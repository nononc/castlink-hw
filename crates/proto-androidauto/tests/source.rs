//! 扮演车机的状态机：连接、版本、握手、服务与计划、存活与结束。用例扮演手机，逐条消息核对。

mod support;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{Format, Lane};
use box_model::capability::{Plan, VideoPlan};
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::InputKinds;
use box_model::status::{EndReason, Liveness};
use box_model::video::{Codec, Size};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::Machine;
use proto_androidauto::message::{
    bye, codec, control, key, media, sensing, stream, AudioConfig, Choice, MicrophoneWanted, Offer,
    Open, Ping, Screen, Service, Status, Unit, Version, VideoConfig, RATE_SIXTY, RATE_THIRTY,
};
use proto_androidauto::secure::Suite;
use proto_androidauto::source::{
    channel, density, offer, Settings, HANDSHAKE_LIMIT, LEAVE_LIMIT, MEDIA, MICROPHONE_CHUNK,
    MOST_HANDSHAKE, MOST_UNSENT, PING_EVERY, PORT, QUIET_LIMIT, REDIAL, RETURN_LIMIT, SPEECH,
    SUSPECT_AFTER, VERSION,
};
use proto_androidauto::wire::CONTROL;
use support::{picture, plan, settings, version, Driven};

#[test]
fn it_listens_and_reports_its_version_to_a_phone_that_connects() {
    let mut driven = Driven::new();
    assert_eq!(driven.requested(), [Request::Listen { port: PORT }]);
    assert!(driven.reported().is_empty());

    driven.connect();
    let heard = driven.hear();
    assert_eq!(heard.len(), 1);
    assert_eq!((heard[0].channel, heard[0].id), (CONTROL, control::VERSION));
    assert!(!heard[0].sealed && !heard[0].shared);
    assert_eq!(&heard[0].body[..], [0, 1, 0, 6]);
    assert_eq!(VERSION, Version { major: 1, minor: 6 });
}

#[test]
fn the_port_and_the_limits_are_the_stated_ones() {
    let seconds = Duration::from_secs;
    assert_eq!(PORT, 5288);
    assert_eq!((HANDSHAKE_LIMIT, LEAVE_LIMIT), (seconds(10), seconds(2)));
    assert_eq!(
        (PING_EVERY, SUSPECT_AFTER, QUIET_LIMIT),
        (seconds(2), seconds(5), seconds(10))
    );
    assert_eq!((RETURN_LIMIT, REDIAL), (seconds(15), seconds(2)));
    assert_eq!((MOST_UNSENT, MOST_HANDSHAKE), (1_048_576, 65_536));
    assert_eq!(proto_androidauto::source::KEYFRAME_SPACING, seconds(2));
    assert_eq!(proto_androidauto::source::MICROPHONE_CHUNK, 8_192);
}

/// 状态机在一条新建立的连接上送出的第一段握手字节。
fn hello(driven: &mut Driven) -> Vec<u8> {
    driven.connect();
    let matching = version().answer(Version::MATCH);
    driven.say_plain(CONTROL, control::VERSION_ANSWER, &matching);
    let hello = driven.heard_on(CONTROL, control::HANDSHAKE).concat();
    driven.hang_up();
    hello
}

#[test]
fn every_handshake_draws_fresh_bytes_from_the_seed_of_the_run() {
    let seeded = |seed: u8| {
        Driven::with(proto_androidauto::source::Settings {
            seed: [seed; 32],
            ..settings()
        })
    };
    let (mut first, mut same, mut other) = (seeded(1), seeded(1), seeded(2));
    let opening = hello(&mut first);
    assert!(opening.len() > 100);
    // 相同的种子得出相同的字节，不同的种子得出不同的字节。
    assert_eq!(hello(&mut same), opening);
    assert_ne!(hello(&mut other), opening);
    // 同一次运行中的下一次握手所用的随机字节不同。
    let again = hello(&mut first);
    assert_ne!(again, opening);
    assert_eq!(hello(&mut same), again);
}

#[test]
fn only_one_phone_is_served_at_a_time() {
    let mut driven = Driven::under_way();
    let first = driven.conn;
    let second = ConnId(90);
    driven.below(Notice::Accepted {
        port: PORT,
        conn: second,
        from: SocketAddr::new(Ipv4Addr::new(192, 0, 2, 20).into(), 5),
    });
    assert_eq!(driven.requested(), [Request::Close { conn: second }]);
    // 被关闭的连接上到达的字节、它的断开均不影响正在进行的投屏。
    driven.below(Notice::Data {
        conn: second,
        bytes: bytes::BytesMut::from(&b"junk"[..]),
    });
    driven.below(Notice::Closed { conn: second });
    assert!(driven.reported().is_empty() && driven.requested().is_empty());
    assert_eq!(driven.conn, first);
    driven.say(CONTROL, control::PING, &Ping { timestamp: 5 }.write());
    assert_eq!(driven.heard_on(CONTROL, control::PONG).len(), 1);
}

#[test]
fn a_phone_whose_version_does_not_match_is_dropped_without_a_report() {
    // 版本不相符；答复不足六个字节；答复的不是版本。
    let answers: [(u16, Vec<u8>); 3] = [
        (
            control::VERSION_ANSWER,
            version().answer(Version::MISMATCH).to_vec(),
        ),
        (control::VERSION_ANSWER, vec![0, 1, 0]),
        (control::AUTHENTICATED, Status::SUCCESS.write().to_vec()),
    ];
    for (id, body) in answers {
        let mut driven = Driven::new();
        driven.connect();
        driven.requested();
        driven.say_plain(CONTROL, id, &body);
        assert!(driven.closed(), "{id}");
        assert!(driven.reported().is_empty());
        assert!(driven.jobs.is_empty(), "不相符时不开始握手");
        // 此后另一部手机可以接入。
        driven.greet();
    }
}

