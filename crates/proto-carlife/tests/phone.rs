//! 直接驱动虚拟 CarLife 手机：用例扮演转接盒，逐条消息往来。

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_entropy::Entropy;
use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::Size;
use box_types::datagram;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top,
};
use bytes::{Bytes, BytesMut};
use proto_carlife::beacon;
use proto_carlife::cipher::Cipher;
use proto_carlife::key::Private;
use proto_carlife::message::{
    self, car, key, phone, Action, Contact, Contacts, Device, Encoder, Feature, Matched, Module,
    Pcm, Pressed, Sound, Spot, Version,
};
use proto_carlife::phone::{Manner, Phone, BEAT, MOST_WAITING};
use proto_carlife::sink::Medium;
use proto_carlife::wire::{self, Channel, Decoder};

type Out = OutputOf<Phone>;
type Said = (u32, Vec<u8>);

const BOXED: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
const OTHER_SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x28, 0, 0, 0, 1, 0x68, 0xCE];
/// 用例中转接盒报告的显示区域。
const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

fn events(outputs: &[Out]) -> Vec<PhoneEvent> {
    let event = |output: &Out| match output {
        Output::Above(event) => Some(event.clone()),
        _ => None,
    };
    outputs.iter().filter_map(event).collect()
}

fn closed(outputs: &[Out]) -> Vec<ConnId> {
    let close = |output: &Out| match output {
        Output::Below(Either::Left(Request::Close { conn })) => Some(*conn),
        _ => None,
    };
    outputs.iter().filter_map(close).collect()
}

/// 各项动作中发出的数据报：本地端口、目的地址与载荷。
fn calls(outputs: &[Out]) -> Vec<(u16, SocketAddr, Bytes)> {
    let call = |output: &Out| match output {
        Output::Below(Either::Right(datagram::Request::Send { port, to, payload })) => {
            Some((*port, *to, payload.clone()))
        }
        _ => None,
    };
    outputs.iter().filter_map(call).collect()
}

/// 转接盒一侧内容加密所用的私钥：生成一次，各个用例共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

fn picture(keyframe: bool, data: &[u8]) -> PhoneCommand {
    PhoneCommand::Picture {
        keyframe,
        data: data.to_vec(),
    }
}

/// 由用例扮演转接盒、逐步驱动的虚拟手机。
struct Driven {
    phone: Strict<Phone>,
    manner: Manner,
    now: Instant,
    decoders: Vec<Decoder>,
    /// 此刻存在的连接：已建立，尚未由任何一方关闭。
    open: BTreeSet<ConnId>,
    /// 手机交出密钥之后，它发来的长度不为零的正文以该密钥还原。
    opens: Option<Cipher>,
    /// 转接盒确认收到密钥之后，它发出的长度不为零的正文以该密钥加密。
    seals: Option<Cipher>,
}

impl Driven {
    fn new(manner: Manner) -> Self {
        let mut driven = Driven {
            phone: Strict::new(Phone::new(BOXED, manner.clone())),
            manner,
            now: Instant::ORIGIN,
            decoders: Channel::ALL
                .map(|channel| Decoder::new(channel, 8 << 20))
                .into(),
            open: BTreeSet::new(),
            opens: None,
            seals: None,
        };
        assert!(driven.drain().is_empty(), "被要求接入之前没有任何动作");
        driven
    }

    /// 取尽虚拟手机给出的各项动作。它关闭的连接须是此刻存在的连接。
    fn drain(&mut self) -> Vec<Out> {
        let outputs: Vec<Out> = std::iter::from_fn(|| self.phone.poll_output(self.now)).collect();
        for conn in closed(&outputs) {
            assert!(self.open.remove(&conn), "关闭了不存在的连接：{conn:?}");
        }
        outputs
    }

    fn feed(&mut self, input: InputOf<Phone>) -> Vec<Out> {
        match &input {
            Input::Below(Either::Left(Notice::Accepted { conn, .. })) => {
                self.open.insert(*conn);
            }
            Input::Below(Either::Left(Notice::Closed { conn })) => {
                assert!(self.open.remove(conn), "断开的须是存在的连接：{conn:?}");
            }
            _ => {}
        }
        self.phone.handle(self.now, input);
        self.drain()
    }

