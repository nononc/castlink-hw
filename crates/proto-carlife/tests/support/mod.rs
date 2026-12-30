//! 直接驱动扮演手机的会话状态机的器材：用例扮演车机，逐条消息往来。
#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{Format, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoPlan};
use box_model::endpoint::{Content, SinkNotice, SinkRequest};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top};
use bytes::{Bytes, BytesMut};
use proto_carlife::cipher::Cipher;
use proto_carlife::head_unit::{public_key, unseal};
use proto_carlife::message::{self, car, phone, Encoder, Feature, Matched, Version};
use proto_carlife::sink::{Medium, Settings, Sink};
use proto_carlife::wire::{self, Channel, Decoder};

pub type Out = OutputOf<Sink>;

/// 用例中使用的参数集：序列参数集与图像参数集各一个。
pub const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
/// 另一份参数集。
pub const OTHER_SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x28, 0, 0, 0, 1, 0x68, 0xCE];

/// 媒体声音的一种格式。
pub const MUSIC: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
/// 语音的一种格式，即车机的麦克风所提供的格式。
pub const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

/// 手机在车机一侧所见的一条消息：消息号与正文。
pub type Said = (u32, Vec<u8>);

fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

pub fn settings() -> Settings {
    Settings {
        // 每秒 30 帧时为 3 帧。
        backlog: Duration::from_millis(100),
        sound_backlog: 4,
        ..Settings::new([7; 32])
    }
}

/// 一帧画面：一个 NAL 单元，首字节为 `kind`，其后 `len` 个非零的字节。
pub fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

/// 一个关键帧：不依赖此前各帧的片。
pub fn key(len: usize) -> Vec<u8> {
    unit(0x65, len)
}

/// 一个依赖此前各帧的帧。
pub fn delta(len: usize) -> Vec<u8> {
    unit(0x41, len)
}

pub fn config(sets: &[u8]) -> SinkRequest {
    SinkRequest::Content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::copy_from_slice(sets),
    }))
}

pub fn frame(keyframe: bool, data: &[u8]) -> SinkRequest {
    SinkRequest::Content(Content::Video(VideoFrame {
        data: Bytes::copy_from_slice(data),
        keyframe,
        received: Instant::ORIGIN,
    }))
}

pub fn content(content: Content) -> SinkRequest {
    SinkRequest::Content(content)
}

/// 画面为 `width`×`height`、有媒体、播报、语音与通话四路声音、有麦克风与三种输入的计划。
pub fn plan(width: u16, height: u16) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size { width, height },
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(MUSIC),
            guidance: Some(SPEECH),
            voice: Some(SPEECH),
            call: Some(SPEECH),
        },
        microphone: vec![SPEECH],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 各项动作中向上层报告的事。
pub fn notices(outputs: &[Out]) -> Vec<SinkNotice> {
    let notice = |output: &Out| match output {
        Output::Above(notice) => Some(notice.clone()),
        _ => None,
    };
    outputs.iter().filter_map(notice).collect()
}

/// 各项动作中被要求关闭的连接。
pub fn closed(outputs: &[Out]) -> Vec<ConnId> {
    let close = |output: &Out| match output {
        Output::Below(Request::Close { conn }) => Some(*conn),
        _ => None,
    };
    outputs.iter().filter_map(close).collect()
}

/// 各项动作中的唯一一份能力。
pub fn only_offer(outputs: &[Out]) -> SinkOffer {
    match notices(outputs).as_slice() {
        [SinkNotice::Offer(offer)] => offer.clone(),
        other => panic!("应当恰好报告一次能力：{other:?}"),
    }
}

/// 握手完成、车机要求内容加密并交出公钥之后，车机一侧还原出密钥并确认：此后双向加密。
pub fn sealed() -> Driven {
    let mut driven = Driven::new();
    driven.greet();
    assert!(driven.list(&[(Feature::ENCRYPTION, 1)]).is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::PUBLIC_KEY_WANTED, vec![])]
    );
    let text = message::with_text(&public_key());
    assert!(driven
        .say(Channel::Command, car::PUBLIC_KEY, &text)
        .is_empty());
    let said = driven.said(Channel::Command);
    let [(phone::KEY, body)] = said.as_slice() else {
        panic!("应当交出加密之后的密钥：{said:?}");
    };
    let key = unseal(message::text(body).expect("密钥以文本给出")).expect("密钥可以还原");
    driven.cipher = Some(Cipher::new(&key));
    assert!(!driven.sink.inner().sealed());
    assert!(driven
        .say(Channel::Command, car::KEY_RECEIVED, &[])
        .is_empty());
    assert!(driven.sink.inner().sealed());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::CIPHER_READY, vec![])]
    );
    driven
}

/// 由用例扮演车机、逐步驱动的状态机。
pub struct Driven {
    pub sink: Strict<Sink>,
    pub now: Instant,
    medium: Medium,
    next: u32,
    conns: [Option<ConnId>; 6],
    decoders: Vec<Decoder>,
    /// 车机一侧的内容加密：给出之后，车机发出与收到的长度不为零的正文均经过它。
    pub cipher: Option<Cipher>,
    /// 下层取走字节时状态机给出的各项动作，尚未被用例查看。
    stash: Vec<Out>,
}