#[test]
fn the_handshake_is_given_a_limited_time() {
    let mut driven = Driven::new();
    driven.connect();
    driven.requested();
    assert_eq!(
        driven.machine.next_wake(),
        Some(driven.now + HANDSHAKE_LIMIT)
    );
    driven.pass(HANDSHAKE_LIMIT - Duration::from_millis(1));
    assert!(driven.requested().is_empty());
    driven.pass(Duration::from_millis(1));
    assert!(driven.closed());
    assert!(driven.reported().is_empty());
    assert_eq!(driven.machine.next_wake(), None);

    // 握手进行到一半而不再继续的手机同样如此。
    let mut driven = Driven::new();
    driven.connect();
    driven.pass(Duration::from_secs(4));
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MATCH),
    );
    driven.requested();
    driven.pass(Duration::from_secs(5));
    assert!(driven.requested().is_empty());
    driven.pass(Duration::from_secs(1));
    assert!(driven.closed());
}

#[test]
fn the_handshake_leaves_what_is_known_of_the_phone() {
    for suite in Suite::ALL {
        let mut driven = Driven::with(proto_androidauto::source::Settings {
            suites: vec![suite],
            ..settings()
        });
        driven.requested();
        driven.greet();
        let phone = driven.machine.inner().phone();
        assert_eq!(phone.version, Some(version()));
        assert_eq!(phone.suite, Some(suite));
        assert_eq!((phone.name.as_str(), &phone.failure), ("", &None));
        assert!(driven.reported().is_empty(), "握手完成时尚不报告能力");
        assert!(driven.requested().is_empty());
    }
}

#[test]
fn handshake_bytes_that_arrive_while_a_step_is_running_wait_for_it() {
    let mut driven = Driven::new();
    driven.connect();
    driven.hear();
    driven.held = true;
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MATCH),
    );
    assert_eq!(driven.jobs.len(), 1, "握手的第一步已交出");
    driven.work();
    let hello = driven.heard_on(CONTROL, control::HANDSHAKE).concat();
    assert!(!hello.is_empty());

    // 手机的应答分两条消息到达；第一条引出一步计算，其执行期间第二条到达。
    let reply = {
        use box_types::Job;
        let work = proto_androidauto::secure::Work::accept(
            support::seed(200),
            support::phone_identity(),
            &[],
            hello,
        );
        work.run()
    };
    let (first, second) = reply.outgoing.split_at(reply.outgoing.len() / 2);
    driven.say_plain(CONTROL, control::HANDSHAKE, first);
    assert_eq!(driven.jobs.len(), 1);
    driven.say_plain(CONTROL, control::HANDSHAKE, second);
    assert_eq!(driven.jobs.len(), 1, "上一步执行期间不交出下一步");
    driven.work();
    // 上一步完成之后，留待交付的字节随即交出；此时手机的应答到齐，状态机送来它的第二段字节。
    assert_eq!(driven.jobs.len(), 1);
    assert!(driven.heard_on(CONTROL, control::HANDSHAKE).is_empty());
    driven.work();
    assert!(driven.jobs.is_empty());
    assert!(!driven
        .heard_on(CONTROL, control::HANDSHAKE)
        .concat()
        .is_empty());
}

#[test]
fn too_many_handshake_bytes_waiting_drop_the_phone() {
    let mut driven = Driven::new();
    driven.connect();
    driven.held = true;
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MATCH),
    );
    driven.requested();
    let chunk = vec![0; 16 * 1024];
    for _ in 0..MOST_HANDSHAKE / chunk.len() {
        driven.say_plain(CONTROL, control::HANDSHAKE, &chunk);
    }
    assert!(driven.requested().is_empty(), "恰为上限时仍然留待交付");
    driven.say_plain(CONTROL, control::HANDSHAKE, &[0]);
    assert!(driven.closed());
    driven.hear();
    // 已交出的一步完成时，它所属的连接已不存在：结果被丢弃。
    driven.work();
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
    assert!(driven.requested().is_empty());
}

#[test]
fn a_step_that_finishes_for_a_connection_that_moved_on_is_dropped() {
    // 其间另一条连接已经建立：它的握手不受影响。
    let mut driven = Driven::new();
    driven.connect();
    driven.held = true;
    let matching = version().answer(Version::MATCH);
    driven.say_plain(CONTROL, control::VERSION_ANSWER, &matching);
    driven.hang_up();
    driven.connect();
    driven.hear();
    driven.work();
    assert!(driven.hear().is_empty() && driven.jobs.is_empty());
    driven.held = false;
    driven.shake_hands();
    assert_eq!(driven.heard_on(CONTROL, control::AUTHENTICATED).len(), 1);

    // 其间会话要求停止：连接只是在等待手机断开，握手不再继续。
    let mut driven = Driven::new();
    driven.connect();
    driven.held = true;
    driven.say_plain(CONTROL, control::VERSION_ANSWER, &matching);
    driven.above(SourceRequest::Stop(EndReason::Requested));
    driven.hear();
    driven.requested();
    driven.work();
    assert!(driven.hear().is_empty() && driven.jobs.is_empty());
    driven.pass(LEAVE_LIMIT);
    assert!(driven.closed());
}

#[test]
fn a_connection_that_only_waits_for_the_phone_to_leave_gives_way_to_a_new_one() {
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    let old = driven.conn;
    // 手机没有断开旧的连接，径自建立新的连接。
    driven.greet();
    assert_eq!(driven.requested(), [Request::Close { conn: old }]);
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
    // 旧连接的时限不再有效。
    driven.pass(LEAVE_LIMIT);
    assert!(driven.requested().is_empty() && driven.reported().is_empty());
}