    fn order(&mut self, command: PhoneCommand) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    /// 时间流逝 `by`：其间到期的唤醒逐一交付。
    fn advance(&mut self, by: Duration) -> Vec<Out> {
        let until = self.now + by;
        let mut outputs = Vec::new();
        while let Some(wake) = self.phone.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            outputs.extend(self.feed(Input::Tick));
        }
        self.now = until;
        outputs
    }

    /// `channel` 的连接的编号：用例按通道的编号分配。
    fn conn(channel: Channel) -> ConnId {
        ConnId(u32::from(channel.number()) + 100)
    }

    /// 转接盒在 `channel` 的端口上建立一条连接。
    fn accept(&mut self, channel: Channel) -> Vec<Out> {
        let accepted = Notice::Accepted {
            port: self.manner.medium.port(channel),
            conn: Driven::conn(channel),
            from: SocketAddr::new(BOXED, 50_000 + channel.number()),
        };
        self.feed(Input::Below(Either::Left(accepted)))
    }

    /// 转接盒一侧断开 `channel` 的连接。
    fn close(&mut self, channel: Channel) -> Vec<Out> {
        let conn = Driven::conn(channel);
        self.feed(Input::Below(Either::Left(Notice::Closed { conn })))
    }

    /// 已被要求接入：六个端口均在等待，第一个数据报已发出。
    fn joined(manner: Manner) -> Self {
        let mut driven = Driven::new(manner);
        let outputs = driven.order(PhoneCommand::Join);
        assert_eq!(calls(&outputs).len(), 1, "{outputs:?}");
        driven
    }

    /// 六条连接均已建立。
    fn connected(manner: Manner) -> Self {
        let mut driven = Driven::joined(manner);
        for channel in Channel::ALL {
            let outputs = driven.accept(channel);
            assert!(outputs.is_empty(), "{outputs:?}");
        }
        driven
    }

    /// 转接盒已给出版本，手机已答复相符并询问各项功能。
    fn matched(manner: Manner) -> Self {
        let mut driven = Driven::connected(manner);
        let version = Version { major: 1, minor: 0 }.encode();
        let outputs = driven.say(Channel::Command, car::VERSION, &version);
        assert!(outputs.is_empty(), "{outputs:?}");
        let said: Vec<u32> = driven.ids(Channel::Command);
        assert_eq!(said, [phone::MATCH, phone::FEATURES_WANTED]);
        driven
    }

    /// 转接盒已报告显示区域，手机已答复画面的大小。
    fn sized(manner: Manner) -> Self {
        let mut driven = Driven::matched(manner);
        let screen = Encoder {
            width: u32::from(SCREEN.width),
            height: u32::from(SCREEN.height),
            frame_rate: 30,
        };
        let outputs = driven.say(Channel::Command, car::ENCODER, &screen.encode());
        assert_eq!(
            events(&outputs),
            [PhoneEvent::Planned {
                size: SCREEN,
                frame_rate: 30
            }]
        );
        assert_eq!(driven.ids(Channel::Command), [phone::ENCODER_READY]);
        driven
    }

    /// 转接盒已要求开始发送画面。
    fn streaming(manner: Manner) -> Self {
        let mut driven = Driven::sized(manner);
        assert!(driven.say(Channel::Command, car::START, &[]).is_empty());
        driven
    }

    /// 转接盒在 `channel` 上发送一条消息。确认收到密钥之后，长度不为零的正文加密。
    fn say(&mut self, channel: Channel, id: u32, body: &[u8]) -> Vec<Out> {
        let mut sealed = BytesMut::new();
        let body = match self.seals.as_ref().filter(|_| !body.is_empty()) {
            Some(cipher) => {
                cipher.seal(body, &mut sealed);
                &sealed[..]
            }
            None => body,
        };
        let mut bytes = BytesMut::new();
        wire::encode(channel, id, 0, body, &mut bytes).expect("可以容纳");
        self.bytes(channel, bytes)
    }

    /// 转接盒在 `channel` 的连接上送来一段字节。
    fn bytes(&mut self, channel: Channel, bytes: BytesMut) -> Vec<Out> {
        let conn = Driven::conn(channel);
        self.feed(Input::Below(Either::Left(Notice::Data { conn, bytes })))
    }

    /// 下层在 `channel` 的连接上取走全部待发送的字节，连同其间虚拟手机给出的各项动作。
    fn pull(&mut self, channel: Channel) -> (Vec<u8>, Vec<Out>) {
        let mut out = Segments::new();
        let lane = Either::Left(Driven::conn(channel));
        self.phone
            .poll_transmit(self.now, lane, usize::MAX, &mut out, &mut Top);
        (out.parts().concat(), self.drain())
    }

    /// 手机在 `channel` 上待发送的各条消息：时间戳、消息号与正文。
    fn stamped(&mut self, channel: Channel) -> Vec<(u32, u32, Vec<u8>)> {
        let (bytes, outputs) = self.pull(channel);
        assert!(outputs.is_empty(), "{outputs:?}");
        self.decoders[place(channel)].push(BytesMut::from(&bytes[..]));
        let mut messages = Vec::new();
        while let Some(message) = self.decoders[place(channel)]
            .poll()
            .expect("长度在上限之内")
        {
            let mut body = message.body;
            if let Some(cipher) = self.opens.as_ref().filter(|_| !body.is_empty()) {
                cipher.open(&mut body).expect("正文以商定的密钥加密");
            }
            messages.push((message.stamp, message.id, body.to_vec()));
        }
        messages
    }

    /// 手机在 `channel` 上待发送的各条消息：消息号与正文。
    fn said(&mut self, channel: Channel) -> Vec<Said> {
        let messages = self.stamped(channel);
        messages
            .into_iter()
            .map(|(_, id, body)| (id, body))
            .collect()
    }

    /// 手机在 `channel` 上待发送的各条消息的消息号。
    fn ids(&mut self, channel: Channel) -> Vec<u32> {
        self.said(channel).into_iter().map(|(id, _)| id).collect()
    }

    /// 六条通道上均没有待发送的消息。
    fn silent(&mut self) -> bool {
        Channel::ALL
            .into_iter()
            .all(|channel| self.said(channel).is_empty())
    }
}

#[test]
fn it_listens_on_the_six_ports_and_calls_the_box_until_it_connects() {
    for medium in [Medium::Network, Medium::Multiplexed] {
        let manner = Manner {
            medium,
            ..Manner::default()
        };
        let mut driven = Driven::new(manner);
        let outputs = driven.order(PhoneCommand::Join);
        let listen = |channel: Channel| {
            let port = medium.port(channel);
            Output::Below(Either::Left(Request::Listen { port }))
        };
        let call = (
            beacon::LOCAL,
            SocketAddr::new(BOXED, beacon::PORT),
            Bytes::from_static(&beacon::PAYLOAD),
        );
        let mut expected: Vec<Out> = Channel::ALL.map(listen).into();
        expected.push(Output::Below(Either::Right(datagram::Request::Bind {
            port: beacon::LOCAL,
        })));
        assert_eq!(
            outputs[..7],
            expected[..],
            "先在六个端口上等待，再绑定数据报的端口"
        );
        let once = std::slice::from_ref(&call);
        assert_eq!(calls(&outputs), once, "接入时随即发出一个数据报");
        assert_eq!(outputs.len(), 8);

        // 已被要求接入时再次要求没有任何动作。
        assert!(driven.order(PhoneCommand::Join).is_empty());

        // 没有连接期间每隔一段时间发出一个：间隔之前没有，到时发出。
        assert!(driven
            .advance(beacon::EVERY - Duration::from_millis(1))
            .is_empty());
        assert_eq!(calls(&driven.advance(Duration::from_millis(1))), once);
        assert_eq!(calls(&driven.advance(beacon::EVERY * 3)).len(), 3);

        // 转接盒建立了一条连接：不再发出。
        assert!(driven.accept(Channel::Command).is_empty());
        assert!(driven.advance(beacon::EVERY * 4).is_empty());
    }
}

#[test]
fn it_takes_one_connection_on_each_of_its_ports_and_none_before_it_is_asked_to_join() {
    // 被要求接入之前建立的连接随即关闭。
    let mut driven = Driven::new(Manner::default());
    assert_eq!(
        closed(&driven.accept(Channel::Command)),
        [Driven::conn(Channel::Command)]
    );

    let mut driven = Driven::joined(Manner::default());
    assert!(driven.accept(Channel::Video).is_empty());
    // 同一个端口上的第二条连接随即关闭，已有的一条不受影响。
    let twice = Notice::Accepted {
        port: Medium::Network.port(Channel::Video),
        conn: ConnId(900),
        from: SocketAddr::new(BOXED, 50_900),
    };
    assert_eq!(
        closed(&driven.feed(Input::Below(Either::Left(twice)))),
        [ConnId(900)]
    );
    // 不承载通道的端口上的连接随即关闭：此处是另一种介质上的端口。
    let elsewhere = Notice::Accepted {
        port: Medium::Multiplexed.port(Channel::Media),
        conn: ConnId(901),
        from: SocketAddr::new(BOXED, 50_901),
    };
    assert_eq!(
        closed(&driven.feed(Input::Below(Either::Left(elsewhere)))),
        [ConnId(901)]
    );
    // 手机不主动连接：意外建立的出站连接随即关闭。
    driven.open.insert(ConnId(902));
    let dialed = Notice::Connected {
        request: ConnectRequest(1),
        conn: ConnId(902),
    };
    assert_eq!(
        closed(&driven.feed(Input::Below(Either::Left(dialed)))),
        [ConnId(902)]
    );
    assert_eq!(
        driven.open,
        BTreeSet::from([Driven::conn(Channel::Video)]),
        "已有的一条连接不受影响"
    );
}

