//! 直接驱动 CarLife 扮演手机的会话状态机：连接、握手的各步、能力的报告、告别与车机的重新接入。

mod support;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::endpoint::{SinkNotice, SinkRequest};
use box_model::status::EndReason;
use box_model::video::Size;
use box_types::stream::{ConnId, ConnectRequest, Notice};
use box_types::{Input, Instant, Machine};
use bytes::BytesMut;
use proto_carlife::auth;
use proto_carlife::car::{Basis, Car, Profile, MICROPHONE};
use proto_carlife::cipher::Cipher;
use proto_carlife::head_unit::{public_key, unseal};
use proto_carlife::message::{
    self, car, key, phone, Device, Encoder, Feature, FrameRate, Matched, Module, Pressed, Version,
};
use proto_carlife::sink::{Medium, Settings, BEAT, FEATURES_WITHIN, LEAVE_WITHIN};
use proto_carlife::wire::Channel;
use support::{closed, notices, only_offer, plan, sealed, settings, Driven};

const MILLISECOND: Duration = Duration::from_millis(1);

fn size(width: u16, height: u16) -> Size {
    Size { width, height }
}

fn version(major: u32) -> Vec<u8> {
    Version { major, minor: 0 }.encode().to_vec()
}

fn stop() -> SinkRequest {
    SinkRequest::Stop(EndReason::Requested)
}

/// 各条通道的连接的编号，依通道的顺序。
fn conns(driven: &Driven) -> Vec<ConnId> {
    Channel::ALL.map(|channel| driven.conn(channel)).into()
}

/// 功能表中的各项：名称与取值。
fn listed(body: &[u8]) -> Vec<(String, i32)> {
    let mut listed = Vec::new();
    Feature::parse_list(body, |feature| {
        listed.push((feature.name.to_owned(), feature.value));
    })
    .expect("功能表合乎编码");
    listed
}

#[test]
fn the_ports_are_those_of_the_medium() {
    let expected = [
        (
            Medium::Network,
            [7240, 8240, 9240, 9241, 9242, 9340],
            Module::WIRELESS,
        ),
        (
            Medium::Multiplexed,
            [7210, 8210, 9210, 9211, 9212, 9310],
            Module::MULTIPLEXED,
        ),
    ];
    for (medium, ports, kind) in expected {
        let mapped: Vec<u16> = Channel::ALL.map(|channel| medium.port(channel)).into();
        assert_eq!(mapped, ports);
        for channel in Channel::ALL {
            assert_eq!(medium.channel(medium.port(channel)), Some(channel));
        }
        assert_eq!(medium.channel(7200), None);
        assert_eq!(medium.channel(0), None);
        assert_eq!(medium.kind(), kind);

        // 状态机开始时在这些端口上等待：器材在构造时核对。
        let driven = Driven::with(Settings {
            medium,
            ..settings()
        });
        assert_eq!(driven.sink.inner().settings().medium, medium);
    }
    assert_eq!(
        Medium::Network.channel(7210),
        None,
        "另一种介质的端口不承载通道"
    );
    assert_eq!(Medium::Multiplexed.channel(7240), None);
    assert_eq!(Medium::default(), Medium::Network);
    assert_eq!((Module::WIRELESS, Module::MULTIPLEXED), (5, 8));
}