#[test]
fn a_handshake_that_fails_is_remembered_and_the_phone_is_let_go() {
    let mut driven = Driven::new();
    driven.connect();
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MATCH),
    );
    driven.hear();
    driven.requested();
    driven.say_plain(CONTROL, control::HANDSHAKE, &[9; 50]);
    let failure = driven.machine.inner().phone().failure.clone();
    assert!(failure.is_some_and(|reason| !reason.is_empty()));
    assert!(driven.reported().is_empty());
    // 手机得到一条告警；连接留待它取走告警之后断开，至多等待一段时间。
    let alert = driven.heard_on(CONTROL, control::HANDSHAKE).concat();
    assert_eq!(alert.first(), Some(&21), "{alert:?}");
    assert!(driven.requested().is_empty());
    assert_eq!(driven.machine.next_wake(), Some(driven.now + LEAVE_LIMIT));
    // 其间手机送来的消息不予理会。
    driven.say_plain(CONTROL, control::HANDSHAKE, &[9; 50]);
    assert!(driven.jobs.is_empty() && driven.hear().is_empty());
    driven.pass(LEAVE_LIMIT);
    assert!(driven.closed());

    // 下一次握手完成时，失败的原因清除。
    driven.greet();
    assert_eq!(driven.machine.inner().phone().failure, None);
}

#[test]
fn anything_but_handshake_bytes_during_the_handshake_drops_the_phone() {
    for (channel, id) in [(CONTROL, control::SERVICES_WANTED), (1, control::HANDSHAKE)] {
        let mut driven = Driven::new();
        driven.connect();
        driven.held = true;
        driven.say_plain(
            CONTROL,
            control::VERSION_ANSWER,
            &version().answer(Version::MATCH),
        );
        driven.requested();
        driven.say_plain(channel, id, &[1, 2, 3]);
        assert!(driven.closed(), "{channel} {id}");
        assert!(driven.reported().is_empty());
    }
    // 对方是否仍在的询问在握手期间同样得到答复。
    let mut driven = Driven::new();
    driven.connect();
    driven.held = true;
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MATCH),
    );
    driven.requested();
    driven.say_plain(CONTROL, control::PING, &[8, 5]);
    assert_eq!(driven.heard_on(CONTROL, control::PONG), [[8, 5]]);
    assert!(driven.requested().is_empty());
}

#[test]
fn after_the_handshake_only_the_keepalive_may_go_in_the_clear() {
    // 尚未报告能力时，违反协议的连接只是被关闭。
    let mut driven = Driven::new();
    driven.greet();
    driven.say_plain(CONTROL, control::SERVICES_WANTED, &[]);
    assert!(driven.closed());
    assert!(driven.reported().is_empty());

    // 已报告能力之后报告结束。
    let mut driven = Driven::under_way();
    driven.say_plain(channel::VIDEO, media::DATA, &picture(0x65, 10));
    assert!(driven.closed());
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );

    // 询问与答复不论是否加密均可。
    let mut driven = Driven::under_way();
    let ping = Ping { timestamp: 77 }.write();
    driven.say_plain(CONTROL, control::PING, &ping);
    driven.say(CONTROL, control::PING, &ping);
    driven.say_plain(CONTROL, control::PONG, &ping);
    driven.say(CONTROL, control::PONG, &ping);
    let answers = driven.hear();
    assert_eq!(answers.len(), 2);
    for answer in answers {
        assert_eq!(
            (answer.id, &answer.body[..], answer.sealed),
            (control::PONG, &ping[..], false)
        );
    }
    assert!(driven.reported().is_empty() && driven.requested().is_empty());
}

#[test]
fn a_phone_that_asks_for_the_services_brings_about_the_offer() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
    assert_eq!(driven.machine.inner().phone().name, "Pixel");
    assert!(driven.hear().is_empty(), "计划下达之前暂缓答复");
    // 再次询问不重复报告。
    driven.ask();
    assert!(driven.reported().is_empty() && driven.hear().is_empty());

    // 询问的正文不合格式：尚未报告能力，连接只是被关闭。
    let mut driven = Driven::new();
    driven.greet();
    driven.say(CONTROL, control::SERVICES_WANTED, &[0x22]);
    assert!(driven.closed());
    assert!(driven.reported().is_empty());
}

#[test]
fn the_offer_does_not_depend_on_the_phone() {
    let offer = offer();
    let video = offer.video.expect("有画面");
    assert_eq!(video.codecs, [Codec::H264]);
    assert_eq!(video.max_frame_rate, 60);
    let size = |width, height| Size { width, height };
    assert_eq!(
        video.sizes,
        box_model::capability::Sizes::Listed(vec![
            size(800, 480),
            size(1280, 720),
            size(1920, 1080)
        ])
    );
    assert_eq!(offer.audio.media, [MEDIA]);
    assert_eq!(offer.audio.guidance, [SPEECH]);
    assert!(offer.audio.voice.is_empty() && offer.audio.call.is_empty());
    assert_eq!(
        offer.microphone,
        box_model::capability::MicrophoneAccepted::Listed(vec![SPEECH])
    );
    assert!(offer.inputs.touch && offer.inputs.keys && offer.inputs.rotary);
    assert_eq!((MEDIA.sample_rate, MEDIA.channels), (48_000, 2));
    assert_eq!((SPEECH.sample_rate, SPEECH.channels), (16_000, 1));
}

