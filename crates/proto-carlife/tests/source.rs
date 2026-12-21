//! 扮演车机的会话状态机：用例扮演手机，逐条消息往来。
//!
//! 转接盒在数据报端口上等待；用例发来一个数据报，它连接用例给出的六个端口并给出版本；用例答复版本相符，
//! 它报告可输出的内容；用例下达计划之后，它把画面的大小告知用例，用例答复输出的大小，它要求开始发送画面；
//! 用例在画面通道上发来一帧，它向上层报告参数集与画面。

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_entropy::{Entropy, Random};
use box_model::audio::{Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{
    Bounds, MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered, VideoPlan,
};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input as InputEvent, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig};
use box_types::datagram;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top,
};
use bytes::BytesMut;
use proto_carlife::beacon;
use proto_carlife::cipher::Cipher;
use proto_carlife::head_unit::MOST_SOUND;
use proto_carlife::key::Private;
use proto_carlife::message::{
    self, car, key, phone, Action, Contact, Contacts, Encoder, Matched, Module, Pcm, Pressed,
    Sound, Spot, Version,
};
use proto_carlife::sink::Medium;
use proto_carlife::source::{Phone as Known, Picture, Settings, Source};
use proto_carlife::wire::{self, Channel, Decoder};

type Out = OutputOf<Source>;
type In = InputOf<Source>;

/// 用例中转接盒报告的显示区域的大小。
const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

/// 序列参数集与图像参数集各一个。
const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];

fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 一个 NAL 单元：首字节为 `kind`，其后 `len` 个非零的字节。
fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

/// 一个以参数集开头、其后是不依赖此前各帧的片的关键帧。
fn keyframe() -> Vec<u8> {
    [&SETS[..], &unit(0x65, 32)].concat()
}

fn plan(width: u16, height: u16) -> Plan {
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

/// 一路声音可采用的格式，与转接盒报告的一致。
fn audio_formats(first: u8) -> Vec<Format> {
    let other = if first == 1 { 2 } else { 1 };
    [48_000u32, 44_100, 32_000, 24_000, 16_000, 8_000]
        .into_iter()
        .flat_map(|sample_rate| {
            [first, other].map(|channels| Format {
                sample_rate,
                channels,
            })
        })
        .collect()
}

/// 转接盒可输出的内容：H.264 画面（大小不超过显示区域，每秒至多 30 帧）、三路 PCM 声音、触控 / 按键 / 旋钮；
/// 暂不接收麦克风。
fn offer() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            // 各边为偶数，不小于 16、不超过设定的上限。
            sizes: Sizes::Within(Bounds {
                smallest: Size {
                    width: 16,
                    height: 16,
                },
                largest: SCREEN,
                most_pixels: u32::MAX,
                even: true,
            }),
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: audio_formats(2),
            guidance: audio_formats(1),
            voice: audio_formats(1),
            call: Vec::new(),
        },
        microphone: MicrophoneAccepted::Listed(vec![Format {
            sample_rate: 16_000,
            channels: 1,
        }]),
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 一次回馈。
fn feedback(feedback: Feedback) -> SourceRequest {
    SourceRequest::Feedback(feedback)
}

/// 各项动作中向上层报告的事。
fn notices(outputs: &[Out]) -> Vec<SourceNotice> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(notice) => Some(notice.clone()),
            _ => None,
        })
        .collect()
}

/// 内容加密所用的私钥：生成一次，各个用例共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

/// 不要求内容加密的设定：大多数用例采用它。
fn clear() -> Settings {
    Settings {
        encrypts: false,
        ..Settings::new(SCREEN)
    }
}