#[test]
fn it_heeds_the_box_only_once_all_six_connections_are_up() {
    let mut driven = Driven::joined(Manner::default());
    let version = Version { major: 1, minor: 0 }.encode();
    // 命令通道先建立，版本随即到达；其余各条尚未建立：只保存，不答复。
    assert!(driven.accept(Channel::Command).is_empty());
    assert!(driven
        .say(Channel::Command, car::VERSION, &version)
        .is_empty());
    assert!(driven.said(Channel::Command).is_empty());
    for channel in [
        Channel::Video,
        Channel::Media,
        Channel::Guidance,
        Channel::Voice,
    ] {
        assert!(driven.accept(channel).is_empty());
        assert!(driven.said(Channel::Command).is_empty());
    }
    // 第六条建立之后处理其间到达的消息。
    assert!(driven.accept(Channel::Touch).is_empty());
    assert_eq!(
        driven.ids(Channel::Command),
        [phone::MATCH, phone::FEATURES_WANTED]
    );
}

#[test]
fn it_answers_the_version_asks_for_the_features_and_introduces_itself_once() {
    let mut driven = Driven::connected(Manner::default());
    // 版本相符之前，其他消息不予理会。
    let screen = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    };
    assert!(driven
        .say(Channel::Command, car::ENCODER, &screen.encode())
        .is_empty());
    assert!(driven
        .say(
            Channel::Command,
            car::STATISTICS,
            &message::with_text("box")
        )
        .is_empty());
    assert!(driven.silent());

    let version = Version { major: 1, minor: 0 }.encode();
    assert!(driven
        .say(Channel::Command, car::VERSION, &version)
        .is_empty());
    let own = [Feature {
        name: Feature::CONNECTION,
        value: Module::WIRELESS as i32,
    }];
    assert_eq!(
        driven.said(Channel::Command),
        [
            (phone::MATCH, Matched(true).encode().to_vec()),
            (phone::FEATURES_WANTED, Feature::encode_list(&own).to_vec()),
        ]
    );

    // 转接盒给出统计信息时交出设备信息；其后给出设备信息时记下，不再交出。
    let device = Manner::default().device.encode().to_vec();
    driven.say(
        Channel::Command,
        car::STATISTICS,
        &message::with_text("box"),
    );
    assert_eq!(driven.said(Channel::Command), [(phone::DEVICE, device)]);
    assert_eq!(driven.phone.inner().car(), None);
    let boxed = Device {
        model: String::from("Example Box"),
        ..Device::default()
    };
    driven.say(Channel::Command, car::DEVICE, &boxed.encode());
    assert!(driven.said(Channel::Command).is_empty());
    assert_eq!(driven.phone.inner().car(), Some(&boxed));
}

#[test]
fn the_device_of_the_box_alone_also_makes_it_introduce_itself() {
    let mut driven = Driven::matched(Manner::default());
    driven.say(Channel::Command, car::DEVICE, &Device::default().encode());
    assert_eq!(driven.ids(Channel::Command), [phone::DEVICE]);
    driven.say(
        Channel::Command,
        car::STATISTICS,
        &message::with_text("box"),
    );
    assert!(driven.said(Channel::Command).is_empty());
}

#[test]
fn a_second_version_or_one_that_does_not_read_makes_it_hang_up() {
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let version = Version { major: 1, minor: 0 }.encode();

    let mut driven = Driven::matched(Manner::default());
    let outputs = driven.say(Channel::Command, car::VERSION, &version);
    assert_eq!(closed(&outputs), all);
    assert_eq!(events(&outputs), [PhoneEvent::Gone]);

    let mut driven = Driven::connected(Manner::default());
    let outputs = driven.say(Channel::Command, car::VERSION, &[0xFF]);
    assert_eq!(closed(&outputs), all);
    assert_eq!(events(&outputs), [PhoneEvent::Gone]);
}

/// 转接盒声明要求内容加密，手机索取公钥，转接盒给出公钥：返回手机交来的密钥。
fn exchanged(driven: &mut Driven) -> [u8; 16] {
    let wanted = [Feature {
        name: Feature::ENCRYPTION,
        value: 1,
    }];
    driven.say(
        Channel::Command,
        car::FEATURES,
        &Feature::encode_list(&wanted),
    );
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::PUBLIC_KEY_WANTED, vec![])]
    );
    let public = private().public_text().expect("公钥可以写出");
    driven.say(
        Channel::Command,
        car::PUBLIC_KEY,
        &message::with_text(&public),
    );
    let said = driven.said(Channel::Command);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, phone::KEY);
    let text = message::text(&said[0].1).expect("密钥以文本交来");
    private().unseal(text).expect("密钥以转接盒的公钥加密")
}

#[test]
fn a_box_that_wants_encryption_gets_a_key_and_everything_sealed_both_ways() {
    let mut driven = Driven::matched(Manner::default());
    let key = exchanged(&mut driven);
    assert!(!driven.phone.inner().sealed());

    // 密钥交出之后，手机发出的长度不为零的正文加密；转接盒尚未确认，它发来的正文仍是明文。
    driven.opens = Some(Cipher::new(&key));
    driven.say(
        Channel::Command,
        car::STATISTICS,
        &message::with_text("box"),
    );
    let device = Manner::default().device.encode().to_vec();
    assert_eq!(driven.said(Channel::Command), [(phone::DEVICE, device)]);

    // 转接盒确认收到：手机声明加密就绪，此后转接盒发来的正文同样加密。
    driven.say(Channel::Command, car::KEY_RECEIVED, &[]);
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::CIPHER_READY, vec![])]
    );
    assert!(driven.phone.inner().sealed());
    driven.seals = Some(Cipher::new(&key));
    let screen = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    };
    let outputs = driven.say(Channel::Command, car::ENCODER, &screen.encode());
    assert_eq!(
        events(&outputs),
        [PhoneEvent::Planned {
            size: SCREEN,
            frame_rate: 30
        }]
    );
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ENCODER_READY, screen.encode().to_vec())]
    );

    // 画面同样加密：正文长度为零的心跳除外。
    driven.say(Channel::Command, car::START, &[]);
    let frame = unit(0x65, 40);
    driven.order(picture(true, &frame));
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, frame)]);
    // 长度为零的正文不加密：心跳在连接上只有包头。
    driven.advance(BEAT);
    let (bytes, _) = driven.pull(Channel::Video);
    let elapsed = driven.now.since_origin().as_millis() as u32;
    let mut beat = BytesMut::new();
    wire::encode(Channel::Video, phone::HEARTBEAT, elapsed, &[], &mut beat).expect("可以容纳");
    assert_eq!(bytes, beat);
}