#[test]
fn a_connection_on_a_port_that_carries_no_channel_is_closed() {
    let mut driven = Driven::new();
    let accepted = |port, conn| {
        Input::Below(Notice::Accepted {
            port,
            conn: ConnId(conn),
            from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
        })
    };
    assert_eq!(closed(&driven.feed(accepted(5000, 77))), [ConnId(77)]);
    assert_eq!(closed(&driven.feed(accepted(7210, 78))), [ConnId(78)]);

    // 与它无关的通知不引起任何动作。
    let request = ConnectRequest(1);
    let conn = ConnId(99);
    let bytes = BytesMut::from(&[1, 2, 3][..]);
    let unrelated = [
        Notice::Connected { request, conn },
        Notice::ConnectFailed { request },
        Notice::Data { conn, bytes },
        Notice::Closed { conn },
    ];
    for notice in unrelated {
        assert!(driven.feed(Input::Below(notice)).is_empty());
    }
    assert!(driven.feed(Input::Tick).is_empty());
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn the_version_is_answered_and_the_features_of_the_car_are_asked_for() {
    let mut driven = Driven::new();
    driven.connect_all();
    assert!(driven.said_nothing(), "车机给出版本之前手机不发送");
    assert_eq!(driven.sink.next_wake(), None, "版本相符之前没有心跳");

    assert!(driven
        .say(Channel::Command, car::VERSION, &version(1))
        .is_empty());
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 2);
    assert_eq!(said[0], (phone::MATCH, Matched(true).encode().to_vec()));
    assert_eq!(said[1].0, phone::FEATURES_WANTED);
    // 询问时附上手机一侧的几项：不压缩声音，不主动要求加密，连接的方式。
    let own = [
        ("AAC_SUPPORT".to_owned(), 0),
        ("CONTENT_ENCRYPTION".to_owned(), 0),
        ("CONNECT_TYPE".to_owned(), 5),
    ];
    assert_eq!(listed(&said[1].1), own);
    let known = driven.sink.inner().car();
    assert_eq!(known.version, Some(Version { major: 1, minor: 0 }));
    assert_eq!(known.profile(), Some(Profile::Kept));
    assert_eq!(
        driven.sink.next_wake(),
        Some(driven.now + BEAT),
        "版本相符之后开始计心跳"
    );

    // 经复用通道连接时报告的连接方式不同；其余版本的车机同样相符。
    for major in [3, 4] {
        let multiplexed = Settings {
            medium: Medium::Multiplexed,
            ..settings()
        };
        let mut driven = Driven::with(multiplexed);
        driven.connect_all();
        driven.say(Channel::Command, car::VERSION, &version(major));
        let said = driven.said(Channel::Command);
        assert_eq!(said[0], (phone::MATCH, Matched(true).encode().to_vec()));
        assert_eq!(listed(&said[1].1)[2], ("CONNECT_TYPE".to_owned(), 8));
        assert_eq!(driven.sink.inner().car().profile(), Some(Profile::Repeated));
    }
}

#[test]
fn nothing_but_the_version_is_heeded_before_the_versions_match() {
    let mut driven = Driven::new();
    driven.connect_all();
    let screen = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 0,
    };
    let early: [(u32, Vec<u8>); 8] = [
        (car::DEVICE, Device::default().encode().to_vec()),
        (car::STATISTICS, message::with_text("statistics").to_vec()),
        (car::CHALLENGE, message::with_text("2.0;q1w2e3").to_vec()),
        (car::FEATURES, Vec::new()),
        (car::ENCODER, screen.encode().to_vec()),
        (car::START, Vec::new()),
        (car::KEY_RECEIVED, Vec::new()),
        // 不可读的正文此时同样不予理会。
        (car::ENCODER, vec![0x0B]),
    ];
    for (id, body) in early {
        assert!(
            driven.say(Channel::Command, id, &body).is_empty(),
            "{id:#x}"
        );
    }
    assert!(driven.said_nothing());
    assert_eq!(driven.sink.inner().car(), &Car::default());

    // 连接仍在：版本到达之后握手仍然进行。
    driven.say(Channel::Command, car::VERSION, &version(1));
    assert_eq!(driven.said(Channel::Command).len(), 2);
}

#[test]
fn a_version_that_is_not_supported_is_answered_so_and_the_car_is_left_alone() {
    for major in [0, 2, 5] {
        let mut driven = Driven::new();
        driven.connect_all();
        let outputs = driven.say(Channel::Command, car::VERSION, &version(major));
        assert!(outputs.is_empty(), "各条连接不随即关闭：答复尚待车机读到");
        assert_eq!(
            driven.said(Channel::Command),
            [(phone::MATCH, Matched(false).encode().to_vec())]
        );
        assert_eq!(driven.sink.inner().car(), &Car::default());
        // 此后车机发来的内容不再处理。
        assert!(driven.screen(1280, 720).is_empty());

        // 车机读到答复之后自行断开：其余的连接随之关闭。没有报告过能力，不报告结束。
        let outputs = driven.close(Channel::Command);
        assert_eq!(closed(&outputs).len(), 5, "{major}");
        assert!(notices(&outputs).is_empty());
        assert_eq!(driven.sink.next_wake(), None);
    }
}

#[test]
fn a_second_version_ends_the_connection() {
    let mut driven = Driven::new();
    driven.greet();
    let outputs = driven.say(Channel::Command, car::VERSION, &version(1));
    assert_eq!(closed(&outputs), conns(&driven));
    assert!(notices(&outputs).is_empty(), "没有报告过能力时不报告结束");

    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let outputs = driven.say(Channel::Command, car::VERSION, &version(1));
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
    assert_eq!(closed(&outputs).len(), 6);
}