/// 转接盒发起的六个连接请求及其各自的通道：每个请求连接 `from` 所在地址上该通道的端口。
fn dials(outputs: &[Out], from: SocketAddr) -> Vec<(ConnectRequest, Channel)> {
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
fn datagram_from(from: SocketAddr) -> In {
    Input::Below(Either::Right(datagram::Notice::Received {
        port: beacon::PORT,
        from,
        payload: BytesMut::new(),
    }))
}

/// 由用例扮演手机、逐步驱动的状态机。
struct Phone {
    source: Strict<Source>,
    now: Instant,
    conns: [Option<ConnId>; 6],
    /// 此刻存在的连接：已建立，尚未由任何一方关闭。
    open: BTreeSet<ConnId>,
    decoders: Vec<Decoder>,
    next: u32,
    stash: Vec<Out>,
    /// 内容加密生效之后，手机发出与收到的长度不为零的正文均经过它。
    cipher: Option<Cipher>,
}

impl Phone {
    fn new() -> Self {
        Phone::with(clear())
    }

    fn with(settings: Settings) -> Self {
        let mut phone = Phone {
            source: Strict::new(Source::new(settings, private())),
            now: Instant::ORIGIN,
            conns: [None; 6],
            open: BTreeSet::new(),
            decoders: Channel::ALL
                .map(|channel| Decoder::new(channel, 8 * 1024 * 1024))
                .into(),
            next: 0,
            stash: Vec::new(),
            cipher: None,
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

    /// 取尽状态机给出的各项动作。它关闭的连接须是此刻存在的连接。
    fn drain(&mut self) -> Vec<Out> {
        let outputs: Vec<Out> = std::iter::from_fn(|| self.source.poll_output(self.now)).collect();
        for output in &outputs {
            if let Output::Below(Either::Left(Request::Close { conn })) = output {
                assert!(self.open.remove(conn), "关闭了不存在的连接：{conn:?}");
            }
        }
        outputs
    }

    /// 交付一项输入。连接的建立与断开同时记入此刻存在的连接。
    fn feed(&mut self, input: In) -> Vec<Out> {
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

    fn above(&mut self, request: SourceRequest) -> Vec<Out> {
        self.feed(Input::Above(request))
    }

    /// 时间流逝 `by`：其间到期的唤醒逐一交付。
    fn advance(&mut self, by: Duration) -> Vec<Out> {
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
    fn discover(&mut self) {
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
    fn say(&mut self, channel: Channel, id: u32, body: &[u8]) -> Vec<Out> {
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
    fn pull(&mut self, channel: Channel) -> Vec<u8> {
        let conn = self.conns[place(channel)].expect("该通道的连接已建立");
        let mut out = Segments::new();
        self.source
            .poll_transmit(self.now, Either::Left(conn), usize::MAX, &mut out, &mut Top);
        let outputs = self.drain();
        self.stash.extend(outputs);
        out.parts().concat()
    }

    /// 转接盒在 `channel` 上待发送的各条消息：消息号与正文。
    fn said(&mut self, channel: Channel) -> Vec<(u32, Vec<u8>)> {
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
    fn stashed(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.stash)
    }

    /// 发现、握手、报告能力：返回报告的能力。
    fn greeted(&mut self) -> SourceOffer {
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

    /// 握手已完成：下达 `width`×`height` 的计划，告知手机，手机答复同样的大小，要求开始。
    fn projecting(&mut self, width: u16, height: u16) -> Plan {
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

#[test]
fn a_phone_is_discovered_handshakes_and_is_offered_what_it_can_send() {
    let mut phone = Phone::new();
    assert_eq!(phone.greeted(), offer());
}

#[test]
fn the_phone_information_it_sends_is_recorded() {
    let mut phone = Phone::new();
    phone.greeted();
    let device = proto_carlife::message::Device {
        model: String::from("Example Phone"),
        ..proto_carlife::message::Device::default()
    };
    assert!(notices(&phone.say(Channel::Command, phone::DEVICE, &device.encode())).is_empty());
    assert_eq!(phone.source.inner().phone().device, Some(device));
}

#[test]
fn what_is_known_of_the_phone_builds_up_and_starts_anew_with_the_next_handshake() {
    let mut phone = Phone::new();
    assert_eq!(*phone.source.inner().phone(), Known::default());
    phone.greeted();
    let device = proto_carlife::message::Device {
        model: String::from("Example Phone"),
        ..proto_carlife::message::Device::default()
    };
    phone.say(Channel::Command, phone::DEVICE, &device.encode());
    let size = Size {
        width: 1280,
        height: 720,
    };
    phone.projecting(size.width, size.height);
    let known = Known {
        device: Some(device),
        sealed: false,
        picture: Some(Picture {
            asked: size,
            answered: size,
        }),
    };
    assert_eq!(*phone.source.inner().phone(), known);

    // 手机离开之后保留，供查看。
    let conn = phone.conns[place(Channel::Command)].expect("已建立");
    phone.feed(Input::Below(Either::Left(Notice::Closed { conn })));
    assert_eq!(*phone.source.inner().phone(), known);

    // 下一次手机答复版本相符时重新开始：此前的各项不沿用。
    phone.discover();
    assert_eq!(*phone.source.inner().phone(), known);
    phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(*phone.source.inner().phone(), Known::default());
}

#[test]
fn a_frame_is_reported_as_its_parameter_sets_and_then_each_picture() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let outputs = phone.say(Channel::Video, phone::PICTURE, &keyframe());
    match notices(&outputs).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(config)), SourceNotice::Content(Content::Video(frame))] =>
        {
            assert_eq!(
                *config,
                VideoConfig {
                    codec: Codec::H264,
                    parameter_sets: bytes::Bytes::copy_from_slice(&SETS),
                }
            );
            assert!(frame.keyframe);
            assert_eq!(
                &frame.data[..],
                &keyframe()[SETS.len()..],
                "报告的画面不含参数集"
            );
        }
        other => panic!("应当先报告参数集，再报告画面：{other:?}"),
    }

    // 参数集只报告一次；其后以不依赖此前各帧的片开头的帧是关键帧，只报告画面。
    let idr = unit(0x65, 48);
    let outputs = phone.say(Channel::Video, phone::PICTURE, &idr);
    match notices(&outputs).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe, "以 IDR 片开头的帧是关键帧");
            assert_eq!(&frame.data[..], &idr[..]);
        }
        other => panic!("参数集不应再次报告：{other:?}"),
    }

    // 依赖此前各帧的帧不是关键帧。
    let delta = unit(0x41, 48);
    match notices(&phone.say(Channel::Video, phone::PICTURE, &delta)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => assert!(!frame.keyframe),
        other => panic!("应当报告一帧画面：{other:?}"),
    }

    // 其后再次带有参数集的关键帧也只报告画面：参数集不再报告，画面中不含参数集。
    match notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe);
            assert_eq!(&frame.data[..], &keyframe()[SETS.len()..]);
        }
        other => panic!("参数集只应报告一次：{other:?}"),
    }

    // 参数集之后是依赖此前各帧的片时，该帧不是关键帧。
    let led = [&SETS[..], &unit(0x41, 48)].concat();
    match notices(&phone.say(Channel::Video, phone::PICTURE, &led)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(!frame.keyframe, "参数集之后不是 IDR 片的帧不是关键帧");
            assert_eq!(&frame.data[..], &led[SETS.len()..]);
        }
        other => panic!("应当报告一帧画面：{other:?}"),
    }

    // 只有参数集的一帧没有画面可报告。
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &SETS)).is_empty());

    // 画面通道上的心跳（空正文）不产生报告。
    assert!(notices(&phone.say(Channel::Video, phone::HEARTBEAT, &[])).is_empty());
}