#[test]
fn a_box_that_does_not_ask_for_encryption_is_not_asked_for_its_key() {
    let mut driven = Driven::matched(Manner::default());
    let listed = [
        Feature {
            name: Feature::MICROPHONE,
            value: 0,
        },
        Feature {
            name: Feature::ENCRYPTION,
            value: 0,
        },
    ];
    let outputs = driven.say(
        Channel::Command,
        car::FEATURES,
        &Feature::encode_list(&listed),
    );
    assert!(outputs.is_empty());
    assert!(driven.silent());
}

#[test]
fn a_step_of_the_key_exchange_out_of_turn_or_a_body_that_does_not_open_makes_it_hang_up() {
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let public = private().public_text().expect("公钥可以写出");

    // 没有索取过公钥而公钥到达。
    let mut driven = Driven::matched(Manner::default());
    let outputs = driven.say(
        Channel::Command,
        car::PUBLIC_KEY,
        &message::with_text(&public),
    );
    assert_eq!(closed(&outputs), all);

    // 没有交出过密钥而转接盒确认收到。
    let mut driven = Driven::matched(Manner::default());
    assert_eq!(
        closed(&driven.say(Channel::Command, car::KEY_RECEIVED, &[])),
        all
    );

    // 公钥无法使用。
    let mut driven = Driven::matched(Manner::default());
    let wanted = [Feature {
        name: Feature::ENCRYPTION,
        value: 1,
    }];
    driven.say(
        Channel::Command,
        car::FEATURES,
        &Feature::encode_list(&wanted),
    );
    let outputs = driven.say(
        Channel::Command,
        car::PUBLIC_KEY,
        &message::with_text("AAAA"),
    );
    assert_eq!(closed(&outputs), all);

    // 加密生效之后到达一段不是以商定的密钥加密的正文。
    let mut driven = Driven::matched(Manner::default());
    let key = exchanged(&mut driven);
    driven.opens = Some(Cipher::new(&key));
    driven.say(Channel::Command, car::KEY_RECEIVED, &[]);
    let outputs = driven.say(Channel::Command, car::STATISTICS, &[1, 2, 3]);
    assert_eq!(closed(&outputs), all);
    assert_eq!(events(&outputs), [PhoneEvent::Gone]);
}

#[test]
fn the_screen_is_reported_as_the_plan_and_answered_with_the_size_of_the_picture() {
    // 通常输出与显示区域相同的画面，每秒的帧数原样答复。
    let mut driven = Driven::matched(Manner::default());
    let screen = Encoder {
        width: 1024,
        height: 600,
        frame_rate: 25,
    };
    let outputs = driven.say(Channel::Command, car::ENCODER, &screen.encode());
    let size = Size {
        width: 1024,
        height: 600,
    };
    assert_eq!(
        events(&outputs),
        [PhoneEvent::Planned {
            size,
            frame_rate: 25
        }]
    );
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ENCODER_READY, screen.encode().to_vec())]
    );

    // 设定了输出的大小的手机答复该大小；上报的计划仍是转接盒报告的显示区域。
    let fixed = Size {
        width: 800,
        height: 480,
    };
    let mut driven = Driven::matched(Manner {
        size: Some(fixed),
        ..Manner::default()
    });
    let outputs = driven.say(Channel::Command, car::ENCODER, &screen.encode());
    assert_eq!(
        events(&outputs),
        [PhoneEvent::Planned {
            size,
            frame_rate: 25
        }]
    );
    let told = Encoder {
        width: 800,
        height: 480,
        frame_rate: 25,
    };
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ENCODER_READY, told.encode().to_vec())]
    );
}

#[test]
fn a_screen_it_cannot_read_or_hold_makes_it_hang_up() {
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let wide = Encoder {
        width: 70_000,
        height: 720,
        frame_rate: 30,
    };
    let tall = Encoder {
        width: 1280,
        height: 70_000,
        frame_rate: 30,
    };
    for body in [wide.encode().to_vec(), tall.encode().to_vec(), vec![0xFF]] {
        let mut driven = Driven::matched(Manner::default());
        let outputs = driven.say(Channel::Command, car::ENCODER, &body);
        assert_eq!(closed(&outputs), all);
        assert_eq!(events(&outputs), [PhoneEvent::Gone]);
    }
}

#[test]
fn pictures_wait_until_the_box_asks_to_start_and_the_sets_lead_the_first_keyframe() {
    let mut driven = Driven::sized(Manner::default());
    let (key, delta) = (unit(0x65, 40), unit(0x41, 30));
    driven.order(PhoneCommand::Configure(SETS.to_vec()));
    driven.order(picture(true, &key));
    driven.order(picture(false, &delta));
    assert!(driven.said(Channel::Video).is_empty(), "要求开始之前不发送");

    let outputs = driven.say(Channel::Command, car::START, &[]);
    assert!(events(&outputs).is_empty());
    let led = [&SETS[..], &key].concat();
    assert_eq!(
        driven.said(Channel::Video),
        [(phone::PICTURE, led), (phone::PICTURE, delta.clone())]
    );

    // 其后的关键帧不再带有参数集；再次配置之后的第一个关键帧带有新的参数集。
    driven.order(picture(true, &key));
    driven.order(picture(false, &delta));
    assert_eq!(
        driven.said(Channel::Video),
        [
            (phone::PICTURE, key.clone()),
            (phone::PICTURE, delta.clone())
        ]
    );
    driven.order(PhoneCommand::Configure(OTHER_SETS.to_vec()));
    driven.order(picture(false, &delta));
    driven.order(picture(true, &key));
    driven.order(picture(true, &key));
    let led = [&OTHER_SETS[..], &key].concat();
    assert_eq!(
        driven.said(Channel::Video),
        [
            (phone::PICTURE, delta),
            (phone::PICTURE, led),
            (phone::PICTURE, key)
        ]
    );
}

#[test]
fn a_phone_that_repeats_the_sets_leads_every_keyframe_with_them() {
    let mut driven = Driven::streaming(Manner {
        repeats: true,
        ..Manner::default()
    });
    let (key, delta) = (unit(0x65, 40), unit(0x41, 30));
    // 尚未配置时没有参数集可附。
    driven.order(picture(true, &key));
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, key.clone())]);

    driven.order(PhoneCommand::Configure(SETS.to_vec()));
    let led = [&SETS[..], &key].concat();
    for _ in 0..2 {
        driven.order(picture(true, &key));
        driven.order(picture(false, &delta));
        assert_eq!(
            driven.said(Channel::Video),
            [
                (phone::PICTURE, led.clone()),
                (phone::PICTURE, delta.clone())
            ]
        );
    }
}