#[test]
fn the_phone_tells_its_device_once_when_the_car_tells_or_asks() {
    let mut driven = Driven::new();
    driven.greet();
    // 车机的统计信息到达：手机交出自身的设备信息。
    let statistics = message::with_text("statistics");
    driven.say(Channel::Command, car::STATISTICS, &statistics);
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, phone::DEVICE);
    let told = Device::parse(&said[0].1).expect("设备信息合乎编码");
    assert_eq!(told, settings().phone);
    assert_eq!(
        (told.os.as_str(), told.brand.as_str(), told.model.as_str()),
        ("Android", "CastLink", "Relay")
    );
    assert_eq!((told.release.as_str(), told.sdk.as_str()), ("11", "30"));
    assert_eq!((told.level, told.app.as_str()), (30, "4.0.0"));

    // 此后车机的设备信息、又一次统计信息均不再引出它。
    let device = Device {
        model: "Head Unit".into(),
        ..Device::default()
    };
    assert!(driven
        .say(Channel::Command, car::DEVICE, &device.encode())
        .is_empty());
    driven.say(Channel::Command, car::STATISTICS, &statistics);
    assert!(driven.said(Channel::Command).is_empty());
    assert_eq!(driven.sink.inner().car().device, Some(device));
}

#[test]
fn the_device_of_the_car_alone_also_brings_the_device_of_the_phone() {
    let mut driven = Driven::new();
    for _ in 0..2 {
        driven.greet();
        let device = Device::default().encode();
        driven.say(Channel::Command, car::DEVICE, &device);
        let said = driven.said(Channel::Command);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, phone::DEVICE);
        // 下一次连接再交一次。
        driven.close(Channel::Touch);
    }
}