#[test]
fn messages_on_other_channels_before_the_plan_end_the_projection() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.reported();
    driven.say(channel::VIDEO, media::SETUP, &Choice(codec::H264).write());
    assert!(driven.closed());
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn the_services_follow_the_plan() {
    let mut driven = Driven::with(proto_androidauto::source::Settings {
        name: "盒子".into(),
        unit: Unit {
            make: "Make".into(),
            head_model: "Head".into(),
            ..Unit::default()
        },
        right_hand_drive: true,
        ..settings()
    });
    driven.greet();
    driven.ask();
    driven.reported();
    let services = driven.start(plan());
    assert_eq!(services.name, "盒子");
    assert_eq!(
        (
            services.unit.make.as_str(),
            services.unit.head_model.as_str()
        ),
        ("Make", "Head")
    );
    assert!(services.right_hand_drive);
    let audio = |rate, channels| AudioConfig {
        rate,
        bits: 16,
        channels,
    };
    let mut keys: Vec<u32> = vec![
        4, 3, 82, 19, 20, 21, 22, 23, 24, 25, 164, 126, 127, 85, 86, 87, 88, 89, 90, 84, 5, 6,
    ];
    keys.push(key::ROTARY);
    let expected = [
        Service {
            channel: channel::VIDEO,
            offer: Offer::Video(vec![VideoConfig {
                tier: 2,
                rate: RATE_THIRTY,
                margin_width: 0,
                margin_height: 0,
                density: 210,
            }]),
        },
        Service {
            channel: channel::MEDIA,
            offer: Offer::Audio {
                stream: stream::MEDIA,
                formats: vec![audio(48_000, 2)],
            },
        },
        Service {
            channel: channel::GUIDANCE,
            offer: Offer::Audio {
                stream: stream::GUIDANCE,
                formats: vec![audio(16_000, 1)],
            },
        },
        Service {
            channel: channel::INPUT,
            offer: Offer::Input {
                keys,
                screen: Some(Screen {
                    width: 1280,
                    height: 720,
                }),
            },
        },
        Service {
            channel: channel::SENSORS,
            offer: Offer::Sensors(vec![sensing::DRIVING, sensing::NIGHT]),
        },
        Service {
            channel: channel::MICROPHONE,
            offer: Offer::Microphone(audio(16_000, 1)),
        },
    ];
    assert_eq!(services.services, expected);
    assert!(driven.reported().is_empty());
    assert_eq!(
        [
            channel::VIDEO,
            channel::MEDIA,
            channel::GUIDANCE,
            channel::INPUT,
            channel::SENSORS,
            channel::MICROPHONE
        ],
        [1, 2, 3, 4, 5, 6]
    );
}

/// 按 `change` 改动过的计划所得的各项服务。
fn served(change: impl FnOnce(&mut Plan)) -> Vec<Service> {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    let mut plan = plan();
    change(&mut plan);
    driven.start(plan).services
}

#[test]
fn what_the_plan_leaves_out_is_not_offered() {
    let channels = |services: &[Service]| {
        services
            .iter()
            .map(|service| service.channel)
            .collect::<Vec<_>>()
    };
    // 没有播报一路；没有媒体一路；没有麦克风。
    assert_eq!(
        channels(&served(|plan| plan.audio.guidance = None)),
        [1, 2, 4, 5, 6]
    );
    assert_eq!(
        channels(&served(|plan| plan.audio.media = None)),
        [1, 3, 4, 5, 6]
    );
    assert_eq!(
        channels(&served(|plan| plan.microphone.clear())),
        [1, 2, 3, 4, 5]
    );
    // 没有任何输入：不提供输入的服务；传感器始终提供。
    assert_eq!(
        channels(&served(|plan| plan.inputs = InputKinds::default())),
        [1, 2, 3, 5, 6]
    );

    let input = |change: fn(&mut Plan)| {
        let services = served(change);
        let found = services
            .into_iter()
            .find(|service| service.channel == channel::INPUT);
        match found.expect("有输入的服务").offer {
            Offer::Input { keys, screen } => (keys, screen),
            other => panic!("通道 4 应当是输入：{other:?}"),
        }
    };
    // 只有触控：没有按键；只有按键：没有触摸屏也没有旋钮；只有旋钮。
    let (keys, screen) = input(|plan| {
        plan.inputs = InputKinds {
            touch: true,
            keys: false,
            rotary: false,
        }
    });
    assert!(keys.is_empty() && screen.is_some());
    let (keys, screen) = input(|plan| {
        plan.inputs = InputKinds {
            touch: false,
            keys: true,
            rotary: false,
        }
    });
    assert_eq!((keys.len(), screen), (22, None));
    assert!(!keys.contains(&key::ROTARY));
    let (keys, screen) = input(|plan| {
        plan.inputs = InputKinds {
            touch: false,
            keys: false,
            rotary: true,
        }
    });
    assert_eq!((keys, screen), (vec![key::ROTARY], None));

    // 没有画面：不提供画面的服务，也没有触摸屏。
    let services = served(|plan| plan.video = None);
    assert_eq!(channels(&services), [2, 3, 4, 5, 6]);
    assert!(matches!(
        &services[2].offer,
        Offer::Input { screen: None, .. }
    ));
}

#[test]
fn the_picture_is_one_of_the_fixed_sizes_at_thirty_or_sixty_frames() {
    let video = |width, height, frame_rate| {
        let services = served(|plan| {
            plan.video = Some(VideoPlan {
                codec: Codec::H264,
                size: Size { width, height },
                frame_rate,
            })
        });
        match &services[0].offer {
            Offer::Video(configs) => configs[0],
            other => panic!("通道 1 应当是画面：{other:?}"),
        }
    };
    let config = |tier, rate, density| VideoConfig {
        tier,
        rate,
        margin_width: 0,
        margin_height: 0,
        density,
    };
    assert_eq!(video(800, 480, 30), config(1, RATE_THIRTY, 140));
    assert_eq!(video(1920, 1080, 60), config(3, RATE_SIXTY, 315));
    // 每秒的帧数不足 60 时取 30，不足 30 时同样取 30。
    assert_eq!(video(1280, 720, 59).rate, RATE_THIRTY);
    assert_eq!(video(1280, 720, 25).rate, RATE_THIRTY);
    assert_eq!(video(1280, 720, 61).rate, RATE_SIXTY);
}