#[test]
fn parameter_sets_that_arrive_alone_are_reported_before_the_pictures_that_follow() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    match notices(&phone.say(Channel::Video, phone::PICTURE, &SETS)).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(config))] => {
            assert_eq!(&config.parameter_sets[..], &SETS[..]);
        }
        other => panic!("只有参数集的一帧应当只报告参数集：{other:?}"),
    }
    let idr = unit(0x65, 48);
    match notices(&phone.say(Channel::Video, phone::PICTURE, &idr)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe);
            assert_eq!(&frame.data[..], &idr[..]);
        }
        other => panic!("参数集已报告，其后的画面应当逐帧报告：{other:?}"),
    }
}

#[test]
fn content_encryption_is_negotiated_and_applied_both_ways() {
    struct Filler<'a>(&'a mut box_sim::Rng);
    impl Random for Filler<'_> {
        fn fill(&mut self, out: &mut [u8]) {
            out.copy_from_slice(&self.0.bytes(out.len()));
        }
    }

    let mut phone = Phone::with(Settings::new(SCREEN));
    phone.greeted();

    // 手机询问各项功能：车机声明要求内容加密。
    assert!(notices(&phone.say(Channel::Command, phone::FEATURES_WANTED, &[])).is_empty());
    assert_eq!(
        phone.said(Channel::Command).first().map(|(id, _)| *id),
        Some(car::FEATURES)
    );

    // 密钥交换：取公钥、生成密钥、封好交回。
    assert!(notices(&phone.say(Channel::Command, phone::PUBLIC_KEY_WANTED, &[])).is_empty());
    let said = phone.said(Channel::Command);
    assert_eq!(said[0].0, car::PUBLIC_KEY);
    let public = message::text(&said[0].1).expect("公钥文本");
    let mut rng = box_sim::Rng::new(91);
    let (secret, sealed) =
        proto_carlife::key::exchange(public, &mut Filler(&mut rng)).expect("公钥可用");

    assert!(!phone.source.inner().sealed());
    assert!(!phone.source.inner().phone().sealed);
    let keyed = phone.say(Channel::Command, phone::KEY, &message::with_text(&sealed));
    assert!(notices(&keyed).is_empty());
    assert!(phone.source.inner().sealed(), "车机收到密钥后加密生效");
    assert!(phone.source.inner().phone().sealed);
    assert_eq!(phone.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
    phone.cipher = Some(Cipher::new(&secret));

    // 加密尚未就绪：即使下达计划也不发送显示区域的大小。
    assert!(notices(&phone.above(SourceRequest::Start(plan(1280, 720)))).is_empty());
    assert!(
        phone.said(Channel::Command).is_empty(),
        "加密就绪之前不发送大小"
    );

    // 手机声明加密就绪：这才发送大小，并且已加密（用例解密后核对）。
    assert!(notices(&phone.say(Channel::Command, phone::CIPHER_READY, &[])).is_empty());
    let said = phone.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, car::ENCODER);
    let encoder = Encoder::parse(&said[0].1).expect("可解析");
    assert_eq!((encoder.width, encoder.height), (1280, 720));

    let ready = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    }
    .encode();
    assert!(notices(&phone.say(Channel::Command, phone::ENCODER_READY, &ready)).is_empty());
    assert_eq!(phone.said(Channel::Command), [(car::START, vec![])]);

    // 加密之后画面仍然报告。
    match notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(_)), SourceNotice::Content(Content::Video(_))] =>
            {}
        other => panic!("加密之后画面应仍然报告：{other:?}"),
    }
}