#[test]
fn only_so_many_pictures_wait_for_the_box_to_ask_and_the_earliest_give_way() {
    let mut driven = Driven::sized(Manner::default());
    let frame = |index: usize| unit(0x41, 10 + index);
    for index in 0..MOST_WAITING + 2 {
        driven.order(picture(false, &frame(index)));
    }
    driven.say(Channel::Command, car::START, &[]);
    let expected: Vec<Said> = (2..MOST_WAITING + 2)
        .map(|index| (phone::PICTURE, frame(index)))
        .collect();
    assert_eq!(driven.said(Channel::Video), expected);
}

#[test]
fn a_start_before_the_screen_is_reported_is_not_heeded() {
    let mut driven = Driven::matched(Manner::default());
    driven.order(picture(false, &unit(0x41, 10)));
    assert!(driven.say(Channel::Command, car::START, &[]).is_empty());
    assert!(
        driven.said(Channel::Video).is_empty(),
        "画面的大小尚未答复时不开始"
    );
    // 暂停与重新开始的要求此时同样没有作用。
    assert!(driven.say(Channel::Command, car::PAUSE, &[]).is_empty());
    assert!(driven.say(Channel::Command, car::RESET, &[]).is_empty());
}

#[test]
fn pausing_hides_starting_again_shows_and_a_restart_asks_for_a_keyframe() {
    let mut driven = Driven::streaming(Manner::default());
    let frame = unit(0x41, 20);

    // 发送期间再次要求开始、或要求从关键帧重新开始：关键帧请求。
    let outputs = driven.say(Channel::Command, car::START, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::KeyframeAsked]);
    let outputs = driven.say(Channel::Command, car::RESET, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::KeyframeAsked]);

    // 暂停：车机切换到了其他界面，其间交来的画面不发送。
    let outputs = driven.say(Channel::Command, car::PAUSE, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::Hidden(true)]);
    assert!(driven.say(Channel::Command, car::PAUSE, &[]).is_empty());
    assert!(driven.say(Channel::Command, car::RESET, &[]).is_empty());
    driven.order(picture(false, &frame));
    assert!(driven.said(Channel::Video).is_empty());

    // 暂停之后要求开始：车机返回，此后的画面继续发送，暂停期间的不补发。
    let outputs = driven.say(Channel::Command, car::START, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::Hidden(false)]);
    assert!(driven.said(Channel::Video).is_empty());
    driven.order(picture(false, &frame));
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, frame)]);
}

#[test]
fn a_pause_before_the_first_start_keeps_what_waits_until_the_box_asks() {
    let mut driven = Driven::sized(Manner::default());
    let frame = unit(0x65, 20);
    driven.order(picture(true, &frame));
    let outputs = driven.say(Channel::Command, car::PAUSE, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::Hidden(true)]);
    let outputs = driven.say(Channel::Command, car::START, &[]);
    assert_eq!(events(&outputs), [PhoneEvent::Hidden(false)]);
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, frame)]);
}

#[test]
fn sets_given_while_paused_still_lead_the_next_keyframe_that_is_sent() {
    let mut driven = Driven::streaming(Manner::default());
    let key = unit(0x65, 40);
    driven.order(PhoneCommand::Configure(SETS.to_vec()));
    driven.say(Channel::Command, car::PAUSE, &[]);
    driven.order(picture(true, &key));
    driven.say(Channel::Command, car::START, &[]);
    driven.order(picture(true, &key));
    let led = [&SETS[..], &key].concat();
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, led)]);
}

#[test]
fn a_heartbeat_goes_out_on_the_picture_channel_every_second_once_the_versions_match() {
    let mut driven = Driven::connected(Manner::default());
    assert!(driven.advance(BEAT * 3).is_empty());
    assert!(driven.silent(), "版本相符之前没有心跳");

    let version = Version { major: 1, minor: 0 }.encode();
    driven.say(Channel::Command, car::VERSION, &version);
    driven.said(Channel::Command);
    driven.advance(BEAT - Duration::from_millis(1));
    assert!(driven.said(Channel::Video).is_empty());
    driven.advance(Duration::from_millis(1));
    assert_eq!(driven.said(Channel::Video), [(phone::HEARTBEAT, vec![])]);
    driven.advance(BEAT * 3);
    assert_eq!(driven.ids(Channel::Video), [phone::HEARTBEAT; 3]);
}

#[test]
fn each_message_on_a_long_headed_channel_carries_the_time_in_milliseconds() {
    let mut driven = Driven::streaming(Manner::default());
    driven.said(Channel::Video);
    driven.advance(Duration::from_millis(1_234));
    driven.said(Channel::Video);
    let frame = unit(0x41, 10);
    driven.order(picture(false, &frame));
    let elapsed = driven.now.since_origin().as_millis() as u32;
    assert_eq!(
        driven.stamped(Channel::Video),
        [(elapsed, phone::PICTURE, frame)]
    );
    assert_eq!(elapsed, 1_234);
}

#[test]
fn sound_is_declared_sent_and_stopped_on_the_channel_of_its_lane() {
    let lanes = [
        (Lane::Media, Channel::Media),
        (Lane::Guidance, Channel::Guidance),
        (Lane::Voice, Channel::Voice),
    ];
    for (lane, channel) in lanes {
        let sound = Format {
            sample_rate: 44_100,
            channels: 1,
        };
        let mut driven = Driven::matched(Manner {
            lane,
            sound,
            ..Manner::default()
        });
        let ids = Sound::on(channel).expect("该通道承载声音");
        let format = Pcm {
            sample_rate: 44_100,
            channels: 1,
            bits: 16,
        };

        // 没有出声时交来的声音不发送，停止也没有作用。
        driven.order(PhoneCommand::Sound(vec![9; 8]));
        driven.order(PhoneCommand::SoundStop);
        assert!(driven.silent());

        driven.order(PhoneCommand::SoundStart);
        driven.order(PhoneCommand::SoundStart);
        driven.order(PhoneCommand::Sound(vec![1, 2, 3, 4]));
        driven.order(PhoneCommand::SoundStop);
        driven.order(PhoneCommand::SoundStop);
        assert_eq!(
            driven.said(channel),
            [
                (ids.start, format.encode().to_vec()),
                (ids.data, vec![1, 2, 3, 4]),
                (ids.stop, vec![]),
            ],
            "{lane:?}"
        );
        assert!(driven.silent(), "声音只在该路的通道上发送");
    }

    // 通话一路在本协议中没有通道：不出声。
    let mut driven = Driven::matched(Manner {
        lane: Lane::Call,
        ..Manner::default()
    });
    driven.order(PhoneCommand::SoundStart);
    driven.order(PhoneCommand::Sound(vec![1, 2, 3, 4]));
    driven.order(PhoneCommand::SoundStop);
    assert!(driven.silent());
}