#[test]
fn the_pixel_density_follows_the_width_of_the_screen_when_it_is_known() {
    let size = |width, height| Size { width, height };
    // 宽度未知：高 480 的画面为 140，其余按高成比例。
    assert_eq!(density(size(800, 480), 0), 140);
    assert_eq!(density(size(1280, 720), 0), 210);
    assert_eq!(density(size(1920, 1080), 0), 315);
    // 宽度已知：每英寸（25.4 毫米）的像素数，四舍五入。
    assert_eq!(density(size(1280, 720), 200), 163);
    assert_eq!(density(size(1280, 720), 254), 128);
    assert_eq!(density(size(800, 480), 160), 127);
    assert_eq!(density(size(1920, 1080), 254), 192);
    // 小数部分不足一半时舍去，恰为一半时进位：144.498 与 63.5。
    assert_eq!(density(size(1280, 720), 225), 144);
    assert_eq!(density(size(800, 480), 320), 64);
    // 可用的宽度在 2 与 500 之间，其余视为未知。
    assert_eq!(density(size(800, 480), 2), 10_160);
    assert_eq!(density(size(800, 480), 500), 41);
    assert_eq!(density(size(800, 480), 1), 140);
    assert_eq!(density(size(800, 480), 501), 140);

    // 答复的服务中即是该密度。
    let mut driven = Driven::with(Settings {
        width_mm: 200,
        ..settings()
    });
    driven.greet();
    driven.ask();
    let services = driven.start(plan()).services;
    assert!(matches!(&services[0].offer, Offer::Video(configs) if configs[0].density == 163));
}

#[test]
fn a_picture_of_any_other_size_cannot_be_served() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.reported();
    let mut plan = plan();
    plan.video = Some(VideoPlan {
        codec: Codec::H264,
        size: Size {
            width: 1908,
            height: 672,
        },
        frame_rate: 30,
    });
    driven.above(SourceRequest::Start(plan));
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::NegotiationFailed)]
    );
    assert!(driven.closed());
    assert!(driven.hear().is_empty());
}

#[test]
fn a_plan_that_comes_at_the_wrong_time_is_ignored() {
    // 没有连接；握手尚未完成；握手已完成而手机尚未询问服务。
    let mut driven = Driven::new();
    driven.above(SourceRequest::Start(plan()));
    driven.connect();
    driven.above(SourceRequest::Start(plan()));
    driven.hear();
    driven.shake_hands();
    driven.above(SourceRequest::Start(plan()));
    assert!(driven.heard_on(CONTROL, control::SERVICES).is_empty());
    assert!(driven.reported().is_empty());
    // 手机询问之后才报告能力：此前下达的计划已经过时，须重新下达。
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
    assert!(driven.hear().is_empty());
    driven.start(plan());
    driven.requested();

    // 投屏期间再次下达同一份计划：不重复答复。
    driven.above(SourceRequest::Start(plan()));
    assert!(
        driven.hear().is_empty() && driven.reported().is_empty() && driven.requested().is_empty()
    );
}

/// 与 [`plan`] 不同的一份计划。
fn other() -> Plan {
    let mut plan = plan();
    plan.video = Some(VideoPlan {
        codec: Codec::H264,
        size: Size {
            width: 800,
            height: 480,
        },
        frame_rate: 30,
    });
    plan
}

/// 各项服务中没有的两种声音格式。
const NARROW: Format = Format {
    sample_rate: 8_000,
    channels: 1,
};
const WIDER: Format = Format {
    sample_rate: 48_000,
    channels: 1,
};

#[test]
fn a_changed_plan_that_the_services_still_cover_leaves_the_projection_alone() {
    // 不再有播报一路；不再有触控与旋钮；不再有麦克风；麦克风多了一种格式；不再有画面。
    let changes: [fn(&mut Plan); 5] = [
        |plan| plan.audio.guidance = None,
        |plan| {
            plan.inputs = InputKinds {
                touch: false,
                keys: true,
                rotary: false,
            }
        },
        |plan| plan.microphone.clear(),
        |plan| plan.microphone = vec![NARROW, SPEECH],
        |plan| plan.video = None,
    ];
    for change in changes {
        let mut driven = Driven::under_way();
        let mut changed = plan();
        change(&mut changed);
        driven.above(SourceRequest::Start(changed));
        assert!(driven.hear().is_empty() && driven.reported().is_empty());
        assert!(driven.requested().is_empty());
        // 手机仍按已答复的各项服务送来内容：如实报告，是否在计划之内由会话判断。
        driven.begin(channel::GUIDANCE, codec::PCM, 3);
        let started = Content::AudioStart {
            lane: Lane::Guidance,
            format: SPEECH,
        };
        assert_eq!(driven.contents(), [started]);
        // 计划恢复原样时同样不受影响。
        driven.above(SourceRequest::Start(plan()));
        assert!(driven.requested().is_empty() && driven.reported().is_empty());
    }
}

#[test]
fn a_changed_plan_that_needs_other_services_makes_the_phone_come_again() {
    // 各项服务答复时所依据的计划，以及其后的计划：多出一路声音；多出一种输入；麦克风的格式不同；
    // 声音的格式不同；每秒的帧数不同。
    type Change = fn(&mut Plan);
    let nothing: Change = |_| {};
    let cases: [(Change, Change); 5] = [
        (|plan| plan.audio.media = None, nothing),
        (|plan| plan.inputs.rotary = false, nothing),
        (nothing, |plan| plan.microphone = vec![WIDER]),
        (nothing, |plan| plan.audio.guidance = Some(WIDER)),
        (nothing, |plan| {
            plan.video.as_mut().expect("有画面").frame_rate = 60
        }),
    ];
    for (before, after) in cases {
        let mut driven = Driven::new();
        driven.greet();
        driven.ask();
        let mut first = plan();
        before(&mut first);
        driven.start(first);
        driven.reported();
        let mut second = plan();
        after(&mut second);
        driven.above(SourceRequest::Start(second));
        let farewell = driven.heard_on(CONTROL, control::BYE);
        assert_eq!(farewell, [Choice(bye::USER).write().to_vec()]);
        assert!(driven.reported().is_empty());
    }
}