#[test]
fn a_second_version_answer_ends_the_connection() {
    let mut phone = Phone::new();
    phone.greeted();
    // 版本只答复一次：再次答复是违反协议，本次连接结束。
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(
        notices(&outputs),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn a_picture_before_the_size_is_confirmed_is_ignored() {
    let mut phone = Phone::new();
    phone.greeted();
    // 尚未下达计划、手机尚未确认大小：画面通道上到达的帧不向上层报告。
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());
}

#[test]
fn audio_on_each_channel_is_reported_with_its_declared_format() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let cases = [
        (Channel::Media, Lane::Media, 48_000u32, 2u8),
        (Channel::Guidance, Lane::Guidance, 16_000, 1),
        (Channel::Voice, Lane::Voice, 16_000, 1),
    ];
    for (channel, lane, sample_rate, channels) in cases {
        let ids = Sound::on(channel).expect("声音通道");
        let pcm = Pcm {
            sample_rate,
            channels: u32::from(channels),
            bits: 16,
        };
        match notices(&phone.say(channel, ids.start, &pcm.encode())).as_slice() {
            [SourceNotice::Content(Content::AudioStart {
                lane: reported,
                format,
            })] => {
                assert_eq!(*reported, lane);
                assert_eq!(
                    *format,
                    Format {
                        sample_rate,
                        channels
                    }
                );
            }
            other => panic!("{channel:?} 开始应报告起播：{other:?}"),
        }

        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        match notices(&phone.say(channel, ids.data, &data)).as_slice() {
            [SourceNotice::Content(Content::Audio(frame))] => {
                assert_eq!(frame.lane, lane);
                assert_eq!(&frame.data[..], &data[..]);
            }
            other => panic!("{channel:?} 的声音应逐段报告：{other:?}"),
        }

        match notices(&phone.say(channel, ids.stop, &[])).as_slice() {
            [SourceNotice::Content(Content::AudioStop { lane: reported })] => {
                assert_eq!(*reported, lane);
            }
            other => panic!("{channel:?} 停止应报告：{other:?}"),
        }
    }
}

