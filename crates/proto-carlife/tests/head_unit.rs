//! 直接驱动虚拟 CarLife 车机：用例扮演手机，逐条消息往来。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_entropy::{Entropy, Random};
use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::video::Size;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top};
use bytes::BytesMut;
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};
use proto_carlife::auth;
use proto_carlife::cipher::Cipher;
use proto_carlife::head_unit::{
    public_key, unseal, HeadUnit, Manner, MOST_FORMAT, MOST_PICTURE, MOST_SOUND, WATCH_AFTER,
    WATCH_EVERY,
};
use proto_carlife::key::{self as exchange, PublicKey};
use proto_carlife::message::{
    self, car, key, phone, Action, Contact, Contacts, Device, Encoder, Feature, Matched, Module,
    Pcm, Pressed, Sound, Spot, Version,
};
use proto_carlife::sink::Medium;
use proto_carlife::wire::{self, Channel, Decoder};

type Out = OutputOf<HeadUnit>;
type Said = (u32, Vec<u8>);

const BOXED: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];

fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

fn with_sets(picture: &[u8]) -> Vec<u8> {
    [&SETS[..], picture].concat()
}

fn events(outputs: &[Out]) -> Vec<CarEvent> {
    let event = |output: &Out| match output {
        Output::Above(event) => Some(event.clone()),
        _ => None,
    };
    outputs.iter().filter_map(event).collect()
}

fn closed(outputs: &[Out]) -> Vec<ConnId> {
    let close = |output: &Out| match output {
        Output::Below(Request::Close { conn }) => Some(*conn),
        _ => None,
    };
    outputs.iter().filter_map(close).collect()
}

/// 由用例扮演手机、逐步驱动的虚拟车机。
struct Driven {
    car: Strict<HeadUnit>,
    now: Instant,
    decoders: Vec<Decoder>,
    /// 手机一侧的内容加密。
    cipher: Option<Cipher>,
}

impl Driven {
    fn new(manner: Manner) -> Self {
        let mut driven = Driven {
            car: Strict::new(HeadUnit::new(BOXED, manner)),
            now: Instant::ORIGIN,
            decoders: Channel::ALL
                .map(|channel| Decoder::new(channel, 1 << 20))
                .into(),
            cipher: None,
        };
        assert!(driven.drain().is_empty(), "被要求出现之前没有任何动作");
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.car.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<HeadUnit>) -> Vec<Out> {
        self.car.handle(self.now, input);
        self.drain()
    }

    fn order(&mut self, command: CarCommand) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    fn advance(&mut self, by: Duration) -> Vec<Out> {
        let until = self.now + by;
        let mut outputs = Vec::new();
        while let Some(wake) = self.car.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            outputs.extend(self.feed(Input::Tick));
        }
        self.now = until;
        outputs
    }

    /// 连接 `channel` 的编号：用例按通道的编号分配。
    fn conn(channel: Channel) -> ConnId {
        ConnId(u32::from(channel.number()) + 100)
    }

    /// 车机被要求出现，六条连接均建立。
    fn connected(manner: Manner) -> Self {
        let mut driven = Driven::new(manner);
        let outputs = driven.order(CarCommand::Arrive);
        assert_eq!(outputs.len(), 6);
        for channel in Channel::ALL {
            let request = ConnectRequest(u32::from(channel.number()));
            let conn = Driven::conn(channel);
            let outputs = driven.feed(Input::Below(Notice::Connected { request, conn }));
            assert!(outputs.is_empty(), "{outputs:?}");
        }
        driven
    }

    /// 六条连接建立，车机给出版本，手机答复相符：返回车机随后在命令通道上发出的各条消息。
    fn matched(manner: Manner) -> (Self, Vec<Said>) {
        let mut driven = Driven::connected(manner);
        let said = driven.said(Channel::Command);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, car::VERSION);
        let outputs = driven.say(Channel::Command, phone::MATCH, &Matched(true).encode());
        assert!(outputs.is_empty(), "{outputs:?}");
        let said = driven.said(Channel::Command);
        (driven, said)
    }

    /// 手机交出密钥，车机确认之后手机声明就绪：此后双向加密，车机报告显示区域的大小。
    fn keyed(&mut self) {
        let mut entropy = Entropy::new([5; 32]);
        let (key, text) = exchange::exchange(&public_key(), &mut entropy).expect("公钥可以使用");
        self.say(Channel::Command, phone::KEY, &message::with_text(&text));
        assert_eq!(self.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
        self.cipher = Some(Cipher::new(&key));
        self.say(Channel::Command, phone::CIPHER_READY, &[]);
        let said = self.said(Channel::Command);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, car::ENCODER);
    }

    /// 握手完成，手机告知 1280×720 的画面，车机要求开始。车机要求内容加密时，密钥已就绪。
    fn showing(manner: Manner) -> Self {
        let encrypts = manner.encrypts;
        let (mut driven, _) = Driven::matched(manner);
        if encrypts {
            driven.keyed();
        }
        let told = Encoder {
            width: 1280,
            height: 720,
            frame_rate: 30,
        };
        let outputs = driven.say(Channel::Command, phone::ENCODER_READY, &told.encode());
        let size = Size {
            width: 1280,
            height: 720,
        };
        assert_eq!(events(&outputs), [CarEvent::Began { size }]);
        assert_eq!(driven.said(Channel::Command), [(car::START, vec![])]);
        driven
    }

    /// 手机在 `channel` 上发送一条消息。
    fn say(&mut self, channel: Channel, id: u32, body: &[u8]) -> Vec<Out> {
        let mut sealed = BytesMut::new();
        let body = match self.cipher.as_ref().filter(|_| !body.is_empty()) {
            Some(cipher) => {
                cipher.seal(body, &mut sealed);
                &sealed[..]
            }
            None => body,
        };
        let mut bytes = BytesMut::new();
        wire::encode(channel, id, 7, body, &mut bytes).expect("可以容纳");
        let conn = Driven::conn(channel);
        self.feed(Input::Below(Notice::Data { conn, bytes }))
    }

    /// 手机送来一帧画面。
    fn show(&mut self, data: &[u8]) -> Vec<CarEvent> {
        events(&self.say(Channel::Video, phone::PICTURE, data))
    }

    /// 车机在 `channel` 上待发送的各条消息。
    fn said(&mut self, channel: Channel) -> Vec<Said> {
        let mut out = Segments::new();
        let conn = Driven::conn(channel);
        self.car
            .poll_transmit(self.now, conn, usize::MAX, &mut out, &mut Top);
        assert!(self.drain().is_empty(), "被取走字节时车机没有其他动作");
        self.decoders[place(channel)].push(BytesMut::from(&out.parts().concat()[..]));
        let mut messages = Vec::new();
        while let Some(message) = self.decoders[place(channel)]
            .poll()
            .expect("长度在上限之内")
        {
            let mut body = message.body;
            if let Some(cipher) = self.cipher.as_ref().filter(|_| !body.is_empty()) {
                cipher.open(&mut body).expect("正文应当以商定的密钥加密");
            }
            assert_eq!(message.stamp, 0, "车机发出的消息不带时间戳");
            messages.push((message.id, body.to_vec()));
        }
        messages
    }
}