#[test]
fn a_changed_plan_waits_for_the_phone_to_come_back() {
    let mut driven = Driven::under_way();
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &MicrophoneWanted {
            open: true,
            unacked: 0,
        }
        .write(),
    );
    driven.reported();
    driven.hear();
    driven.above(SourceRequest::Start(other()));
    // 向手机告别；不报告结束，只报告手机停止使用麦克风。
    assert_eq!(
        driven.heard_on(CONTROL, control::BYE),
        [Choice(bye::USER).write().to_vec()]
    );
    assert_eq!(
        driven.reported(),
        [SourceNotice::Content(Content::MicrophoneClose)]
    );
    assert!(driven.requested().is_empty());
    driven.say(CONTROL, control::BYE_ANSWER, &[]);
    assert!(driven.closed());
    driven.hang_up();
    assert!(driven.reported().is_empty());

    // 手机重新接入并询问服务：不再报告能力，随即按新的计划答复。
    driven.pass(Duration::from_secs(3));
    driven.greet();
    driven.ask();
    assert!(driven.reported().is_empty());
    let answers = driven.heard_on(CONTROL, control::SERVICES);
    let services = proto_androidauto::message::Services::read(&answers[0]).expect("合乎格式");
    assert!(matches!(&services.services[0].offer, Offer::Video(configs) if configs[0].tier == 1));
    // 此后不再等待：时限过后没有报告。
    for _ in 0..8 {
        driven.pass(Duration::from_secs(2));
        driven.say(CONTROL, control::PONG, &[8, 1]);
    }
    assert!(driven.reported().is_empty());
    // 重新接入的连接结束时，同样报告结束。
    driven.hang_up();
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
}

#[test]
fn a_phone_that_does_not_come_back_in_time_ends_the_projection() {
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Start(other()));
    driven.hang_up();
    assert!(driven.reported().is_empty());
    driven.pass(RETURN_LIMIT - Duration::from_millis(1));
    assert!(driven.reported().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    driven.pass(RETURN_LIMIT);
    assert!(driven.reported().is_empty(), "只报告一次");

    // 此后手机接入时重新报告能力。
    driven.greet();
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
}

#[test]
fn a_phone_that_neither_answers_nor_leaves_is_let_go_before_the_wait_for_its_return_ends() {
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Start(other()));
    driven.hear();
    // 手机既不答复告别，也不断开：等待它断开的时限先到，连接由转接盒关闭，不报告结束。
    driven.pass(LEAVE_LIMIT - Duration::from_millis(1));
    assert!(!driven.closed());
    driven.pass(Duration::from_millis(1));
    assert!(driven.closed());
    assert!(driven.reported().is_empty());
    // 等待它重新接入的时限自计划变更时起算。
    driven.pass(RETURN_LIMIT - LEAVE_LIMIT - Duration::from_millis(1));
    assert!(driven.reported().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
}

#[test]
fn while_waiting_for_the_phone_the_latest_plan_counts_and_a_stop_ends_the_wait() {
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Start(other()));
    // 等待期间计划又变回原样。
    driven.above(SourceRequest::Start(plan()));
    driven.hang_up();
    driven.greet();
    driven.ask();
    let answers = driven.heard_on(CONTROL, control::SERVICES);
    let services = proto_androidauto::message::Services::read(&answers[0]).expect("合乎格式");
    assert!(matches!(&services.services[0].offer, Offer::Video(configs) if configs[0].tier == 2));

    // 等待期间会话要求停止：不再等待，也不报告结束；手机再来时重新报告能力。
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Start(other()));
    driven.above(SourceRequest::Stop(EndReason::Requested));
    driven.hang_up();
    driven.pass(RETURN_LIMIT);
    assert!(driven.reported().is_empty());
    driven.greet();
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
}

#[test]
fn the_phone_opens_the_channels_it_was_offered() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.start(plan());
    driven.reported();
    for channel in 1..=6 {
        driven.open(channel);
        let heard = driven.hear();
        assert_eq!(heard.len(), 1);
        assert_eq!((heard[0].channel, heard[0].id), (channel, control::OPENED));
        assert!(heard[0].shared && heard[0].sealed);
        assert_eq!(&heard[0].body[..], &Status::SUCCESS.write()[..]);
    }
    assert!(driven.reported().is_empty());

    // 请求中的通道号与所在的通道不符；请求不合格式。
    let bodies = [
        Open {
            priority: 0,
            channel: 2,
        }
        .write()
        .to_vec(),
        vec![0x08],
    ];
    for body in bodies {
        let mut driven = Driven::under_way();
        driven.say_shared(channel::VIDEO, control::OPEN, &body);
        assert!(driven.closed());
        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::Internal)]
        );
    }
}

#[test]
fn a_message_on_a_channel_that_was_not_offered_ends_the_projection() {
    let mut driven = Driven::under_way();
    driven.say(9, media::SETUP, &Choice(codec::PCM).write());
    assert!(driven.closed());
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn the_phone_is_asked_whether_it_is_there_every_so_often() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.hear();
    driven.reported();
    let mut stamps = Vec::new();
    for _ in 0..3 {
        driven.pass(PING_EVERY);
        // 手机逐次答复，连接不致被认为可疑。
        for body in driven.heard_on(CONTROL, control::PING) {
            stamps.push(Ping::read(&body).expect("合乎格式").timestamp);
            driven.say_plain(CONTROL, control::PONG, &body);
        }
    }
    assert_eq!(stamps.len(), 3);
    assert!(
        stamps.windows(2).all(|pair| pair[1] - pair[0] == 2_000_000),
        "{stamps:?}"
    );
    assert!(driven.reported().is_empty());

    // 握手完成之前不询问。
    let mut driven = Driven::new();
    driven.connect();
    driven.hear();
    driven.pass(PING_EVERY * 2);
    assert!(driven.hear().is_empty());
}