#[test]
fn the_microphone_is_opened_fed_back_and_closed() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let voice = MicrophoneAudio {
        data: bytes::Bytes::copy_from_slice(&[9, 8, 7, 6]),
        received: Instant::ORIGIN,
    };
    // 手机尚未要求录音：车机麦克风的声音不发送。
    assert!(phone
        .above(feedback(Feedback::Microphone(voice.clone())))
        .is_empty());
    assert!(phone.said(Channel::Voice).is_empty());

    // 手机要求录音：向上层报告开启，格式是车机麦克风的格式。
    match notices(&phone.say(Channel::Command, phone::MICROPHONE_START, &[])).as_slice() {
        [SourceNotice::Content(Content::MicrophoneOpen { format })] => assert_eq!(
            *format,
            Format {
                sample_rate: 16_000,
                channels: 1,
            }
        ),
        other => panic!("应报告麦克风开启：{other:?}"),
    }

    // 录音期间车机麦克风的声音在语音通道上发往手机。
    assert!(phone
        .above(feedback(Feedback::Microphone(voice)))
        .is_empty());
    assert_eq!(
        phone.said(Channel::Voice),
        [(car::MICROPHONE, vec![9, 8, 7, 6])]
    );

    // 手机要求停止：向上层报告关闭。
    match notices(&phone.say(Channel::Command, phone::MICROPHONE_END, &[])).as_slice() {
        [SourceNotice::Content(Content::MicrophoneClose)] => {}
        other => panic!("应报告麦克风关闭：{other:?}"),
    }
}

#[test]
fn media_losing_and_regaining_the_focus_pauses_and_resumes_the_phone_media() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let focus = |available| {
        feedback(Feedback::AudioOutput {
            lane: Lane::Media,
            available,
        })
    };
    let idle = Module {
        module: Module::MUSIC,
        status: Module::IDLE,
    };
    let running = Module {
        module: Module::MUSIC,
        status: Module::RUNNING,
    };
    assert!(phone.above(focus(false)).is_empty());
    assert_eq!(
        phone.said(Channel::Command),
        [(car::MODULE, idle.encode().to_vec())]
    );
    assert!(phone.above(focus(true)).is_empty());
    assert_eq!(
        phone.said(Channel::Command),
        [(car::MODULE, running.encode().to_vec())]
    );
}

#[test]
fn a_sound_packet_over_the_limit_ends_the_connection() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    let ids = Sound::on(Channel::Media).expect("声音通道");
    let over = vec![0u8; MOST_SOUND];
    assert_eq!(
        notices(&phone.say(Channel::Media, ids.data, &over)),
        [SourceNotice::Ended(EndReason::Internal)],
        "一包声音不得达到上限"
    );
}

/// 画面为 1280×720 时位于像素 (`x`, `y`) 的一次触控。
fn touch_at(pointer: u8, phase: Phase, x: u32, y: u32) -> SourceRequest {
    feedback(Feedback::Input(InputEvent::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio::of(x, 1280),
            y: Ratio::of(y, 720),
        },
    })))
}