#[test]
fn what_the_car_can_take_is_offered_once_its_screen_and_features_are_known() {
    let mut driven = Driven::new();
    driven.greet();
    assert!(
        driven.list(&[(Feature::MICROPHONE, 0)]).is_empty(),
        "显示区域尚未得知"
    );
    let offer = only_offer(&driven.screen(1280, 720));
    let basis = Basis {
        screen: size(1280, 720),
        frame_rate: 0,
        microphone: true,
        sound: true,
        media_fixed: false,
    };
    assert_eq!(offer, basis.offer(30));
    assert!(driven.sink.inner().car().features.listed);

    // 先后相反：显示区域先到时等待功能表，功能表到达即报告。
    let mut driven = Driven::new();
    driven.greet();
    assert!(driven.screen(1280, 720).is_empty(), "等待功能表");
    assert_eq!(only_offer(&driven.list(&[])), offer);
    // 同样的报告再次到达时不再报告。
    assert!(driven.list(&[]).is_empty());
    assert!(driven.screen(1280, 720).is_empty());
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn a_car_that_never_lists_its_features_is_offered_as_far_as_is_known() {
    assert_eq!(FEATURES_WITHIN, Duration::from_secs(1));
    let mut driven = Driven::new();
    driven.greet();
    // 显示区域的报告晚于版本：报告能力的时刻与心跳的时刻各不相同，先到的先唤醒。
    driven.advance(Duration::from_millis(300));
    assert!(driven.screen(800, 480).is_empty());
    assert_eq!(driven.sink.next_wake(), Some(Instant::ORIGIN + BEAT));
    assert!(driven.advance(FEATURES_WITHIN - MILLISECOND).is_empty());
    assert_eq!(driven.sink.next_wake(), Some(driven.now + MILLISECOND));
    let offer = only_offer(&driven.advance(MILLISECOND));
    let video = offer.video.as_ref().expect("车机有屏幕");
    assert_eq!(video.sizes[0], size(800, 480));
    assert_eq!(offer.microphone, [MICROPHONE], "没有声明的各项按缺省对待");

    // 功能表仍未到达而显示区域有变：已报告过能力，不再等待，随即再次报告。
    let again = only_offer(&driven.screen(1024, 600));
    assert_eq!(
        again.video.map(|video| video.sizes[0]),
        Some(size(1024, 600))
    );

    // 功能表此后才到：没有使能力改变时不再报告，使能力改变时再次报告。
    assert!(driven.list(&[]).is_empty());
    let offer = only_offer(&driven.list(&[(Feature::MICROPHONE, 1)]));
    assert!(offer.microphone.is_empty());
    assert!(driven.advance(Duration::from_secs(5)).is_empty());
}

#[test]
fn what_the_car_tells_before_its_screen_waits_for_the_screen() {
    let mut driven = Driven::new();
    driven.greet();
    // 麦克风模块的状态先于显示区域到达：显示区域未知，既不报告能力，也不开始等待。
    let module = Module::MICROPHONE;
    let elsewhere = Module { module, status: 1 }.encode();
    assert!(driven
        .say(Channel::Command, car::MODULE, &elsewhere)
        .is_empty());
    assert_eq!(driven.sink.next_wake(), Some(driven.now + BEAT));

    driven.screen(1280, 720);
    let offer = only_offer(&driven.advance(FEATURES_WITHIN));
    assert!(offer.microphone.is_empty(), "此前得知的状态计入能力");
}

#[test]
fn a_second_screen_within_the_wait_does_not_put_the_offer_off() {
    let mut driven = Driven::new();
    driven.greet();
    driven.screen(800, 480);
    assert!(driven.advance(Duration::from_millis(600)).is_empty());
    assert!(driven.screen(1280, 720).is_empty());
    assert!(driven.advance(Duration::from_millis(399)).is_empty());
    // 自第一次报告起计；报告的是最近一次给出的显示区域。
    let offer = only_offer(&driven.advance(MILLISECOND));
    assert_eq!(
        offer.video.map(|video| video.sizes[0]),
        Some(size(1280, 720))
    );
}

#[test]
fn a_change_in_what_the_car_can_take_is_offered_again() {
    let mut driven = Driven::new();
    let first = driven.offered(1280, 720);

    let second = only_offer(&driven.screen(800, 480));
    assert_ne!(first, second);
    assert_eq!(
        second.video.map(|video| video.sizes[0]),
        Some(size(800, 480))
    );

    // 车机此后告知的麦克风模块的状态。
    let microphone = |status| {
        let module = Module::MICROPHONE;
        Module { module, status }.encode()
    };
    let third = only_offer(&driven.say(Channel::Command, car::MODULE, &microphone(1)));
    assert!(third.microphone.is_empty());
    assert!(
        driven
            .say(Channel::Command, car::MODULE, &microphone(1))
            .is_empty(),
        "没有变化时不再报告"
    );
    // 其他模块的状态与能力无关。
    for module in [Module::PHONE, Module::NAVIGATION, Module::CONNECTION] {
        let other = Module { module, status: 1 }.encode();
        assert!(driven.say(Channel::Command, car::MODULE, &other).is_empty());
    }

    // 功能表的各项在已知的各项之上累积。
    let fourth = only_offer(&driven.list(&[(Feature::SOUND_PATH, 1)]));
    assert!(fourth.audio.media.is_empty());
    assert!(fourth.microphone.is_empty(), "此前得知的麦克风一项仍在");

    let fifth = only_offer(&driven.say(Channel::Command, car::MODULE, &microphone(0)));
    assert_eq!(fifth.microphone, [MICROPHONE]);
}

#[test]
fn a_screen_out_of_range_ends_the_connection() {
    for (width, height) in [(15, 720), (1280, 15), (16_385, 720), (1280, 16_385), (0, 0)] {
        let mut driven = Driven::new();
        driven.greet();
        let outputs = driven.screen(width, height);
        assert_eq!(closed(&outputs).len(), 6, "{width}×{height}");
        assert!(notices(&outputs).is_empty());
    }
    // 范围的两端仍被报告。
    for (width, height) in [(16, 16), (16_384, 16_384)] {
        let mut driven = Driven::new();
        let offer = driven.offered(width, height);
        assert_eq!(
            offer.video.map(|video| video.sizes[0]),
            Some(size(width, height))
        );
    }
    // 报告过能力之后的同样结束，并报告一次。
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let outputs = driven.screen(15, 15);
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
}

#[test]
fn the_challenge_of_the_car_is_answered_from_the_device_of_the_phone() {
    let challenge = message::with_text("2.0;q1w2e3");
    let mut driven = Driven::new();
    driven.greet();
    assert!(driven
        .say(Channel::Command, car::CHALLENGE, &challenge)
        .is_empty());
    let expected = auth::answer("CastLink", "Relay", "30", "2.0;q1w2e3").expect("可以应答");
    let answer = message::with_text(&expected).to_vec();
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ANSWER, answer.clone())]
    );

    // 车机告知通过：手机确认；车机告知认证结束：手机再次询问各项功能。
    let passed = message::with_flag(true);
    assert!(driven
        .say(Channel::Command, car::VERDICT, &passed)
        .is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::VERDICT_SEEN, passed.to_vec())]
    );
    driven.say(Channel::Command, car::AUTHENTICATED, &[]);
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, phone::FEATURES_WANTED);

    // 应答取决于设定中报告给车机的设备信息。
    let mut other = settings();
    other.phone.brand = "Other".into();
    let mut driven = Driven::with(other);
    driven.greet();
    driven.say(Channel::Command, car::CHALLENGE, &challenge);
    let said = driven.said(Channel::Command);
    assert_eq!(said[0].0, phone::ANSWER);
    assert_ne!(said[0].1, answer);
}

#[test]
fn a_failed_or_unanswerable_authentication_ends_the_connection() {
    let failed = [SinkNotice::Ended(EndReason::AuthenticationFailed)];

    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let refused = message::with_flag(false);
    let outputs = driven.say(Channel::Command, car::VERDICT, &refused);
    assert_eq!(notices(&outputs), failed);
    assert_eq!(closed(&outputs).len(), 6);

    // 手机无从应答的挑战。
    for challenge in ["1.0;q1w2e3", "2.0;", "nothing"] {
        let mut driven = Driven::new();
        driven.offered(1280, 720);
        let body = message::with_text(challenge);
        let outputs = driven.say(Channel::Command, car::CHALLENGE, &body);
        assert_eq!(notices(&outputs), failed, "{challenge}");
        assert!(driven.said_nothing());
    }
}