#[test]
fn a_silent_phone_is_first_suspect_and_then_gone() {
    let mut driven = Driven::under_way();
    driven.pass(SUSPECT_AFTER - Duration::from_millis(1));
    assert!(driven.reported().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(
        driven.reported(),
        [SourceNotice::Liveness(Liveness::Suspect)]
    );
    // 再有字节到达时恢复。
    driven.say(CONTROL, control::PONG, &[8, 1]);
    assert_eq!(driven.reported(), [SourceNotice::Liveness(Liveness::Alive)]);
    driven.pass(SUSPECT_AFTER);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Liveness(Liveness::Suspect)]
    );
    driven.requested();
    driven.pass(QUIET_LIMIT - SUSPECT_AFTER - Duration::from_millis(1));
    assert!(driven.reported().is_empty() && driven.requested().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    assert!(driven.closed());

    // 尚未报告能力的连接只是被关闭，其间也不报告可疑。
    let mut driven = Driven::new();
    driven.greet();
    driven.requested();
    driven.pass(QUIET_LIMIT);
    assert!(driven.reported().is_empty());
    assert!(driven.closed());
}

#[test]
fn a_phone_that_takes_nothing_is_not_fed_without_limit() {
    let mut driven = Driven::under_way();
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &MicrophoneWanted {
            open: true,
            unacked: 0,
        }
        .write(),
    );
    driven.reported();
    // 下层不再取走待发送的字节：以另一条连接的编号拉取。
    let conn = driven.conn;
    driven.conn = ConnId(999);
    let voice = box_model::audio::MicrophoneAudio {
        data: bytes::Bytes::from(vec![0; 64 * 1024]),
        received: driven.now,
    };
    let mut rounds = 0;
    while driven.reported().is_empty() {
        driven.feedback(Feedback::Microphone(voice.clone()));
        rounds += 1;
        assert!(rounds <= MOST_UNSENT / (64 * 1024) + 2, "积压应当有上限");
    }
    assert!(rounds >= MOST_UNSENT / (64 * 1024));
    driven.conn = conn;
    assert!(driven.closed());
}

#[test]
fn the_backlog_may_reach_the_limit_and_not_exceed_it() {
    let mut driven = Driven::under_way();
    let wanted = MicrophoneWanted {
        open: true,
        unacked: 0,
    };
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted.write(),
    );
    driven.reported();
    let conn = driven.conn;
    driven.conn = ConnId(999);
    // 一段麦克风声音在连接上另占的字节：帧头 4，记录头 5，采用 AES-GCM 时逐条写明的随机数 8，消息号 2，
    // 时间戳 8，标签 16。
    let explicit = match driven.machine.inner().phone().suite {
        Some(Suite::ChaCha20Poly1305) => 0,
        _ => 8,
    };
    let around = 4 + 5 + explicit + 2 + 8 + 16;
    let chunks = MOST_UNSENT.div_ceil(MICROPHONE_CHUNK + around);
    let exactly = MOST_UNSENT - chunks * around;
    assert_eq!(exactly.div_ceil(MICROPHONE_CHUNK), chunks);
    let now = driven.now;
    let voice = |len| {
        Feedback::Microphone(box_model::audio::MicrophoneAudio {
            data: bytes::Bytes::from(vec![0; len]),
            received: now,
        })
    };
    // 积压恰为上限时连接仍然继续；再多一个字节即结束。
    driven.feedback(voice(exactly));
    assert!(driven.reported().is_empty());
    driven.feedback(voice(1));
    assert_eq!(
        driven.reported(),
        [
            SourceNotice::Content(Content::MicrophoneClose),
            SourceNotice::Ended(EndReason::Internal)
        ]
    );
    driven.conn = conn;
    assert!(driven.closed());
}

#[test]
fn a_phone_that_says_goodbye_ends_the_projection_once() {
    let mut driven = Driven::under_way();
    driven.say(CONTROL, control::BYE, &Choice(bye::USER).write());
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    assert_eq!(
        driven.heard_on(CONTROL, control::BYE_ANSWER),
        [Vec::<u8>::new()]
    );
    assert!(driven.requested().is_empty(), "答复留待手机取走");
    // 手机随即断开：不再报告。
    driven.hang_up();
    assert!(driven.reported().is_empty());
    assert_eq!(driven.machine.next_wake(), None);

    // 手机迟迟不断开时由转接盒关闭；其间它送来的内容不予理会。
    let mut driven = Driven::under_way();
    driven.say(CONTROL, control::BYE, &Choice(bye::USER).write());
    driven.reported();
    driven.say(channel::VIDEO, media::CODEC, &[0, 0, 0, 1, 0x67]);
    driven.pass(LEAVE_LIMIT - Duration::from_millis(1));
    assert!(driven.requested().is_empty() && driven.reported().is_empty());
    driven.pass(Duration::from_millis(1));
    assert!(driven.closed());
    assert!(driven.reported().is_empty());
}