#[test]
fn touches_are_sent_with_every_contact_and_its_number() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    let told = |phone: &mut Phone, request: SourceRequest| {
        assert!(notices(&phone.above(request)).is_empty());
        let said = phone.said(Channel::Touch);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].0, car::CONTACTS);
        let all = Contacts::parse(&said[0].1).expect("可解析");
        let action = all.action();
        (action.kind(), action.index(), all.contacts().to_vec())
    };
    let (first, second) = (
        Contact {
            id: 1,
            x: 640,
            y: 360,
        },
        Contact {
            id: 4,
            x: 100,
            y: 50,
        },
    );

    // 触控：比例按已确认的大小换算为像素，触点的编号原样给出。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Began, 640, 360)),
        (Action::DOWN, 0, vec![first])
    );
    // 另一个触点按下：动作码中是它的序号，正文中是全部触点。
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Began, 100, 50)),
        (Action::ANOTHER_DOWN, 1, vec![first, second])
    );
    let moved = Contact { x: 110, ..second };
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Moved, 110, 50)),
        (Action::MOVE, 0, vec![first, moved])
    );
    // 一个触点抬起而另一个仍按下：动作码中是抬起的触点的序号，此后它不再出现。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Ended, 640, 360)),
        (Action::ANOTHER_UP, 0, vec![first, moved])
    );
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Ended, 110, 50)),
        (Action::UP, 0, vec![moved])
    );
    // 全部抬起之后再次按下是一次新的按下，而非又一个触点按下。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Began, 640, 360)),
        (Action::DOWN, 0, vec![first])
    );
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Cancelled, 640, 360)),
        (Action::CANCEL, 0, vec![first])
    );

    // 未经按下的移动与抬起不发送。
    for phase in [Phase::Moved, Phase::Ended, Phase::Cancelled] {
        assert!(phone.above(touch_at(2, phase, 5, 5)).is_empty());
        assert!(phone.said(Channel::Touch).is_empty());
    }
}

#[test]
fn touch_keys_and_the_knob_are_sent_to_the_phone() {
    let mut phone = Phone::with(Settings {
        contacts: false,
        ..clear()
    });
    phone.greeted();
    phone.projecting(1280, 720);

    // 触控：比例按已确认的大小换算为像素。不以全部触点的写法报告时，采用一个动作码加触点的写法。
    assert!(notices(&phone.above(touch_at(0, Phase::Began, 640, 360))).is_empty());
    let said = phone.said(Channel::Touch);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, car::ACTION);
    let action = Action::parse(&said[0].1).expect("可解析");
    assert_eq!(action.kind(), Action::DOWN);
    assert_eq!(action.first, Some(Spot { x: 640, y: 360 }));

    phone.above(touch_at(0, Phase::Ended, 640, 360));
    let said = phone.said(Channel::Touch);
    assert_eq!(
        Action::parse(&said[0].1).expect("可解析").kind(),
        Action::UP
    );

    // 抬起之后再次按下是一次新的按下，而非又一个触点按下。
    phone.above(touch_at(0, Phase::Began, 640, 360));
    let said = phone.said(Channel::Touch);
    assert_eq!(
        Action::parse(&said[0].1).expect("可解析").kind(),
        Action::DOWN
    );
    // 清理此后的按下状态。
    phone.above(touch_at(0, Phase::Ended, 640, 360));
    let _ = phone.said(Channel::Touch);

    // 按键：按下发送，抬起不发送。
    phone.above(feedback(Feedback::Input(InputEvent::Key {
        key: Key::Home,
        pressed: true,
    })));
    assert_eq!(
        phone.said(Channel::Touch),
        [(car::KEY, Pressed(key::HOME).encode().to_vec())]
    );
    let released = feedback(Feedback::Input(InputEvent::Key {
        key: Key::Home,
        pressed: false,
    }));
    assert!(phone.above(released).is_empty());
    assert!(phone.said(Channel::Touch).is_empty());

    // 旋钮：转过一格切换焦点。
    phone.above(feedback(Feedback::Input(InputEvent::Rotary(
        Turn::Clockwise,
    ))));
    assert_eq!(
        phone.said(Channel::Touch),
        [(car::KEY, Pressed(key::NEXT_ITEM).encode().to_vec())]
    );
}

#[test]
fn hiding_and_showing_pause_and_resume_the_picture() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    assert!(!notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());

    // 隐藏：要求暂停，此后到达的帧不向上层报告。
    phone.above(feedback(Feedback::Presence(Presence::Hidden)));
    assert_eq!(phone.said(Channel::Command), [(car::PAUSE, vec![])]);
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());

    // 显示：要求开始，帧重新报告。
    phone.above(feedback(Feedback::Presence(Presence::Shown)));
    assert_eq!(phone.said(Channel::Command), [(car::START, vec![])]);
    assert!(!notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());
}

