//! 直接驱动扮演车机的会话状态机的器材：用例扮演手机，逐条消息往来。
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_entropy::Entropy;
use box_model::audio::PerLane;
use box_model::capability::{Plan, SourceOffer, VideoPlan};
use box_model::endpoint::{Feedback, SourceNotice, SourceRequest};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};
use box_types::datagram;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Segments, Strict, Top,
};
use bytes::BytesMut;
use proto_carlife::beacon;
use proto_carlife::cipher::Cipher;
use proto_carlife::key::{self, Private};
use proto_carlife::message::{self, car, phone, Encoder, Matched, Version};
use proto_carlife::sink::Medium;
use proto_carlife::source::{Settings, Source, Unseal};
use proto_carlife::wire::{self, Channel, Decoder};

pub type Out = OutputOf<Source>;
pub type In = InputOf<Source>;

/// 用例中转接盒报告的显示区域的大小。
pub const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

/// 序列参数集与图像参数集各一个。
pub const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];

pub fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 一个 NAL 单元：首字节为 `kind`，其后 `len` 个非零的字节。
pub fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

/// 一个以参数集开头、其后是不依赖此前各帧的片的关键帧。
pub fn keyframe() -> Vec<u8> {
    [&SETS[..], &unit(0x65, 32)].concat()
}

pub fn plan(width: u16, height: u16) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size { width, height },
            frame_rate: 30,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds::default(),
    }
}

/// 一次回馈。
pub fn feedback(feedback: Feedback) -> SourceRequest {
    SourceRequest::Feedback(feedback)
}

/// 各项动作中向上层报告的事。
pub fn notices(outputs: &[Out]) -> Vec<SourceNotice> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(notice) => Some(notice.clone()),
            _ => None,
        })
        .collect()
}

/// 内容加密所用的私钥：生成一次，各个用例共用。
pub fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

/// 不要求内容加密的设定：大多数用例采用它。
pub fn clear() -> Settings {
    Settings {
        encrypts: false,
        ..Settings::new(SCREEN)
    }
}

/// 转接盒发起的六个连接请求及其各自的通道：每个请求连接 `from` 所在地址上该通道的端口。
pub fn dials(outputs: &[Out], from: SocketAddr) -> Vec<(ConnectRequest, Channel)> {
    let requests: Vec<(ConnectRequest, Channel)> = outputs
        .iter()
        .map(|output| match output {
            Output::Below(Either::Left(Request::Connect { request, to })) => {
                assert_eq!(to.ip(), from.ip(), "应当连接发来数据报的地址");
                let channel = Channel::ALL
                    .into_iter()
                    .find(|channel| Medium::default().port(*channel) == to.port())
                    .expect("连接的端口对应一条通道");
                (*request, channel)
            }
            other => panic!("只应发起连接：{other:?}"),
        })
        .collect();
    let mut channels: Vec<usize> = requests
        .iter()
        .map(|(_, channel)| place(*channel))
        .collect();
    channels.sort_unstable();
    assert_eq!(channels, [0, 1, 2, 3, 4, 5], "六条通道应当各连接一次");
    requests
}

/// 手机发来的一个数据报。
pub fn datagram_from(from: SocketAddr) -> In {
    Input::Below(Either::Right(datagram::Notice::Received {
        port: beacon::PORT,
        from,
        payload: BytesMut::new(),
    }))
}

/// 由用例扮演手机、逐步驱动的状态机。
pub struct Phone {
    pub source: Strict<Source>,
    pub now: Instant,
    pub conns: [Option<ConnId>; 6],
    /// 此刻存在的连接：已建立，尚未由任何一方关闭。
    pub open: BTreeSet<ConnId>,
    pub decoders: Vec<Decoder>,
    pub next: u32,
    pub stash: Vec<Out>,
    /// 内容加密生效之后，手机发出与收到的长度不为零的正文均经过它。
    pub cipher: Option<Cipher>,
    /// 状态机交出的计算留待用例执行（[`Phone::finish`]）。否则随即执行，结果作为下一项输入送回。
    pub deferring: bool,
    /// 状态机交出、尚未执行的计算。
    pub jobs: Vec<Unseal>,
}

impl Phone {
    pub fn new() -> Self {
        Phone::with(clear())
    }

    pub fn with(settings: Settings) -> Self {
        Phone::holding(settings, Some(private()))
    }