#[test]
fn a_car_that_wants_encryption_is_asked_for_its_key_once() {
    let mut driven = Driven::new();
    driven.greet();
    assert!(driven.list(&[(Feature::ENCRYPTION, 1)]).is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::PUBLIC_KEY_WANTED, vec![])]
    );
    driven.list(&[(Feature::ENCRYPTION, 1)]);
    assert!(
        driven.said(Channel::Command).is_empty(),
        "一次连接之内只索取一次"
    );
    assert!(!driven.sink.inner().sealed());

    // 不要求加密的车机不被索取。
    let mut driven = Driven::new();
    driven.greet();
    driven.list(&[(Feature::ENCRYPTION, 0), (Feature::MICROPHONE, 0)]);
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn once_the_key_is_handed_over_what_is_sent_is_sealed_and_once_confirmed_what_arrives_too() {
    let mut driven = Driven::new();
    driven.greet();
    driven.list(&[(Feature::ENCRYPTION, 1)]);
    driven.said(Channel::Command);
    let public = message::with_text(&public_key());
    assert!(driven
        .say(Channel::Command, car::PUBLIC_KEY, &public)
        .is_empty());

    // 带有密钥的消息本身不加密：其中的密钥已由车机的公钥加密。
    let said = driven.said(Channel::Command);
    let [(phone::KEY, body)] = said.as_slice() else {
        panic!("应当交出加密之后的密钥：{said:?}");
    };
    let key = unseal(message::text(body).expect("密钥以文本给出")).expect("密钥可以还原");
    assert!(
        key.iter().all(u8::is_ascii_alphanumeric),
        "车机把密钥当作一段文本保存：{key:?}"
    );
    let cipher = Cipher::new(&key);

    // 此后手机发出的正文加密，车机发来的尚未加密：车机以明文索取设备信息，得到的是密文。
    let statistics = message::with_text("statistics");
    driven.say(Channel::Command, car::STATISTICS, &statistics);
    let bytes = driven.pull(Channel::Command, usize::MAX);
    let length = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
    assert_eq!(bytes.len(), 8 + length, "包头为明文，其中是密文的长度");
    assert_eq!(length % 16, 0);
    assert_eq!(bytes[4..8], phone::DEVICE.to_be_bytes());
    let mut device = BytesMut::from(&bytes[8..]);
    cipher.open(&mut device).expect("以交出的密钥加密");
    assert_eq!(Device::parse(&device), Ok(settings().phone));
    assert!(!driven.sink.inner().sealed());

    // 车机确认收到密钥：此后它发来的正文同样加密。没有正文的消息不加密。
    assert!(driven
        .say(Channel::Command, car::KEY_RECEIVED, &[])
        .is_empty());
    assert!(driven.sink.inner().sealed());
    driven.cipher = Some(cipher);
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::CIPHER_READY, vec![])]
    );
    let offer = driven.offered_after_greeting(1280, 720);
    assert_eq!(
        offer.video.map(|video| video.sizes[0]),
        Some(size(1280, 720))
    );
}

#[test]
fn a_body_that_does_not_open_under_the_key_ends_the_connection() {
    // 车机在内容加密生效之后发来明文。
    let mut driven = sealed();
    driven.offered_after_greeting(1280, 720);
    driven.cipher = None;
    let outputs = driven.screen(800, 480);
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
    assert_eq!(closed(&outputs).len(), 6);

    // 长度是整块而填充不符的正文。
    let mut driven = sealed();
    driven.cipher = None;
    let outputs = driven.say(Channel::Voice, car::MICROPHONE, &[0x5A; 32]);
    assert_eq!(closed(&outputs).len(), 6);
    assert!(notices(&outputs).is_empty(), "没有报告过能力");
}