#[test]
fn a_keyframe_request_asks_the_phone_to_restart_from_a_keyframe() {
    let mut phone = Phone::new();
    phone.greeted();
    // 画面的大小尚未确认时，手机尚未发送画面：不必请求。
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert!(phone.said(Channel::Command).is_empty());

    phone.projecting(1280, 720);
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert_eq!(phone.said(Channel::Command), [(car::RESET, vec![])]);

    // 界面隐藏期间手机不发送画面：不必请求；重新显示时要求开始，手机自一个关键帧发送。
    phone.above(feedback(Feedback::Presence(Presence::Hidden)));
    let _ = phone.said(Channel::Command);
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert!(phone.said(Channel::Command).is_empty());
}

#[test]
fn a_size_the_phone_does_not_match_ends_the_projection() {
    let mut phone = Phone::new();
    phone.greeted();
    let outputs = phone.above(SourceRequest::Start(plan(1280, 720)));
    assert!(notices(&outputs).is_empty());
    assert_eq!(phone.said(Channel::Command)[0].0, car::ENCODER);

    let other = Encoder {
        width: 800,
        height: 480,
        frame_rate: 30,
    };
    let outputs = phone.say(Channel::Command, phone::ENCODER_READY, &other.encode());
    assert_eq!(
        notices(&outputs),
        [SourceNotice::Ended(EndReason::NegotiationFailed)],
        "手机输出的大小与计划不同时应当以协商失败结束"
    );
    // 要求的与手机答复的大小均留待查看。
    let differing = Picture {
        asked: Size {
            width: 1280,
            height: 720,
        },
        answered: Size {
            width: 800,
            height: 480,
        },
    };
    assert_eq!(phone.source.inner().phone().picture, Some(differing));
}

#[test]
fn the_phone_exiting_or_a_connection_closing_ends_the_projection() {
    for ending in ["exit", "close"] {
        let mut phone = Phone::new();
        phone.greeted();
        phone.projecting(1280, 720);
        // 手机告知退出时六条连接均由转接盒关闭；一条连接已断开时，该连接不再存在，只关闭其余五条。
        let (outputs, closing) = match ending {
            "exit" => (phone.say(Channel::Command, phone::EXIT, &[]), 6),
            _ => {
                let conn = phone.conns[place(Channel::Video)].expect("已建立");
                let closed = Notice::Closed { conn };
                (phone.feed(Input::Below(Either::Left(closed))), 5)
            }
        };
        assert_eq!(
            notices(&outputs),
            [SourceNotice::Ended(EndReason::PeerClosed)],
            "{ending}"
        );
        assert_eq!(outputs.len(), closing + 1, "{ending}：{outputs:?}");
        assert!(phone.open.is_empty(), "{ending}：各条连接均应关闭");
    }
}

#[test]
fn a_phone_that_stops_sending_pictures_is_given_up() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    // 版本相符之后五秒起每秒查看一次；连续三次没有画面到达即放弃：第八秒放弃，第七秒尚未。
    assert!(
        notices(&phone.advance(Duration::from_secs(7))).is_empty(),
        "连续两次之内不应放弃"
    );
    assert_eq!(
        notices(&phone.advance(Duration::from_secs(1))),
        [SourceNotice::Ended(EndReason::Timeout)],
        "连续三次没有画面到达时应当放弃"
    );
}

#[test]
fn stopping_drops_the_connections_without_reporting_an_end_and_the_phone_is_offered_again() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    // 停止不是对端离开：六条连接被关闭，不向上层报告结束。
    let outputs = phone.above(SourceRequest::Stop(EndReason::Requested));
    let mut closed: Vec<ConnId> = outputs
        .iter()
        .map(|output| match output {
            Output::Below(Either::Left(Request::Close { conn })) => *conn,
            other => panic!("停止时只应关闭连接：{other:?}"),
        })
        .collect();
    closed.sort();
    let mut held: Vec<ConnId> = phone.conns.iter().flatten().copied().collect();
    held.sort();
    assert_eq!(closed, held, "停止时应当关闭全部六条连接");

    // 手机重新接入：再次握手、再次得到能力，计划再次告知手机。
    assert_eq!(phone.greeted(), offer());
    phone.projecting(1280, 720);
    let _ = phone.stashed();
}