fn picture(keyframe: bool, data: &[u8]) -> CarEvent {
    CarEvent::Picture {
        keyframe,
        data: data.to_vec(),
    }
}

fn later(major: u32) -> Manner {
    Manner {
        version: Version { major, minor: 0 },
        ..Manner::default()
    }
}

#[test]
fn it_dials_the_six_ports_in_order_and_gives_its_version_once_all_are_up() {
    for medium in [Medium::Network, Medium::Multiplexed] {
        let manner = Manner {
            medium,
            ..Manner::default()
        };
        let mut driven = Driven::new(manner);
        let outputs = driven.order(CarCommand::Arrive);
        let expected: Vec<Out> = Channel::ALL
            .map(|channel| {
                Output::Below(Request::Connect {
                    request: ConnectRequest(u32::from(channel.number())),
                    to: SocketAddr::new(BOXED, medium.port(channel)),
                })
            })
            .into();
        assert_eq!(outputs, expected);
        assert!(
            driven.order(CarCommand::Arrive).is_empty(),
            "已在连接时不重复连接"
        );

        for channel in Channel::ALL {
            assert!(
                driven.said(Channel::Command).is_empty(),
                "六条连接到齐之前不给出版本"
            );
            let request = ConnectRequest(u32::from(channel.number()));
            let conn = Driven::conn(channel);
            driven.feed(Input::Below(Notice::Connected { request, conn }));
        }
        let version = Version { major: 1, minor: 0 };
        assert_eq!(
            driven.said(Channel::Command),
            [(car::VERSION, version.encode().to_vec())]
        );
        assert!(
            driven.order(CarCommand::Arrive).is_empty(),
            "已连接时不重复连接"
        );
        // 六条连接到齐之后才建立的连接不属于它：随即关闭，已有的连接不受影响。
        let late = Notice::Connected {
            request: ConnectRequest(1),
            conn: ConnId(900),
        };
        assert_eq!(closed(&driven.feed(Input::Below(late))), [ConnId(900)]);
        assert!(driven.said(Channel::Command).is_empty());
    }
}

#[test]
fn after_the_versions_match_it_tells_about_itself_and_its_screen() {
    let (_, said) = Driven::matched(Manner::default());
    let ids: Vec<u32> = said.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        [car::STATISTICS, car::DEVICE, car::MODULE, car::ENCODER]
    );

    let device = Device::parse(&said[1].1).expect("设备信息合乎编码");
    assert_eq!(device.model, "Head Unit");
    let module = Module::parse(&said[2].1).expect("模块状态合乎编码");
    assert_eq!((module.module, module.status), (Module::CONNECTION, 5));
    let screen = Encoder::parse(&said[3].1).expect("显示区域合乎编码");
    assert_eq!(
        (screen.width, screen.height, screen.frame_rate),
        (1280, 720, 0)
    );

    // 经复用通道连接时报告的连接方式不同。
    let (_, said) = Driven::matched(Manner {
        medium: Medium::Multiplexed,
        ..Manner::default()
    });
    assert_eq!(Module::parse(&said[2].1).map(|module| module.status), Ok(8));
}

#[test]
fn a_mismatch_a_second_answer_or_an_answer_that_does_not_read_makes_it_leave() {
    let mut driven = Driven::connected(Manner::default());
    let outputs = driven.say(Channel::Command, phone::MATCH, &Matched(false).encode());
    assert_eq!(events(&outputs), [CarEvent::Gone]);
    assert_eq!(closed(&outputs).len(), 6);

    let (mut driven, _) = Driven::matched(Manner::default());
    let outputs = driven.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(events(&outputs), [CarEvent::Gone]);

    let mut driven = Driven::connected(Manner::default());
    let outputs = driven.say(Channel::Command, phone::MATCH, &[0x0B]);
    assert_eq!(closed(&outputs).len(), 6);
}

#[test]
fn nothing_else_is_heeded_before_the_versions_match() {
    let mut driven = Driven::connected(Manner::default());
    driven.said(Channel::Command);
    let others = [
        phone::FEATURES_WANTED,
        phone::ENCODER_READY,
        phone::EXIT,
        phone::DEVICE,
    ];
    for id in others {
        assert!(driven.say(Channel::Command, id, &[]).is_empty(), "{id:#x}");
    }
    assert!(driven.said(Channel::Command).is_empty());
    assert!(
        driven.advance(Duration::from_secs(60)).is_empty(),
        "尚未开始查看画面通道"
    );
}