#[test]
fn the_microphone_is_asked_for_and_released_and_its_voice_reported_while_in_use() {
    let mut driven = Driven::matched(Manner::default());
    let voice = [9, 8, 7, 6];

    // 没有使用麦克风时到达的声音不上报。
    assert!(driven
        .say(Channel::Voice, car::MICROPHONE, &voice)
        .is_empty());

    driven.order(PhoneCommand::Listen(true));
    driven.order(PhoneCommand::Listen(true));
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::MICROPHONE_START, vec![])]
    );
    let outputs = driven.say(Channel::Voice, car::MICROPHONE, &voice);
    assert_eq!(events(&outputs), [PhoneEvent::Voice(voice.to_vec())]);
    // 语音通道上其他的消息不是麦克风的声音。
    assert!(driven.say(Channel::Voice, 0x0005_8002, &voice).is_empty());

    driven.order(PhoneCommand::Listen(false));
    driven.order(PhoneCommand::Listen(false));
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::MICROPHONE_END, vec![])]
    );
    assert!(driven
        .say(Channel::Voice, car::MICROPHONE, &voice)
        .is_empty());
}

fn touched(pointer: u8, phase: Phase, x: u16, y: u16) -> PhoneEvent {
    PhoneEvent::Touched {
        pointer,
        phase,
        x,
        y,
    }
}

#[test]
fn a_touch_that_tells_all_its_contacts_is_reported_per_finger_as_ratios() {
    let mut driven = Driven::sized(Manner::default());
    let tell = |driven: &mut Driven, code: i32, contacts: &[Contact]| {
        let body = Contacts::new(code, contacts).encode();
        events(&driven.say(Channel::Touch, car::CONTACTS, &body))
    };
    // 画面为 1280×720：最右一列是横向的终点，正中的一行约是纵向的一半。
    let (first, second) = (
        Contact {
            id: 1,
            x: 1279,
            y: 0,
        },
        Contact {
            id: 4,
            x: 0,
            y: 719,
        },
    );
    assert_eq!(
        tell(&mut driven, Action::DOWN, &[first]),
        [touched(1, Phase::Began, u16::MAX, 0)]
    );
    // 另一个触点按下：已按下而位置未变的触点不上报。
    assert_eq!(
        tell(&mut driven, Action::ANOTHER_DOWN | 1 << 8, &[first, second]),
        [touched(4, Phase::Began, 0, u16::MAX)]
    );
    // 移动：位置有变的触点各上报一次。
    let moved = Contact { x: 639, ..first };
    let half = ((639u32 * 65_535 + 1279 / 2) / 1279) as u16;
    assert_eq!(
        tell(&mut driven, Action::MOVE, &[moved, second]),
        [touched(1, Phase::Moved, half, 0)]
    );
    // 位置与上一次相同的移动不再上报。
    assert!(tell(&mut driven, Action::MOVE, &[moved, second]).is_empty());
    // 一个触点抬起而另一个仍按下：抬起的是消息中该序号的触点。
    assert_eq!(
        tell(&mut driven, Action::ANOTHER_UP | 1 << 8, &[moved, second]),
        [touched(4, Phase::Ended, 0, u16::MAX)]
    );
    // 已抬起的触点再次被称为抬起时不上报。
    assert!(tell(&mut driven, Action::ANOTHER_UP | 1 << 8, &[moved, second]).is_empty());
    // 最后一个触点抬起：消息中给出了最后的位置时取其中的位置。
    let last = Contact { y: 719, ..moved };
    assert_eq!(
        tell(&mut driven, Action::UP, &[last]),
        [touched(1, Phase::Ended, half, u16::MAX)]
    );
    // 全部抬起之后的抬起没有可上报的触点。
    assert!(tell(&mut driven, Action::UP, &[last]).is_empty());

    // 取消：仍按下的各个触点均被取消；消息中没有给出位置时取此前记下的位置。
    tell(&mut driven, Action::DOWN, &[first]);
    tell(&mut driven, Action::ANOTHER_DOWN | 1 << 8, &[first, second]);
    assert_eq!(
        tell(&mut driven, Action::CANCEL, &[]),
        [
            touched(1, Phase::Cancelled, u16::MAX, 0),
            touched(4, Phase::Cancelled, 0, u16::MAX)
        ]
    );
    // 未知的动作码不上报。
    assert!(tell(&mut driven, 9, &[first]).is_empty());
}

#[test]
fn a_touch_that_tells_a_code_and_one_or_two_fingers_numbers_them_by_their_order() {
    let mut driven = Driven::sized(Manner::default());
    let tell = |driven: &mut Driven, code: i32, spots: [Option<Spot>; 2]| {
        let action = Action {
            code,
            first: spots[0],
            second: spots[1],
        };
        events(&driven.say(Channel::Touch, car::ACTION, &action.encode()))
    };
    let (first, second) = (Spot { x: 1279, y: 719 }, Spot { x: 5, y: 719 });
    let near = ((5u32 * 65_535 + 1279 / 2) / 1279) as u16;
    assert_eq!(
        tell(&mut driven, Action::DOWN, [Some(first), None]),
        [touched(0, Phase::Began, u16::MAX, u16::MAX)]
    );
    assert_eq!(
        tell(
            &mut driven,
            Action::ANOTHER_DOWN | 1 << 8,
            [Some(first), Some(second)]
        ),
        [touched(1, Phase::Began, near, u16::MAX)]
    );
    assert_eq!(
        tell(&mut driven, Action::ANOTHER_UP, [Some(first), Some(second)]),
        [touched(0, Phase::Ended, u16::MAX, u16::MAX)]
    );
    // 画面之外的坐标取边界：负的取起点。
    let outside = Spot { x: -7, y: 5_000 };
    assert_eq!(
        tell(&mut driven, Action::MOVE, [None, Some(outside)]),
        [touched(1, Phase::Moved, 0, u16::MAX)]
    );
}

#[test]
fn touches_before_the_screen_is_reported_or_that_do_not_read_are_not_reported() {
    // 画面的大小尚未答复时，位置无从换算。
    let mut driven = Driven::matched(Manner::default());
    let contact = Contact { id: 0, x: 5, y: 5 };
    let body = Contacts::new(Action::DOWN, &[contact]).encode();
    assert!(driven.say(Channel::Touch, car::CONTACTS, &body).is_empty());

    // 无法读出的触控使它断开。
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let mut driven = Driven::sized(Manner::default());
    let outputs = driven.say(Channel::Touch, car::CONTACTS, &[0, 0, 0]);
    assert_eq!(closed(&outputs), all);
    assert_eq!(events(&outputs), [PhoneEvent::Stopped, PhoneEvent::Gone]);
}