    /// 同 [`Phone::with`]，转接盒持有的私钥由用例给出。
    pub fn holding(settings: Settings, private: Option<Private>) -> Self {
        let mut phone = Phone {
            source: Strict::new(Source::new(settings, private)),
            now: Instant::ORIGIN,
            conns: [None; 6],
            open: BTreeSet::new(),
            decoders: Channel::ALL
                .map(|channel| Decoder::new(channel, 8 * 1024 * 1024))
                .into(),
            next: 0,
            stash: Vec::new(),
            cipher: None,
            deferring: false,
            jobs: Vec::new(),
        };
        let bound = phone.drain();
        assert_eq!(
            bound,
            [Output::Below(Either::Right(datagram::Request::Bind {
                port: beacon::PORT,
            }))],
            "开始时应当在数据报端口上等待"
        );
        phone
    }

    /// 取尽状态机给出的各项动作。它关闭的连接须是此刻存在的连接。它交出的计算不在其中：
    /// 随即执行并把结果送回，或留待用例执行。
    pub fn drain(&mut self) -> Vec<Out> {
        let mut outputs = Vec::new();
        loop {
            while let Some(output) = self.source.poll_output(self.now) {
                match output {
                    Output::Job(job) => self.jobs.push(job),
                    Output::Below(Either::Left(Request::Close { conn })) => {
                        assert!(self.open.remove(&conn), "关闭了不存在的连接：{conn:?}");
                        outputs.push(Output::Below(Either::Left(Request::Close { conn })));
                    }
                    other => outputs.push(other),
                }
            }
            if self.deferring || self.jobs.is_empty() {
                return outputs;
            }
            let job = self.jobs.remove(0);
            self.source.handle(self.now, Input::Done(job.run()));
        }
    }

    /// 执行留待用例执行的各项计算，把结果逐项送回。
    pub fn finish(&mut self) -> Vec<Out> {
        let mut outputs = Vec::new();
        for job in std::mem::take(&mut self.jobs) {
            outputs.extend(self.feed(Input::Done(job.run())));
        }
        outputs
    }

    /// 交付一项输入。连接的建立与断开同时记入此刻存在的连接。
    pub fn feed(&mut self, input: In) -> Vec<Out> {
        match &input {
            Input::Below(Either::Left(Notice::Connected { conn, .. })) => {
                self.open.insert(*conn);
            }
            Input::Below(Either::Left(Notice::Closed { conn })) => {
                assert!(self.open.remove(conn), "断开的须是存在的连接：{conn:?}");
            }
            _ => {}
        }
        self.source.handle(self.now, input);
        self.drain()
    }

    pub fn above(&mut self, request: SourceRequest) -> Vec<Out> {
        self.feed(Input::Above(request))
    }