#[test]
fn a_connection_left_over_from_an_earlier_round_is_closed_and_not_taken_for_the_current_one() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);

    // 第一轮：一条连接未能建立，本轮到此结束；其余各条的结果尚未到达。
    let first = dials(&phone.feed(datagram_from(from)), from);
    let failed = Notice::ConnectFailed {
        request: first[0].0,
    };
    assert!(phone.feed(Input::Below(Either::Left(failed))).is_empty());

    // 第二轮：连接请求的编号与第一轮的各不相同。
    let second = dials(&phone.feed(datagram_from(from)), from);
    for (request, _) in &first {
        assert!(
            second.iter().all(|(again, _)| again != request),
            "两轮的连接请求应当可以区分"
        );
    }

    // 第一轮迟到的结果：建立的连接随即关闭，未能建立的不影响本轮。
    let late = Notice::Connected {
        request: first[1].0,
        conn: ConnId(900),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(late))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(900)
        }))]
    );
    let failed = Notice::ConnectFailed {
        request: first[2].0,
    };
    assert!(phone.feed(Input::Below(Either::Left(failed))).is_empty());

    // 第二轮的六条连接均建立之后给出版本。
    for (request, channel) in second {
        phone.next += 1;
        let conn = ConnId(phone.next);
        phone.conns[place(channel)] = Some(conn);
        let connected = Notice::Connected { request, conn };
        assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
    }
    let said: Vec<u32> = phone
        .said(Channel::Command)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(said, [car::VERSION]);
}

#[test]
fn a_connection_established_after_its_round_has_ended_is_closed() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
    let round = dials(&phone.feed(datagram_from(from)), from);

    // 两条已建立。同一个请求的结果再次到达时，其中的连接随即关闭，不取代已建立的一条。
    let mut closed = Vec::new();
    for (index, (request, _)) in round.iter().take(2).enumerate() {
        let conn = ConnId(10 + index as u32);
        let connected = Notice::Connected {
            request: *request,
            conn,
        };
        assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        closed.push(Output::Below(Either::Left(Request::Close { conn })));
    }
    let twice = Notice::Connected {
        request: round[0].0,
        conn: ConnId(30),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(twice))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(30)
        }))]
    );

    // 第三条未能建立：本轮到此结束，已建立的两条被关闭。
    let failed = Notice::ConnectFailed {
        request: round[2].0,
    };
    assert_eq!(phone.feed(Input::Below(Either::Left(failed))), closed);

    // 本轮其余的连接此后才建立：随即关闭。
    let late = Notice::Connected {
        request: round[3].0,
        conn: ConnId(20),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(late))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(20)
        }))]
    );
}

#[test]
fn what_the_phone_sends_before_the_six_connections_are_established_is_ignored() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
    let round = dials(&phone.feed(datagram_from(from)), from);

    // 命令通道与画面通道已建立，其余各条尚未建立：转接盒尚未给出版本，手机的答复不予理会。
    for (request, channel) in &round {
        if matches!(channel, Channel::Command | Channel::Video) {
            phone.next += 1;
            let conn = ConnId(phone.next);
            phone.conns[place(*channel)] = Some(conn);
            let connected = Notice::Connected {
                request: *request,
                conn,
            };
            assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        }
    }
    assert!(phone
        .say(Channel::Command, phone::MATCH, &Matched(true).encode())
        .is_empty());
    assert!(phone.say(Channel::Video, phone::HEARTBEAT, &[]).is_empty());

    // 其余各条建立之后给出版本，此后的答复才被接受。
    for (request, channel) in &round {
        if !matches!(channel, Channel::Command | Channel::Video) {
            phone.next += 1;
            let conn = ConnId(phone.next);
            phone.conns[place(*channel)] = Some(conn);
            let connected = Notice::Connected {
                request: *request,
                conn,
            };
            assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        }
    }
    assert_eq!(phone.said(Channel::Command).len(), 1);
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(notices(&outputs), [SourceNotice::Offer(offer())]);
}