#[test]
fn a_new_screen_forgets_the_fingers_that_were_down() {
    let mut driven = Driven::sized(Manner::default());
    let contact = Contact { id: 2, x: 5, y: 5 };
    let down = Contacts::new(Action::DOWN, &[contact]).encode();
    assert_eq!(
        events(&driven.say(Channel::Touch, car::CONTACTS, &down)).len(),
        1
    );
    let screen = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    };
    driven.say(Channel::Command, car::ENCODER, &screen.encode());
    // 此前按下的触点已不在：同一个触点再次出现时是一次新的按下。
    let again = events(&driven.say(Channel::Touch, car::CONTACTS, &down));
    assert!(matches!(
        again.as_slice(),
        [PhoneEvent::Touched {
            pointer: 2,
            phase: Phase::Began,
            ..
        }]
    ));
}

#[test]
fn a_key_is_reported_pressed_and_released_and_the_two_focus_keys_as_turns() {
    let mut driven = Driven::matched(Manner::default());
    let keys = [
        (key::HOME, Key::Home),
        (key::CALL, Key::Call),
        (key::HANG_UP, Key::HangUp),
        (key::BACK, Key::Back),
        (key::PREVIOUS_TRACK, Key::Previous),
        (key::NEXT_TRACK, Key::Next),
        (key::VOLUME_DOWN, Key::VolumeDown),
        (key::VOLUME_UP, Key::VolumeUp),
        (key::MUTE, Key::Mute),
        (key::SELECT, Key::Select),
        (key::LEFT, Key::Left),
        (key::RIGHT, Key::Right),
        (key::UP, Key::Up),
        (key::DOWN, Key::Down),
        (key::PLAY, Key::Play),
        (key::STOP, Key::Stop),
        (key::VOICE, Key::Voice),
    ];
    for (code, key) in keys {
        let outputs = driven.say(Channel::Touch, car::KEY, &Pressed(code).encode());
        let pressed = |pressed| PhoneEvent::Pressed { key, pressed };
        assert_eq!(events(&outputs), [pressed(true), pressed(false)], "{key:?}");
    }
    let turns = [
        (key::NEXT_ITEM, Turn::Clockwise),
        (key::PREVIOUS_ITEM, Turn::CounterClockwise),
    ];
    for (code, turn) in turns {
        let outputs = driven.say(Channel::Touch, car::KEY, &Pressed(code).encode());
        assert_eq!(events(&outputs), [PhoneEvent::Turned(turn)]);
    }
    // 未知的键码被略过。
    assert!(driven
        .say(Channel::Touch, car::KEY, &Pressed(0x7F).encode())
        .is_empty());
}

#[test]
fn the_music_module_going_idle_or_running_is_reported_as_the_media_output() {
    let mut driven = Driven::matched(Manner::default());
    let tell = |driven: &mut Driven, module: u32, status: u32| {
        let body = Module { module, status }.encode();
        events(&driven.say(Channel::Command, car::MODULE, &body))
    };
    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    assert_eq!(
        tell(&mut driven, Module::MUSIC, Module::IDLE),
        [output(false)]
    );
    assert_eq!(
        tell(&mut driven, Module::MUSIC, Module::RUNNING),
        [output(true)]
    );
    // 其他模块的状态、音乐模块其他的状态不上报。
    assert!(tell(&mut driven, Module::CONNECTION, Module::WIRELESS).is_empty());
    assert!(tell(&mut driven, Module::NAVIGATION, Module::IDLE).is_empty());
    assert!(tell(&mut driven, Module::MUSIC, 7).is_empty());
}

#[test]
fn leaving_says_so_and_hangs_up_once_the_message_has_been_taken() {
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let mut driven = Driven::sized(Manner::default());
    let outputs = driven.order(PhoneCommand::Leave);
    let unlisten = |channel: Channel| {
        let port = Medium::Network.port(channel);
        Output::Below(Either::Left(Request::Unlisten { port }))
    };
    let mut expected: Vec<Out> = Channel::ALL.map(unlisten).into();
    expected.push(Output::Below(Either::Right(datagram::Request::Unbind {
        port: beacon::LOCAL,
    })));
    assert_eq!(outputs, expected, "不再等待连接；各条连接尚未断开");

    // 已被要求离开时再次要求没有任何动作。
    assert!(driven.order(PhoneCommand::Leave).is_empty());

    // 其他通道上的内容被取走时尚不断开；告知退出的消息被取走之后断开各条连接，不上报任何事件。
    let (_, outputs) = driven.pull(Channel::Video);
    assert!(outputs.is_empty());
    let (bytes, outputs) = driven.pull(Channel::Command);
    let mut exit = BytesMut::new();
    wire::encode(Channel::Command, phone::EXIT, 0, &[], &mut exit).expect("可以容纳");
    assert_eq!(bytes, exit);
    assert_eq!(outputs.len(), 6, "{outputs:?}");
    assert_eq!(closed(&outputs), all);

    // 此后不再发出数据报，也没有心跳。
    assert!(driven.advance(beacon::EVERY * 3).is_empty());
    assert_eq!(driven.phone.next_wake(), None);
}

#[test]
fn a_box_that_hangs_up_first_after_the_farewell_is_not_reported() {
    let mut driven = Driven::sized(Manner::default());
    driven.order(PhoneCommand::Leave);
    // 转接盒先行断开另一条连接：其余各条仍等待告知退出的消息被取走。
    assert!(driven.close(Channel::Video).is_empty());
    // 命令通道的连接已不在：该消息无从送达，其余各条随即断开。
    let outputs = driven.close(Channel::Command);
    assert!(events(&outputs).is_empty());
    assert_eq!(
        closed(&outputs),
        [
            Driven::conn(Channel::Media),
            Driven::conn(Channel::Guidance),
            Driven::conn(Channel::Voice),
            Driven::conn(Channel::Touch),
        ]
    );
    assert!(driven.open.is_empty());
}

#[test]
fn leaving_without_a_connection_only_stops_waiting_and_joining_again_starts_anew() {
    let mut driven = Driven::joined(Manner::default());
    let outputs = driven.order(PhoneCommand::Leave);
    assert_eq!(outputs.len(), 7, "{outputs:?}");
    assert!(closed(&outputs).is_empty());
    assert!(driven.advance(beacon::EVERY * 3).is_empty());
    // 离开之后建立的连接随即关闭。
    assert_eq!(closed(&driven.accept(Channel::Command)).len(), 1);

    // 再次被要求接入：重新等待连接，随即发出数据报。
    let outputs = driven.order(PhoneCommand::Join);
    assert_eq!(outputs.len(), 8, "{outputs:?}");
    assert_eq!(calls(&outputs).len(), 1);
    assert!(driven.accept(Channel::Command).is_empty());
}