#[test]
fn a_key_out_of_turn_or_one_that_cannot_be_used_ends_the_connection() {
    let public = message::with_text(&public_key());

    // 没有索取过公钥时到达的公钥；没有交出过密钥时到达的确认。
    for (id, body) in [(car::PUBLIC_KEY, &public[..]), (car::KEY_RECEIVED, &[][..])] {
        let mut driven = Driven::new();
        driven.greet();
        let outputs = driven.say(Channel::Command, id, body);
        assert_eq!(closed(&outputs).len(), 6, "{id:#x}");
    }
    // 已索取公钥而尚未交出密钥时到达的确认。
    let mut driven = Driven::new();
    driven.greet();
    driven.list(&[(Feature::ENCRYPTION, 1)]);
    let outputs = driven.say(Channel::Command, car::KEY_RECEIVED, &[]);
    assert_eq!(closed(&outputs).len(), 6);

    // 无法使用的公钥：双方无从就加密达成一致。
    for text in ["AAAA", "不是 base64"] {
        let mut driven = Driven::new();
        driven.offered(1280, 720);
        driven.list(&[(Feature::ENCRYPTION, 1)]);
        let body = message::with_text(text);
        let outputs = driven.say(Channel::Command, car::PUBLIC_KEY, &body);
        let failed = SinkNotice::Ended(EndReason::NegotiationFailed);
        assert_eq!(notices(&outputs), [failed], "{text}");
    }
    // 公钥的消息不可读。
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    driven.list(&[(Feature::ENCRYPTION, 1)]);
    let outputs = driven.say(Channel::Command, car::PUBLIC_KEY, &[0x0B]);
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);

    // 内容加密生效之后再次到达的公钥与确认。
    for (id, body) in [(car::PUBLIC_KEY, &public[..]), (car::KEY_RECEIVED, &[][..])] {
        let mut driven = sealed();
        let outputs = driven.say(Channel::Command, id, body);
        assert_eq!(closed(&outputs).len(), 6, "{id:#x}");
        assert!(!driven.sink.inner().sealed());
    }
}

/// 车机要求内容加密并交出公钥：返回手机为本次连接生成的密钥。
fn key_of(driven: &mut Driven) -> [u8; 16] {
    driven.greet();
    driven.list(&[(Feature::ENCRYPTION, 1)]);
    driven.said(Channel::Command);
    let public = message::with_text(&public_key());
    driven.say(Channel::Command, car::PUBLIC_KEY, &public);
    let said = driven.said(Channel::Command);
    let text = message::text(&said[0].1).expect("密钥以文本给出");
    unseal(text).expect("密钥可以还原")
}

#[test]
fn each_connection_gets_a_key_of_its_own() {
    let mut driven = Driven::new();
    let first = key_of(&mut driven);
    driven.close(Channel::Command);
    let second = key_of(&mut driven);
    assert_ne!(first, second);

    // 密钥由设定中的种子生成：同一粒种子给出同样的密钥，另一粒种子给出另一把。
    assert_eq!(key_of(&mut Driven::new()), first);
    let other = Settings {
        seed: [8; 32],
        ..settings()
    };
    assert_ne!(key_of(&mut Driven::with(other)), first);
}

#[test]
fn a_message_that_does_not_read_ends_the_connection() {
    let unreadable: [(u32, &[u8]); 11] = [
        (car::VERSION, &[0x0B]),
        (car::DEVICE, &[0x0B]),
        (car::CHALLENGE, &[0x0B]),
        (car::VERDICT, &[0x0B]),
        (car::FEATURES, &[0x0B]),
        (car::MODULE, &[0x0B]),
        (car::ENCODER, &[0x0B]),
        (car::FRAME_RATE, &[0x0B]),
        // 必需的字段缺失。
        (car::MODULE, &[]),
        (car::ENCODER, &[]),
        (car::FRAME_RATE, &[]),
    ];
    for (id, body) in unreadable {
        let mut driven = Driven::new();
        driven.offered(1280, 720);
        let outputs = driven.say(Channel::Command, id, body);
        let broken = SinkNotice::Ended(EndReason::Internal);
        assert_eq!(notices(&outputs), [broken], "{id:#x} {body:?}");
        assert_eq!(closed(&outputs).len(), 6);
        assert_eq!(driven.sink.inner().car(), &Car::default());
    }
}

#[test]
fn a_header_that_declares_too_long_a_body_ends_the_connection() {
    // 命令与触控通道的长度字段只有 16 位，无从超出上限；语音通道上声明 65537 字节。
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let header = [0, 1, 0, 1, 0, 0, 0, 0, 0, 5, 0x80, 1];
    let outputs = driven.say_bytes(Channel::Voice, &header);
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
    assert_eq!(closed(&outputs).len(), 6);

    // 长度恰为上限时仍然等待其余的字节。
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let header = [0, 1, 0, 0, 0, 0, 0, 0, 0, 5, 0x80, 1];
    assert!(driven.say_bytes(Channel::Voice, &header).is_empty());
}