    /// 时间流逝 `by`：其间到期的唤醒逐一交付。
    pub fn advance(&mut self, by: Duration) -> Vec<Out> {
        let until = self.now + by;
        let mut outputs = Vec::new();
        while let Some(wake) = self.source.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            outputs.extend(self.feed(Input::Tick));
        }
        self.now = until;
        outputs
    }

    /// 发来一个数据报，接受转接盒发起的六条连接，并确认它给出了版本。此前的连接已不复存在。
    pub fn discover(&mut self) {
        self.conns = [None; 6];
        self.decoders = Channel::ALL
            .map(|channel| Decoder::new(channel, 8 * 1024 * 1024))
            .into();
        self.cipher = None;
        let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
        let outputs = self.feed(datagram_from(from));
        let requests = dials(&outputs, from);
        for (request, channel) in requests {
            self.next += 1;
            let conn = ConnId(self.next);
            self.conns[place(channel)] = Some(conn);
            let outputs = self.feed(Input::Below(Either::Left(Notice::Connected {
                request,
                conn,
            })));
            assert!(
                notices(&outputs).is_empty(),
                "握手之前不应向上层报告：{outputs:?}"
            );
        }
        assert_eq!(
            self.said(Channel::Command),
            [(
                car::VERSION,
                Version { major: 1, minor: 0 }.encode().to_vec()
            )],
            "六条连接建立之后应当给出版本"
        );
    }

    /// 手机在 `channel` 上发送一条消息。内容加密生效之后，长度不为零的正文加密。
    pub fn say(&mut self, channel: Channel, id: u32, body: &[u8]) -> Vec<Out> {
        let conn = self.conns[place(channel)].expect("该通道的连接已建立");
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
        self.feed(Input::Below(Either::Left(Notice::Data { conn, bytes })))
    }

    /// 下层在 `channel` 的连接上取走全部待发送的字节。
    pub fn pull(&mut self, channel: Channel) -> Vec<u8> {
        let conn = self.conns[place(channel)].expect("该通道的连接已建立");
        let mut out = Segments::new();
        self.source
            .poll_transmit(self.now, Either::Left(conn), usize::MAX, &mut out, &mut Top);
        let outputs = self.drain();
        self.stash.extend(outputs);
        out.parts().concat()
    }

    /// 转接盒在 `channel` 上待发送的各条消息：消息号与正文。
    pub fn said(&mut self, channel: Channel) -> Vec<(u32, Vec<u8>)> {
        let bytes = self.pull(channel);
        self.decoders[place(channel)].push(BytesMut::from(&bytes[..]));
        let mut messages = Vec::new();
        while let Some(message) = self.decoders[place(channel)]
            .poll()
            .expect("长度在上限之内")
        {
            let mut body = message.body;
            if let Some(cipher) = self.cipher.as_ref().filter(|_| !body.is_empty()) {
                cipher.open(&mut body).expect("正文以商定的密钥加密");
            }
            messages.push((message.id, body.to_vec()));
        }
        messages
    }

    /// 下层取走字节时状态机给出的各项动作：自上一次查看以来的。
    pub fn stashed(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.stash)
    }

    /// 发现、握手、报告能力：返回报告的能力。
    pub fn greeted(&mut self) -> SourceOffer {
        self.discover();
        let outputs = self.say(Channel::Command, phone::MATCH, &Matched(true).encode());
        let offer = match notices(&outputs).as_slice() {
            [SourceNotice::Offer(offer)] => offer.clone(),
            other => panic!("版本相符之后应当恰好报告一次能力：{other:?}"),
        };
        let said: Vec<u32> = self
            .said(Channel::Command)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            said,
            [car::STATISTICS, car::DEVICE, car::MODULE],
            "相符之后应当给出统计、设备信息与连接方式"
        );
        offer
    }

    /// 握手已完成，转接盒要求内容加密：询问各项功能，索取公钥，交出密钥，声明加密就绪。
    /// 此后用例发出与收到的长度不为零的正文均加密。
    pub fn keyed(&mut self) {
        self.say(Channel::Command, phone::FEATURES_WANTED, &[]);
        self.say(Channel::Command, phone::PUBLIC_KEY_WANTED, &[]);
        let said = self.said(Channel::Command);
        let [(car::FEATURES, _), (car::PUBLIC_KEY, public)] = said.as_slice() else {
            panic!("应当先后给出功能表与公钥：{said:?}");
        };
        let public = message::text(public).expect("公钥以文本给出");
        let mut random = Entropy::new([3; 32]);
        let (secret, sealed) = key::exchange(public, &mut random).expect("公钥可以使用");
        self.say(Channel::Command, phone::KEY, &message::with_text(&sealed));
        assert_eq!(self.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
        self.cipher = Some(Cipher::new(&secret));
        let outputs = self.say(Channel::Command, phone::CIPHER_READY, &[]);
        assert!(outputs.is_empty(), "{outputs:?}");
    }

    /// 握手已完成：下达 `width`×`height` 的计划，告知手机，手机答复同样的大小，要求开始。
    pub fn projecting(&mut self, width: u16, height: u16) -> Plan {
        let plan = plan(width, height);
        let outputs = self.above(SourceRequest::Start(plan.clone()));
        assert!(notices(&outputs).is_empty());
        let said = self.said(Channel::Command);
        assert_eq!(said.len(), 1, "应当把画面的大小告知手机：{said:?}");
        assert_eq!(said[0].0, car::ENCODER);
        let ready = Encoder {
            width: u32::from(width),
            height: u32::from(height),
            frame_rate: 30,
        };
        let outputs = self.say(Channel::Command, phone::ENCODER_READY, &ready.encode());
        assert!(notices(&outputs).is_empty());
        assert_eq!(
            self.said(Channel::Command),
            [(car::START, vec![])],
            "大小相符之后应当要求开始发送画面"
        );
        plan
    }
}