#[test]
fn a_connection_that_closes_ends_the_projection_only_if_the_offer_was_reported() {
    let mut driven = Driven::under_way();
    driven.hang_up();
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    assert!(driven.requested().is_empty());

    // 已报告能力、计划尚未下达时同样报告。
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.reported();
    driven.hang_up();
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );

    // 此前断开的连接不报告。
    let mut driven = Driven::new();
    driven.connect();
    driven.hang_up();
    driven.greet();
    driven.hang_up();
    assert!(driven.reported().is_empty());
    // 另一条连接的断开不影响当前的连接。
    driven.greet();
    driven.below(Notice::Closed { conn: ConnId(500) });
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);
}

#[test]
fn being_told_to_stop_says_goodbye_without_reporting_an_end() {
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(
        driven.heard_on(CONTROL, control::BYE),
        [Choice(bye::USER).write().to_vec()]
    );
    assert!(driven.reported().is_empty() && driven.requested().is_empty());
    // 再次要求停止不重复告别。
    driven.above(SourceRequest::Stop(EndReason::Requested));
    assert!(driven.hear().is_empty());
    // 等待期间手机的其他消息不是答复，消息号相同而位于其他通道上的同样不是。
    driven.say(CONTROL, control::NAVIGATION_FOCUS_WANTED, &[8, 1]);
    driven.say(channel::VIDEO, control::BYE_ANSWER, &[]);
    assert!(!driven.closed() && driven.hear().is_empty());
    // 手机答复之后关闭连接；此后手机再来时重新报告能力。
    driven.say(CONTROL, control::BYE_ANSWER, &[]);
    assert!(driven.closed());
    driven.hang_up();
    assert!(driven.reported().is_empty());
    driven.greet();
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);

    // 手机不答复而径自断开；手机既不答复也不断开。
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    driven.hang_up();
    assert!(driven.reported().is_empty() && driven.requested().is_empty());
    let mut driven = Driven::under_way();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    driven.pass(LEAVE_LIMIT);
    assert!(driven.closed());
    assert!(driven.reported().is_empty());

    // 没有连接时无事可做；握手完成之前无从告别，等待之后关闭。
    let mut driven = Driven::new();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.requested(), [Request::Listen { port: PORT }]);
    driven.connect();
    driven.hear();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    assert!(driven.hear().is_empty() && driven.requested().is_empty());
    driven.pass(LEAVE_LIMIT);
    assert!(driven.closed());
}

#[test]
fn bytes_that_are_not_frames_end_the_projection() {
    let mut driven = Driven::under_way();
    // 后续的一帧之前没有第一帧。
    driven.raw(&[1, 0x0A, 0, 2, 0, 1]);
    assert!(driven.closed());
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
    // 连接关闭之后到达的字节不予理会。
    driven.raw(&[1, 0x0B, 0, 2, 0, 1]);
    assert!(driven.reported().is_empty() && driven.requested().is_empty());

    // 加密的帧无法解密。
    let mut driven = Driven::under_way();
    driven.raw(&[
        1, 0x0B, 0, 30, 23, 3, 3, 0, 25, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
        18, 19, 20, 21, 22, 23, 24, 25,
    ]);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn a_phone_can_be_dialled_instead_of_waited_for() {
    let to = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 5277);
    let mut driven = Driven::with(proto_androidauto::source::Settings {
        dial: Some(to),
        ..settings()
    });
    let request = |number| Request::Connect {
        request: ConnectRequest(number),
        to,
    };
    assert_eq!(driven.requested(), [request(1)], "不监听");
    assert_eq!(driven.machine.next_wake(), None);

    // 连接未能建立：稍后再次发起。
    driven.below(Notice::ConnectFailed {
        request: ConnectRequest(1),
    });
    assert_eq!(driven.machine.next_wake(), Some(driven.now + REDIAL));
    driven.pass(REDIAL - Duration::from_millis(1));
    assert!(driven.requested().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.requested(), [request(2)]);

    // 连接建立之后与等来的连接相同。
    driven.conn = ConnId(7);
    driven.peer = proto_androidauto::tunnel::Tunnel::new();
    driven.below(Notice::Connected {
        request: ConnectRequest(2),
        conn: ConnId(7),
    });
    assert_eq!(driven.heard_on(CONTROL, control::VERSION).len(), 1);
    driven.shake_hands();
    driven.ask();
    assert_eq!(driven.reported(), [SourceNotice::Offer(offer())]);

    // 连接断开之后再次发起；由转接盒关闭的连接同样如此。
    driven.hang_up();
    driven.pass(REDIAL);
    assert_eq!(driven.requested(), [request(3)]);
    driven.conn = ConnId(8);
    driven.peer = proto_androidauto::tunnel::Tunnel::new();
    driven.below(Notice::Connected {
        request: ConnectRequest(3),
        conn: ConnId(8),
    });
    driven.say_plain(
        CONTROL,
        control::VERSION_ANSWER,
        &version().answer(Version::MISMATCH),
    );
    assert_eq!(driven.requested(), [Request::Close { conn: ConnId(8) }]);
    driven.pass(REDIAL);
    assert_eq!(driven.requested(), [request(4)]);

    // 投屏因手机违反协议而结束之后同样如此。
    driven.conn = ConnId(9);
    driven.peer = proto_androidauto::tunnel::Tunnel::new();
    driven.below(Notice::Connected {
        request: ConnectRequest(4),
        conn: ConnId(9),
    });
    driven.hear();
    driven.shake_hands();
    driven.ask();
    driven.raw(&[1, 0x0A, 0, 2, 0, 1]);
    assert_eq!(driven.requested(), [Request::Close { conn: ConnId(9) }]);
    driven.pass(REDIAL - Duration::from_millis(1));
    assert!(driven.requested().is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.requested(), [request(5)]);
}

#[test]
fn the_audio_output_of_other_lanes_is_not_the_phones_business() {
    let mut driven = Driven::under_way();
    for lane in [Lane::Guidance, Lane::Voice, Lane::Call] {
        driven.feedback(Feedback::AudioOutput {
            lane,
            available: false,
        });
    }
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
}