#[test]
fn it_lists_its_features_when_asked_unless_it_keeps_them_to_itself() {
    let manner = Manner {
        microphone: 2,
        sound_path: 1,
        encrypts: true,
        ..Manner::default()
    };
    let (mut driven, _) = Driven::matched(manner);
    driven.say(Channel::Command, phone::FEATURES_WANTED, &[]);
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, car::FEATURES);
    let mut listed = Vec::new();
    Feature::parse_list(&said[0].1, |feature| {
        listed.push((feature.name.to_owned(), feature.value));
    })
    .expect("功能表合乎编码");
    let listed: Vec<(&str, i32)> = listed
        .iter()
        .map(|(name, value)| (&name[..], *value))
        .collect();
    assert_eq!(
        listed,
        [
            ("VOICE_MIC", 2),
            ("AUDIO_TRANSMISSION_MODE", 1),
            ("MEDIA_SAMPLE_RATE", 0),
            ("CONTENT_ENCRYPTION", 1),
            ("FOCUS_UI", 0),
        ]
    );

    let (mut driven, _) = Driven::matched(Manner {
        silent_about_features: true,
        ..Manner::default()
    });
    driven.say(Channel::Command, phone::FEATURES_WANTED, &[]);
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn a_car_that_challenges_tells_its_screen_only_after_the_right_answer() {
    let manner = Manner {
        challenge: Some("2.0;q1w2e3".into()),
        ..Manner::default()
    };
    let (mut driven, said) = Driven::matched(manner.clone());
    let ids: Vec<u32> = said.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        [car::STATISTICS, car::DEVICE, car::MODULE],
        "尚未报告显示区域"
    );

    let phone_device = Device {
        brand: "Example".into(),
        model: "Relay".into(),
        sdk: "30".into(),
        ..Device::default()
    };
    driven.say(Channel::Command, phone::DEVICE, &phone_device.encode());
    assert_eq!(
        driven.said(Channel::Command),
        [(car::CHALLENGE, message::with_text("2.0;q1w2e3").to_vec())]
    );
    assert_eq!(driven.car.inner().phone(), Some(&phone_device));

    let answer = auth::answer("Example", "Relay", "30", "2.0;q1w2e3").expect("可以应答");
    driven.say(
        Channel::Command,
        phone::ANSWER,
        &message::with_text(&answer),
    );
    assert_eq!(
        driven.said(Channel::Command),
        [(car::VERDICT, message::with_flag(true).to_vec())]
    );
    driven.say(
        Channel::Command,
        phone::VERDICT_SEEN,
        &message::with_flag(true),
    );
    let ids: Vec<u32> = driven
        .said(Channel::Command)
        .iter()
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(ids, [car::AUTHENTICATED, car::ENCODER]);

    // 应答不符：告知未通过，然后断开。
    let (mut driven, _) = Driven::matched(manner.clone());
    driven.say(Channel::Command, phone::DEVICE, &phone_device.encode());
    driven.said(Channel::Command);
    let wrong = auth::answer("Other", "Relay", "30", "2.0;q1w2e3").expect("可以应答");
    let outputs = driven.say(Channel::Command, phone::ANSWER, &message::with_text(&wrong));
    assert_eq!(events(&outputs), [CarEvent::Gone]);

    // 设备信息尚未到达时的应答无从核对。
    let (mut driven, _) = Driven::matched(manner);
    let outputs = driven.say(
        Channel::Command,
        phone::ANSWER,
        &message::with_text(&answer),
    );
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn the_device_of_the_phone_must_read() {
    let (mut driven, _) = Driven::matched(Manner::default());
    let outputs = driven.say(Channel::Command, phone::DEVICE, &[0x0B]);
    assert_eq!(events(&outputs), [CarEvent::Gone]);

    // 不要求认证的车机不给出挑战。
    let (mut driven, _) = Driven::matched(Manner::default());
    driven.say(Channel::Command, phone::DEVICE, &Device::default().encode());
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn a_car_that_encrypts_tells_its_screen_only_once_the_key_is_in_place() {
    let manner = Manner {
        encrypts: true,
        ..Manner::default()
    };
    let (mut driven, said) = Driven::matched(manner);
    assert!(
        said.iter().all(|(id, _)| *id != car::ENCODER),
        "尚未报告显示区域"
    );
    assert!(!driven.car.inner().sealed());

    driven.say(Channel::Command, phone::PUBLIC_KEY_WANTED, &[]);
    assert_eq!(
        driven.said(Channel::Command),
        [(car::PUBLIC_KEY, message::with_text(&public_key()).to_vec())]
    );

    let mut entropy = Entropy::new([5; 32]);
    let (key, text) = exchange::exchange(&public_key(), &mut entropy).expect("公钥可以使用");
    driven.say(Channel::Command, phone::KEY, &message::with_text(&text));
    assert!(driven.car.inner().sealed());
    assert_eq!(driven.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);

    // 此后双向加密：车机报告的显示区域须以该密钥还原。
    driven.cipher = Some(Cipher::new(&key));
    driven.say(Channel::Command, phone::CIPHER_READY, &[]);
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(
        Encoder::parse(&said[0].1).map(|screen| screen.width),
        Ok(1280)
    );
    // 再次声明就绪不再报告。
    driven.say(Channel::Command, phone::CIPHER_READY, &[]);
    assert!(driven.said(Channel::Command).is_empty());

    // 手机发来的明文无从还原：断开。
    driven.cipher = None;
    let outputs = driven.say(Channel::Command, phone::FEATURES_WANTED, &[1, 2, 3]);
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn a_key_that_is_not_sixteen_characters_of_text_makes_it_leave() {
    let manner = Manner {
        encrypts: true,
        ..Manner::default()
    };
    let public = PublicKey::from_text(&public_key()).expect("公钥可以使用");
    let mut entropy = Entropy::new([5; 32]);
    let keys: [&[u8]; 4] = [
        // 带有高位的字节不是文本。
        &[0x80; 16],
        b"fifteen letters",
        b"seventeen letters",
        b"",
    ];
    for key in keys {
        let sealed = public.encrypt(key, &mut entropy).expect("明文不过长");
        let text = exchange::encode(&sealed);
        assert_eq!(unseal(&text), None, "{key:?}");

        let (mut driven, _) = Driven::matched(manner.clone());
        let outputs = driven.say(Channel::Command, phone::KEY, &message::with_text(&text));
        assert_eq!(events(&outputs), [CarEvent::Gone], "{key:?}");
    }

    // 文本本身不可读。
    let unreadable = [
        &[0x0B][..],
        &message::with_text("不是 base64"),
        &message::with_text("AAAA"),
    ];
    for body in unreadable {
        let (mut driven, _) = Driven::matched(manner.clone());
        let outputs = driven.say(Channel::Command, phone::KEY, body);
        assert_eq!(events(&outputs), [CarEvent::Gone]);
    }
}

#[test]
fn the_key_of_the_car_undoes_what_its_public_key_seals() {
    let public = PublicKey::from_text(&public_key()).expect("公钥可以使用");
    assert_eq!(public.size(), 128);

    let mut entropy = Entropy::new([9; 32]);
    for _ in 0..8 {
        let (key, text) = exchange::exchange(&public_key(), &mut entropy).expect("公钥可以使用");
        assert_eq!(unseal(&text), Some(key));
    }

    // 长度与模数不符、或填充不合规则的密文无从还原。
    let mut random = [0u8; 128];
    entropy.fill(&mut random);
    random[0] = 0x7F;
    assert_eq!(unseal(&exchange::encode(&random)), None);
    assert_eq!(unseal(&exchange::encode(&random[..127])), None);
    assert_eq!(unseal("不是 base64"), None);
}

/// 以车机的公钥对一个与模数等长的数作模幂：用例以此造出手机一侧的实现不会给出的密文。
fn raised(block: &[u8; 128]) -> Vec<u8> {
    let der = exchange::decode(&public_key(), exchange::MOST_TEXT).expect("公钥是 base64");
    // 公钥的结构中，模数是第 29 个字节起的 128 个字节；指数是 65537。
    let modulus = BoxedUint::from_be_slice(&der[29..157], 1024).expect("模数为 1024 位");
    let modulus = Odd::new(modulus).into_option().expect("模数为奇数");
    let params = BoxedMontyParams::new_vartime(modulus);
    let number = BoxedUint::from_be_slice(block, 1024).expect("与模数等长");
    BoxedMontyForm::new(number, &params)
        .pow(&BoxedUint::from(65_537_u64))
        .retrieve()
        .to_be_bytes()
        .to_vec()
}

/// 填充合乎规则的一个块：`00 02`、109 个非零的字节、`00`，然后是 16 个字符的密钥。
fn padded(padding: u8, key: &[u8; 16]) -> [u8; 128] {
    let mut block = [padding; 128];
    block[0] = 0;
    block[1] = 2;
    block[111] = 0;
    block[112..].copy_from_slice(key);
    block
}

#[test]
fn a_key_padded_in_any_way_but_the_one_for_encryption_is_not_undone() {
    let key = *b"0123456789abcdef";
    let text = |block: &[u8; 128]| exchange::encode(&raised(block));
    let good = padded(0x11, &key);
    assert_eq!(unseal(&text(&good)), Some(key), "用例造出的密文可以还原");
    // 明文自填充之后的第一个零之后开始：密钥中的零不是分隔。
    let zeroed = *b"0123456\x0089abcdef";
    assert_eq!(unseal(&text(&padded(0x11, &zeroed))), Some(zeroed));

    // 填充的种类不是 2：签名所用的填充不被接受。
    let mut signed = padded(0xFF, &key);
    signed[1] = 1;
    assert_eq!(unseal(&text(&signed)), None);
    // 最前面的字节不是零。
    let mut led = good;
    led[0] = 1;
    assert_eq!(unseal(&text(&led)), None);
    // 填充之后没有作为分隔的零。
    let mut unbroken = good;
    unbroken[111] = 0x11;
    assert_eq!(unseal(&text(&unbroken)), None);
    // 分隔的零提前一个字节：明文成为 17 个字节。
    let mut early = good;
    early[110] = 0;
    early[111] = b'0';
    assert_eq!(unseal(&text(&early)), None);
}

#[test]
fn a_sealed_key_must_be_as_long_as_the_modulus() {
    let key = *b"0123456789abcdef";
    // 该填充经挑选，使密文的最高字节为零。
    let mut block = padded(0x11, &key);
    block[2] = 0x01;
    block[3] = 0x2F;
    let sealed = raised(&block);
    assert_eq!(sealed.len(), 128);
    assert_eq!(sealed[0], 0);
    assert_eq!(unseal(&exchange::encode(&sealed)), Some(key));

    // 省去最高的零之后数值不变，长度与模数不符：不予还原。
    assert_eq!(unseal(&exchange::encode(&sealed[1..])), None);
    // 前面再添一个零同样如此。
    let longer = [&[0][..], &sealed].concat();
    assert_eq!(unseal(&exchange::encode(&longer)), None);
}

#[test]
fn the_size_of_the_picture_is_told_upward_and_the_picture_asked_for() {
    Driven::showing(Manner::default());

    let wide = Encoder {
        width: 70_000,
        height: 720,
        frame_rate: 30,
    };
    for body in [&[0x0B][..], &wide.encode()] {
        let (mut driven, _) = Driven::matched(Manner::default());
        let outputs = driven.say(Channel::Command, phone::ENCODER_READY, body);
        assert_eq!(events(&outputs), [CarEvent::Gone]);
    }
    let (mut driven, _) = Driven::matched(Manner::default());
    let tall = Encoder {
        width: 1280,
        height: 70_000,
        frame_rate: 30,
    };
    let outputs = driven.say(Channel::Command, phone::ENCODER_READY, &tall.encode());
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn a_car_that_keeps_the_sets_takes_them_from_the_first_frame_only() {
    let mut driven = Driven::showing(Manner::default());
    let (key, delta) = (unit(0x65, 300), unit(0x41, 70));

    // 第一帧须以参数集开头：此前的帧一概丢弃。
    assert!(driven.show(&delta).is_empty());
    assert!(driven.show(&key).is_empty());
    // 只有参数集、其后没有第三个起始码的帧同样不予采用。
    assert!(driven.show(&SETS).is_empty());

    assert_eq!(
        driven.show(&with_sets(&key)),
        [picture(true, &with_sets(&key))]
    );
    assert_eq!(driven.show(&delta), [picture(false, &delta)]);
    // 此后的关键帧不带参数集：上报时以保存的参数集开头。
    let second = unit(0x65, 200);
    assert_eq!(driven.show(&second), [picture(true, &with_sets(&second))]);
    // 码流中再次出现的参数集仍然解码。
    assert_eq!(
        driven.show(&with_sets(&key)),
        [picture(true, &with_sets(&key))]
    );
    // 心跳不是画面。
    assert!(driven.say(Channel::Video, phone::HEARTBEAT, &[]).is_empty());
}

#[test]
fn only_start_codes_of_four_bytes_mark_where_the_sets_end() {
    // 图像参数集之前是 3 字节的起始码：车机无从确定参数集的边界，不把该帧当作以参数集开头的帧。
    let short = [
        &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F][..],
        &[0, 0, 1, 0x68, 0xEE],
        &unit(0x65, 300),
    ]
    .concat();
    for major in [1, 4] {
        let mut driven = Driven::showing(later(major));
        assert!(driven.show(&short).is_empty(), "主版本 {major}");
        let key = unit(0x65, 300);
        assert_eq!(driven.show(&with_sets(&key)).len(), 1);
    }
}

#[test]
fn only_a_frame_led_by_the_sequence_set_counts_as_led_by_sets() {
    // 三个单元，第三个是不依赖此前各帧的片，但第一个不是序列参数集。
    let led = [
        &unit(0x06, 5)[..],
        &[0, 0, 0, 1, 0x68, 0xEE],
        &unit(0x65, 300),
    ]
    .concat();
    let key = unit(0x65, 300);
    for major in [1, 4] {
        let mut driven = Driven::showing(later(major));
        assert!(driven.show(&led).is_empty(), "主版本 {major}");
        assert_eq!(
            driven.show(&with_sets(&key)),
            [picture(true, &with_sets(&key))],
            "主版本 {major}"
        );
    }
}

#[test]
fn a_first_frame_whose_sets_are_not_followed_by_a_slice_leaves_the_car_waiting_for_one() {
    let mut driven = Driven::showing(Manner::default());
    let (key, delta) = (unit(0x65, 300), unit(0x41, 70));

    assert!(
        driven.show(&with_sets(&delta)).is_empty(),
        "参数集被保存，画面不解码"
    );
    assert!(driven.show(&delta).is_empty(), "等待关键帧期间其余的帧丢弃");
    assert!(
        driven.show(&with_sets(&key)).is_empty(),
        "只接受以片开头的帧"
    );
    assert_eq!(driven.show(&key), [picture(true, &with_sets(&key))]);
    assert_eq!(driven.show(&delta), [picture(false, &delta)]);
}

#[test]
fn turning_away_and_back_makes_the_car_wait_for_a_frame_that_begins_with_a_slice() {
    let mut driven = Driven::showing(Manner::default());
    let (key, delta) = (unit(0x65, 300), unit(0x41, 70));
    driven.show(&with_sets(&key));

    assert!(driven.order(CarCommand::Hide(true)).is_empty());
    assert_eq!(driven.said(Channel::Command), [(car::PAUSE, vec![])]);
    assert!(driven.show(&delta).is_empty(), "界面不在显示时不解码");
    assert!(driven.show(&key).is_empty());

    assert!(driven.order(CarCommand::Hide(false)).is_empty());
    assert_eq!(driven.said(Channel::Command), [(car::START, vec![])]);
    assert!(driven.show(&delta).is_empty());
    assert!(
        driven.show(&with_sets(&key)).is_empty(),
        "以参数集开头的帧不被接受"
    );
    assert_eq!(driven.show(&key), [picture(true, &with_sets(&key))]);
    assert_eq!(driven.show(&delta), [picture(false, &delta)]);

    // 没有离开过的车机被要求返回：只是再次要求开始。
    driven.order(CarCommand::Hide(false));
    assert_eq!(driven.show(&delta), [picture(false, &delta)]);
}

#[test]
fn a_car_that_turns_away_before_the_first_frame_keeps_its_sets_and_waits() {
    let mut driven = Driven::showing(Manner::default());
    let key = unit(0x65, 300);
    driven.order(CarCommand::Hide(true));
    assert!(driven.show(&with_sets(&key)).is_empty());
    driven.order(CarCommand::Hide(false));
    assert_eq!(driven.show(&key), [picture(true, &with_sets(&key))]);
}

#[test]
fn a_car_of_the_later_kind_begins_and_resumes_only_at_frames_led_by_sets() {
    for major in [3, 4] {
        let mut driven = Driven::showing(later(major));
        let (key, delta) = (unit(0x65, 300), unit(0x41, 70));

        assert!(driven.show(&delta).is_empty());
        assert!(driven.show(&key).is_empty(), "不带参数集的关键帧不被接受");
        assert!(
            driven.show(&with_sets(&delta)).is_empty(),
            "参数集之后须是片"
        );
        assert_eq!(
            driven.show(&with_sets(&key)),
            [picture(true, &with_sets(&key))]
        );
        assert_eq!(driven.show(&delta), [picture(false, &delta)]);
        assert!(driven.show(&key).is_empty());
        assert_eq!(
            driven.show(&with_sets(&key)),
            [picture(true, &with_sets(&key))]
        );

        driven.order(CarCommand::Hide(true));
        assert!(driven.show(&with_sets(&key)).is_empty());
        driven.order(CarCommand::Hide(false));
        assert!(driven.show(&delta).is_empty());
        assert_eq!(
            driven.show(&with_sets(&key)),
            [picture(true, &with_sets(&key))]
        );
        assert_eq!(driven.show(&delta), [picture(false, &delta)]);
    }
}

#[test]
fn a_picture_larger_than_its_buffer_makes_it_leave() {
    let mut driven = Driven::showing(Manner::default());
    let mut large = with_sets(&unit(0x65, 10));
    large.resize(MOST_PICTURE, 0xAA);
    assert_eq!(driven.show(&large).len(), 1);
    large.push(0xAA);
    assert_eq!(driven.show(&large), [CarEvent::Gone]);
    assert_eq!(MOST_PICTURE, 3_110_400);
}

#[test]
fn it_leaves_when_nothing_comes_on_the_picture_channel_for_three_looks() {
    let (mut driven, _) = Driven::matched(Manner::default());
    // 相符 5 秒之后开始查看，此后每秒一次：第一次查看时此前有过数据，其后连续三次没有。
    assert!(driven.advance(Duration::from_millis(7999)).is_empty());
    let outputs = driven.advance(Duration::from_millis(1));
    assert_eq!(events(&outputs), [CarEvent::Gone]);
    assert_eq!(closed(&outputs).len(), 6);
    assert!(
        driven.advance(Duration::from_secs(60)).is_empty(),
        "断开之后不再查看"
    );
    assert_eq!(
        (WATCH_AFTER, WATCH_EVERY),
        (Duration::from_secs(5), Duration::from_secs(1))
    );
}

#[test]
fn a_heartbeat_or_a_picture_within_every_three_looks_keeps_it() {
    let (mut driven, _) = Driven::matched(Manner::default());
    for round in 0..40 {
        assert!(
            driven.advance(Duration::from_millis(2900)).is_empty(),
            "{round}"
        );
        if round % 2 == 0 {
            driven.say(Channel::Video, phone::HEARTBEAT, &[]);
        } else {
            driven.show(&unit(0x41, 10));
        }
    }
    // 其他通道上的数据不起作用。
    for _ in 0..3 {
        driven.advance(Duration::from_millis(900));
        driven.say(Channel::Command, phone::FEATURES_WANTED, &[]);
        driven.say(Channel::Media, 0x0003_0003, &[]);
    }
    let outputs = driven.advance(Duration::from_secs(2));
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn each_sound_channel_tells_its_start_its_sound_and_its_stop() {
    let lanes = [
        (Channel::Media, Lane::Media),
        (Channel::Guidance, Lane::Guidance),
        (Channel::Voice, Lane::Voice),
    ];
    for (channel, lane) in lanes {
        let mut driven = Driven::showing(Manner::default());
        let ids = Sound::on(channel).expect("该通道承载声音");
        let format = Format {
            sample_rate: 44_100,
            channels: 2,
        };
        let pcm = Pcm {
            sample_rate: 44_100,
            channels: 2,
            bits: 16,
        };
        let outputs = driven.say(channel, ids.start, &pcm.encode());
        assert_eq!(events(&outputs), [CarEvent::SoundStarted { lane, format }]);
        let outputs = driven.say(channel, ids.data, &[1, 2, 3, 4]);
        let data = vec![1, 2, 3, 4];
        assert_eq!(events(&outputs), [CarEvent::Sound { lane, data }]);
        let outputs = driven.say(channel, ids.stop, &[]);
        assert_eq!(events(&outputs), [CarEvent::SoundStopped { lane }]);

        // 暂停、继续之类没有正文的消息不上报。
        assert!(driven.say(channel, ids.start + 0x10, &[]).is_empty());
    }
}

#[test]
fn a_sound_message_it_cannot_take_makes_it_leave() {
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    let leaves = |id: u32, body: &[u8]| {
        let mut driven = Driven::showing(Manner::default());
        let outputs = driven.say(Channel::Media, id, body);
        assert_eq!(events(&outputs), [CarEvent::Gone], "{id:#x}");
    };
    // 停止的消息只读包头：带有正文时其后的字节无从解读。
    leaves(media.stop, &[1]);
    leaves(0x0003_0003, &[1, 2]);
    // 开始的消息不可读。
    leaves(media.start, &[0x0B]);
    // 一包声音过长。
    leaves(media.data, &vec![0; MOST_SOUND]);

    let mut driven = Driven::showing(Manner::default());
    let outputs = driven.say(Channel::Media, media.data, &vec![0; MOST_SOUND - 1]);
    assert_eq!(events(&outputs).len(), 1);
    assert_eq!(MOST_SOUND, 102_400);
}

#[test]
fn the_microphone_is_told_on_and_off_and_its_voice_goes_out_while_on() {
    let mut driven = Driven::showing(Manner::default());
    assert!(driven.order(CarCommand::Speak(vec![1, 2])).is_empty());
    assert!(driven.said(Channel::Voice).is_empty(), "没有在录音时不发送");

    for id in [phone::MICROPHONE_START, phone::MICROPHONE_WAKE] {
        let outputs = driven.say(Channel::Command, id, &[]);
        assert_eq!(events(&outputs), [CarEvent::Listening(true)]);
        assert!(
            driven.say(Channel::Command, id, &[]).is_empty(),
            "只上报一次"
        );

        driven.order(CarCommand::Speak(vec![9, 8, 7, 6]));
        assert_eq!(
            driven.said(Channel::Voice),
            [(car::MICROPHONE, vec![9, 8, 7, 6])]
        );

        let outputs = driven.say(Channel::Command, phone::MICROPHONE_END, &[]);
        assert_eq!(events(&outputs), [CarEvent::Listening(false)]);
        assert!(driven
            .say(Channel::Command, phone::MICROPHONE_END, &[])
            .is_empty());
    }

    // 声明使用手机的麦克风的车机忽略录音的要求。
    let mut driven = Driven::showing(Manner {
        microphone: 1,
        ..Manner::default()
    });
    assert!(driven
        .say(Channel::Command, phone::MICROPHONE_START, &[])
        .is_empty());
}

#[test]
fn a_touch_is_told_as_a_code_with_the_fingers_that_are_down() {
    let mut driven = Driven::showing(Manner::default());
    let tap = |driven: &mut Driven, pointer, phase, x, y| {
        driven.order(CarCommand::Tap {
            pointer,
            phase,
            x,
            y,
        });
        let said = driven.said(Channel::Touch);
        assert!(said.len() <= 1);
        said.first().map(|(id, body)| {
            assert_eq!(*id, car::ACTION);
            Action::parse(body).expect("动作合乎编码")
        })
    };
    let spot = |x, y| Some(Spot { x, y });
    let action = |code, first, second| {
        Some(Action {
            code,
            first,
            second,
        })
    };

    assert_eq!(
        tap(&mut driven, 0, Phase::Began, 100, 50),
        action(Action::DOWN, spot(100, 50), None)
    );
    assert_eq!(
        tap(&mut driven, 0, Phase::Moved, 110, 50),
        action(Action::MOVE, spot(110, 50), None)
    );
    assert_eq!(
        tap(&mut driven, 5, Phase::Began, 400, 300),
        action(Action::ANOTHER_DOWN | 1 << 8, spot(110, 50), spot(400, 300))
    );
    // 已按下的手指再次「按下」只是移动。
    assert_eq!(
        tap(&mut driven, 5, Phase::Began, 410, 300),
        action(Action::MOVE, spot(110, 50), spot(410, 300))
    );
    assert_eq!(
        tap(&mut driven, 0, Phase::Ended, 120, 50),
        action(Action::ANOTHER_UP, spot(120, 50), spot(410, 300))
    );
    assert_eq!(
        tap(&mut driven, 5, Phase::Ended, 420, 300),
        action(Action::UP, spot(420, 300), None)
    );
    // 没有按下过的手指的移动、抬起与取消不发送。
    for phase in [Phase::Moved, Phase::Ended, Phase::Cancelled] {
        assert_eq!(tap(&mut driven, 0, phase, 1, 1), None);
    }

    tap(&mut driven, 0, Phase::Began, 100, 50);
    tap(&mut driven, 1, Phase::Began, 200, 60);
    assert_eq!(
        tap(&mut driven, 1, Phase::Cancelled, 0, 0),
        action(Action::CANCEL, spot(100, 50), spot(200, 60))
    );
    assert_eq!(
        tap(&mut driven, 0, Phase::Ended, 0, 0),
        None,
        "取消之后没有按下的手指"
    );
}

#[test]
fn a_car_that_tells_all_its_contacts_names_each_finger() {
    let mut driven = Driven::showing(Manner {
        contacts: true,
        ..Manner::default()
    });
    let mut tap = |pointer, phase, x, y| {
        driven.order(CarCommand::Tap {
            pointer,
            phase,
            x,
            y,
        });
        let said = driven.said(Channel::Touch);
        let (id, body) = said.first().expect("应当发送一条消息");
        assert_eq!(*id, car::CONTACTS);
        Contacts::parse(body).expect("触点合乎格式")
    };
    let contact = |id, x, y| Contact { id, x, y };

    let down = tap(7, Phase::Began, 100, 50);
    assert_eq!(
        (down.code, down.contacts()),
        (Action::DOWN, &[contact(7, 100, 50)][..])
    );
    let joined = tap(2, Phase::Began, 400, 300);
    assert_eq!(joined.code, Action::ANOTHER_DOWN | 1 << 8);
    assert_eq!(
        joined.contacts(),
        [contact(7, 100, 50), contact(2, 400, 300)]
    );
    let left = tap(7, Phase::Ended, 105, 50);
    assert_eq!(left.code, Action::ANOTHER_UP);
    assert_eq!(left.contacts(), [contact(7, 105, 50), contact(2, 400, 300)]);
    let up = tap(2, Phase::Ended, 400, 310);
    assert_eq!(
        (up.code, up.contacts()),
        (Action::UP, &[contact(2, 400, 310)][..])
    );

    // 后按下的手指先抬起：动作码中是它在各个触点中的序号。
    tap(4, Phase::Began, 10, 10);
    tap(9, Phase::Began, 20, 20);
    let second = tap(9, Phase::Ended, 20, 25);
    assert_eq!(second.code, Action::ANOTHER_UP | 1 << 8);
    assert_eq!(second.contacts(), [contact(4, 10, 10), contact(9, 20, 25)]);
}

#[test]
fn a_key_goes_out_once_when_pressed_and_a_turn_as_one_of_two_keys() {
    let mut driven = Driven::showing(Manner::default());
    let keys = [
        (Key::Home, key::HOME),
        (Key::Back, key::BACK),
        (Key::Select, key::SELECT),
        (Key::Left, key::LEFT),
        (Key::Right, key::RIGHT),
        (Key::Up, key::UP),
        (Key::Down, key::DOWN),
        (Key::VolumeUp, key::VOLUME_UP),
        (Key::VolumeDown, key::VOLUME_DOWN),
        (Key::Mute, key::MUTE),
        (Key::Play, key::PLAY),
        (Key::Stop, key::STOP),
        (Key::Next, key::NEXT_TRACK),
        (Key::Previous, key::PREVIOUS_TRACK),
        (Key::Voice, key::VOICE),
        (Key::Call, key::CALL),
        (Key::HangUp, key::HANG_UP),
    ];
    for (pressed, code) in keys {
        driven.order(CarCommand::Press {
            key: pressed,
            pressed: true,
        });
        driven.order(CarCommand::Press {
            key: pressed,
            pressed: false,
        });
        assert_eq!(
            driven.said(Channel::Touch),
            [(car::KEY, Pressed(code).encode().to_vec())],
            "{pressed:?}"
        );
    }
    // 协议中没有对应键码的键不发送。
    let absent = [
        Key::Menu,
        Key::Pause,
        Key::PlayPause,
        Key::Rewind,
        Key::FastForward,
    ];
    for pressed in absent {
        driven.order(CarCommand::Press {
            key: pressed,
            pressed: true,
        });
        assert!(driven.said(Channel::Touch).is_empty(), "{pressed:?}");
    }

    for (turn, code) in [
        (Turn::Clockwise, key::NEXT_ITEM),
        (Turn::CounterClockwise, key::PREVIOUS_ITEM),
    ] {
        driven.order(CarCommand::Turn(turn));
        assert_eq!(
            driven.said(Channel::Touch),
            [(car::KEY, Pressed(code).encode().to_vec())]
        );
    }
}

#[test]
fn the_phone_leaving_is_told_and_the_car_hangs_up() {
    let mut driven = Driven::showing(Manner::default());
    let outputs = driven.say(Channel::Command, phone::EXIT, &[]);
    assert_eq!(events(&outputs), [CarEvent::Ended, CarEvent::Gone]);
    assert_eq!(closed(&outputs).len(), 6);

    // 车机自行离开。
    let mut driven = Driven::showing(Manner::default());
    let outputs = driven.order(CarCommand::Leave);
    assert_eq!(events(&outputs), [CarEvent::Gone]);
    assert_eq!(closed(&outputs).len(), 6);
    // 断开之后可以再次出现。
    assert_eq!(driven.order(CarCommand::Arrive).len(), 6);
}

#[test]
fn a_connection_that_closes_takes_the_others_with_it() {
    for channel in Channel::ALL {
        let mut driven = Driven::showing(Manner::default());
        let conn = Driven::conn(channel);
        let outputs = driven.feed(Input::Below(Notice::Closed { conn }));
        assert_eq!(events(&outputs), [CarEvent::Gone], "{channel:?}");
        assert_eq!(closed(&outputs).len(), 5);
    }
    // 不属于它的连接关闭与它无关。
    let mut driven = Driven::showing(Manner::default());
    let outputs = driven.feed(Input::Below(Notice::Closed { conn: ConnId(999) }));
    assert!(outputs.is_empty());
}

#[test]
fn a_port_that_cannot_be_reached_makes_it_give_up_quietly() {
    let mut driven = Driven::new(Manner::default());
    driven.order(CarCommand::Arrive);
    let up = |driven: &mut Driven, channel: Channel| {
        let request = ConnectRequest(u32::from(channel.number()));
        let conn = Driven::conn(channel);
        driven.feed(Input::Below(Notice::Connected { request, conn }))
    };
    up(&mut driven, Channel::Command);
    up(&mut driven, Channel::Video);
    let request = ConnectRequest(3);
    let outputs = driven.feed(Input::Below(Notice::ConnectFailed { request }));
    assert_eq!(closed(&outputs).len(), 2, "已建立的两条连接被关闭");
    assert!(
        events(&outputs).is_empty(),
        "六条连接没有到齐过，不上报断开"
    );

    // 此后才建立的连接不再需要。
    let outputs = up(&mut driven, Channel::Touch);
    assert_eq!(closed(&outputs), [Driven::conn(Channel::Touch)]);
    // 编号不属于任何通道的连接同样关闭。
    driven.order(CarCommand::Arrive);
    let stray = ConnectRequest(77);
    let outputs = driven.feed(Input::Below(Notice::Connected {
        request: stray,
        conn: ConnId(500),
    }));
    assert_eq!(closed(&outputs), [ConnId(500)]);
}

#[test]
fn it_accepts_no_connections_and_heeds_no_commands_until_it_is_connected() {
    let mut driven = Driven::new(Manner::default());
    let outputs = driven.feed(Input::Below(Notice::Accepted {
        port: 7240,
        conn: ConnId(9),
        from: SocketAddr::new(BOXED, 1),
    }));
    assert_eq!(closed(&outputs), [ConnId(9)]);

    let commands = [
        CarCommand::Leave,
        CarCommand::Hide(true),
        CarCommand::Speak(vec![1]),
        CarCommand::Turn(Turn::Clockwise),
        CarCommand::Press {
            key: Key::Home,
            pressed: true,
        },
    ];
    for command in commands {
        assert!(driven.order(command).is_empty());
    }

    // 连接尚未全部建立时同样如此：已建立的连接不因离开的命令而关闭。
    driven.order(CarCommand::Arrive);
    for channel in [Channel::Command, Channel::Video] {
        let request = ConnectRequest(u32::from(channel.number()));
        let conn = Driven::conn(channel);
        driven.feed(Input::Below(Notice::Connected { request, conn }));
    }
    assert!(driven.order(CarCommand::Leave).is_empty());
}

#[test]
fn what_the_protocol_has_no_message_for_is_not_sent() {
    let mut driven = Driven::showing(Manner::default());
    let commands = [
        CarCommand::Dark(true),
        CarCommand::Hold(true),
        CarCommand::Busy {
            lane: Lane::Guidance,
            busy: true,
        },
    ];
    for command in commands {
        assert!(driven.order(command).is_empty());
    }
    for channel in Channel::ALL {
        assert!(driven.said(channel).is_empty(), "{channel:?}");
    }
    // 手机发来的未知的消息、触控通道上的任何内容均被略过。
    assert!(driven.say(Channel::Command, 0x0001_0039, &[1]).is_empty());
    assert!(driven.say(Channel::Touch, 0x0006_0009, &[1]).is_empty());
    // 数据到达不属于它的连接时不予理会。
    let outputs = driven.feed(Input::Below(Notice::Data {
        conn: ConnId(999),
        bytes: BytesMut::from(&[1, 2, 3][..]),
    }));
    assert!(outputs.is_empty());
}

#[test]
fn a_header_that_declares_more_than_any_message_may_hold_makes_it_leave() {
    let mut driven = Driven::showing(Manner::default());
    // 命令通道的长度字段只有 16 位，无从超出；画面通道上声明四百万字节。
    let conn = Driven::conn(Channel::Video);
    let bytes = BytesMut::from(&[0, 0x40, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1][..]);
    let outputs = driven.feed(Input::Below(Notice::Data { conn, bytes }));
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn the_lengths_it_checks_are_those_in_the_header_which_count_the_sealed_body() {
    let encrypting = Manner {
        encrypts: true,
        ..Manner::default()
    };
    // 明文比缓冲少一个字节时，加密之后恰好是缓冲的大小；明文恰为缓冲的大小时多出一块。
    let mut driven = Driven::showing(encrypting.clone());
    let mut large = with_sets(&unit(0x65, 10));
    large.resize(MOST_PICTURE - 1, 0xAA);
    assert_eq!(driven.show(&large).len(), 1);
    large.push(0xAA);
    assert_eq!(driven.show(&large), [CarEvent::Gone]);

    // 一包声音加密之后须小于上限。
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    let mut driven = Driven::showing(encrypting);
    let outputs = driven.say(Channel::Media, media.data, &vec![0; MOST_SOUND - 17]);
    assert_eq!(events(&outputs).len(), 1);
    let outputs = driven.say(Channel::Media, media.data, &vec![0; MOST_SOUND - 16]);
    assert_eq!(events(&outputs), [CarEvent::Gone]);
}

#[test]
fn a_declaration_of_a_format_longer_than_its_buffer_makes_it_leave() {
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    let pcm = Pcm {
        sample_rate: 44_100,
        channels: 2,
        bits: 16,
    };
    // 格式之后附上一个未知的字段，使整条消息共 `total` 字节。
    let padded = |total: usize| {
        let mut body = pcm.encode().to_vec();
        let extra = total - body.len() - 2;
        body.extend([0x7A, u8::try_from(extra).expect("一个字节的长度")]);
        body.resize(total, 0);
        body
    };

    let mut driven = Driven::showing(Manner::default());
    let outputs = driven.say(Channel::Media, media.start, &padded(MOST_FORMAT));
    assert_eq!(events(&outputs).len(), 1, "恰好容纳");
    let outputs = driven.say(Channel::Media, media.start, &padded(MOST_FORMAT + 1));
    assert_eq!(events(&outputs), [CarEvent::Gone]);
    assert_eq!(MOST_FORMAT, 120);
}

#[test]
fn losing_and_regaining_the_audio_focus_asks_the_phone_to_stop_and_resume_the_music() {
    let mut driven = Driven::showing(Manner::default());
    for (busy, status) in [(true, Module::IDLE), (false, Module::RUNNING)] {
        let lane = Lane::Media;
        assert!(driven.order(CarCommand::Busy { lane, busy }).is_empty());
        let music = Module {
            module: Module::MUSIC,
            status,
        };
        assert_eq!(
            driven.said(Channel::Command),
            [(car::MODULE, music.encode().to_vec())]
        );
    }
    assert_eq!((Module::MUSIC, Module::IDLE, Module::RUNNING), (3, 0, 1));
}