#[test]
fn messages_the_phone_does_not_know_and_channels_it_does_not_read_are_passed_over() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let passed_over = [
        (Channel::Command, 0x0001_8055),
        (Channel::Command, car::PAUSE_MEDIA),
        (Channel::Command, car::CIPHER_ON),
        (Channel::Video, 0x0002_8001),
        (Channel::Media, 0x0003_8001),
        (Channel::Guidance, 0x0004_8001),
        (Channel::Voice, 0x0005_8009),
        (Channel::Touch, 0x0006_8009),
    ];
    for (channel, id) in passed_over {
        assert!(driven.say(channel, id, &[1, 2, 3]).is_empty(), "{id:#x}");
    }
    assert!(driven.said_nothing());
    assert!(driven.sink.inner().car().basis().is_some(), "连接仍在");
}

#[test]
fn the_frame_rate_the_car_asks_for_is_acknowledged() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let wanted = FrameRate(15).encode();
    assert!(driven
        .say(Channel::Command, car::FRAME_RATE, &wanted)
        .is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::FRAME_RATE_SET, wanted.to_vec())]
    );
}

#[test]
fn a_connection_the_car_closes_ends_it_all_and_is_told_once_there_was_an_offer() {
    for channel in Channel::ALL {
        let mut driven = Driven::new();
        driven.greet();
        let outputs = driven.close(channel);
        assert_eq!(closed(&outputs).len(), 5, "{channel:?}");
        assert!(notices(&outputs).is_empty(), "没有报告过能力");

        let mut driven = Driven::new();
        driven.offered(1280, 720);
        let closing = driven.conn(channel);
        let outputs = driven.close(channel);
        assert_eq!(
            notices(&outputs),
            [SinkNotice::Ended(EndReason::PeerClosed)],
            "{channel:?}"
        );
        assert_eq!(closed(&outputs).len(), 5);
        assert!(!closed(&outputs).contains(&closing));
        // 回到等待车机接入的状态。
        assert_eq!(driven.sink.next_wake(), None);
        assert_eq!(driven.sink.inner().car(), &Car::default());
    }

    // 只建立了一部分连接时同样如此。
    let mut driven = Driven::new();
    driven.connect(Channel::Command);
    driven.connect(Channel::Video);
    let command = driven.conn(Channel::Command);
    assert_eq!(closed(&driven.close(Channel::Video)), [command]);
}

#[test]
fn a_car_that_connects_again_on_a_port_in_use_starts_over() {
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let old = conns(&driven);

    // 命令通道的端口上又来一条连接：先前的六条到此结束。
    let outputs = driven.connect(Channel::Command);
    assert_eq!(closed(&outputs), old);
    assert_eq!(
        notices(&outputs),
        [SinkNotice::Ended(EndReason::PeerClosed)]
    );

    // 新的连接属于新的一次：其余五条到齐之后仍然握手、报告能力。
    let rest = [
        Channel::Video,
        Channel::Media,
        Channel::Guidance,
        Channel::Voice,
        Channel::Touch,
    ];
    for channel in rest {
        assert!(driven.connect(channel).is_empty());
    }
    driven.say(Channel::Command, car::VERSION, &version(1));
    assert_eq!(driven.said(Channel::Command).len(), 2);
    let offer = driven.offered_after_greeting(800, 480);
    assert_eq!(
        offer.video.map(|video| video.sizes[0]),
        Some(size(800, 480))
    );
}

#[test]
fn a_stop_says_goodbye_and_waits_for_the_car_to_leave() {
    assert_eq!(LEAVE_WITHIN, Duration::from_secs(2));
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let outputs = driven.command(stop());
    assert!(
        outputs.is_empty(),
        "各条连接不随即关闭，被要求停止时也不报告结束"
    );
    assert_eq!(driven.said(Channel::Command), [(phone::EXIT, vec![])]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + LEAVE_WITHIN));
    assert_eq!(driven.sink.inner().car(), &Car::default());

    // 此后车机发来的内容不再处理。
    let home = Pressed(key::HOME).encode();
    assert!(driven.say(Channel::Touch, car::KEY, &home).is_empty());

    // 车机读到之后自行断开。其他通道先断开时等待命令通道；命令通道断开时其余的由手机关闭。
    assert!(driven.close(Channel::Touch).is_empty());
    let outputs = driven.close(Channel::Command);
    assert_eq!(closed(&outputs).len(), 4);
    assert!(notices(&outputs).is_empty());
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn a_car_that_does_not_leave_after_the_goodbye_is_closed_in_time() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let all = conns(&driven);
    driven.command(stop());
    assert!(driven.advance(LEAVE_WITHIN - MILLISECOND).is_empty());
    let outputs = driven.advance(MILLISECOND);
    assert_eq!(closed(&outputs), all);
    assert!(notices(&outputs).is_empty());
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn a_stop_with_no_car_or_a_second_stop_leaves_nothing_waiting() {
    let mut driven = Driven::new();
    assert!(driven.command(stop()).is_empty());
    assert_eq!(driven.sink.next_wake(), None);

    // 没有命令通道时告别无从送达：已有的连接随即关闭。
    driven.connect(Channel::Video);
    driven.connect(Channel::Touch);
    let outputs = driven.command(stop());
    assert_eq!(closed(&outputs).len(), 2);
    assert_eq!(driven.sink.next_wake(), None);

    // 告别期间再次被要求停止：先前的连接随即关闭。
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let all = conns(&driven);
    assert!(driven.command(stop()).is_empty());
    let outputs = driven.command(stop());
    assert_eq!(closed(&outputs), all);
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn the_car_may_come_back_while_the_goodbye_is_still_under_way() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let old = conns(&driven);
    driven.command(stop());

    // 车机尚未断开先前的连接即重新接入：新的六条连接仍然握手、报告能力。
    driven.connect_all();
    driven.say(Channel::Command, car::VERSION, &version(1));
    assert_eq!(driven.said(Channel::Command).len(), 2);
    let offer = driven.offered_after_greeting(1280, 720);
    assert!(offer.video.is_some());

    // 先前的连接到期关闭，新的不受影响。
    let outputs = driven.advance(LEAVE_WITHIN);
    assert_eq!(closed(&outputs), old);
    assert!(notices(&outputs).is_empty());
    assert!(driven.sink.inner().car().basis().is_some());
    let told = driven.command(SinkRequest::Start(plan(1280, 720)));
    assert!(told.is_empty());
    let said = driven.said(Channel::Command);
    assert_eq!(said.last().map(|(id, _)| *id), Some(phone::ENCODER_READY));
}