impl Driven {
    pub fn new() -> Self {
        Driven::with(settings())
    }

    pub fn with(settings: Settings) -> Self {
        let medium = settings.medium;
        let mut driven = Driven {
            sink: Strict::new(Sink::new(settings)),
            now: Instant::ORIGIN,
            medium,
            next: 0,
            conns: [None; 6],
            decoders: Channel::ALL
                .map(|channel| Decoder::new(channel, 8 * 1024 * 1024))
                .into(),
            cipher: None,
            stash: Vec::new(),
        };
        let listened: Vec<Out> = driven.drain();
        let expected: Vec<Out> = Channel::ALL
            .map(|channel| {
                let port = medium.port(channel);
                Output::Below(Request::Listen { port })
            })
            .into();
        assert_eq!(listened, expected, "开始时应当在六个端口上等待");
        driven
    }

    pub fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.sink.poll_output(self.now)).collect()
    }

    pub fn feed(&mut self, input: InputOf<Sink>) -> Vec<Out> {
        self.sink.handle(self.now, input);
        self.drain()
    }

    pub fn command(&mut self, command: SinkRequest) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    /// 时间流逝 `by`：其间到期的唤醒逐一交付。
    pub fn advance(&mut self, by: Duration) -> Vec<Out> {
        let until = self.now + by;
        let mut outputs = Vec::new();
        while let Some(wake) = self.sink.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            outputs.extend(self.feed(Input::Tick));
        }
        self.now = until;
        outputs
    }

    /// 连接 `channel` 的编号。
    pub fn conn(&self, channel: Channel) -> ConnId {
        self.conns[place(channel)].expect("该通道的连接已建立")
    }

    /// 车机在 `channel` 的端口上建立连接。
    pub fn connect(&mut self, channel: Channel) -> Vec<Out> {
        self.next += 1;
        let conn = ConnId(self.next);
        self.conns[place(channel)] = Some(conn);
        self.decoders[place(channel)] = Decoder::new(channel, 8 * 1024 * 1024);
        self.feed(Input::Below(Notice::Accepted {
            port: self.medium.port(channel),
            conn,
            from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
        }))
    }

    /// 车机依次建立六条连接。
    pub fn connect_all(&mut self) {
        for channel in Channel::ALL {
            let outputs = self.connect(channel);
            assert!(outputs.is_empty(), "建立连接不应立即产生动作：{outputs:?}");
        }
    }

    /// 车机关闭 `channel` 的连接。
    pub fn close(&mut self, channel: Channel) -> Vec<Out> {
        let conn = self.conns[place(channel)]
            .take()
            .expect("该通道的连接已建立");
        self.feed(Input::Below(Notice::Closed { conn }))
    }

    /// 车机在 `channel` 上发送一条消息。
    pub fn say(&mut self, channel: Channel, id: u32, body: &[u8]) -> Vec<Out> {
        let mut sealed = BytesMut::new();
        let body = match self.cipher.as_ref().filter(|_| !body.is_empty()) {
            Some(cipher) => {
                cipher.seal(body, &mut sealed);
                &sealed[..]
            }
            None => body,
        };
        let mut bytes = BytesMut::new();
        wire::encode(channel, id, 0, body, &mut bytes).expect("可以容纳");
        self.say_bytes(channel, &bytes)
    }

    /// 车机在 `channel` 的连接上发送一段字节。
    pub fn say_bytes(&mut self, channel: Channel, bytes: &[u8]) -> Vec<Out> {
        let conn = self.conn(channel);
        self.feed(Input::Below(Notice::Data {
            conn,
            bytes: BytesMut::from(bytes),
        }))
    }

    /// 下层在 `channel` 的连接上取走至多 `budget` 字节。
    pub fn pull(&mut self, channel: Channel, budget: usize) -> Vec<u8> {
        let conn = self.conn(channel);
        let mut out = Segments::new();
        self.sink
            .poll_transmit(self.now, conn, budget, &mut out, &mut Top);
        assert!(out.bytes() <= budget, "取走的字节不应超过所给的上限");
        let outputs = self.drain();
        self.stash.extend(outputs);
        out.parts().concat()
    }

    /// 下层在 `channel` 的连接上取走至多 `budget` 字节，交给车机一侧的解码器：返回取走的字节数。
    pub fn take(&mut self, channel: Channel, budget: usize) -> usize {
        let bytes = self.pull(channel, budget);
        self.decoders[place(channel)].push(BytesMut::from(&bytes[..]));
        bytes.len()
    }

    /// 下层取走字节时状态机给出的各项动作：自上一次查看以来的。
    pub fn stashed(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.stash)
    }

    /// 手机在 `channel` 上待发送的各条消息：消息号、包头中的时间戳与正文。
    pub fn stamped(&mut self, channel: Channel) -> Vec<(u32, u32, Vec<u8>)> {
        loop {
            let bytes = self.pull(channel, usize::MAX);
            if bytes.is_empty() {
                break;
            }
            self.decoders[place(channel)].push(BytesMut::from(&bytes[..]));
        }
        let mut messages = Vec::new();
        while let Some(message) = self.decoders[place(channel)]
            .poll()
            .expect("长度在上限之内")
        {
            let mut body = message.body;
            if let Some(cipher) = self.cipher.as_ref().filter(|_| !body.is_empty()) {
                cipher.open(&mut body).expect("正文应当以商定的密钥加密");
            }
            messages.push((message.id, message.stamp, body.to_vec()));
        }
        messages
    }

    /// 手机在 `channel` 上待发送的各条消息：消息号与正文。
    pub fn said(&mut self, channel: Channel) -> Vec<Said> {
        let stamped = self.stamped(channel);
        stamped
            .into_iter()
            .map(|(id, _, body)| (id, body))
            .collect()
    }

    /// 六条连接建立，车机给出版本 `major`，手机答复相符并询问各项功能。
    pub fn greet_as(&mut self, major: u32) {
        self.connect_all();
        let outputs = self.say(
            Channel::Command,
            car::VERSION,
            &Version { major, minor: 0 }.encode(),
        );
        assert!(outputs.is_empty(), "{outputs:?}");
        let said = self.said(Channel::Command);
        assert_eq!(said.len(), 2, "应当答复版本相符并询问各项功能：{said:?}");
        assert_eq!(said[0], (phone::MATCH, Matched(true).encode().to_vec()));
        assert_eq!(said[1].0, phone::FEATURES_WANTED);
    }

    /// 六条连接建立，车机给出版本 1.0。
    pub fn greet(&mut self) {
        self.greet_as(1);
    }

    /// 车机给出它的各项功能。
    pub fn list(&mut self, features: &[(&str, i32)]) -> Vec<Out> {
        let features: Vec<Feature<'_>> = features
            .iter()
            .map(|(name, value)| Feature {
                name,
                value: *value,
            })
            .collect();
        self.say(
            Channel::Command,
            car::FEATURES,
            &Feature::encode_list(&features),
        )
    }

    /// 车机报告显示区域的大小。
    pub fn screen(&mut self, width: u32, height: u32) -> Vec<Out> {
        let screen = Encoder {
            width,
            height,
            frame_rate: 0,
        };
        self.say(Channel::Command, car::ENCODER, &screen.encode())
    }

    /// 握手完成，车机给出空的功能表并报告 `width`×`height` 的显示区域：返回向上层报告的能力。
    pub fn offered(&mut self, width: u16, height: u16) -> SinkOffer {
        self.greet();
        self.offered_after_greeting(width, height)
    }

    /// 握手已完成：车机给出空的功能表并报告 `width`×`height` 的显示区域，返回向上层报告的能力。
    pub fn offered_after_greeting(&mut self, width: u16, height: u16) -> SinkOffer {
        assert!(self.list(&[]).is_empty());
        let outputs = self.screen(u32::from(width), u32::from(height));
        only_offer(&outputs)
    }

    /// 六条通道上均没有待发送的消息。
    pub fn said_nothing(&mut self) -> bool {
        Channel::ALL
            .into_iter()
            .all(|channel| self.said(channel).is_empty())
    }

    /// 能力已报告，计划已下达并告知车机，车机已要求开始发送画面。返回计划。
    pub fn projecting(&mut self, width: u16, height: u16) -> Plan {
        self.greet();
        self.projecting_after_greeting(width, height)
    }

    /// 握手已完成：能力报告，计划下达并告知车机。车机尚未要求开始发送画面。返回计划。
    pub fn planned_after_greeting(&mut self, width: u16, height: u16) -> Plan {
        self.offered_after_greeting(width, height);
        let plan = plan(width, height);
        assert!(self.command(SinkRequest::Start(plan.clone())).is_empty());
        let said = self.said(Channel::Command);
        assert_eq!(said.len(), 1, "应当把画面的大小告知车机：{said:?}");
        assert_eq!(said[0].0, phone::ENCODER_READY);
        plan
    }

    /// 握手已完成：能力报告，计划下达并告知车机，车机要求开始发送画面。返回计划。
    pub fn projecting_after_greeting(&mut self, width: u16, height: u16) -> Plan {
        self.offered_after_greeting(width, height);
        let plan = plan(width, height);
        assert!(self.command(SinkRequest::Start(plan.clone())).is_empty());
        let told = Encoder {
            width: u32::from(width),
            height: u32::from(height),
            frame_rate: 30,
        };
        assert_eq!(
            self.said(Channel::Command),
            [(phone::ENCODER_READY, told.encode().to_vec())]
        );
        let outputs = self.say(Channel::Command, car::START, &[]);
        assert!(outputs.is_empty(), "{outputs:?}");
        plan
    }
}