#[test]
fn leaving_and_joining_again_before_the_farewell_is_taken_keeps_both_apart() {
    let mut driven = Driven::sized(Manner::default());
    driven.order(PhoneCommand::Leave);
    driven.order(PhoneCommand::Join);
    // 新的连接以新的编号建立：此前的各条仍等待告知退出的消息被取走。
    let accepted = Notice::Accepted {
        port: Medium::Network.port(Channel::Command),
        conn: ConnId(300),
        from: SocketAddr::new(BOXED, 50_300),
    };
    assert!(driven.feed(Input::Below(Either::Left(accepted))).is_empty());
    let (_, outputs) = driven.pull(Channel::Command);
    assert_eq!(closed(&outputs).len(), 6);
    assert_eq!(driven.open, BTreeSet::from([ConnId(300)]));
}

#[test]
fn leaving_again_hangs_up_what_was_still_waiting_from_the_leave_before() {
    let before: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let mut driven = Driven::sized(Manner::default());
    driven.order(PhoneCommand::Leave);
    driven.order(PhoneCommand::Join);
    let accepted = Notice::Accepted {
        port: Medium::Network.port(Channel::Command),
        conn: ConnId(300),
        from: SocketAddr::new(BOXED, 50_300),
    };
    driven.feed(Input::Below(Either::Left(accepted)));

    // 上一次离开时告知退出的消息尚未被取走，又被要求离开：此前的各条连接随即断开，
    // 新的连接等待它的消息被取走。
    let outputs = driven.order(PhoneCommand::Leave);
    assert_eq!(closed(&outputs), before);
    assert_eq!(driven.open, BTreeSet::from([ConnId(300)]));
    let mut out = Segments::new();
    let lane = Either::Left(ConnId(300));
    driven
        .phone
        .poll_transmit(driven.now, lane, usize::MAX, &mut out, &mut Top);
    let mut exit = BytesMut::new();
    wire::encode(Channel::Command, phone::EXIT, 0, &[], &mut exit).expect("可以容纳");
    assert_eq!(out.parts().concat(), exit);
    assert_eq!(closed(&driven.drain()), [ConnId(300)]);
}

#[test]
fn a_connection_that_closes_takes_the_others_with_it_and_the_phone_calls_again() {
    let others = |closed: Channel| -> Vec<ConnId> {
        let open = Channel::ALL
            .into_iter()
            .filter(|channel| *channel != closed);
        open.map(Driven::conn).collect()
    };

    // 转接盒已报告过显示区域：先上报它要求停止，再上报连接断开。
    let mut driven = Driven::sized(Manner::default());
    let outputs = driven.close(Channel::Video);
    assert_eq!(closed(&outputs), others(Channel::Video));
    assert_eq!(events(&outputs), [PhoneEvent::Stopped, PhoneEvent::Gone]);
    assert!(
        calls(&outputs).is_empty(),
        "断开之后间隔一段时间才发出数据报"
    );

    // 间隔之后再次发出数据报，此后每隔一段时间一个；不再有心跳。
    assert!(driven
        .advance(beacon::COOLDOWN - Duration::from_millis(1))
        .is_empty());
    let outputs = driven.advance(Duration::from_millis(1));
    assert_eq!(calls(&outputs).len(), 1);
    assert_eq!(outputs.len(), 1);
    assert_eq!(driven.advance(beacon::EVERY * 2).len(), 2);

    // 转接盒再次连接：重新握手，此前的进度不保留。
    for channel in Channel::ALL {
        assert!(driven.accept(channel).is_empty());
    }
    let version = Version { major: 1, minor: 0 }.encode();
    driven.say(Channel::Command, car::VERSION, &version);
    driven.decoders = Channel::ALL
        .map(|channel| Decoder::new(channel, 8 << 20))
        .into();
    assert_eq!(
        driven.ids(Channel::Command),
        [phone::MATCH, phone::FEATURES_WANTED]
    );

    // 转接盒尚未报告显示区域：只上报连接断开。
    let mut driven = Driven::matched(Manner::default());
    let outputs = driven.close(Channel::Touch);
    assert_eq!(closed(&outputs), others(Channel::Touch));
    assert_eq!(events(&outputs), [PhoneEvent::Gone]);

    // 六条连接尚未全部建立：不上报。
    let mut driven = Driven::joined(Manner::default());
    driven.accept(Channel::Command);
    driven.accept(Channel::Video);
    let outputs = driven.close(Channel::Command);
    assert_eq!(closed(&outputs), [Driven::conn(Channel::Video)]);
    assert!(events(&outputs).is_empty());
    assert_eq!(calls(&driven.advance(beacon::COOLDOWN)).len(), 1);
}

#[test]
fn a_header_that_declares_more_than_any_message_may_hold_makes_it_hang_up() {
    let all: Vec<ConnId> = Channel::ALL.map(Driven::conn).into();
    let mut driven = Driven::matched(Manner::default());
    // 语音通道的包头：正文的长度 2 MiB，超出上限。
    let mut header = BytesMut::new();
    wire::header(Channel::Voice, car::MICROPHONE, 0, 2 << 20, &mut header).expect("可以写出");
    let outputs = driven.bytes(Channel::Voice, header);
    assert_eq!(closed(&outputs), all);
    assert_eq!(events(&outputs), [PhoneEvent::Gone]);
}

#[test]
fn commands_before_the_versions_match_are_not_heeded() {
    let mut driven = Driven::connected(Manner::default());
    driven.order(PhoneCommand::Configure(SETS.to_vec()));
    driven.order(picture(true, &unit(0x65, 20)));
    driven.order(PhoneCommand::SoundStart);
    driven.order(PhoneCommand::Sound(vec![1, 2]));
    driven.order(PhoneCommand::Listen(true));
    driven.order(PhoneCommand::Quiet(30));
    assert!(driven.silent());

    // 版本相符之后，此前的命令没有留下任何作用：没有排队的画面，出声与麦克风从头开始。
    let version = Version { major: 1, minor: 0 }.encode();
    driven.say(Channel::Command, car::VERSION, &version);
    driven.said(Channel::Command);
    let screen = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    };
    driven.say(Channel::Command, car::ENCODER, &screen.encode());
    driven.say(Channel::Command, car::START, &[]);
    assert_eq!(driven.ids(Channel::Command), [phone::ENCODER_READY]);
    assert!(driven.said(Channel::Video).is_empty());
    driven.order(PhoneCommand::Sound(vec![1, 2]));
    assert!(driven.said(Channel::Media).is_empty());
    driven.order(PhoneCommand::Listen(true));
    assert_eq!(driven.ids(Channel::Command), [phone::MICROPHONE_START]);
    // 压低媒体的音量在本协议中没有对应的消息。
    driven.order(PhoneCommand::Quiet(30));
    assert!(driven.silent());
}