#[test]
fn a_plan_is_heeded_only_after_an_offer() {
    let mut driven = Driven::new();
    let start = || SinkRequest::Start(plan(800, 480));
    assert!(driven.command(start()).is_empty());
    driven.greet();
    assert!(driven.command(start()).is_empty());
    assert!(
        driven.said(Channel::Command).is_empty(),
        "没有报告过能力时计划无从执行"
    );

    // 此后车机报告显示区域：先前的计划没有被记下，画面的大小不告知车机。
    driven.offered_after_greeting(1280, 720);
    assert!(driven.said(Channel::Command).is_empty());

    // 报告过能力之后下达的计划：其中画面的大小告知车机。
    assert!(driven.command(start()).is_empty());
    let told = Encoder {
        width: 800,
        height: 480,
        frame_rate: 30,
    };
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ENCODER_READY, told.encode().to_vec())]
    );
    // 同一份计划再次下达时不再告知。
    assert!(driven.command(start()).is_empty());
    assert!(driven.said(Channel::Command).is_empty());

    // 没有画面的计划没有可告知车机的大小。
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    let mut blind = plan(1280, 720);
    blind.video = None;
    driven.command(SinkRequest::Start(blind));
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn the_same_screen_again_is_answered_with_the_plan_in_hand() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let told = |width, height| {
        let told = Encoder {
            width,
            height,
            frame_rate: 30,
        };
        [(phone::ENCODER_READY, told.encode().to_vec())]
    };

    // 车机再次报告同样的显示区域：能力没有变化，按现有的计划再次告知画面的大小。
    assert!(driven.screen(1280, 720).is_empty());
    assert_eq!(driven.said(Channel::Command), told(1280, 720));

    // 另一种显示区域：能力改变，等待新的计划，不以原有的计划答复。
    only_offer(&driven.screen(800, 480));
    assert!(driven.said(Channel::Command).is_empty());
    assert!(driven
        .command(SinkRequest::Start(plan(800, 480)))
        .is_empty());
    assert_eq!(driven.said(Channel::Command), told(800, 480));
}

#[test]
fn the_basis_of_the_offer_follows_what_the_car_says() {
    let mut driven = Driven::new();
    driven.greet();
    driven.list(&[
        (Feature::MICROPHONE, 1),
        (Feature::SOUND_PATH, 1),
        (Feature::MEDIA_RATE, 1),
    ]);
    let screen = Encoder {
        width: 1919,
        height: 719,
        frame_rate: 25,
    };
    let offer = only_offer(&driven.say(Channel::Command, car::ENCODER, &screen.encode()));
    let basis = Basis {
        screen: size(1919, 719),
        frame_rate: 25,
        microphone: false,
        sound: false,
        media_fixed: true,
    };
    assert_eq!(driven.sink.inner().car().basis(), Some(basis));
    assert_eq!(offer, basis.offer(30));
    assert_eq!(offer.video.map(|video| video.max_frame_rate), Some(25));

    // 每秒的帧数不超过设定中的上限。
    let slow = Settings {
        max_frame_rate: 20,
        ..settings()
    };
    let offer = Driven::with(slow).offered(1280, 720);
    assert_eq!(offer.video.map(|video| video.max_frame_rate), Some(20));
}
