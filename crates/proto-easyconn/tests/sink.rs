//! 直接驱动亿连扮演手机的会话状态机：握手、C2P 的回执规则、控制端口上的尺寸协商、画面拉帧、声音、
//! 画面通路的中断与恢复，以及各种结束情形。

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio};
use box_model::capability::{Plan, SinkOffer, VideoPlan, VideoWanted};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::Rng;
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Supply};
use bytes::{Bytes, BytesMut};
use proto_easyconn::audio::{
    data_command, formats, stop_body, Cushion, Start, Track, FORMAT_S16LE,
};
use proto_easyconn::business::{self, Kind, Packet};
use proto_easyconn::button::{self, Action};
use proto_easyconn::capture::Config;
use proto_easyconn::car::{Medium, AWAY_MARGIN, QUIET_WIRELESS};
use proto_easyconn::client_info::PhoneInfo;
use proto_easyconn::command::{c2p, p2c, sys};
use proto_easyconn::microphone;
use proto_easyconn::sink::{
    Settings, Sink, BACKLOG, BUSINESS, CONTROL, LEAVE_WITHIN, MOST_UNSENT, MOST_WAITING,
    PICTURE_HIDDEN_AFTER, PICTURE_RETURN_LIMIT, PULL_HOLD, VIDEO,
};
use proto_easyconn::status::{focus_body, run_body, Focus, Run};
use video_framing::annex_b::units;

type Out = OutputOf<Sink>;

/// 车机没有声明时限、连接是无线的时，判定它掉线的时限：画面在显示时的，以及不在显示时的。
const SILENCE_LIMIT: Duration = QUIET_WIRELESS;
const AWAY_SILENCE_LIMIT: Duration = Duration::from_secs(12);

/// 车机的地址。
const CAR: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 20);
/// 同一网络中的另一台设备。
const BYSTANDER: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 21);

/// 车机在某个端口上建立了连接。
fn accepted(port: u16, conn: ConnId) -> Notice {
    accepted_from(CAR, port, conn)
}

/// 地址为 `address` 的设备在某个端口上建立了连接。
fn accepted_from(address: Ipv4Addr, port: u16, conn: ConnId) -> Notice {
    Notice::Accepted {
        port,
        conn,
        from: SocketAddr::new(address.into(), 40_000),
    }
}

fn settings() -> Settings {
    Settings {
        phone: PhoneInfo {
            version_code: 7,
            ..PhoneInfo::default()
        },
        medium: Medium::Wireless,
        max_frame_rate: 30,
        // 每秒 30 帧时为 3 帧。
        backlog: Duration::from_millis(100),
        sound_backlog: 4,
        cushion: None,
    }
}

/// 车机报告的能力：带有屏幕触控的标志。
fn client_info_body() -> Bytes {
    let json = r#"{"HUID":"HU-1","supportScreenTouch":true,"screenType":0}"#;
    Bytes::copy_from_slice(json.as_bytes())
}

/// 一段 32 字节的视频配置。
fn capture_body(width: u32, height: u32) -> Bytes {
    Config::h264(width, height).encode()
}

struct Driven {
    sink: Strict<Sink>,
    now: Instant,
    next: u32,
}

impl Driven {
    fn new() -> Self {
        Driven::with(settings())
    }

    fn with(settings: Settings) -> Self {
        let mut driven = Driven {
            sink: Strict::new(Sink::new(settings)),
            now: Instant::ORIGIN,
            next: 0,
        };
        // 三个监听端口。
        assert_eq!(driven.drain().len(), 3, "开始时应当在三个端口上监听");
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.sink.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Sink>) -> Vec<Out> {
        self.sink.handle(self.now, input);
        self.drain()
    }

    fn command(&mut self, command: SinkRequest) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    /// 车机在某个端口上建立连接，返回连接编号。
    fn connect(&mut self, port: u16) -> ConnId {
        self.next += 1;
        let conn = ConnId(self.next);
        let outputs = self.feed(Input::Below(accepted(port, conn)));
        // 建立连接本身不产生其他动作（第三条业务连接除外，该情形另有用例）。
        assert!(outputs.is_empty(), "建立连接不应立即产生动作：{outputs:?}");
        conn
    }

    /// 另一台设备在某个端口上建立连接，返回连接编号与随之产生的动作。
    fn intrude(&mut self, port: u16) -> (ConnId, Vec<Out>) {
        self.next += 1;
        let conn = ConnId(self.next);
        let outputs = self.feed(Input::Below(accepted_from(BYSTANDER, port, conn)));
        (conn, outputs)
    }

    /// 车机在一条连接上发送一个包。
    fn send(&mut self, conn: ConnId, kind: Kind, packet: &Packet) -> Vec<Out> {
        let mut wire = BytesMut::new();
        business::encode(kind, packet, &mut wire).expect("可以容纳");
        self.feed(Input::Below(Notice::Data { conn, bytes: wire }))
    }

    fn send_bytes(&mut self, conn: ConnId, bytes: &[u8]) -> Vec<Out> {
        self.feed(Input::Below(Notice::Data {
            conn,
            bytes: BytesMut::from(bytes),
        }))
    }

    /// 手机在该连接上待发送的各个包。
    fn replies(&mut self, conn: ConnId, kind: Kind) -> Vec<Packet> {
        let (packets, outputs) = self.taken(conn, kind);
        assert!(outputs.is_empty(), "拉取不应产生其他动作");
        packets
    }

    /// 下层取走手机在该连接上待发送的各个包：各个包，以及取走之后状态机的动作。
    fn taken(&mut self, conn: ConnId, kind: Kind) -> (Vec<Packet>, Vec<Out>) {
        let mut out = Segments::new();
        self.sink
            .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut Top);
        let outputs = self.drain();
        let mut decoder = business::Decoder::new(kind);
        decoder.push(BytesMut::from(&out.parts().concat()[..]));
        let packets = std::iter::from_fn(|| decoder.poll().expect("各包均合乎格式")).collect();
        (packets, outputs)
    }

    /// 视频连接上手机发出的各帧的帧体（不含长度前缀）。与下层相同，反复拉取直至没有所得。
    fn bodies(&mut self, conn: ConnId) -> Vec<Bytes> {
        let mut decoder = business::pull::Decoder::new();
        loop {
            let mut out = Segments::new();
            self.sink
                .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut Top);
            self.drain();
            if out.is_empty() {
                break;
            }
            decoder.push(BytesMut::from(&out.parts().concat()[..]));
        }
        std::iter::from_fn(|| decoder.poll().expect("长度不超限")).collect()
    }

    /// 视频连接上手机发出的各帧，各以其中各个单元的内容依次相连表示（见 [`unit`]）：
    /// 用例以单元的内容区分各帧与参数集。
    fn frames(&mut self, conn: ConnId) -> Vec<Bytes> {
        let content = |body: Bytes| {
            let units = units(&body).map(|unit| unit.expect("帧体合乎结构"));
            let inner: Vec<u8> = units.flat_map(|unit| body[unit][1..].to_vec()).collect();
            Bytes::from(inner)
        };
        self.bodies(conn).into_iter().map(content).collect()
    }

    fn one_reply(&mut self, conn: ConnId, kind: Kind) -> Packet {
        let mut replies = self.replies(conn, kind);
        assert_eq!(replies.len(), 1, "应当恰好应答一个包");
        replies.remove(0)
    }

    /// 完成握手：业务两条连接、控制连接协商出尺寸。返回 (c2p, p2c, control)。
    fn linked(&mut self, width: u32, height: u32) -> (ConnId, ConnId, ConnId) {
        let c2p = self.connect(BUSINESS);
        assert_eq!(
            self.send(c2p, Kind::Business, &Packet::command(0x0001_0000))
                .len(),
            0
        );
        assert_eq!(self.one_reply(c2p, Kind::Business).command, 0x0001_0001);

        let info = Packet::new(0x0001_0010, client_info_body());
        self.send(c2p, Kind::Business, &info);
        assert_eq!(self.one_reply(c2p, Kind::Business).command, 0x0001_0011);

        let p2c = self.connect(BUSINESS);
        self.send(p2c, Kind::Business, &Packet::command(0x0002_0000));
        assert_eq!(self.one_reply(p2c, Kind::Business).command, 0x0002_0001);

        let control = self.connect(CONTROL);
        let outputs = self.send(
            control,
            Kind::Control,
            &Packet::new(0x0010, capture_body(width, height)),
        );
        assert!(matches!(
            outputs.as_slice(),
            [Output::Above(SinkNotice::Offer(_))]
        ));
        assert_eq!(self.one_reply(control, Kind::Control).command, 0x0011);
        (c2p, p2c, control)
    }
}

/// 最上层没有可拉取的一方。
struct Top;

impl Supply<core::convert::Infallible> for Top {
    fn pull(&mut self, lane: core::convert::Infallible, _budget: usize, _out: &mut Segments) {
        match lane {}
    }
}

fn offer(outputs: &[Out]) -> Option<SinkOffer> {
    outputs.iter().find_map(|output| match output {
        Output::Above(SinkNotice::Offer(offer)) => Some(offer.clone()),
        _ => None,
    })
}

/// 一个单元的 Annex-B 写法：起始码、一个字节的单元头、内容。
fn unit(header: u8, content: &[u8]) -> Bytes {
    Bytes::from([&[0, 0, 0, 1, header], content].concat())
}

/// 一组参数集，以 `content` 区分。
fn sets(content: &'static [u8]) -> Bytes {
    unit(0x67, content)
}

/// 一帧画面，只有一个切片单元，以 `data` 区分。
fn frame(data: &[u8], keyframe: bool, now: Instant) -> VideoFrame {
    let header = if keyframe { 0x65 } else { 0x41 };
    VideoFrame {
        data: unit(header, data),
        keyframe,
        received: now,
    }
}

#[test]
fn it_listens_on_the_three_ports() {
    let mut driven = Driven {
        sink: Strict::new(Sink::new(settings())),
        now: Instant::ORIGIN,
        next: 0,
    };
    let ports: Vec<u16> = driven
        .drain()
        .iter()
        .filter_map(|output| match output {
            Output::Below(Request::Listen { port }) => Some(*port),
            _ => None,
        })
        .collect();
    assert_eq!(ports, [BUSINESS, CONTROL, VIDEO]);
}

#[test]
fn the_handshake_runs_and_the_cars_capability_is_offered() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);

    // 建链。
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x0001_0001);
    // 报告能力：手机应答自身的信息。
    let reply = {
        driven.send(
            c2p,
            Kind::Business,
            &Packet::new(0x0001_0010, client_info_body()),
        );
        driven.one_reply(c2p, Kind::Business)
    };
    assert_eq!(reply.command, 0x0001_0011);
    let body = String::from_utf8(reply.body.to_vec()).unwrap();
    assert!(body.contains(r#""versionCode":7"#), "{body}");
    // 报告能力时尚未协商尺寸，不报告 Offer。
    let p2c = driven.connect(BUSINESS);
    driven.send(p2c, Kind::Business, &Packet::command(0x0002_0000));
    assert_eq!(driven.one_reply(p2c, Kind::Business).command, 0x0002_0001);

    let control = driven.connect(CONTROL);
    let outputs = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1908, 672)),
    );

    let offered = offer(&outputs).expect("协商出尺寸之后报告能力");
    assert_eq!(
        offered.video,
        Some(VideoWanted {
            codecs: vec![Codec::H264],
            // 1908 向下取为 16 的倍数是 1904。
            sizes: vec![Size {
                width: 1904,
                height: 672
            }],
            max_frame_rate: 30,
        })
    );
    assert_eq!(
        offered.inputs,
        InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        }
    );
    for lane in Lane::ALL {
        assert_eq!(offered.audio.get(lane), &formats(), "{lane:?}");
    }
    assert_eq!(offered.microphone, microphone::formats());
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x0011);
}

#[test]
fn the_capability_is_offered_once_however_often_the_car_reports_itself() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    // 已协商出尺寸并报告过能力，车机再次报告自身的信息：不重复报告能力。
    let outputs = driven.send(
        c2p,
        Kind::Business,
        &Packet::new(0x0001_0010, client_info_body()),
    );
    assert!(offer(&outputs).is_none(), "能力只报告一次：{outputs:?}");
    // 它仍然应答一次 0x10011。
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x0001_0011);
}

#[test]
fn each_pull_serves_exactly_one_frame() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));

    // 车机只请求一次，而有两帧可用：只发送一帧，另一帧等待下一次请求。
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"first", true, driven.now,
    ))));
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"second", true, driven.now,
    ))));
    driven.send(video, Kind::Control, &Packet::command(0x0072));
    assert_eq!(driven.frames(video), vec![Bytes::from_static(b"first")]);

    driven.send(video, Kind::Control, &Packet::command(0x0072));
    assert_eq!(driven.frames(video), vec![Bytes::from_static(b"second")]);
}

#[test]
fn the_cars_heartbeats_are_answered_on_both_the_business_and_the_control_port() {
    let mut driven = Driven::new();
    let (c2p, _p2c, control) = driven.linked(1280, 720);

    driven.send(c2p, Kind::Business, &Packet::command(0x7000_0000));
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x7000_0001);
    driven.send(control, Kind::Control, &Packet::command(0x0040));
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x0041);
    driven.send(control, Kind::Control, &Packet::command(0x0070));
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x0071);
}

#[test]
fn c2p_is_a_strict_question_and_answer() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    // 单向命令：不回复任何字节。
    for command in c2p::ONE_WAY {
        driven.send(c2p, Kind::Business, &Packet::command(command));
        assert!(
            driven.replies(c2p, Kind::Business).is_empty(),
            "{command:#x}"
        );
    }
    // 只以正文为空的回执应答的命令。
    for command in c2p::ACKNOWLEDGED_UNREAD {
        driven.send(c2p, Kind::Business, &Packet::command(command));
        let reply = driven.one_reply(c2p, Kind::Business);
        assert_eq!(reply.command, command + 1);
        assert!(reply.body.is_empty());
    }
    // 授权校验与无法识别的命令：应答不支持。
    for command in [
        c2p::CHECK_CAR_UUID,
        c2p::CHECK_SN,
        0x0001_9999,
        sys::INPUT_SELECTION,
    ] {
        driven.send(c2p, Kind::Business, &Packet::command(command));
        assert_eq!(
            driven.one_reply(c2p, Kind::Business).command,
            sys::UNSUPPORT
        );
    }
}

#[test]
fn the_extra_word_is_echoed_in_every_reply() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    let ask = Packet {
        command: 0x0001_0000,
        body: Bytes::new(),
        extra: 0xABCD_1234,
    };
    driven.send(c2p, Kind::Business, &ask);
    assert_eq!(driven.one_reply(c2p, Kind::Business).extra, 0xABCD_1234);
}

#[test]
fn a_frame_is_served_only_when_the_car_asks_for_it() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));
    driven.command(SinkRequest::Content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: sets(b"SPSPPS"),
    })));

    // 帧已到达，但车机尚未请求：不发送。
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"keyframe",
        true,
        driven.now,
    ))));
    assert!(driven.frames(video).is_empty());

    // 车机请求一帧（控制包 0x72）。
    driven.send(video, Kind::Control, &Packet::command(0x0072));
    let served = driven.frames(video);
    assert_eq!(
        served,
        vec![Bytes::from_static(b"SPSPPSkeyframe")],
        "关键帧附带参数集"
    );

    // 再请求一帧，此时没有可用的帧：等待。
    driven.send(video, Kind::Control, &Packet::command(0x0072));
    assert!(driven.frames(video).is_empty());
    // 到达一帧增量帧：立即发送（车机已请求的帧尚未发送）。
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"delta", false, driven.now,
    ))));
    assert_eq!(driven.frames(video), vec![Bytes::from_static(b"delta")]);
}

#[test]
fn frames_pile_up_only_to_the_backlog_and_then_a_keyframe_is_asked_for() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));

    // 缓存达到上限（3）之后再到达一个增量帧：丢弃已缓存的帧，请求一个关键帧。
    for i in 0..3 {
        driven.command(SinkRequest::Content(Content::Video(frame(
            &[i],
            false,
            driven.now,
        ))));
    }
    let outputs = driven.command(SinkRequest::Content(Content::Video(frame(
        b"overflow",
        false,
        driven.now,
    ))));
    assert!(matches!(
        outputs.as_slice(),
        [Output::Above(SinkNotice::Feedback(
            Feedback::KeyframeNeeded
        ))]
    ));
    // 此后只接收关键帧，增量帧被丢弃。
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"still delta",
        false,
        driven.now,
    ))));
    driven.send(video, Kind::Control, &Packet::command(0x0072));
    assert!(driven.frames(video).is_empty(), "等待关键帧时不缓存帧");
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"fresh key",
        true,
        driven.now,
    ))));
    driven.send(video, Kind::Control, &Packet::command(0x0072));
    assert_eq!(driven.frames(video), vec![Bytes::from_static(b"fresh key")]);
}

#[test]
fn an_unreadable_capture_or_control_command_is_answered_with_unsupported() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);

    driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, Bytes::from_static(b"short")),
    );
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x7F02);
    driven.send(control, Kind::Control, &Packet::command(0x00FF));
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x7F02);
}

#[test]
fn a_mid_session_resize_offers_the_new_size() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);

    let outputs = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1908, 672)),
    );
    let offered = offer(&outputs).expect("尺寸变化之后再次报告");
    assert_eq!(
        offered.video.unwrap().sizes,
        vec![Size {
            width: 1904,
            height: 672
        }]
    );
    // 尺寸未变时不重复报告。
    let again = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1908, 672)),
    );
    assert!(offer(&again).is_none());
}

/// 动作中被关闭的连接，按先后顺序。
fn closed(outputs: &[Out]) -> Vec<ConnId> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Below(Request::Close { conn }) => Some(*conn),
            _ => None,
        })
        .collect()
}

fn ended(outputs: &[Out]) -> Vec<EndReason> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(SinkNotice::Ended(reason)) => Some(*reason),
            _ => None,
        })
        .collect()
}

#[test]
fn a_business_connection_is_told_apart_by_what_it_says_first_not_by_when_it_arrived() {
    let mut driven = Driven::new();
    // 两条连接均已建立，后建立的一条先发来数据，内容是请求通道的建链。
    let earlier = driven.connect(BUSINESS);
    let later = driven.connect(BUSINESS);

    driven.send(later, Kind::Business, &Packet::command(0x0001_0000));
    assert_eq!(driven.one_reply(later, Kind::Business).command, 0x0001_0001);
    driven.send(earlier, Kind::Business, &Packet::command(0x0002_0000));
    assert_eq!(
        driven.one_reply(earlier, Kind::Business).command,
        0x0002_0001
    );

    // 后建立的一条是请求通道：对能力报告的应答在其上发送。
    driven.send(
        later,
        Kind::Business,
        &Packet::new(0x0001_0010, client_info_body()),
    );
    assert_eq!(driven.one_reply(later, Kind::Business).command, 0x0001_0011);
}

#[test]
fn the_downlink_cannot_come_before_the_request_channel() {
    let mut driven = Driven::new();
    let conn = driven.connect(BUSINESS);

    let outputs = driven.send(conn, Kind::Business, &Packet::command(0x0002_0000));

    assert_eq!(outputs, [Output::Below(Request::Close { conn })]);
}

#[test]
fn a_business_connection_that_opens_with_anything_but_a_link_is_closed() {
    let mut driven = Driven::new();
    for command in [0x0001_0010, 0x7000_0000, 0x0001_0001, 0x0002_0090] {
        let conn = driven.connect(BUSINESS);
        let outputs = driven.send(conn, Kind::Business, &Packet::command(command));
        assert_eq!(
            outputs,
            [Output::Below(Request::Close { conn })],
            "{command:#x}"
        );
    }
    // 此后仍可正常建立连接。
    driven.linked(1280, 720);
}

#[test]
fn only_two_silent_business_connections_are_kept_and_the_oldest_gives_way() {
    let mut driven = Driven::new();
    let first = driven.connect(BUSINESS);
    let second = driven.connect(BUSINESS);

    driven.next += 1;
    let third = ConnId(driven.next);
    let outputs = driven.feed(Input::Below(accepted(BUSINESS, third)));
    assert_eq!(outputs, [Output::Below(Request::Close { conn: first })]);

    // 保留的两条连接仍正常使用。
    driven.send(second, Kind::Business, &Packet::command(0x0001_0000));
    assert_eq!(
        driven.one_reply(second, Kind::Business).command,
        0x0001_0001
    );
    driven.send(third, Kind::Business, &Packet::command(0x0002_0000));
    assert_eq!(driven.one_reply(third, Kind::Business).command, 0x0002_0001);
}

#[test]
fn a_silent_connection_that_goes_away_does_not_end_anything() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let silent = driven.connect(BUSINESS);

    let outputs = driven.feed(Input::Below(Notice::Closed { conn: silent }));

    assert!(outputs.is_empty(), "{outputs:?}");
}

#[test]
fn a_silent_connection_that_went_away_no_longer_takes_one_of_the_two_places() {
    let mut driven = Driven::new();
    let gone = driven.connect(BUSINESS);
    let kept = driven.connect(BUSINESS);
    driven.feed(Input::Below(Notice::Closed { conn: gone }));

    driven.next += 1;
    let newcomer = ConnId(driven.next);
    let outputs = driven.feed(Input::Below(accepted(BUSINESS, newcomer)));

    assert!(outputs.is_empty(), "没有连接需要被取代：{outputs:?}");
    driven.send(kept, Kind::Business, &Packet::command(0x0001_0000));
    assert_eq!(driven.one_reply(kept, Kind::Business).command, 0x0001_0001);
}

#[test]
fn a_car_that_starts_over_ends_the_old_projection_and_begins_a_new_one() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);

    // 先前的四条连接均未断开，车机已建立一条新连接，内容是请求通道的建链。
    let again = driven.connect(BUSINESS);
    let outputs = driven.send(again, Kind::Business, &Packet::command(0x0001_0000));

    assert_eq!(closed(&outputs), [c2p, p2c, control, video]);
    assert_eq!(ended(&outputs), [EndReason::PeerClosed]);
    assert_eq!(driven.one_reply(again, Kind::Business).command, 0x0001_0001);

    // 新的投屏从头开始：协商出尺寸之后重新报告能力。
    driven.send(
        again,
        Kind::Business,
        &Packet::new(0x0001_0010, client_info_body()),
    );
    driven.replies(again, Kind::Business);
    let downlink = driven.connect(BUSINESS);
    driven.send(downlink, Kind::Business, &Packet::command(0x0002_0000));
    driven.replies(downlink, Kind::Business);
    let fresh_control = driven.connect(CONTROL);
    let outputs = driven.send(
        fresh_control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1024, 600)),
    );
    assert_eq!(
        offer(&outputs)
            .and_then(|offer| offer.video)
            .map(|video| video.sizes),
        Some(vec![Size {
            width: 1024,
            height: 592
        }])
    );
}

#[test]
fn a_connection_from_another_address_neither_joins_the_projection_nor_replaces_any_of_its_connections(
) {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    let close = |conn| vec![Output::Below(Request::Close { conn })];

    for port in [CONTROL, VIDEO] {
        let (stranger, outputs) = driven.intrude(port);
        assert_eq!(outputs, close(stranger), "端口 {port}");
        assert_eq!(driven.send_bytes(stranger, b"not the car"), []);
    }
    for link in [0x0001_0000, 0x0002_0000] {
        let (stranger, outputs) = driven.intrude(BUSINESS);
        assert_eq!(outputs, []);
        let outputs = driven.send(stranger, Kind::Business, &Packet::command(link));
        assert_eq!(outputs, close(stranger), "建链 {link:#x}");
    }

    // 本次投屏的四条连接仍然各司其职。
    driven.send(c2p, Kind::Business, &Packet::command(0x7000_0000));
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x7000_0001);
    driven.send(control, Kind::Control, &Packet::command(0x0040));
    assert_eq!(driven.one_reply(control, Kind::Control).command, 0x0041);
    let outputs = driven.command(SinkRequest::Stop(EndReason::Requested));
    assert_eq!(closed(&outputs), [c2p, p2c, control, video]);
}

#[test]
fn a_connection_from_another_address_does_not_pass_for_the_car_being_heard() {
    let mut driven = Driven::new();
    driven.linked(1280, 720);
    driven.connect(VIDEO);

    driven.now = driven.now + (SILENCE_LIMIT - MS);
    for port in [CONTROL, VIDEO] {
        driven.intrude(port);
    }
    driven.now = driven.now + MS;
    let outputs = driven.feed(Input::Tick);

    assert_eq!(ended(&outputs), [EndReason::Timeout]);
}

#[test]
fn connections_made_from_another_address_before_the_request_channel_are_closed_when_it_arrives() {
    let mut driven = Driven::new();
    let (control, outputs) = driven.intrude(CONTROL);
    assert_eq!(outputs, []);
    let (video, outputs) = driven.intrude(VIDEO);
    assert_eq!(outputs, []);

    let c2p = driven.connect(BUSINESS);
    let outputs = driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));

    assert_eq!(closed(&outputs), [control, video]);
    assert_eq!(ended(&outputs), [EndReason::PeerClosed]);
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x0001_0001);
    // 车机随后建立的连接正常归入本次投屏。
    let control = driven.connect(CONTROL);
    let outputs = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1280, 720)),
    );
    assert!(offer(&outputs).is_some());
}

#[test]
fn connections_the_car_itself_made_before_the_request_channel_stay() {
    let mut driven = Driven::new();
    let control = driven.connect(CONTROL);
    let video = driven.connect(VIDEO);

    let c2p = driven.connect(BUSINESS);
    let outputs = driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));

    assert_eq!(outputs, []);
    let outputs = driven.command(SinkRequest::Stop(EndReason::Requested));
    assert_eq!(closed(&outputs), [c2p, control, video]);
}

#[test]
fn a_second_downlink_replaces_the_first() {
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);

    let newer = driven.connect(BUSINESS);
    let outputs = driven.send(newer, Kind::Business, &Packet::command(0x0002_0000));

    assert_eq!(outputs, [Output::Below(Request::Close { conn: p2c })]);
    assert_eq!(driven.one_reply(newer, Kind::Business).command, 0x0002_0001);
}

#[test]
fn a_new_control_connection_replaces_the_old_one() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, old) = driven.linked(1280, 720);

    driven.next += 1;
    let new = ConnId(driven.next);
    let outputs = driven.feed(Input::Below(accepted(CONTROL, new)));
    assert_eq!(outputs, [Output::Below(Request::Close { conn: old })]);
    // 新的连接上正常协商尺寸。
    let outputs = driven.send(
        new,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1024, 600)),
    );
    assert!(offer(&outputs).is_some());
}

#[test]
fn a_business_connection_closing_ends_the_projection_and_closes_the_rest() {
    for downlink_goes in [false, true] {
        let mut driven = Driven::new();
        let (c2p, p2c, control) = driven.linked(1280, 720);
        let video = driven.connect(VIDEO);
        let (gone, left) = if downlink_goes {
            (p2c, c2p)
        } else {
            (c2p, p2c)
        };

        let outputs = driven.feed(Input::Below(Notice::Closed { conn: gone }));

        assert_eq!(closed(&outputs), [left, control, video]);
        assert_eq!(ended(&outputs), [EndReason::PeerClosed]);
        assert_eq!(outputs.len(), 4);
    }
}

#[test]
fn before_a_size_is_agreed_a_control_connection_closing_ends_the_attempt() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    let p2c = driven.connect(BUSINESS);
    driven.send(p2c, Kind::Business, &Packet::command(0x0002_0000));
    let control = driven.connect(CONTROL);

    let outputs = driven.feed(Input::Below(Notice::Closed { conn: control }));

    assert_eq!(closed(&outputs), [c2p, p2c]);
    assert_eq!(ended(&outputs), [EndReason::PeerClosed]);
}

/// 一个校验不符的业务包。
fn broken_business_packet() -> BytesMut {
    let mut wire = BytesMut::new();
    business::encode(Kind::Business, &Packet::command(0x0001_0000), &mut wire).unwrap();
    wire[8] ^= 0xFF;
    wire
}

#[test]
fn malformed_bytes_on_a_connection_of_the_projection_end_it() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);

    let outputs = driven.feed(Input::Below(Notice::Data {
        conn: c2p,
        bytes: broken_business_packet(),
    }));

    assert_eq!(closed(&outputs), [c2p, p2c, control]);
    assert_eq!(ended(&outputs), [EndReason::Internal]);
}

#[test]
fn malformed_bytes_on_a_connection_that_has_not_spoken_close_only_that_connection() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let silent = driven.connect(BUSINESS);

    let outputs = driven.feed(Input::Below(Notice::Data {
        conn: silent,
        bytes: broken_business_packet(),
    }));

    assert_eq!(outputs, [Output::Below(Request::Close { conn: silent })]);
}

/// 车机在请求通道上要求手机停止投屏。
fn asks_to_stop(driven: &mut Driven, c2p: ConnId) -> Vec<Out> {
    driven.send(c2p, Kind::Business, &Packet::command(c2p::REQUEST_APP_STOP))
}

#[test]
fn a_car_that_asks_to_stop_is_answered_and_then_the_projection_ends_as_asked_for() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);

    // 应答尚未被下层取走：投屏不结束，至迟在 `LEAVE_WITHIN` 之后结束。
    assert!(asks_to_stop(&mut driven, c2p).is_empty());
    assert_eq!(driven.sink.next_wake(), Some(driven.now + LEAVE_WITHIN));
    // 其他连接被拉取不视为应答已取走。
    assert_eq!(driven.taken(p2c, Kind::Business), (Vec::new(), Vec::new()));

    let (replies, outputs) = driven.taken(c2p, Kind::Business);

    let [reply] = replies.as_slice() else {
        panic!("应当恰好应答一个包：{replies:?}");
    };
    assert_eq!(reply.command, c2p::REQUEST_APP_STOP + 1);
    assert!(reply.body.is_empty());
    assert_eq!(closed(&outputs), [c2p, p2c, control, video]);
    assert_eq!(ended(&outputs), [EndReason::Requested]);
    assert_eq!(outputs.len(), 5);

    // 车机再次接入并协商出尺寸，重新报告能力；上一次的要求不带入新的一次投屏。
    let (c2p, _p2c, _control) = driven.linked(1280, 720);
    assert_eq!(driven.taken(c2p, Kind::Business), (Vec::new(), Vec::new()));
    assert_ne!(driven.sink.next_wake(), Some(driven.now + LEAVE_WITHIN));
}

#[test]
fn an_answer_the_lower_layer_does_not_take_holds_the_end_back_only_so_long() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    asks_to_stop(&mut driven, c2p);

    assert!(driven.advance(LEAVE_WITHIN - MS).is_empty());
    // 车机重复要求时期限不顺延。
    assert!(asks_to_stop(&mut driven, c2p).is_empty());
    let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();

    assert_eq!(closed(&outputs), [c2p, p2c, control]);
    assert_eq!(ended(&outputs), [EndReason::Requested]);
}

#[test]
fn a_car_that_closes_its_connections_after_asking_to_stop_is_not_taken_to_have_dropped() {
    for downlink_goes in [false, true] {
        let mut driven = Driven::new();
        let (c2p, p2c, control) = driven.linked(1280, 720);
        asks_to_stop(&mut driven, c2p);
        let (gone, left) = if downlink_goes {
            (p2c, c2p)
        } else {
            (c2p, p2c)
        };

        let outputs = driven.feed(Input::Below(Notice::Closed { conn: gone }));

        assert_eq!(closed(&outputs), [left, control]);
        assert_eq!(ended(&outputs), [EndReason::Requested]);
    }
}

#[test]
fn stopping_closes_the_connections_without_reporting_an_end_and_the_car_can_come_back() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);

    let outputs = driven.command(SinkRequest::Stop(EndReason::Requested));

    // 会话要求停止：关闭本次投屏的各条连接，不报告结束。
    assert_eq!(closed(&outputs), [c2p, p2c, control, video]);
    assert_eq!(outputs.len(), 4, "只有关闭：{outputs:?}");

    // 车机再次接入并协商出尺寸，重新报告能力。
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    // 停止时没有任何连接：不做任何处理。
    let mut idle = Driven::new();
    assert!(idle
        .command(SinkRequest::Stop(EndReason::Requested))
        .is_empty());
}

fn picture_plan() -> Plan {
    picture_plan_at(30)
}

/// 画面为每秒 `frame_rate` 帧的计划。
fn picture_plan_at(frame_rate: u8) -> Plan {
    use box_model::audio::PerLane;
    use box_model::capability::VideoPlan;
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size {
                width: 1280,
                height: 720,
            },
            frame_rate,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            ..InputKinds::default()
        },
    }
}

/// 没有车机的请求时，接连到达而不致请求关键帧的非关键帧的帧数。
fn held(settings: Settings, frame_rate: u8, frame: &Bytes) -> usize {
    let mut driven = Driven::with(settings);
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let _video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan_at(frame_rate)));
    let mut count = 0;
    loop {
        let outputs = driven.command(picture(frame.clone(), false));
        if outputs == [keyframe_needed()] {
            return count;
        }
        assert_eq!(outputs, [], "第 {count} 帧");
        count += 1;
    }
}

#[test]
fn the_backlog_is_a_length_of_time_counted_in_frames_at_the_planned_rate() {
    assert_eq!(Settings::default().backlog, BACKLOG);
    assert_eq!(BACKLOG, Duration::from_millis(250));

    let small = annex_b(&[SLICE]);
    for (millis, frame_rate, frames) in [
        (250, 60, 15),
        (250, 30, 8),
        (200, 60, 12),
        (200, 30, 6),
        (150, 60, 9),
        // 不足一帧的部分计为一帧。
        (200, 24, 5),
        (101, 30, 4),
        (100, 30, 3),
        // 至少一帧。
        (10, 30, 1),
        (0, 60, 1),
        (200, 0, 1),
        (200, 255, 51),
    ] {
        let settings = Settings {
            backlog: Duration::from_millis(millis),
            max_frame_rate: 60,
            ..settings()
        };
        assert_eq!(
            held(settings, frame_rate, &small),
            frames,
            "{millis} 毫秒，每秒 {frame_rate} 帧"
        );
    }
}

#[test]
fn the_backlog_never_holds_more_bytes_than_its_limit_unless_in_a_single_frame() {
    assert_eq!(MOST_WAITING, 2 * 1024 * 1024);
    let long = Settings {
        backlog: Duration::from_secs(1),
        ..settings()
    };
    let sized = |len: usize| annex_b(&[&vec![0x41; len - 4]]);

    // 恰为上限时仍可容纳，多一个字节时不可。
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 2)), 2);
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 2 + 1)), 1);
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 8)), 8);
    // 单独一帧不受该上限约束：它在缓存之中等待车机请求，其后的一帧到达时作废。
    assert_eq!(held(long, 30, &sized(MOST_WAITING + 1)), 1);
}

#[test]
fn a_keyframe_that_finds_the_backlog_full_takes_the_place_of_what_waited() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    for index in 0..3u8 {
        driven.command(picture(annex_b(&[&[0x41, index]]), false));
    }

    assert_eq!(driven.command(picture(annex_b(&[IDR]), true)), []);
    driven.command(picture(annex_b(&[&[0x41, 9]]), false));
    for _ in 0..4 {
        driven.send(showing.video, Kind::Control, &pull());
    }
    let sent = driven.bodies(showing.video);
    assert_eq!(sent, [annex_b(&[SPS, PPS, IDR]), annex_b(&[&[0x41, 9]])]);
}

#[test]
fn a_whole_backlog_is_handed_to_the_car_in_order_as_it_asks() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    let frames: Vec<Bytes> = (0..3u8).map(|index| annex_b(&[&[0x41, index]])).collect();
    for frame in &frames {
        assert_eq!(driven.command(picture(frame.clone(), false)), []);
    }

    for frame in &frames {
        driven.send(showing.video, Kind::Control, &pull());
        assert_eq!(driven.bodies(showing.video), std::slice::from_ref(frame));
    }
    // 缓存排空之后可再容纳同样多的帧。
    for frame in &frames {
        assert_eq!(driven.command(picture(frame.clone(), false)), []);
    }
}

#[test]
fn no_sequence_of_car_bytes_brings_the_machine_down() {
    let mut rng = Rng::new(91);
    for _ in 0..200 {
        let mut driven = Driven::new();
        let ports = [BUSINESS, BUSINESS, CONTROL, VIDEO];
        let mut conns = Vec::new();
        for _ in 0..50 {
            match rng.below(5) {
                0 if conns.len() < 6 => {
                    let port = ports[rng.below(ports.len() as u64) as usize];
                    driven.next += 1;
                    let conn = ConnId(driven.next);
                    let address = [CAR, BYSTANDER][rng.below(2) as usize];
                    driven.feed(Input::Below(accepted_from(address, port, conn)));
                    conns.push(conn);
                }
                1 if !conns.is_empty() => {
                    let conn = conns[rng.below(conns.len() as u64) as usize];
                    let len = rng.below(60) as usize;
                    driven.send_bytes(conn, &rng.bytes(len));
                }
                2 => {
                    let len = rng.below(20) as usize;
                    let data = rng.bytes(len);
                    let keyframe = rng.below(2) == 0;
                    driven.command(SinkRequest::Content(Content::Video(frame(
                        &data, keyframe, driven.now,
                    ))));
                }
                3 if !conns.is_empty() => {
                    let conn = conns[rng.below(conns.len() as u64) as usize];
                    driven.feed(Input::Below(Notice::Closed { conn }));
                }
                _ => {
                    driven.command(SinkRequest::Start(picture_plan()));
                }
            }
        }
    }
}

#[test]
fn the_car_can_report_it_has_no_touch() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    let body = Bytes::copy_from_slice(br#"{"HUID":"HU","supportScreenTouch":false}"#);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    driven.replies(c2p, Kind::Business);
    driven.send(c2p, Kind::Business, &Packet::new(0x0001_0010, body));
    driven.replies(c2p, Kind::Business);

    let control = driven.connect(CONTROL);
    let outputs = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(800, 480)),
    );
    let offered = offer(&outputs).unwrap();
    assert!(!offered.inputs.touch, "车机声明没有触控");
    driven.replies(control, Kind::Control);

    // 这样的车机仍发来触控时不向上层交付；按键不受影响。
    assert_eq!(driven.input(control, &finger(DOWN, 10, 10, 0)), []);
    assert_eq!(driven.input(control, &finger(UP, 10, 10, 0)), []);
    assert_eq!(driven.input(control, &key_press(0x414)).len(), 2);
}

#[test]
fn a_frame_survives_being_cut_across_several_deliveries() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"keyframe-data",
        true,
        driven.now,
    ))));

    // 车机的 0x72 分三段到达。
    let mut wire = BytesMut::new();
    business::encode(Kind::Control, &Packet::command(0x0072), &mut wire).unwrap();
    let bytes = wire.to_vec();
    driven.send_bytes(video, &bytes[..2]);
    assert!(driven.frames(video).is_empty());
    driven.send_bytes(video, &bytes[2..5]);
    let outputs = driven.send_bytes(video, &bytes[5..]);
    driven.drain();
    let _ = outputs;
    assert_eq!(
        driven.frames(video),
        vec![Bytes::from_static(b"keyframe-data")]
    );
}

/// 控制端口 `0x20` 的包体，按偏移手工构造：事件种类、横坐标、纵坐标、手指编号、键码，其后是八字节时间戳。
fn input_body(kind: u16, x: i16, y: i16, slot: u16, code: u16) -> Bytes {
    let mut body = Vec::new();
    body.extend(kind.to_le_bytes());
    body.extend(x.to_le_bytes());
    body.extend(y.to_le_bytes());
    body.extend(slot.to_le_bytes());
    body.extend(code.to_le_bytes());
    body.extend([0x78, 0x56, 0x34, 0x12, 0, 0, 0, 0]);
    Bytes::from(body)
}

const UP: u16 = 1;
const DOWN: u16 = 2;
const MOVE: u16 = 3;

/// 触控包中键码字段没有定义，填入一个无关的数。
fn finger(kind: u16, x: i16, y: i16, slot: u16) -> Packet {
    Packet::new(0x0020, input_body(kind, x, y, slot, 0xBEEF))
}

fn key_press(code: u16) -> Packet {
    Packet::new(0x0020, input_body(4, 0, 0, 0, code))
}

fn feedback(outputs: &[Out]) -> Vec<Feedback> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(SinkNotice::Feedback(feedback)) => Some(feedback.clone()),
            _ => None,
        })
        .collect()
}

fn touched(pointer: u8, phase: Phase, x: (u32, u32), y: (u32, u32)) -> Feedback {
    Feedback::Input(Entered::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio::of(x.0, x.1),
            y: Ratio::of(y.0, y.1),
        },
    }))
}

impl Driven {
    /// 车机在控制端口上发送一个输入包，返回手机向上层报告的回馈。对该种包手机不回复任何字节。
    fn input(&mut self, control: ConnId, packet: &Packet) -> Vec<Feedback> {
        let outputs = self.send(control, Kind::Control, packet);
        assert!(
            self.replies(control, Kind::Control).is_empty(),
            "触控与按键不应答"
        );
        assert!(
            outputs
                .iter()
                .all(|output| matches!(output, Output::Above(SinkNotice::Feedback(_)))),
            "只应当有回馈：{outputs:?}"
        );
        feedback(&outputs)
    }
}

#[test]
fn a_touch_is_placed_in_the_cars_view_with_the_margin_added_back() {
    let mut driven = Driven::new();
    // 屏区 1908×672，码流 1904×672：视图 1904×672，左右各留 2 像素。
    let (_c2p, _p2c, control) = driven.linked(1908, 672);

    let pressed = driven.input(control, &finger(DOWN, 474, 166, 0));

    assert_eq!(
        pressed,
        [touched(0, Phase::Began, (476, 1904), (166, 672))],
        "线上的横坐标已减去留边的 2"
    );
    let Feedback::Input(Entered::Touch(touch)) = &pressed[0] else {
        panic!("应当是触控");
    };
    assert_eq!(touch.point.x.on(1904), 476);
    assert_eq!(touch.point.y.on(672), 166);
}

#[test]
fn a_view_letterboxed_top_and_bottom_adds_the_margin_to_the_vertical_coordinate() {
    let mut driven = Driven::new();
    // 屏区 2016×756，码流 2016×752：视图 2016×752，上下各留 2 像素。
    let (_c2p, _p2c, control) = driven.linked(2016, 756);

    let pressed = driven.input(control, &finger(DOWN, 100, 50, 0));

    assert_eq!(pressed, [touched(0, Phase::Began, (100, 2016), (52, 752))]);
}

#[test]
fn negative_wire_coordinates_are_offset_before_being_clamped() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1908, 672);
    let column = |driven: &mut Driven, wire: i16, slot: u16| match driven
        .input(control, &finger(DOWN, wire, 0, slot))
        .as_slice()
    {
        [Feedback::Input(Entered::Touch(touch))] => touch.point.x.on(1904),
        other => panic!("应当是一次触控：{other:?}"),
    };

    // -2 加上留边 2 恰为第 0 列，-1 为第 1 列；加上之后仍为负值的才取左边缘。
    assert_eq!(column(&mut driven, -2, 0), 0);
    assert_eq!(column(&mut driven, -1, 1), 1);
    assert_eq!(column(&mut driven, 0, 2), 2);
    assert_eq!(column(&mut driven, -5, 3), 0);
    // 超出右边缘的取最后一列。
    assert_eq!(column(&mut driven, 5000, 4), 1903);
}

#[test]
fn a_finger_is_followed_from_press_to_lift_under_its_own_number() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);

    let events: Vec<Feedback> = [
        finger(DOWN, 10, 20, 0),
        finger(DOWN, 300, 200, 1),
        finger(MOVE, 310, 190, 1),
        finger(UP, 10, 20, 0),
        finger(UP, 310, 190, 1),
    ]
    .iter()
    .flat_map(|packet| driven.input(control, packet))
    .collect();

    assert_eq!(
        events,
        [
            touched(0, Phase::Began, (10, 1280), (20, 720)),
            touched(1, Phase::Began, (300, 1280), (200, 720)),
            touched(1, Phase::Moved, (310, 1280), (190, 720)),
            touched(0, Phase::Ended, (10, 1280), (20, 720)),
            touched(1, Phase::Ended, (310, 1280), (190, 720)),
        ]
    );
}

#[test]
fn a_move_or_a_lift_without_a_press_is_dropped() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);

    assert!(driven.input(control, &finger(MOVE, 5, 5, 0)).is_empty());
    assert!(driven.input(control, &finger(UP, 5, 5, 0)).is_empty());
    // 抬起之后到达的移动与又一次抬起，同样没有在先的按下。
    driven.input(control, &finger(DOWN, 5, 5, 0));
    assert_eq!(driven.input(control, &finger(UP, 5, 5, 0)).len(), 1);
    assert!(driven.input(control, &finger(MOVE, 6, 6, 0)).is_empty());
    assert!(driven.input(control, &finger(UP, 6, 6, 0)).is_empty());
}

#[test]
fn a_finger_number_out_of_range_or_an_unknown_kind_of_event_is_dropped() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);

    assert!(driven.input(control, &finger(DOWN, 5, 5, 10)).is_empty());
    assert!(driven
        .input(control, &finger(DOWN, 5, 5, 0xFFFF))
        .is_empty());
    assert_eq!(driven.input(control, &finger(DOWN, 5, 5, 9)).len(), 1);
    assert!(driven.input(control, &finger(0, 5, 5, 0)).is_empty());
    assert!(driven.input(control, &finger(5, 5, 5, 0)).is_empty());
    // 不足十字节的包。
    let short = Packet::new(0x0020, Bytes::from_static(&[2, 0, 5, 0, 5, 0, 0, 0, 0]));
    assert!(driven.input(control, &short).is_empty());
}

#[test]
fn a_touch_before_the_size_is_negotiated_cannot_be_placed_and_is_dropped() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    driven.replies(c2p, Kind::Business);
    let control = driven.connect(CONTROL);

    assert!(driven.input(control, &finger(DOWN, 5, 5, 0)).is_empty());
    assert!(driven.input(control, &finger(UP, 5, 5, 0)).is_empty());
}

#[test]
fn a_new_control_connection_lets_go_of_the_fingers_still_down() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, old) = driven.linked(1280, 720);
    driven.input(old, &finger(DOWN, 300, 200, 1));
    driven.input(old, &finger(DOWN, 10, 20, 0));
    driven.input(old, &finger(MOVE, 310, 190, 1));

    driven.next += 1;
    let new = ConnId(driven.next);
    let outputs = driven.feed(Input::Below(accepted(CONTROL, new)));

    // 按手指编号的顺序放开，位置为各自最后报告的位置；然后才关闭先前的连接。
    assert_eq!(
        outputs,
        [
            Output::Above(SinkNotice::Feedback(touched(
                0,
                Phase::Cancelled,
                (10, 1280),
                (20, 720)
            ))),
            Output::Above(SinkNotice::Feedback(touched(
                1,
                Phase::Cancelled,
                (310, 1280),
                (190, 720)
            ))),
            Output::Below(Request::Close { conn: old }),
        ]
    );
    // 在车机一侧这两根手指仍处于按下状态：抬起之前它们的移动与抬起不向上层交付。
    assert!(driven.input(new, &finger(MOVE, 320, 180, 1)).is_empty());
    assert!(driven.input(new, &finger(UP, 320, 180, 1)).is_empty());
    assert!(driven.input(new, &finger(MOVE, 11, 21, 0)).is_empty());
    // 已抬起的手指，此后的移动仍然没有在先的按下；重新按下才视为新的一次。
    assert!(driven.input(new, &finger(MOVE, 321, 181, 1)).is_empty());
    assert_eq!(
        driven.input(new, &finger(DOWN, 322, 182, 1)),
        [touched(1, Phase::Began, (322, 1280), (182, 720))]
    );
    // 未抬起即重新按下的手指同样视为新的一次。
    assert_eq!(
        driven.input(new, &finger(DOWN, 12, 22, 0)),
        [touched(0, Phase::Began, (12, 1280), (22, 720))]
    );
    assert_eq!(
        driven.input(new, &finger(UP, 12, 22, 0)),
        [touched(0, Phase::Ended, (12, 1280), (22, 720))]
    );
}

#[test]
fn a_changed_view_lets_go_of_the_fingers_still_down_and_an_unchanged_one_does_not() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1908, 672);
    driven.input(control, &finger(DOWN, 100, 100, 0));

    // 相同的配置再次到达：视图未变，手指仍视为按下。
    let same = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1908, 672)),
    );
    assert!(feedback(&same).is_empty(), "{same:?}");
    driven.replies(control, Kind::Control);
    assert_eq!(driven.input(control, &finger(MOVE, 101, 101, 0)).len(), 1);

    // 屏区相差几个像素，码流尺寸未变（均为 1904×672），视图的留边却发生变化：放开。
    let shifted = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1906, 672)),
    );
    assert_eq!(
        feedback(&shifted),
        [touched(0, Phase::Cancelled, (103, 1904), (101, 672))]
    );
    assert!(offer(&shifted).is_none(), "码流尺寸未变，不重新报告能力");
    driven.replies(control, Kind::Control);
    assert!(driven.input(control, &finger(MOVE, 102, 102, 0)).is_empty());
    // 此后按新的留边（1）换算。
    driven.input(control, &finger(UP, 102, 102, 0));
    assert_eq!(
        driven.input(control, &finger(DOWN, 50, 60, 0)),
        [touched(0, Phase::Began, (51, 1904), (60, 672))]
    );
}

#[test]
fn a_key_from_the_car_is_reported_as_a_press_and_a_release() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, control) = driven.linked(1280, 720);
    let pressed_then_released =
        |key| [true, false].map(|pressed| Feedback::Input(Entered::Key { key, pressed }));

    assert_eq!(
        driven.input(control, &key_press(0x414)),
        pressed_then_released(Key::Back)
    );
    assert_eq!(
        driven.input(control, &key_press(0x412)),
        pressed_then_released(Key::Home)
    );
    assert_eq!(
        driven.input(control, &key_press(0x429)),
        pressed_then_released(Key::Right)
    );
    // 无法识别的键码、模型中没有的键：丢弃。
    assert!(driven.input(control, &key_press(0x999)).is_empty());
    assert!(driven.input(control, &key_press(0x425)).is_empty());
    assert!(driven.input(control, &key_press(0x41A)).is_empty());
    // 按键不占用手指：按键之后触控不受影响。
    assert_eq!(driven.input(control, &finger(DOWN, 1, 1, 0)).len(), 1);
}

#[test]
fn keys_are_reported_even_before_the_size_is_negotiated() {
    let mut driven = Driven::new();
    let control = driven.connect(CONTROL);

    assert_eq!(driven.input(control, &key_press(0x414)).len(), 2);
}

#[test]
fn no_sequence_of_touches_leaves_a_finger_both_down_and_let_go() {
    let mut rng = Rng::new(404);
    for _ in 0..200 {
        let mut driven = Driven::new();
        let (_c2p, _p2c, mut control) = driven.linked(1908, 672);
        let mut down = [false; 10];
        for _ in 0..120 {
            match rng.below(10) {
                0 => {
                    driven.next += 1;
                    control = ConnId(driven.next);
                    driven.feed(Input::Below(accepted(CONTROL, control)));
                    down = [false; 10];
                }
                1 => {
                    let width = 1900 + rng.below(12) as u32;
                    driven.send(
                        control,
                        Kind::Control,
                        &Packet::new(0x0010, capture_body(width, 672)),
                    );
                    driven.replies(control, Kind::Control);
                    // 视图可能已变也可能未变，此处不跟踪：以下只核对「向上层报告的事件自洽」。
                    down = [false; 10];
                    for slot in 0..10u16 {
                        driven.input(control, &finger(UP, 0, 0, slot));
                    }
                }
                _ => {
                    let slot = rng.below(11) as u16;
                    let kind = 1 + rng.below(3) as u16;
                    let x = rng.below(2100) as i16 - 50;
                    let y = rng.below(760) as i16 - 40;
                    for event in driven.input(control, &finger(kind, x, y, slot)) {
                        let Feedback::Input(Entered::Touch(touch)) = event else {
                            panic!("应当只有触控");
                        };
                        let held = &mut down[usize::from(touch.pointer)];
                        match touch.phase {
                            Phase::Began => *held = true,
                            Phase::Moved => assert!(*held, "未经按下即移动"),
                            Phase::Ended | Phase::Cancelled => {
                                assert!(*held, "未经按下即抬起");
                                *held = false;
                            }
                        }
                    }
                }
            }
        }
    }
}

const CD: Format = Format {
    sample_rate: 44100,
    channels: 2,
};

fn sound(lane: Lane, data: &'static [u8]) -> SinkRequest {
    SinkRequest::Content(Content::Audio(AudioFrame {
        lane,
        data: Bytes::from_static(data),
        received: Instant::ORIGIN,
    }))
}

fn sound_start(lane: Lane) -> SinkRequest {
    SinkRequest::Content(Content::AudioStart { lane, format: CD })
}

fn declared(track: Track) -> Packet {
    Packet::new(
        p2c::AUDIO_START,
        Start {
            track,
            sample_rate: CD.sample_rate,
            channels: CD.channels,
            format: FORMAT_S16LE,
        }
        .encode(),
    )
}

#[test]
fn sound_goes_out_on_the_downlink_as_start_data_and_stop() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    driven.command(SinkRequest::Start(picture_plan()));

    for command in [
        sound_start(Lane::Media),
        sound(Lane::Media, b"one"),
        sound(Lane::Media, b"two"),
        SinkRequest::Content(Content::AudioStop { lane: Lane::Media }),
    ] {
        assert!(driven.command(command).is_empty(), "声音不产生其他动作");
    }

    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [
            declared(Track::Music),
            Packet::new(data_command(Track::Music), Bytes::from_static(b"one")),
            Packet::new(data_command(Track::Music), Bytes::from_static(b"two")),
            Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music)),
        ]
    );
    assert!(driven.replies(c2p, Kind::Business).is_empty());
    assert!(driven.replies(control, Kind::Control).is_empty());
}

#[test]
fn sound_that_cannot_go_out_waits_only_up_to_the_backlog() {
    assert_eq!(Settings::default().sound_backlog, 50);
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));

    // 下行通道始终无法发送，其他连接正常被拉取。
    for piece in [&b"1"[..], b"2", b"3", b"4", b"5", b"6"] {
        driven.command(sound(Lane::Media, piece));
        assert!(driven.replies(c2p, Kind::Business).is_empty());
        assert!(driven.replies(control, Kind::Control).is_empty());
    }

    // 设定中至多排队四包：最早的两包被丢弃，声明保留。
    let sent: Vec<Bytes> = driven
        .replies(p2c, Kind::Business)
        .into_iter()
        .map(|packet| packet.body)
        .collect();
    assert_eq!(
        sent,
        [
            declared(Track::Music).body,
            Bytes::from_static(b"3"),
            Bytes::from_static(b"4"),
            Bytes::from_static(b"5"),
            Bytes::from_static(b"6"),
        ]
    );
}

#[test]
fn a_slow_downlink_is_handed_sound_only_as_fast_as_it_sends() {
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    for piece in [&b"1"[..], b"2", b"3", b"4"] {
        driven.command(sound(Lane::Media, piece));
    }

    // 下行通道本次只能发出一个字节：交出的只有排在最前的声明。
    let mut sent = Segments::new();
    driven
        .sink
        .poll_transmit(driven.now, p2c, 1, &mut sent, &mut Top);
    assert_eq!(sent.bytes(), 1);
    driven.drain();
    // 其间又到达四包：先前的四包仍在排队，被新到的取代。
    for piece in [&b"5"[..], b"6", b"7", b"8"] {
        driven.command(sound(Lane::Media, piece));
    }
    driven
        .sink
        .poll_transmit(driven.now, p2c, 1 << 20, &mut sent, &mut Top);
    driven.drain();

    let mut decoder = business::Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&sent.parts().concat()[..]));
    let bodies: Vec<Bytes> = std::iter::from_fn(|| decoder.poll().expect("各包均合乎格式"))
        .map(|packet| packet.body)
        .collect();
    assert_eq!(
        bodies,
        [
            declared(Track::Music).body,
            Bytes::from_static(b"5"),
            Bytes::from_static(b"6"),
            Bytes::from_static(b"7"),
            Bytes::from_static(b"8"),
        ]
    );
}

#[test]
fn a_new_plan_stops_what_was_playing_and_drops_the_sound_still_waiting() {
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    driven.command(sound(Lane::Media, b"old"));

    driven.command(SinkRequest::Start(picture_plan()));
    driven.command(sound(Lane::Media, b"not started again yet"));

    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [
            declared(Track::Music),
            Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music)),
        ]
    );
}

#[test]
fn sound_left_over_when_the_car_starts_again_is_not_carried_into_the_new_projection() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    driven.command(sound(Lane::Media, b"left over"));

    driven.feed(Input::Below(Notice::Closed { conn: c2p }));
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound(Lane::Media, b"before the start"));

    assert!(driven.replies(p2c, Kind::Business).is_empty());
}

#[test]
fn what_the_car_answers_on_the_downlink_is_not_answered_back() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);

    for receipt in [p2c::AUDIO_START + 1, p2c::AUDIO_STOP + 1, sys::UNSUPPORT] {
        let outputs = driven.send(p2c, Kind::Business, &Packet::command(receipt));
        assert!(outputs.is_empty(), "{receipt:#x}：{outputs:?}");
    }

    assert!(driven.replies(p2c, Kind::Business).is_empty());
    assert!(driven.replies(c2p, Kind::Business).is_empty());
    assert!(driven.replies(control, Kind::Control).is_empty());
}

#[test]
fn sound_is_pulled_only_through_the_downlink() {
    let mut driven = Driven::new();
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(sound_start(Lane::Media));

    for other in [c2p, control, video] {
        let mut out = Segments::new();
        driven
            .sink
            .poll_transmit(driven.now, other, 1 << 20, &mut out, &mut Top);
        assert!(out.is_empty(), "{other:?}");
    }
    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [declared(Track::Music)]
    );
}

#[test]
fn however_sound_starts_stops_and_piles_up_the_machine_stays_sound() {
    let mut rng = Rng::new(31);
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    for _ in 0..2000 {
        let lane = Lane::ALL[rng.below(4) as usize];
        let command = match rng.below(8) {
            0 => sound_start(lane),
            1 => SinkRequest::Content(Content::AudioStop { lane }),
            2 => SinkRequest::Start(picture_plan()),
            _ => sound(lane, b"pcm"),
        };
        driven.command(command);
        if rng.below(50) == 0 {
            driven.replies(p2c, Kind::Business);
        }
    }
}

fn status(change: Focus) -> Packet {
    Packet::new(c2p::CAR_STATUS, focus_body(change))
}

fn output(lane: Lane, available: bool) -> Out {
    Output::Above(SinkNotice::Feedback(Feedback::AudioOutput {
        lane,
        available,
    }))
}

#[test]
fn the_cars_status_is_acknowledged_whatever_it_says() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);
    let bodies: [&'static [u8]; 4] = [
        br#"{"audioFocusChange": 4147}"#,
        br#"{"bluetooth":4128}"#,
        b"not json",
        b"",
    ];

    for body in bodies {
        let ask = Packet {
            command: c2p::CAR_STATUS,
            body: Bytes::from_static(body),
            extra: 0x55,
        };
        driven.send(c2p, Kind::Business, &ask);
        let reply = driven.one_reply(c2p, Kind::Business);
        assert_eq!(reply.command, c2p::CAR_STATUS + 1);
        assert_eq!(reply.extra, 0x55);
        assert!(reply.body.is_empty());
    }
}

#[test]
fn when_the_car_turns_to_another_source_the_lane_on_the_music_track_falls_silent() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [declared(Track::Music)]
    );
    driven.command(sound(Lane::Media, b"waiting"));

    let outputs = driven.send(c2p, Kind::Business, &status(Focus::LostPermanently));

    assert_eq!(outputs, [output(Lane::Media, false)]);
    driven.command(sound(Lane::Media, b"after"));
    assert!(
        driven.replies(p2c, Kind::Business).is_empty(),
        "排队的被丢弃，后到的不发送，也不要求车机停止"
    );
}

#[test]
fn a_short_loss_of_focus_or_being_ducked_changes_nothing() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));

    for change in [Focus::LostTransiently, Focus::Ducked, Focus::Gained] {
        let outputs = driven.send(c2p, Kind::Business, &status(change));
        assert!(outputs.is_empty(), "{change:?}：{outputs:?}");
    }

    driven.command(sound(Lane::Media, b"goes on"));
    assert_eq!(driven.replies(p2c, Kind::Business).len(), 2);
}

#[test]
fn focus_coming_back_is_reported_once_and_the_lane_waits_to_be_started_again() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    driven.replies(p2c, Kind::Business);
    driven.send(c2p, Kind::Business, &status(Focus::LostPermanently));

    // 车机的其他音源自身被打断或被压低：与手机的该路声音无关。
    for change in [
        Focus::LostTransiently,
        Focus::Ducked,
        Focus::LostPermanently,
    ] {
        let outputs = driven.send(c2p, Kind::Business, &status(change));
        assert!(outputs.is_empty(), "{change:?}：{outputs:?}");
    }
    let outputs = driven.send(c2p, Kind::Business, &status(Focus::Gained));
    assert_eq!(outputs, [output(Lane::Media, true)]);
    let again = driven.send(c2p, Kind::Business, &status(Focus::Gained));
    assert!(again.is_empty(), "只报告一次：{again:?}");

    driven.command(sound(Lane::Media, b"not started yet"));
    assert!(driven.replies(p2c, Kind::Business).is_empty());
}

#[test]
fn starting_on_the_music_track_again_takes_the_cars_sound_back() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    driven.replies(p2c, Kind::Business);
    driven.send(c2p, Kind::Business, &status(Focus::LostPermanently));

    // 播报不使用音乐音轨：它开始不视为收回声音。
    assert!(driven.command(sound_start(Lane::Guidance)).is_empty());
    // 语音助手使用音乐音轨：它开始时即视为收回声音。
    let outputs = driven.command(sound_start(Lane::Voice));

    assert_eq!(outputs, [output(Lane::Media, true)]);
    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [declared(Track::Prompt), declared(Track::Music)]
    );
    assert!(
        driven.command(sound_start(Lane::Media)).is_empty(),
        "不再次报告"
    );
}

#[test]
fn losing_focus_with_nothing_on_the_music_track_reports_nothing_and_spares_the_prompts() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Guidance));

    let outputs = driven.send(c2p, Kind::Business, &status(Focus::LostPermanently));
    assert!(outputs.is_empty(), "{outputs:?}");
    let outputs = driven.send(c2p, Kind::Business, &status(Focus::Gained));
    assert!(outputs.is_empty(), "{outputs:?}");

    driven.command(sound(Lane::Guidance, b"turn"));
    assert_eq!(driven.replies(p2c, Kind::Business).len(), 2);
}

const MS: Duration = Duration::from_millis(1);

/// 画面在显示的一次投屏的四条连接。
struct Showing {
    c2p: ConnId,
    p2c: ConnId,
    control: ConnId,
    video: ConnId,
}

impl Driven {
    /// 时间推进 `by`，途中在状态机要求唤醒的各个时刻逐一唤醒。返回途中的动作及其时刻。
    fn advance(&mut self, by: Duration) -> Vec<(Instant, Out)> {
        let target = self.now + by;
        let mut seen = Vec::new();
        for _ in 0..1000 {
            match self.sink.next_wake().filter(|wake| *wake <= target) {
                Some(wake) => {
                    self.now = self.now.max(wake);
                    let now = self.now;
                    seen.extend(self.feed(Input::Tick).into_iter().map(|out| (now, out)));
                }
                None => {
                    self.now = target;
                    return seen;
                }
            }
        }
        panic!("状态机一直要求在同一时刻唤醒");
    }

    /// 四条连接均已建立并协商出尺寸，会话已下达计划并给出参数集。
    fn showing(&mut self) -> Showing {
        let (c2p, p2c, control) = self.linked(1280, 720);
        let video = self.connect(VIDEO);
        self.command(SinkRequest::Start(picture_plan()));
        self.command(SinkRequest::Content(Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: sets(b"PS"),
        })));
        Showing {
            c2p,
            p2c,
            control,
            video,
        }
    }

    /// 车机在一个端口上建立连接，返回连接编号与由此产生的动作。
    fn accept(&mut self, port: u16) -> (ConnId, Vec<Out>) {
        self.next += 1;
        let conn = ConnId(self.next);
        let outputs = self.feed(Input::Below(accepted(port, conn)));
        (conn, outputs)
    }

    /// 车机重新建立控制连接，按原来的尺寸重新协商，再重新建立视频连接。返回新的两条连接，
    /// 以及整个过程产生的动作。
    fn returns(&mut self) -> (ConnId, ConnId, Vec<Out>) {
        let (control, mut outputs) = self.accept(CONTROL);
        outputs.extend(self.send(
            control,
            Kind::Control,
            &Packet::new(0x0010, capture_body(1280, 720)),
        ));
        assert_eq!(self.one_reply(control, Kind::Control).command, 0x0011);
        let (video, more) = self.accept(VIDEO);
        outputs.extend(more);
        (control, video, outputs)
    }

    fn gone(&mut self, conn: ConnId) -> Vec<Out> {
        self.feed(Input::Below(Notice::Closed { conn }))
    }

    /// 时间推进 `span`，其间车机每三秒在请求通道上发送一次心跳。返回途中的动作。
    fn idles(&mut self, c2p: ConnId, span: Duration) -> Vec<Out> {
        let until = self.now + span;
        let mut seen = Vec::new();
        while self.now < until {
            let step = Duration::from_secs(3).min(until.saturating_duration_since(self.now));
            seen.extend(self.advance(step).into_iter().map(|(_, out)| out));
            seen.extend(self.send(c2p, Kind::Business, &Packet::command(0x7000_0000)));
            assert_eq!(self.one_reply(c2p, Kind::Business).command, 0x7000_0001);
        }
        seen
    }

    fn picture(&mut self, data: &'static [u8], keyframe: bool) -> Vec<Out> {
        let now = self.now;
        self.command(SinkRequest::Content(Content::Video(frame(
            data, keyframe, now,
        ))))
    }

    fn pull(&mut self, video: ConnId) -> Vec<Bytes> {
        self.send(video, Kind::Control, &Packet::command(0x0072));
        self.frames(video)
    }

    /// 车机在请求通道上报告前后台状态，返回由此产生的动作。其中须有回执。
    fn says(&mut self, c2p: ConnId, run: Run) -> Vec<Out> {
        let outputs = self.send(
            c2p,
            Kind::Business,
            &Packet::new(c2p::CAR_STATUS, run_body(run)),
        );
        assert_eq!(
            self.one_reply(c2p, Kind::Business).command,
            c2p::CAR_STATUS + 1
        );
        outputs
    }
}

fn presence(presence: Presence) -> Out {
    Output::Above(SinkNotice::Feedback(Feedback::Presence(presence)))
}

fn keyframe_needed() -> Out {
    Output::Above(SinkNotice::Feedback(Feedback::KeyframeNeeded))
}

#[test]
fn the_picture_limits_are_fixed() {
    assert_eq!(PICTURE_RETURN_LIMIT, Duration::from_secs(10));
    assert_eq!(PICTURE_HIDDEN_AFTER, Duration::from_millis(1500));
}

#[test]
fn the_picture_connections_closing_keeps_the_projection_and_the_sound_going() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.command(sound_start(Lane::Media));

    // 车机切换到其他界面：先关闭视频连接，再关闭控制连接。
    assert!(driven.gone(on.video).is_empty());
    assert!(driven.gone(on.control).is_empty());

    driven.command(sound(Lane::Media, b"song"));
    assert_eq!(driven.replies(on.p2c, Kind::Business).len(), 2);
    driven.send(on.c2p, Kind::Business, &Packet::command(0x7000_0000));
    assert_eq!(
        driven.one_reply(on.c2p, Kind::Business).command,
        0x7000_0001
    );
}

#[test]
fn pictures_given_while_the_car_shows_none_are_not_kept_for_its_return() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.picture(b"before", true);
    driven.gone(on.video);

    driven.picture(b"while away", true);
    let (_control, video, _) = driven.returns();

    assert!(
        driven.pull(video).is_empty(),
        "先前的帧与其间到达的帧均已不在"
    );
}

#[test]
fn the_car_bringing_its_picture_back_at_once_resumes_from_a_keyframe_asked_of_the_source() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.video);
    driven.gone(on.control);

    let (_control, video, outputs) = driven.returns();

    // 很快恢复：只请求一个关键帧，不报告画面不再显示与重新显示。尺寸未变，不重新报告能力。
    assert_eq!(outputs, [keyframe_needed()]);
    assert_eq!(
        driven.sink.next_wake(),
        Some(driven.now + SILENCE_LIMIT),
        "画面通路没有待处理的事项"
    );
    driven.picture(b"delta", false);
    assert!(driven.pull(video).is_empty(), "关键帧之前的帧不发送");
    driven.picture(b"key", true);
    assert_eq!(driven.frames(video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn a_picture_gone_for_more_than_a_moment_is_reported_hidden_and_shown_on_its_return() {
    let mut driven = Driven::new();
    let on = driven.showing();
    let since = driven.now;
    driven.gone(on.video);
    assert_eq!(driven.sink.next_wake(), Some(since + PICTURE_HIDDEN_AFTER));

    assert_eq!(driven.advance(PICTURE_HIDDEN_AFTER - MS), []);
    assert_eq!(
        driven.advance(MS),
        [(since + PICTURE_HIDDEN_AFTER, presence(Presence::Hidden))]
    );
    assert_eq!(driven.sink.next_wake(), Some(since + PICTURE_RETURN_LIMIT));
    // 另一条随后也被关闭：不重复报告，时限按第一条起算。
    assert!(driven.gone(on.control).is_empty());
    assert_eq!(driven.sink.next_wake(), Some(since + PICTURE_RETURN_LIMIT));

    let (_control, _video, outputs) = driven.returns();
    assert_eq!(outputs, [presence(Presence::Shown), keyframe_needed()]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + SILENCE_LIMIT));
}

#[test]
fn a_picture_that_does_not_come_back_in_time_ends_the_projection_as_a_timeout() {
    let mut driven = Driven::new();
    let on = driven.showing();
    let since = driven.now;
    driven.gone(on.control);

    let before: Vec<Out> = driven
        .advance(PICTURE_RETURN_LIMIT - MS)
        .into_iter()
        .map(|(_, out)| out)
        .collect();
    assert_eq!(before, [presence(Presence::Hidden)]);

    let at_the_limit = driven.advance(MS);
    let outputs: Vec<Out> = at_the_limit.iter().map(|(_, out)| out.clone()).collect();
    assert!(at_the_limit
        .iter()
        .all(|(at, _)| *at == since + PICTURE_RETURN_LIMIT));
    assert_eq!(closed(&outputs), [on.c2p, on.p2c, on.video]);
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn a_car_that_says_it_went_to_the_background_is_waited_for_as_long_as_it_takes() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.video);
    driven.gone(on.control);

    // 关闭连接之后约半秒，车机声明应用处于后台。
    driven.advance(MS * 500);
    assert_eq!(
        driven.says(on.c2p, Run::Background),
        [presence(Presence::Hidden)]
    );
    assert_eq!(
        driven.sink.next_wake(),
        Some(driven.now + AWAY_SILENCE_LIMIT),
        "画面何时恢复不设时限，只以车机是否仍有数据到达为准"
    );
    assert_eq!(driven.idles(on.c2p, Duration::from_secs(3600)), []);
    assert!(
        driven.says(on.c2p, Run::Background).is_empty(),
        "重复声明时不再报告"
    );

    // 回到投屏页面：先声明处于前台，再重新建立两条连接。
    assert!(driven.says(on.c2p, Run::Foreground).is_empty());
    let (_control, video, outputs) = driven.returns();
    assert_eq!(outputs, [presence(Presence::Shown), keyframe_needed()]);
    driven.picture(b"key", true);
    assert_eq!(driven.pull(video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn a_car_that_says_it_is_back_must_bring_its_picture_back_in_time() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.video);
    driven.gone(on.control);
    driven.says(on.c2p, Run::Background);
    driven.idles(on.c2p, Duration::from_secs(600));

    let said = driven.now;
    driven.says(on.c2p, Run::Foreground);
    assert_eq!(driven.sink.next_wake(), Some(said + PICTURE_RETURN_LIMIT));
    driven.advance(Duration::from_secs(3));
    assert!(driven.says(on.c2p, Run::Foreground).is_empty());
    assert_eq!(
        driven.sink.next_wake(),
        Some(said + PICTURE_RETURN_LIMIT),
        "重复声明时时限不重新计算"
    );

    assert_eq!(
        driven.advance(PICTURE_RETURN_LIMIT - Duration::from_secs(3) - MS),
        []
    );
    let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();
    assert_eq!(closed(&outputs), [on.c2p, on.p2c]);
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
}

#[test]
fn a_car_saying_it_is_back_right_after_closing_gets_a_fresh_limit() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.video);
    driven.advance(Duration::from_secs(9));

    // 尚未收到「处于后台」，车机先声明处于前台：切换到其他界面之后立即切回。
    let said = driven.now;
    assert!(driven.says(on.c2p, Run::Foreground).is_empty());

    assert_eq!(driven.sink.next_wake(), Some(said + PICTURE_RETURN_LIMIT));
}

#[test]
fn a_car_in_the_background_with_its_connections_still_up_is_sent_no_pictures_until_it_is_back() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.picture(b"old", true);

    assert_eq!(
        driven.says(on.c2p, Run::Background),
        [presence(Presence::Hidden)]
    );
    driven.picture(b"unseen", true);
    assert!(
        driven.pull(on.video).is_empty(),
        "已缓存的帧作废，其间到达的不接收"
    );

    // 两条连接均保持：声明回到前台，立即继续发送。车机先前请求的一帧尚未发送。
    assert_eq!(
        driven.says(on.c2p, Run::Foreground),
        [presence(Presence::Shown), keyframe_needed()]
    );
    driven.picture(b"key", true);
    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn saying_it_is_in_the_foreground_while_the_picture_shows_changes_nothing() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.picture(b"key", true);

    assert!(driven.says(on.c2p, Run::Foreground).is_empty());

    assert_eq!(driven.pull(on.video), [Bytes::from_static(b"PSkey")]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + SILENCE_LIMIT));
}

#[test]
fn a_finger_still_down_is_let_go_when_the_picture_goes() {
    for goes_by_word in [false, true] {
        let mut driven = Driven::new();
        let on = driven.showing();
        driven.input(on.control, &finger(DOWN, 100, 100, 0));

        let outputs = if goes_by_word {
            driven.says(on.c2p, Run::Background)
        } else {
            driven.gone(on.video)
        };

        let cancelled: Vec<Feedback> = feedback(&outputs)
            .into_iter()
            .filter(|feedback| matches!(feedback, Feedback::Input(_)))
            .collect();
        assert!(
            matches!(
                cancelled.as_slice(),
                [Feedback::Input(Entered::Touch(Touch {
                    pointer: 0,
                    phase: Phase::Cancelled,
                    ..
                }))]
            ),
            "{outputs:?}"
        );
    }
}

#[test]
fn a_frame_still_owed_on_a_video_connection_that_stayed_is_served_once_the_control_connection_is_back(
) {
    let mut driven = Driven::new();
    let on = driven.showing();
    assert!(driven.pull(on.video).is_empty(), "车机已请求，尚无可用的帧");
    driven.gone(on.control);

    // 只有控制连接断开后重新建立：视频连接始终保持，车机在其上等待该帧。
    let (_control, outputs) = driven.accept(CONTROL);
    assert_eq!(outputs, [keyframe_needed()]);

    driven.picture(b"key", true);
    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn a_new_video_connection_in_place_of_one_still_open_starts_from_a_keyframe_and_owes_nothing() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.picture(b"old", true);
    driven.send(on.video, Kind::Control, &Packet::command(0x0072));
    driven.send(on.video, Kind::Control, &Packet::command(0x0072));
    driven.frames(on.video);

    let (video, outputs) = driven.accept(VIDEO);

    assert_eq!(
        outputs,
        [
            keyframe_needed(),
            Output::Below(Request::Close { conn: on.video })
        ]
    );
    // 先前连接上尚未发送的一帧不延续到新连接：新连接上请求之后才发送。
    driven.picture(b"key", true);
    assert!(driven.frames(video).is_empty());
    assert_eq!(driven.pull(video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn a_new_video_connection_while_the_control_connection_is_gone_asks_for_nothing_yet() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.control);

    let (_video, outputs) = driven.accept(VIDEO);

    // 画面尚未恢复（控制连接仍断开）：只关闭先前的连接，关键帧在两条连接均建立之后再请求。
    assert_eq!(outputs, [Output::Below(Request::Close { conn: on.video })]);
    let (_control, outputs) = driven.accept(CONTROL);
    assert_eq!(outputs, [keyframe_needed()]);
}

#[test]
fn a_video_connection_that_closes_takes_what_was_owed_on_it_with_it() {
    let mut driven = Driven::new();
    let on = driven.showing();
    assert!(driven.pull(on.video).is_empty());
    driven.gone(on.video);

    let (video, _) = driven.accept(VIDEO);
    driven.picture(b"key", true);

    assert!(driven.frames(video).is_empty(), "新连接上车机尚未请求");
    assert_eq!(driven.pull(video), [Bytes::from_static(b"PSkey")]);
}

#[test]
fn whatever_the_car_does_with_its_picture_connections_the_machine_stays_sound() {
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::new();
        let on = driven.showing();
        let (mut control, mut video) = (Some(on.control), Some(on.video));
        for _ in 0..200 {
            if !ended(&driven.drain()).is_empty() {
                break;
            }
            let outputs = match rng.below(9) {
                0 => video
                    .take()
                    .map(|conn| driven.gone(conn))
                    .unwrap_or_default(),
                1 => control
                    .take()
                    .map(|conn| driven.gone(conn))
                    .unwrap_or_default(),
                2 => {
                    let (conn, outputs) = driven.accept(VIDEO);
                    video = Some(conn);
                    outputs
                }
                3 => {
                    let (conn, outputs) = driven.accept(CONTROL);
                    control = Some(conn);
                    outputs
                }
                4 => driven.says(on.c2p, Run::Background),
                5 => driven.says(on.c2p, Run::Foreground),
                6 => driven.picture(b"frame", rng.below(3) == 0),
                7 => match video {
                    Some(conn) => driven.send(conn, Kind::Control, &Packet::command(0x0072)),
                    None => Vec::new(),
                },
                _ => driven
                    .advance(MS * rng.below(4000) as u32)
                    .into_iter()
                    .map(|(_, out)| out)
                    .collect(),
            };
            if !ended(&outputs).is_empty() {
                break;
            }
        }
    }
}

#[test]
fn by_default_sound_is_cushioned_by_the_clock_the_downlink_is_pulled_at() {
    assert_eq!(Settings::default().cushion, Some(Cushion::STANDARD));
    let mut driven = Driven {
        sink: Strict::new(Sink::new(Settings::default())),
        now: Instant::ORIGIN,
        next: 0,
    };
    driven.drain();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    // 44100 赫兹双声道，每段 20 毫秒。
    let piece = Bytes::from(vec![1u8; 3528]);
    let mut silent = Vec::new();
    for _ in 0..100 {
        let now = driven.now;
        driven.command(SinkRequest::Content(Content::Audio(AudioFrame {
            lane: Lane::Media,
            data: piece.clone(),
            received: now,
        })));
        let sent = driven.replies(p2c, Kind::Business);
        let silence: usize = sent
            .iter()
            .filter(|packet| packet.command == data_command(Track::Music))
            .filter(|packet| packet.body.iter().all(|byte| *byte == 0))
            .map(|packet| packet.body.len())
            .sum();
        silent.push(silence);
        driven.now = driven.now + MS * 20;
    }

    // 第一段之前垫入 625 毫秒，此后声音按实时到达、下行通道按实时拉取，不再垫入。
    assert_eq!(silent[0], 27562 * 4);
    assert!(silent[1..].iter().all(|bytes| *bytes == 0), "{silent:?}");

    // 静默三秒之后再次出声：车机的缓存早已耗尽，重新按起播的时长垫入。
    driven.now = driven.now + Duration::from_secs(3);
    let now = driven.now;
    driven.command(SinkRequest::Content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: piece,
        received: now,
    })));
    let again: usize = driven
        .replies(p2c, Kind::Business)
        .iter()
        .filter(|packet| packet.body.iter().all(|byte| *byte == 0))
        .map(|packet| packet.body.len())
        .sum();
    assert_eq!(again, 27562 * 4);
}

const WIDEBAND: Format = Format {
    sample_rate: 16000,
    channels: 1,
};

fn open(format: Format) -> SinkRequest {
    SinkRequest::Content(Content::MicrophoneOpen { format })
}

fn close() -> SinkRequest {
    SinkRequest::Content(Content::MicrophoneClose)
}

fn recorded(data: &'static [u8]) -> Packet {
    Packet::new(c2p::CAR_RECORD_DATA, Bytes::from_static(data))
}

impl Driven {
    /// 车机在请求通道上发来一包录到的声音。返回向上层交付的麦克风声音；其中须有回执。
    fn records(&mut self, c2p: ConnId, data: &'static [u8]) -> Vec<MicrophoneAudio> {
        let outputs = self.send(c2p, Kind::Business, &recorded(data));
        let reply = self.one_reply(c2p, Kind::Business);
        assert_eq!(reply.command, c2p::AUDIO_DATA_REPLY);
        assert!(reply.body.is_empty());
        feedback(&outputs)
            .into_iter()
            .map(|feedback| match feedback {
                Feedback::Microphone(audio) => audio,
                other => panic!("只应当有麦克风的声音：{other:?}"),
            })
            .collect()
    }
}

#[test]
fn the_cars_microphone_is_asked_to_record_and_what_it_records_is_passed_up() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);

    assert!(driven.command(open(WIDEBAND)).is_empty());
    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [Packet::new(
            p2c::CAR_RECORD_START,
            Bytes::from_static(br#"{"channel":1,"format":3,"sampleRate":16000}"#)
        )]
    );

    driven.now = driven.now + MS * 30;
    assert_eq!(
        driven.records(c2p, b"speech"),
        [MicrophoneAudio {
            data: Bytes::from_static(b"speech"),
            received: driven.now,
        }]
    );

    assert!(driven.command(close()).is_empty());
    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [Packet::command(p2c::CAR_RECORD_STOP)]
    );
}

#[test]
fn what_the_car_records_while_not_asked_is_acknowledged_and_goes_no_further() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);

    assert!(driven.records(c2p, b"unasked").is_empty());

    driven.command(open(WIDEBAND));
    driven.command(close());
    assert!(
        driven.records(c2p, b"late").is_empty(),
        "停止之后延迟到达的声音同样不向上层交付"
    );
    assert_eq!(driven.replies(p2c, Kind::Business).len(), 2);
}

#[test]
fn closing_a_microphone_that_is_not_open_asks_nothing_of_the_car() {
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);

    driven.command(close());
    driven.command(open(WIDEBAND));
    driven.command(close());
    driven.command(close());

    assert_eq!(
        driven
            .replies(p2c, Kind::Business)
            .iter()
            .map(|packet| packet.command)
            .collect::<Vec<_>>(),
        [p2c::CAR_RECORD_START, p2c::CAR_RECORD_STOP]
    );
}

#[test]
fn a_microphone_opened_again_is_stopped_first_and_asked_in_the_new_format() {
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(open(WIDEBAND));

    driven.command(open(Format {
        sample_rate: 48000,
        channels: 1,
    }));

    let asked = driven.replies(p2c, Kind::Business);
    assert_eq!(
        asked
            .iter()
            .map(|packet| packet.command)
            .collect::<Vec<_>>(),
        [
            p2c::CAR_RECORD_START,
            p2c::CAR_RECORD_STOP,
            p2c::CAR_RECORD_START
        ]
    );
    assert_eq!(
        asked[2].body,
        Bytes::from_static(br#"{"channel":1,"format":3,"sampleRate":48000}"#)
    );
}

#[test]
fn a_format_the_cars_microphone_does_not_give_is_not_asked_for() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);

    for (sample_rate, channels) in [(24000, 1), (16000, 2), (44100, 1), (0, 0)] {
        driven.command(open(Format {
            sample_rate,
            channels,
        }));
    }

    assert!(driven.replies(p2c, Kind::Business).is_empty());
    assert!(driven.records(c2p, b"unasked").is_empty());
}

#[test]
fn a_new_plan_stops_the_recording() {
    let mut driven = Driven::new();
    let (c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(open(WIDEBAND));
    driven.replies(p2c, Kind::Business);

    driven.command(SinkRequest::Start(picture_plan()));

    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [Packet::command(p2c::CAR_RECORD_STOP)]
    );
    assert!(driven.records(c2p, b"after").is_empty());
}

#[test]
fn a_car_that_says_it_has_no_microphone_is_offered_without_one_and_never_asked_to_record() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    let silent_car = Bytes::from_static(br#"{"HUID":"HU-1","supportMic":false}"#);
    driven.send(c2p, Kind::Business, &Packet::new(0x0001_0010, silent_car));
    driven.replies(c2p, Kind::Business);
    let p2c = driven.connect(BUSINESS);
    driven.send(p2c, Kind::Business, &Packet::command(0x0002_0000));
    driven.replies(p2c, Kind::Business);
    let control = driven.connect(CONTROL);
    let outputs = driven.send(
        control,
        Kind::Control,
        &Packet::new(0x0010, capture_body(1280, 720)),
    );

    assert!(offer(&outputs).expect("报告能力").microphone.is_empty());
    driven.command(open(WIDEBAND));
    assert!(driven.replies(p2c, Kind::Business).is_empty());
}

#[test]
fn a_microphone_opened_before_the_downlink_exists_is_not_recorded() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));
    driven.replies(c2p, Kind::Business);

    assert!(driven.command(open(WIDEBAND)).is_empty());

    assert!(driven.records(c2p, b"unasked").is_empty());
}

#[test]
fn a_recording_does_not_outlive_the_projection() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);
    driven.command(open(WIDEBAND));

    driven.gone(c2p);
    let (c2p, p2c, _control) = driven.linked(1280, 720);

    assert!(driven.records(c2p, b"next projection").is_empty());
    assert!(driven.replies(p2c, Kind::Business).is_empty());
}

#[test]
fn the_silence_limits_are_fixed() {
    assert_eq!(SILENCE_LIMIT, Duration::from_secs(9));
    assert_eq!(AWAY_SILENCE_LIMIT, SILENCE_LIMIT + AWAY_MARGIN);
}

#[test]
fn before_any_connection_has_spoken_nothing_is_timed() {
    let mut driven = Driven::new();
    assert_eq!(driven.sink.next_wake(), None);

    driven.connect(BUSINESS);
    driven.connect(CONTROL);

    assert_eq!(driven.sink.next_wake(), None);
    assert_eq!(driven.advance(Duration::from_secs(3600)), []);
}

#[test]
fn a_car_that_falls_silent_is_given_up_after_the_limit() {
    let mut driven = Driven::new();
    let on = driven.showing();
    let heard = driven.now;
    assert_eq!(driven.sink.next_wake(), Some(heard + SILENCE_LIMIT));

    assert_eq!(driven.advance(SILENCE_LIMIT - MS), []);
    let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();

    assert_eq!(closed(&outputs), [on.c2p, on.p2c, on.control, on.video]);
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
    assert_eq!(driven.sink.next_wake(), None, "结束之后不再计时");
}

#[test]
fn a_handshake_that_stalls_is_given_up_too() {
    let mut driven = Driven::new();
    let c2p = driven.connect(BUSINESS);
    driven.send(c2p, Kind::Business, &Packet::command(0x0001_0000));

    let outputs: Vec<Out> = driven
        .advance(SILENCE_LIMIT)
        .into_iter()
        .map(|(_, out)| out)
        .collect();

    assert_eq!(closed(&outputs), [c2p]);
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
}

#[test]
fn anything_the_car_sends_on_any_of_its_connections_is_a_sign_of_life() {
    for which in 0..4 {
        let mut driven = Driven::new();
        let on = driven.showing();
        driven.advance(SILENCE_LIMIT - MS);

        // 时限到达之前一毫秒，某一条连接上到达一个包。
        match which {
            0 => driven.send(on.c2p, Kind::Business, &Packet::command(0x7000_0000)),
            1 => driven.send(on.p2c, Kind::Business, &Packet::command(0x0002_0091)),
            2 => driven.send(on.control, Kind::Control, &Packet::command(0x0040)),
            _ => driven.send(on.video, Kind::Control, &Packet::command(0x0072)),
        };
        let heard = driven.now;

        // 视频连接上到达的是一个请求：最近的唤醒是应答空帧的时刻，应答之后才是判定掉线的时刻。
        let soonest = match which {
            3 => heard + PULL_HOLD,
            _ => heard + SILENCE_LIMIT,
        };
        assert_eq!(driven.sink.next_wake(), Some(soonest), "第 {which} 条");
        assert_eq!(driven.advance(PULL_HOLD), [], "第 {which} 条");
        assert_eq!(
            driven.sink.next_wake(),
            Some(heard + SILENCE_LIMIT),
            "第 {which} 条"
        );
        assert_eq!(
            driven.advance(SILENCE_LIMIT - PULL_HOLD - MS),
            [],
            "第 {which} 条"
        );
        assert_eq!(ended(&driven.feed(Input::Tick)), [], "第 {which} 条");
    }
}

#[test]
fn a_silent_business_connection_that_has_not_said_what_it_is_does_not_count() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.advance(SILENCE_LIMIT - MS);

    // 业务端口上新建立一条连接，第一个包只到达一半：它是否属于本次投屏尚未确定。
    let unknown = driven.connect(BUSINESS);
    assert!(driven.send_bytes(unknown, &[0, 0, 1, 0, 16, 0]).is_empty());

    let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
    assert_eq!(closed(&outputs), [on.c2p, on.p2c, on.control, on.video]);
}

#[test]
fn while_no_picture_shows_the_car_may_be_quiet_for_longer() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.video);
    driven.gone(on.control);
    driven.says(on.c2p, Run::Background);
    let heard = driven.now;

    assert_eq!(driven.advance(AWAY_SILENCE_LIMIT - MS), []);
    let at_the_limit = driven.advance(MS);

    assert!(at_the_limit
        .iter()
        .all(|(at, _)| *at == heard + AWAY_SILENCE_LIMIT));
    let outputs: Vec<Out> = at_the_limit.into_iter().map(|(_, out)| out).collect();
    assert_eq!(closed(&outputs), [on.c2p, on.p2c]);
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
}

#[test]
fn a_picture_connection_coming_back_is_itself_a_sign_of_life() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.gone(on.control);
    driven.says(on.c2p, Run::Background);
    // 在后台无数据八秒：长于显示时允许的时长，短于后台允许的时长。
    driven.advance(Duration::from_secs(8));

    // 控制连接重新建立（视频连接始终保持）：画面恢复显示。建立连接本身视为有数据到达，不因先前的八秒立即判为掉线。
    let (_control, outputs) = driven.accept(CONTROL);
    assert_eq!(outputs, [presence(Presence::Shown), keyframe_needed()]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + SILENCE_LIMIT));

    assert_eq!(driven.advance(SILENCE_LIMIT - MS), []);
    let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();
    assert_eq!(ended(&outputs), [EndReason::Timeout]);
}

impl Driven {
    /// 车机在请求通道上声明它的能力。返回由此产生的动作；手机的应答另行取走。
    fn declares(&mut self, c2p: ConnId, json: &str) -> Vec<Out> {
        let body = Bytes::copy_from_slice(json.as_bytes());
        let outputs = self.send(c2p, Kind::Business, &Packet::new(0x0001_0010, body));
        assert_eq!(self.one_reply(c2p, Kind::Business).command, 0x0001_0011);
        outputs
    }
}

#[test]
fn the_frame_rate_the_car_asks_for_limits_the_offer() {
    for (asked, offered) in [(0, 30), (25, 25), (30, 30), (60, 30)] {
        let mut driven = Driven::new();
        let control = driven.connect(CONTROL);
        let config = Config {
            fps: asked,
            ..Config::h264(1280, 720)
        };

        let outputs = driven.send(
            control,
            Kind::Control,
            &Packet::new(0x0010, config.encode()),
        );

        let video = offer(&outputs).and_then(|offer| offer.video);
        assert_eq!(
            video.map(|video| video.max_frame_rate),
            Some(offered),
            "车机要求每秒 {asked} 帧"
        );
    }
}

#[test]
fn the_capability_is_offered_again_when_the_car_declares_something_else() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    // 声明的内容不改变能力时，不重复报告。
    assert_eq!(
        driven.declares(c2p, r#"{"supportScreenTouch":true,"dpi":160}"#),
        []
    );
    let outputs = driven.declares(c2p, r#"{"supportScreenTouch":false,"supportMic":false}"#);

    let again = offer(&outputs).expect("能力变化之后再次报告");
    assert_eq!(outputs.len(), 1);
    assert!(!again.inputs.touch);
    assert_eq!(again.microphone, []);
    assert!(again.video.is_some());
    // 无法读取的声明不改变已知的内容。
    assert_eq!(driven.declares(c2p, "[]"), []);
}

#[test]
fn a_car_is_given_up_after_the_limit_it_declares_for_the_kind_of_connection() {
    let declared = r#"{"socketTimeoutPeriod":15,"socketTimeoutPeriodWifi":20}"#;
    for (medium, limit) in [(Medium::Wireless, 20), (Medium::Wired, 15)] {
        let mut driven = Driven::with(Settings {
            medium,
            ..settings()
        });
        let on = driven.showing();
        driven.declares(on.c2p, declared);
        let heard = driven.now;
        let limit = Duration::from_secs(limit);
        assert_eq!(driven.sink.next_wake(), Some(heard + limit));

        assert_eq!(driven.advance(limit - MS), []);
        let outputs: Vec<Out> = driven.advance(MS).into_iter().map(|(_, out)| out).collect();

        assert_eq!(ended(&outputs), [EndReason::Timeout], "{medium:?}");
    }
}

#[test]
fn the_limit_a_car_declares_is_widened_while_the_picture_is_away() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.declares(on.c2p, r#"{"socketTimeoutPeriodWifi":20}"#);
    driven.send(
        on.c2p,
        Kind::Business,
        &Packet::new(c2p::CAR_STATUS, run_body(Run::Background)),
    );
    driven.one_reply(on.c2p, Kind::Business);
    let heard = driven.now;

    assert_eq!(
        driven.sink.next_wake(),
        Some(heard + Duration::from_secs(20) + AWAY_MARGIN)
    );
}

#[test]
fn the_cars_day_and_night_reach_the_upper_layer() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    for (body, appearance) in [
        (&br#"{"night":true}"#[..], Some(Appearance::Night)),
        (&br#"{"night":false}"#[..], Some(Appearance::Day)),
        // 无法读取的通知同样应答，不向上层报告。
        (&br#"{"night":1}"#[..], None),
        (&b"night"[..], None),
    ] {
        let notice = Packet::new(c2p::NIGHT_MODE, Bytes::copy_from_slice(body));
        let outputs = driven.send(c2p, Kind::Business, &notice);

        let expected: Vec<Out> = appearance
            .map(|appearance| Output::Above(SinkNotice::Feedback(Feedback::Appearance(appearance))))
            .into_iter()
            .collect();
        assert_eq!(outputs, expected);
        let reply = driven.one_reply(c2p, Kind::Business);
        assert_eq!((reply.command, reply.body.len()), (0x0001_0201, 0));
    }
}

/// 车机在请求通道上报告方向盘或面板上一个键的一次动作。返回向上层报告的回馈；手机的应答另行核对。
fn pressed(driven: &mut Driven, c2p: ConnId, code: i64, action: Action) -> Vec<Feedback> {
    let body = button::Event { code, action }.encode();
    let outputs = driven.send(c2p, Kind::Business, &Packet::new(button::COMMAND, body));
    let reply = driven.one_reply(c2p, Kind::Business);
    assert_eq!((reply.command, reply.body.len()), (0x0001_0351, 0));
    assert_eq!(feedback(&outputs).len(), outputs.len(), "只应当有回馈");
    feedback(&outputs)
}

fn clicked(key: Key) -> Vec<Feedback> {
    [true, false]
        .map(|pressed| Feedback::Input(Entered::Key { key, pressed }))
        .to_vec()
}

#[test]
fn a_click_on_the_wheel_or_the_panel_is_a_key_pressed_and_released() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    for (code, key) in [
        (0x1103, Key::Left),
        (0x1104, Key::Right),
        (0x1105, Key::Up),
        (0x1106, Key::Down),
        (0x1107, Key::Select),
        (0x1030, Key::Voice),
        (0x1040, Key::Play),
        (0x1041, Key::Next),
        (0x1042, Key::Previous),
        (0x1043, Key::Pause),
        (0x1044, Key::Stop),
        (0x1047, Key::PlayPause),
        (0x1050, Key::VolumeUp),
        (0x1051, Key::VolumeDown),
        (0x1080, Key::Back),
        (0x1200, Key::Menu),
        (0x1201, Key::Home),
        (0x1202, Key::Back),
    ] {
        assert_eq!(
            pressed(&mut driven, c2p, code, Action::Click),
            clicked(key),
            "{code:#x}"
        );
    }
    assert_eq!(
        pressed(&mut driven, c2p, 0x1107, Action::LongPress),
        clicked(Key::Select)
    );
}

#[test]
fn each_notch_of_the_knob_is_reported_as_a_turn() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    for (code, turn) in [
        (button::FOCUS_FORWARD, Turn::Clockwise),
        (button::FOCUS_BACKWARD, Turn::CounterClockwise),
        // 旋钮连续转动时各格相隔很近，每一格均计入。
        (button::FOCUS_BACKWARD, Turn::CounterClockwise),
    ] {
        assert_eq!(
            pressed(&mut driven, c2p, code, Action::Click),
            [Feedback::Input(Entered::Rotary(turn))]
        );
    }
}

#[test]
fn only_a_click_or_a_long_press_counts_and_keys_without_a_meaning_are_only_answered() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    // 车机的一次按键依次报告按下、抬起、点按：只计为一次。
    let mut seen = Vec::new();
    for action in [Action::Down, Action::Up, Action::Click, Action::DoubleClick] {
        seen.extend(pressed(&mut driven, c2p, 0x1040, action));
    }
    assert_eq!(seen, clicked(Key::Play));
    // 导航、对讲、模式等键在中间模型中没有对应的输入。
    for code in [0x1020, 0x1010, 0x1070, 0x1090, 0, -1] {
        assert_eq!(
            pressed(&mut driven, c2p, code, Action::Click),
            [],
            "{code:#x}"
        );
    }
    // 无法读取的正文同样应答。
    let unreadable = Packet::new(button::COMMAND, Bytes::from_static(b"{\"code\":4160}"));
    assert_eq!(driven.send(c2p, Kind::Business, &unreadable), []);
    assert_eq!(driven.one_reply(c2p, Kind::Business).command, 0x0001_0351);
}

#[test]
fn the_keys_that_change_the_track_are_not_taken_twice_within_half_a_second() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    assert_eq!(
        pressed(&mut driven, c2p, button::NEXT, Action::Click),
        clicked(Key::Next)
    );
    driven.advance(button::DEBOUNCE - MS);
    assert_eq!(pressed(&mut driven, c2p, button::NEXT, Action::Click), []);
    // 另一个键不受影响。
    assert_eq!(
        pressed(&mut driven, c2p, button::PREVIOUS, Action::Click),
        clicked(Key::Previous)
    );
    // 自上一次计为按键的时刻起满半秒之后，再次计入。
    driven.advance(MS);
    assert_eq!(
        pressed(&mut driven, c2p, button::NEXT, Action::Click),
        clicked(Key::Next)
    );
    // 其他键不防抖。
    for _ in 0..2 {
        assert_eq!(
            pressed(&mut driven, c2p, 0x1050, Action::Click),
            clicked(Key::VolumeUp)
        );
    }
}

#[test]
fn what_the_car_keeps_asking_is_answered_in_the_form_it_reads() {
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);

    for (asked, answer) in [
        (
            0x0001_0430,
            &br#"{"status":false,"longitude":0.0,"latitude":0.0}"#[..],
        ),
        (0x0001_0750, br#"{"status":0}"#),
        // 自定义数据：正文为何均以空的正文应答。
        (0x0001_0600, b""),
    ] {
        let packet = Packet {
            command: asked,
            body: Bytes::from_static(b"\xFE\xFF\xFF\xFF whatever"),
            extra: 0x0102_0304,
        };
        assert_eq!(driven.send(c2p, Kind::Business, &packet), []);

        let reply = driven.one_reply(c2p, Kind::Business);
        assert_eq!(
            (reply.command, &reply.body[..], reply.extra),
            (asked + 1, answer, 0x0102_0304),
            "{asked:#x}"
        );
    }
}

/// 车机可能发来的各种正文：合乎格式的、缺项的、类型不符的、不是 JSON 的。
const BODIES: [&[u8]; 12] = [
    b"",
    b"{}",
    br#"{"supportScreenTouch":false,"supportMic":false,"socketTimeoutPeriodWifi":7}"#,
    br#"{"supportScreenTouch":true,"supportMic":true,"socketTimeoutPeriodWifi":-3}"#,
    br#"{"audioFocusChange":4145,"runStatus":4177}"#,
    br#"{"audioFocusChange":4144,"runStatus":4176}"#,
    br#"{"night":true}"#,
    br#"{"code":4161,"type":2}"#,
    br#"{"code":4354,"type":2}"#,
    br#"{"music":false,"tts":true}"#,
    b"[1,2,3]",
    b"\xFF\xFE not json",
];

/// 现有的连接中的一条：多数时候是 `port` 上的某一条，有时是任意一条（车机把包发到了其他连接上）。
fn on(rng: &mut Rng, conns: &[(ConnId, u16)], port: u16) -> ConnId {
    let fitting: Vec<ConnId> = conns
        .iter()
        .filter(|(_, at)| *at == port)
        .map(|(conn, _)| *conn)
        .collect();
    let among = |rng: &mut Rng, count: usize| rng.below(count as u64) as usize;
    match (fitting.len(), conns.len()) {
        (_, 0) => ConnId(9999),
        (some @ 1.., _) if rng.below(4) != 0 => fitting[among(rng, some)],
        (_, all) => conns[among(rng, all)].0,
    }
}

/// 现有的连接中的一条，不论它在哪个端口上。
fn anywhere(rng: &mut Rng, conns: &[(ConnId, u16)]) -> ConnId {
    let port = [BUSINESS, CONTROL, VIDEO][rng.below(3) as usize];
    on(rng, conns, port)
}

/// 一步随机的输入：车机在任一端口上建立或关闭连接、发来任意命令或任意字节，会话的各种要求，
/// 时间流逝，拉取。返回由此产生的动作。
fn chaos_step(driven: &mut Driven, rng: &mut Rng, conns: &mut Vec<(ConnId, u16)>) -> Vec<Out> {
    let body = |rng: &mut Rng| Bytes::from_static(BODIES[rng.below(BODIES.len() as u64) as usize]);
    match rng.below(16) {
        0 | 1 => {
            driven.next += 1;
            let conn = ConnId(driven.next);
            let port = [BUSINESS, BUSINESS, CONTROL, VIDEO, 9][rng.below(5) as usize];
            conns.push((conn, port));
            driven.feed(Input::Below(accepted(port, conn)))
        }
        2 => {
            let conn = anywhere(rng, conns);
            conns.retain(|(open, _)| *open != conn);
            driven.feed(Input::Below(Notice::Closed { conn }))
        }
        3..=6 => {
            // 业务端口上的包：握手、能力、心跳、状态、明暗、按键、音轨的要求、麦克风的数据，以及没有定义的命令。
            let commands = [
                0x0001_0000,
                0x0001_0000,
                0x0001_0010,
                0x0001_0010,
                0x0002_0000,
                0x7000_0000,
                0x0001_0460,
                0x0001_0200,
                0x0001_0350,
                0x0001_0020,
                0x0001_0060,
                0x0001_02B0,
                0x0001_0430,
                0x0001_0600,
                0x0001_9990,
                0x8000_0010,
            ];
            let command = commands[rng.below(commands.len() as u64) as usize];
            let packet = Packet {
                command,
                body: body(rng),
                extra: rng.below(3) as u32,
            };
            let conn = on(rng, conns, BUSINESS);
            driven.send(conn, Kind::Business, &packet)
        }
        7..=9 => {
            // 控制端口与视频端口上的包：视频配置（尺寸随机，偶尔过小或不是 H.264）、心跳、握手、触控、按键、拉帧。
            let config = Config {
                encoder: if rng.below(8) == 0 { 1 } else { 2 },
                fps: rng.below(3) as u32 * 30,
                ..Config::h264(rng.below(4000) as u32, rng.below(2200) as u32)
            };
            let packet = match rng.below(7) {
                0 | 1 => Packet::new(0x0010, config.encode()),
                2 => Packet::command(0x0040),
                3 => Packet::command(0x0070),
                4 => finger(
                    1 + rng.below(3) as u16,
                    rng.below(2000) as i16 - 50,
                    7,
                    rng.below(7) as u16,
                ),
                5 => key_press(0x410 + rng.below(0x20) as u16),
                _ => Packet::command(0x0072),
            };
            let port = if packet.command == 0x0072 {
                VIDEO
            } else {
                CONTROL
            };
            let conn = on(rng, conns, port);
            driven.send(conn, Kind::Control, &packet)
        }
        10 => {
            let len = rng.below(48) as usize;
            let garbage = rng.bytes(len);
            let conn = anywhere(rng, conns);
            driven.send_bytes(conn, &garbage)
        }
        11 => match rng.below(3) {
            0 => driven.command(SinkRequest::Start(picture_plan())),
            1 => driven.command(SinkRequest::Stop(EndReason::Requested)),
            _ => {
                let now = driven.now;
                let keyframe = rng.below(3) == 0;
                driven.command(SinkRequest::Content(Content::Video(frame(
                    b"frame", keyframe, now,
                ))))
            }
        },
        12 => {
            let format = Format {
                sample_rate: [16_000, 48_000, 11_025][rng.below(3) as usize],
                channels: 1 + rng.below(2) as u8,
            };
            let lane =
                [Lane::Media, Lane::Guidance, Lane::Voice, Lane::Call][rng.below(4) as usize];
            let content = match rng.below(5) {
                0 => Content::AudioStart { lane, format },
                1 => Content::AudioStop { lane },
                2 => Content::MicrophoneOpen { format },
                3 => Content::MicrophoneClose,
                _ => Content::Audio(AudioFrame {
                    lane,
                    data: Bytes::from_static(&[0; 64]),
                    received: driven.now,
                }),
            };
            driven.command(SinkRequest::Content(content))
        }
        13 | 14 => {
            // 时间流逝；到达唤醒时刻时唤醒。
            driven.now = driven.now + Duration::from_millis(rng.below(5000));
            match driven.sink.next_wake() {
                Some(wake) if wake <= driven.now => driven.feed(Input::Tick),
                _ => Vec::new(),
            }
        }
        _ => {
            let conn = anywhere(rng, conns);
            let budget = rng.below(70_000) as usize;
            let mut out = Segments::new();
            driven
                .sink
                .poll_transmit(driven.now, conn, budget, &mut out, &mut Top);
            assert!(out.bytes() <= budget, "交出的字节不应当超过拉取的上限");
            driven.drain()
        }
    }
}

#[test]
fn whatever_a_car_does_in_whatever_order_the_sink_holds_together_and_what_it_offers_is_well_formed()
{
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::new();
        let mut conns = Vec::new();
        // 半数的种子从握手完成、尺寸已协商出的状态开始，其余的从车机尚未接入开始。
        if seed % 2 == 0 {
            let (c2p, p2c, control) = driven.linked(1280, 720);
            conns.extend([(c2p, BUSINESS), (p2c, BUSINESS), (control, CONTROL)]);
        }
        for step in 0..500 {
            for output in chaos_step(&mut driven, &mut rng, &mut conns) {
                let which = format!("种子 {seed} 第 {step} 步");
                match output {
                    Output::Above(SinkNotice::Offer(offer)) => {
                        let video = offer.video.expect("亿连的车机总有屏幕");
                        let [size] = video.sizes.as_slice() else {
                            panic!("{which}：画面的尺寸应当恰有一种");
                        };
                        assert_eq!((size.width % 16, size.height % 16), (0, 0), "{which}");
                        assert!(size.width >= 16 && size.height >= 16, "{which}");
                        assert!((1..=30).contains(&video.max_frame_rate), "{which}");
                        assert_eq!(video.codecs, [Codec::H264], "{which}");
                    }
                    Output::Below(Request::Close { conn }) => {
                        // 状态机关闭的连接，此后不再有该连接的报告。
                        conns.retain(|(open, _)| *open != conn);
                    }
                    Output::Below(Request::Connect { .. }) => {
                        panic!("{which}：扮演手机的一侧不发起连接");
                    }
                    Output::Above(_) | Output::Below(_) => {}
                    Output::Job(never) => match never {},
                }
            }
        }
    }
}

/// 画面、媒体与导航两路声音、麦克风与各种输入均在其内的计划。
fn whole_plan() -> Plan {
    use box_model::audio::PerLane;
    Plan {
        audio: PerLane {
            media: Some(CD),
            guidance: Some(CD),
            ..PerLane::default()
        },
        microphone: vec![WIDEBAND],
        ..picture_plan()
    }
}

/// 按 [`whole_plan`] 投屏：一帧关键帧在等待车机请求，媒体与导航两路均在播放，麦克风已打开。
/// 朝车机发出的各个包已取走。
fn under_way(driven: &mut Driven) -> Showing {
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(whole_plan()));
    driven.command(SinkRequest::Content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: sets(b"PS"),
    })));
    let waiting = frame(b"key", true, driven.now);
    driven.command(SinkRequest::Content(Content::Video(waiting)));
    for lane in [Lane::Media, Lane::Guidance] {
        driven.command(sound_start(lane));
        driven.command(sound(lane, b"before"));
    }
    driven.command(open(WIDEBAND));
    assert_eq!(driven.replies(p2c, Kind::Business).len(), 5);
    Showing {
        c2p,
        p2c,
        control,
        video,
    }
}

fn pull() -> Packet {
    Packet::command(0x0072)
}

#[test]
fn a_later_plan_that_only_changes_the_inputs_leaves_picture_sound_and_recording_alone() {
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    let untouchable = Plan {
        inputs: InputKinds::default(),
        ..whole_plan()
    };

    assert_eq!(driven.command(SinkRequest::Start(untouchable)), []);

    // 声音接着播放，录音接着进行：车机没有被要求停止任何一项。
    driven.command(sound(Lane::Media, b"after"));
    assert_eq!(
        driven.replies(showing.p2c, Kind::Business),
        [Packet::new(
            data_command(Track::Music),
            Bytes::from_static(b"after")
        )]
    );
    assert_eq!(driven.records(showing.c2p, b"voice").len(), 1);
    // 等待中的帧仍在，其后的帧接着它送出：画面的参考关系没有中断。
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"delta", false, driven.now,
    ))));
    for _ in 0..2 {
        driven.send(showing.video, Kind::Control, &pull());
    }
    assert_eq!(
        driven.frames(showing.video),
        [Bytes::from_static(b"PSkey"), Bytes::from_static(b"delta")]
    );
}

#[test]
fn a_later_plan_with_another_picture_drops_the_waiting_frames_and_asks_for_a_keyframe() {
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    let mut resized = whole_plan();
    resized.video = resized.video.map(|video| VideoPlan {
        size: Size {
            width: 800,
            height: 480,
        },
        ..video
    });

    assert_eq!(
        driven.command(SinkRequest::Start(resized)),
        [keyframe_needed()]
    );

    // 此前等待的帧不再送出；关键帧之前的帧不予采用。
    driven.send(showing.video, Kind::Control, &pull());
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"stale delta",
        false,
        driven.now,
    ))));
    assert!(driven.frames(showing.video).is_empty());
    driven.command(SinkRequest::Content(Content::Video(frame(
        b"fresh", true, driven.now,
    ))));
    assert_eq!(
        driven.frames(showing.video),
        [Bytes::from_static(b"PSfresh")]
    );
    // 声音与录音不受画面变化的影响。
    driven.command(sound(Lane::Guidance, b"after"));
    assert_eq!(driven.replies(showing.p2c, Kind::Business).len(), 1);
    assert_eq!(driven.records(showing.c2p, b"voice").len(), 1);
}

#[test]
fn a_later_plan_without_a_picture_drops_the_waiting_frames_and_asks_for_nothing() {
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    let blind = Plan {
        video: None,
        ..whole_plan()
    };

    assert_eq!(driven.command(SinkRequest::Start(blind)), []);

    driven.send(showing.video, Kind::Control, &pull());
    assert!(driven.frames(showing.video).is_empty());
}

#[test]
fn a_later_plan_stops_only_the_lanes_whose_format_changed() {
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    let mut changed = whole_plan();
    changed.audio.media = Some(WIDEBAND);

    assert_eq!(driven.command(SinkRequest::Start(changed)), []);

    // 媒体一路停止，待内容源按新的格式重新开始；导航一路接着播放。
    driven.command(sound(Lane::Media, b"not started again yet"));
    driven.command(sound(Lane::Guidance, b"after"));
    assert_eq!(
        driven.replies(showing.p2c, Kind::Business),
        [
            Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music)),
            Packet::new(data_command(Track::Prompt), Bytes::from_static(b"after")),
        ]
    );
}

#[test]
fn a_later_plan_stops_the_recording_only_when_the_format_in_use_is_no_longer_in_it() {
    let narrow = Format {
        sample_rate: 8000,
        channels: 1,
    };
    // 新的计划中仍有正在使用的格式：录音接着进行。
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    let wider = Plan {
        microphone: vec![narrow, WIDEBAND],
        ..whole_plan()
    };
    assert_eq!(driven.command(SinkRequest::Start(wider)), []);
    assert!(driven.replies(showing.p2c, Kind::Business).is_empty());
    assert_eq!(driven.records(showing.c2p, b"voice").len(), 1);

    // 新的计划中没有正在使用的格式：请求车机停止。
    let without = Plan {
        microphone: vec![narrow],
        ..whole_plan()
    };
    assert_eq!(driven.command(SinkRequest::Start(without)), []);
    assert_eq!(
        driven.replies(showing.p2c, Kind::Business),
        [Packet::command(p2c::CAR_RECORD_STOP)]
    );
    assert!(driven.records(showing.c2p, b"after").is_empty());
}

#[test]
fn after_the_car_has_come_again_the_first_plan_starts_everything_afresh() {
    let mut driven = Driven::new();
    let showing = under_way(&mut driven);
    driven.feed(Input::Below(Notice::Closed { conn: showing.c2p }));

    // 车机重新接入：此前的计划不沿用，同一份计划同样使此前留下的内容作废。
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    driven.command(sound(Lane::Media, b"left over"));
    driven.command(SinkRequest::Start(whole_plan()));

    assert_eq!(
        driven.replies(p2c, Kind::Business),
        [
            declared(Track::Music),
            Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music)),
        ]
    );
}

#[test]
fn fingers_still_down_are_let_go_before_the_car_is_reported_to_have_no_touch() {
    let mut driven = Driven::new();
    let (c2p, _p2c, control) = driven.linked(1280, 720);
    driven.command(SinkRequest::Start(picture_plan()));
    assert_eq!(driven.input(control, &finger(DOWN, 10, 10, 0)).len(), 1);

    // 车机再次报告自身，此时声明屏幕不可触控。
    let body = Bytes::from_static(br#"{"HUID":"HU-1","supportScreenTouch":false}"#);
    let outputs = driven.send(c2p, Kind::Business, &Packet::new(0x0001_0010, body));

    // 先放开手指，再报告能力：能力报告之后触控不在计划之内，放开的报告无从送达手机。
    let [Output::Above(SinkNotice::Feedback(released)), Output::Above(SinkNotice::Offer(offered))] =
        outputs.as_slice()
    else {
        panic!("应当先放开手指，再报告能力：{outputs:?}");
    };
    let Feedback::Input(Entered::Touch(touch)) = released else {
        panic!("应当是一次触控：{released:?}");
    };
    assert_eq!((touch.pointer, touch.phase), (0, Phase::Cancelled));
    assert!(!offered.inputs.touch);
    // 此后车机发来的抬起不再向上层交付；恢复触控之后，重新按下视为新的一次。
    assert_eq!(driven.input(control, &finger(UP, 10, 10, 0)), []);
    let body = Bytes::from_static(br#"{"HUID":"HU-1","supportScreenTouch":true}"#);
    let outputs = driven.send(c2p, Kind::Business, &Packet::new(0x0001_0010, body));
    assert!(offer(&outputs).is_some_and(|offer| offer.inputs.touch));
    let pressed = driven.input(control, &finger(DOWN, 20, 20, 0));
    assert!(
        matches!(pressed.as_slice(), [Feedback::Input(Entered::Touch(touch))] if touch.phase == Phase::Began),
        "{pressed:?}"
    );
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

#[test]
fn a_projection_under_way_with_nothing_to_do_allocates_nothing() {
    let mut driven = Driven::new();
    under_way(&mut driven);
    assert!(driven.drain().is_empty());
    let now = driven.now;

    // 驱动在每次调用之后核对状态机内部的条件：核对不重新写出车机的能力。
    let ((), usage) = box_budget::measure(|| {
        for _ in 0..1000 {
            assert!(driven.sink.poll_output(now).is_none());
            let _ = driven.sink.next_wake();
        }
    });

    assert_eq!(usage.allocations, 0);
}

/// 起始码。
const SC: &[u8] = &[0, 0, 0, 1];

/// 若干单元依次排列的 Annex-B 写法：每个单元之前是 4 字节的起始码。
fn annex_b(units: &[&[u8]]) -> Bytes {
    let framed = units.iter().flat_map(|unit| [SC, unit]);
    Bytes::from(framed.flatten().copied().collect::<Vec<u8>>())
}

/// 画面在显示、参数集为 `sets` 的一次投屏。
fn showing_with(driven: &mut Driven, sets: Bytes) -> Showing {
    let (c2p, p2c, control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));
    driven.command(SinkRequest::Content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: sets,
    })));
    Showing {
        c2p,
        p2c,
        control,
        video,
    }
}

fn picture(data: Bytes, keyframe: bool) -> SinkRequest {
    SinkRequest::Content(Content::Video(VideoFrame {
        data,
        keyframe,
        received: Instant::ORIGIN,
    }))
}

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const DELIMITER: &[u8] = &[0x09, 0xF0];
const SUPPLEMENTAL: &[u8] = &[0x06, 0x05, 0x01, 0xAA, 0x80];
const IDR: &[u8] = &[0x65, 0x88, 0x84];
const SLICE: &[u8] = &[0x41, 0x9A, 0x02];

#[test]
fn a_frame_goes_to_the_car_with_its_sets_first_and_without_delimiters_or_supplemental_units() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));

    // 手机送来的访问单元以定界符与增强信息开头；其中一个起始码只有 3 个字节。
    driven.command(picture(annex_b(&[DELIMITER, SUPPLEMENTAL, IDR]), true));
    let short = [&[0, 0, 1][..], DELIMITER, &[0, 0, 1], SLICE].concat();
    driven.command(picture(Bytes::from(short), false));
    for _ in 0..2 {
        driven.send(showing.video, Kind::Control, &pull());
    }

    // 车机自帧体的开头读取参数集：关键帧以参数集开头；这两种单元不在帧体之中；起始码一律为 4 个字节。
    assert_eq!(
        driven.bodies(showing.video),
        [annex_b(&[SPS, PPS, IDR]), annex_b(&[SLICE])]
    );
}

#[test]
fn a_frame_with_nothing_left_to_send_is_passed_over_and_the_request_waits_for_the_next() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    driven.send(showing.video, Kind::Control, &pull());

    // 只有定界符与增强信息的一帧：没有可发送的内容，参数集也不单独发送。
    assert_eq!(
        driven.command(picture(annex_b(&[DELIMITER, SUPPLEMENTAL]), true)),
        []
    );
    assert!(driven.bodies(showing.video).is_empty());

    // 车机的请求仍然有效：下一帧到达即发送。
    driven.command(picture(annex_b(&[IDR]), true));
    assert_eq!(driven.bodies(showing.video), [annex_b(&[SPS, PPS, IDR])]);
}

#[test]
fn a_frame_that_is_not_annex_b_cannot_be_sent_and_a_keyframe_is_asked_for() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    driven.send(showing.video, Kind::Control, &pull());

    let outputs = driven.command(picture(Bytes::from_static(b"no start code"), false));

    assert_eq!(outputs, [keyframe_needed()]);
    assert!(driven.bodies(showing.video).is_empty());
    // 其后的帧所依赖的画面已不完整：关键帧之前的帧不予采用，车机的请求留给关键帧。
    driven.command(picture(annex_b(&[SLICE]), false));
    assert!(driven.bodies(showing.video).is_empty());
    driven.command(picture(annex_b(&[IDR]), true));
    assert_eq!(driven.bodies(showing.video), [annex_b(&[SPS, PPS, IDR])]);
}

#[test]
fn the_bytes_of_a_frame_are_sent_from_where_they_arrived_without_being_copied() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    let frame = annex_b(&[SLICE, &[0x5A; 4_000]]);
    let arrived = frame.as_ptr() as usize..frame.as_ptr() as usize + frame.len();
    driven.command(picture(frame, false));
    driven.send(showing.video, Kind::Control, &pull());

    let mut out = Segments::new();
    driven
        .sink
        .poll_transmit(driven.now, showing.video, 1 << 20, &mut out, &mut Top);
    driven.drain();

    // 长度字段之后的各段均位于到达的那段内存之中。
    let [length, body @ ..] = out.parts() else {
        panic!("应当有长度字段与帧体");
    };
    assert_eq!(length.len(), 4);
    assert!(!body.is_empty());
    for part in body {
        let at = part.as_ptr() as usize;
        assert!(arrived.contains(&at) && at + part.len() <= arrived.end);
    }
}

#[test]
fn once_under_way_sending_a_frame_takes_no_allocations() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    // 各帧位于读入数据的缓冲区之中，与手机一侧交来的相同；车机的各次请求事先备好。
    let mut arrived = box_types::Pool::new(64 * 1024);
    let rounds: Vec<(SinkRequest, BytesMut)> = (0..64)
        .map(|index| {
            let (first, keyframe) = match index % 16 {
                0 => (IDR, true),
                _ => (SLICE, false),
            };
            let data = arrived.copy(&annex_b(&[DELIMITER, first, &[0x5A; 2_000]]));
            let mut asked = BytesMut::new();
            business::encode(Kind::Control, &pull(), &mut asked).expect("可以容纳");
            (picture(data, keyframe), asked)
        })
        .collect();
    let mut out = Segments::new();
    let now = driven.now;
    // 每一帧：到达、车机请求、取走待发送的字节。
    let mut round = |driven: &mut Driven, (frame, asked): (SinkRequest, BytesMut)| {
        driven.sink.handle(now, Input::Above(frame));
        while driven.sink.poll_output(now).is_some() {}
        let asked = Notice::Data {
            conn: showing.video,
            bytes: asked,
        };
        driven.sink.handle(now, Input::Below(asked));
        while driven.sink.poll_output(now).is_some() {}
        out.clear();
        driven
            .sink
            .poll_transmit(now, showing.video, 1 << 20, &mut out, &mut Top);
        while driven.sink.poll_output(now).is_some() {}
        out.bytes()
    };
    let mut rounds = rounds.into_iter();
    for each in rounds.by_ref().take(32) {
        assert!(round(&mut driven, each) > 2_000);
    }

    let (sent, usage) = box_budget::measure(|| {
        let mut sent = 0;
        for each in rounds {
            sent += round(&mut driven, each);
        }
        sent
    });

    assert!(sent > 32 * 2_000);
    assert_eq!(usage.allocations, 0, "{usage:?}");
}

#[test]
fn while_nothing_can_be_sent_only_one_frame_waits_on_the_connection_and_the_backlog_keeps_its_limit(
) {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    // 车机一次请求了许多帧，而下层此后不取走任何数据。
    for _ in 0..24 {
        driven.send(showing.video, Kind::Control, &pull());
    }
    let payload = [0x5A; 60_000];
    let mut asked_for_keyframe = 0;
    for index in 0..24 {
        let frame = match index {
            0 => picture(annex_b(&[IDR, &payload]), true),
            _ => picture(annex_b(&[SLICE, &[index; 8]]), false),
        };
        let outputs = driven.command(frame);
        asked_for_keyframe += outputs
            .iter()
            .filter(|output| **output == keyframe_needed())
            .count();
    }

    // 第一帧已交给连接；其后的帧留在缓存之中，缓存满时作废并请求一个关键帧，此后只等待关键帧。
    assert_eq!(asked_for_keyframe, 1);
    let mut out = Segments::new();
    driven
        .sink
        .poll_transmit(driven.now, showing.video, usize::MAX, &mut out, &mut Top);
    driven.drain();
    let first = annex_b(&[SPS, PPS, IDR, &payload]);
    assert_eq!(out.bytes(), 4 + first.len(), "连接上待发送的只有一帧");
    assert!(driven.bodies(showing.video).is_empty());

    // 下层恢复之后，新的关键帧立即送出；车机此前的请求仍然有效。
    driven.command(picture(annex_b(&[IDR]), true));
    driven.command(picture(annex_b(&[SLICE]), false));
    assert_eq!(
        driven.bodies(showing.video),
        [annex_b(&[SPS, PPS, IDR]), annex_b(&[SLICE])]
    );
}

#[test]
fn a_frame_that_arrives_while_the_one_before_is_still_going_out_follows_it_in_order() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    for _ in 0..3 {
        driven.send(showing.video, Kind::Control, &pull());
    }
    driven.command(picture(annex_b(&[IDR, &[0x5A; 3_000]]), true));
    driven.command(picture(annex_b(&[SLICE, &[1; 8]]), false));
    driven.command(picture(annex_b(&[SLICE, &[2; 8]]), false));

    // 下层每次只取走一小段：各帧依次送出，前一帧取尽之后才轮到后一帧。
    let mut decoder = business::pull::Decoder::new();
    loop {
        let mut out = Segments::new();
        driven
            .sink
            .poll_transmit(driven.now, showing.video, 700, &mut out, &mut Top);
        driven.drain();
        if out.is_empty() {
            break;
        }
        assert!(out.bytes() <= 700);
        decoder.push(BytesMut::from(&out.parts().concat()[..]));
    }
    let sent: Vec<Bytes> = std::iter::from_fn(|| decoder.poll().expect("长度不超限")).collect();

    let expected = [
        annex_b(&[SPS, PPS, IDR, &[0x5A; 3_000]]),
        annex_b(&[SLICE, &[1; 8]]),
        annex_b(&[SLICE, &[2; 8]]),
    ];
    assert_eq!(sent, expected);
}

fn first_picture() -> Out {
    Output::Above(SinkNotice::Progress(Progress::FirstPicture))
}

#[test]
fn the_first_picture_handed_to_the_car_is_reported_once_in_each_projection() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));

    // 帧已到达而车机尚未请求：画面没有交给车机，不报告。
    assert_eq!(driven.command(picture(annex_b(&[IDR]), true)), []);
    // 车机请求时该帧交给视频连接：报告一次。
    let asked = driven.send(showing.video, Kind::Control, &pull());
    assert_eq!(asked, [first_picture()]);
    // 此后的画面不再报告；计划改变之后同样不再报告。
    driven.send(showing.video, Kind::Control, &pull());
    assert_eq!(driven.command(picture(annex_b(&[SLICE]), false)), []);
    let untouchable = Plan {
        inputs: InputKinds::default(),
        ..picture_plan()
    };
    driven.command(SinkRequest::Start(untouchable));
    driven.send(showing.video, Kind::Control, &pull());
    assert_eq!(driven.command(picture(annex_b(&[SLICE]), false)), []);

    // 车机离开之后重新接入，是新的一次投屏：第一帧再次报告。
    driven.feed(Input::Below(Notice::Closed { conn: showing.c2p }));
    let again = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    driven.send(again.video, Kind::Control, &pull());
    assert_eq!(
        driven.command(picture(annex_b(&[IDR]), true)),
        [first_picture()]
    );
    // 会话要求停止之后亦然。
    driven.command(SinkRequest::Stop(EndReason::Requested));
    let once_more = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    driven.send(once_more.video, Kind::Control, &pull());
    assert_eq!(
        driven.command(picture(annex_b(&[IDR]), true)),
        [first_picture()]
    );
}

#[test]
fn a_frame_with_nothing_to_send_is_not_the_first_picture() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    driven.send(showing.video, Kind::Control, &pull());

    assert_eq!(driven.command(picture(annex_b(&[DELIMITER]), true)), []);
    assert_eq!(
        driven.command(picture(annex_b(&[IDR]), true)),
        [first_picture()]
    );
}

#[test]
fn when_a_projection_starts_the_look_of_the_car_is_reported_as_last_told_or_as_day() {
    let appearance =
        |appearance| Output::Above(SinkNotice::Feedback(Feedback::Appearance(appearance)));

    // 车机没有报告过明暗：按日间报告。此后计划改变时不再报告。
    let mut driven = Driven::new();
    driven.linked(1280, 720);
    assert_eq!(
        driven.command(SinkRequest::Start(picture_plan())),
        [appearance(Appearance::Day)]
    );
    let untouchable = Plan {
        inputs: InputKinds::default(),
        ..picture_plan()
    };
    assert_eq!(driven.command(SinkRequest::Start(untouchable)), []);

    // 车机在投屏开始之前报告了夜间：当时报告一次，投屏开始时再报告一次。
    let mut driven = Driven::new();
    let (c2p, _p2c, _control) = driven.linked(1280, 720);
    let night = Packet::new(c2p::NIGHT_MODE, Bytes::from_static(br#"{"night":true}"#));
    assert_eq!(
        driven.send(c2p, Kind::Business, &night),
        [appearance(Appearance::Night)]
    );
    assert_eq!(
        driven.command(SinkRequest::Start(picture_plan())),
        [appearance(Appearance::Night)]
    );
}

/// 视频连接上没有任何字节。
const NOTHING: [u8; 0] = [];
/// 空帧在线上的字节：一个取值为零的长度字段，其后没有帧体。
const EMPTY: [u8; 4] = [0; 4];

impl Driven {
    /// 视频连接上手机发出的全部字节。与下层相同，反复拉取直至没有所得。
    fn wire(&mut self, conn: ConnId) -> Vec<u8> {
        let mut wire = Vec::new();
        loop {
            let mut out = Segments::new();
            self.sink
                .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut Top);
            self.drain();
            if out.is_empty() {
                return wire;
            }
            wire.extend(out.parts().concat());
        }
    }

    /// 车机在视频连接上请求一帧，不取走手机的应答。
    fn ask(&mut self, video: ConnId) {
        let outputs = self.send(video, Kind::Control, &pull());
        assert_eq!(outputs, [], "请求一帧不产生其他动作");
    }
}

#[test]
fn a_request_with_no_picture_to_send_is_answered_with_an_empty_frame_after_a_short_hold() {
    let mut driven = Driven::new();
    let on = driven.showing();
    let asked = driven.now;

    // 请求到达时没有画面可发：先等待，不立即应答。
    driven.ask(on.video);
    assert_eq!(driven.wire(on.video), NOTHING);
    assert_eq!(driven.sink.next_wake(), Some(asked + PULL_HOLD));
    assert_eq!(driven.advance(PULL_HOLD - MS), []);
    assert_eq!(driven.wire(on.video), NOTHING);

    // 等待已满：应答一个空帧，即一个取值为零的长度字段，其后没有帧体。不向上层报告进展。
    assert_eq!(driven.advance(MS), []);
    assert_eq!(driven.wire(on.video), EMPTY);
    // 该请求已经应答：没有尚未应答的请求时不再计时。
    assert_eq!(driven.sink.next_wake(), Some(asked + SILENCE_LIMIT));
    assert_eq!(driven.advance(4 * PULL_HOLD), []);
    assert_eq!(driven.wire(on.video), NOTHING);

    // 此后到达的一帧等待下一次请求。
    driven.command(picture(unit(0x65, b"key"), true));
    assert_eq!(driven.wire(on.video), NOTHING);
    assert_eq!(driven.pull(on.video), [Bytes::from_static(b"PSkey")]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + SILENCE_LIMIT));
}

#[test]
fn a_picture_that_arrives_during_the_hold_is_the_answer_and_no_empty_frame_follows() {
    let mut driven = Driven::new();
    let on = driven.showing();

    driven.ask(on.video);
    driven.advance(PULL_HOLD - MS);
    let outputs = driven.command(picture(unit(0x65, b"key"), true));
    assert_eq!(
        outputs,
        [Output::Above(SinkNotice::Progress(Progress::FirstPicture))]
    );

    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSkey")]);
    assert_eq!(driven.advance(4 * PULL_HOLD), []);
    assert_eq!(driven.wire(on.video), NOTHING, "请求已由该帧应答");
}

#[test]
fn each_unanswered_request_is_answered_in_turn_one_hold_after_the_answer_before_it() {
    let mut driven = Driven::new();
    let on = driven.showing();
    let asked = driven.now;
    for _ in 0..3 {
        driven.ask(on.video);
    }
    // 其后到达的请求不推迟第一个请求的应答。
    assert_eq!(driven.sink.next_wake(), Some(asked + PULL_HOLD));

    for round in 1..=3 {
        driven.advance(PULL_HOLD - MS);
        assert_eq!(driven.wire(on.video), NOTHING, "第 {round} 个");
        driven.advance(MS);
        assert_eq!(driven.wire(on.video), EMPTY, "第 {round} 个");
    }
    assert_eq!(driven.advance(4 * PULL_HOLD), []);
    assert_eq!(driven.wire(on.video), NOTHING);

    // 一帧应答了其中一个请求时，下一个请求的等待自该帧起计。
    driven.ask(on.video);
    driven.ask(on.video);
    driven.advance(PULL_HOLD - MS);
    driven.command(picture(unit(0x65, b"key"), true));
    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSkey")]);
    assert_eq!(driven.sink.next_wake(), Some(driven.now + PULL_HOLD));
    driven.advance(PULL_HOLD - MS);
    assert_eq!(driven.wire(on.video), NOTHING);
    driven.advance(MS);
    assert_eq!(driven.wire(on.video), EMPTY);
}

#[test]
fn an_empty_frame_does_not_queue_behind_an_answer_the_layer_below_has_not_taken() {
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.ask(on.video);
    driven.ask(on.video);
    driven.command(picture(unit(0x65, b"key"), true));

    // 下层没有取走该帧：等待已满时不再放入一份应答，稍后再次查看。
    let stuck = driven.now + PULL_HOLD;
    assert_eq!(driven.advance(PULL_HOLD), []);
    assert_eq!(driven.sink.next_wake(), Some(stuck + PULL_HOLD));
    assert_eq!(driven.advance(3 * PULL_HOLD), []);
    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSkey")]);

    // 下层取走之后，余下的一个请求在下一次查看时得到空帧。
    let waited = driven.sink.next_wake().expect("仍有请求尚未应答");
    assert!(waited <= driven.now + PULL_HOLD);
    driven.advance(PULL_HOLD);
    assert_eq!(driven.wire(on.video), EMPTY);
}

#[test]
fn requests_made_on_a_video_connection_that_is_gone_are_never_answered() {
    // 视频连接被车机关闭。
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.ask(on.video);
    driven.feed(Input::Below(Notice::Closed { conn: on.video }));
    assert_ne!(driven.sink.next_wake(), Some(driven.now + PULL_HOLD));
    driven.advance(PULL_HOLD);
    assert_eq!(driven.wire(on.video), NOTHING);

    // 车机另建了一条视频连接：此前的请求属于先前的连接，新的连接上没有请求时不应答。
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.ask(on.video);
    let (renewed, _) = driven.accept(VIDEO);
    driven.advance(4 * PULL_HOLD);
    assert_eq!(driven.wire(renewed), NOTHING);
    driven.ask(renewed);
    driven.advance(PULL_HOLD);
    assert_eq!(driven.wire(renewed), EMPTY);

    // 会话要求停止。
    let mut driven = Driven::new();
    let on = driven.showing();
    driven.ask(on.video);
    driven.command(SinkRequest::Stop(EndReason::Requested));
    assert_eq!(driven.sink.next_wake(), None);
}

#[test]
fn while_only_a_keyframe_will_do_requests_are_still_answered_with_empty_frames() {
    let mut driven = Driven::new();
    let on = driven.showing();
    // 缓存已满：已缓存的帧作废，此后只等待关键帧。
    driven.command(picture(unit(0x65, b"key"), true));
    let mut asked = Vec::new();
    for _ in 0..3 {
        asked.extend(driven.command(picture(unit(0x41, b"delta"), false)));
    }
    assert_eq!(
        asked,
        [Output::Above(SinkNotice::Feedback(
            Feedback::KeyframeNeeded
        ))]
    );

    for _ in 0..3 {
        driven.ask(on.video);
        driven.advance(PULL_HOLD);
        assert_eq!(driven.wire(on.video), EMPTY);
    }
    // 关键帧到达之后，请求由它应答。
    driven.ask(on.video);
    driven.command(picture(unit(0x65, b"again"), true));
    assert_eq!(driven.frames(on.video), [Bytes::from_static(b"PSagain")]);
}

#[test]
fn answering_with_empty_frames_takes_no_allocations() {
    let mut driven = Driven::new();
    let showing = showing_with(&mut driven, annex_b(&[SPS, PPS]));
    let asked: Vec<BytesMut> = (0..64)
        .map(|_| {
            let mut asked = BytesMut::new();
            business::encode(Kind::Control, &pull(), &mut asked).expect("可以容纳");
            asked
        })
        .collect();
    let mut out = Segments::new();
    // 每一轮：车机请求一帧，等待已满，取走空帧。
    let mut round = |driven: &mut Driven, asked: BytesMut| {
        let asked = Notice::Data {
            conn: showing.video,
            bytes: asked,
        };
        driven.sink.handle(driven.now, Input::Below(asked));
        while driven.sink.poll_output(driven.now).is_some() {}
        driven.now = driven.sink.next_wake().expect("有请求尚未应答");
        driven.sink.handle(driven.now, Input::Tick);
        while driven.sink.poll_output(driven.now).is_some() {}
        out.clear();
        driven
            .sink
            .poll_transmit(driven.now, showing.video, 1 << 20, &mut out, &mut Top);
        while driven.sink.poll_output(driven.now).is_some() {}
        out.bytes()
    };
    let mut asked = asked.into_iter();
    for each in asked.by_ref().take(32) {
        assert_eq!(round(&mut driven, each), 4);
    }

    let (sent, usage) = box_budget::measure(|| {
        let mut sent = 0;
        for each in asked {
            sent += round(&mut driven, each);
        }
        sent
    });

    assert_eq!(sent, 32 * 4);
    assert_eq!(usage.allocations, 0, "{usage:?}");
}

#[test]
fn once_under_way_sound_goes_to_the_car_without_allocating() {
    static SILENT: [u8; 3840] = [0; 3840];
    let mut driven = Driven::new();
    let (_c2p, p2c, _control) = driven.linked(1280, 720);
    driven.command(sound_start(Lane::Media));
    let now = driven.now;
    let mut out = Segments::new();
    let mut round = |driven: &mut Driven| {
        let piece = sound(Lane::Media, &SILENT);
        driven.sink.handle(now, Input::Above(piece));
        out.clear();
        driven
            .sink
            .poll_transmit(now, p2c, 1 << 20, &mut out, &mut Top);
        while driven.sink.poll_output(now).is_some() {}
        out.bytes()
    };
    // 预热期间存放包头的块更换过几轮。
    for _ in 0..1000 {
        assert!(round(&mut driven) >= 16 + SILENT.len());
    }

    let (sent, usage) = box_budget::measure(|| {
        let mut sent = 0;
        for _ in 0..1000 {
            sent += round(&mut driven);
        }
        sent
    });

    assert_eq!(sent, 1000 * (16 + SILENT.len()));
    assert_eq!(usage.allocations, 0, "{usage:?}");
}

/// 车机在 `conn` 上反复发送 `packet` 而不取走应答：状态机第一次有所动作时已发送的个数，以及这些动作。
/// 应答的积压无论如何应当已经超过上限时仍无动作，用例失败。
fn unread(driven: &mut Driven, conn: ConnId, kind: Kind, packet: &Packet) -> (usize, Vec<Out>) {
    driven.send(conn, kind, packet);
    let (replies, outputs) = driven.taken(conn, kind);
    assert_eq!((replies.len(), outputs.len()), (1, 0));
    let mut wire = BytesMut::new();
    business::encode(kind, &replies[0], &mut wire).expect("可以容纳");
    let most = MOST_UNSENT / wire.len() + 1;
    for sent in 1..=most {
        let outputs = driven.send(conn, kind, packet);
        if !outputs.is_empty() {
            return (sent, outputs);
        }
    }
    panic!("应答的积压已超过上限，投屏仍未结束");
}

#[test]
fn replies_the_car_does_not_take_pile_up_only_to_a_limit_on_each_connection_that_carries_them() {
    assert_eq!(MOST_UNSENT, 1 << 20);
    // 请求通道与控制端口上的心跳、下行通道上重复的建链，连同各自的应答的字节数。
    let flooding = [
        (0, Kind::Business, 0x7000_0000, 16),
        (1, Kind::Business, 0x0002_0000, 16),
        (2, Kind::Control, 0x0040, 8),
    ];
    for (which, kind, command, reply) in flooding {
        let mut driven = Driven::new();
        let (c2p, p2c, control) = driven.linked(1280, 720);
        let conn = [c2p, p2c, control][which];

        let (sent, outputs) = unread(&mut driven, conn, kind, &Packet::command(command));

        // 积压恰好超过上限的那一个应答使投屏结束，结束的原因与车机发来不符合协议的字节时相同。
        assert_eq!(sent, MOST_UNSENT / reply + 1, "{command:#x}");
        assert_eq!(closed(&outputs), [c2p, p2c, control]);
        assert_eq!(ended(&outputs), [EndReason::Internal]);
        assert_eq!(outputs.len(), 4, "{outputs:?}");
        // 积压的应答随连接一同丢弃。
        assert_eq!(driven.replies(conn, kind), []);
    }
}

#[test]
fn a_car_that_takes_its_replies_is_never_held_to_have_left_them_unread() {
    let mut driven = Driven::new();
    let (c2p, _p2c, control) = driven.linked(1280, 720);

    // 应答的总量是上限的两倍，而每一批均被取走。
    for _ in 0..128 {
        for _ in 0..1024 {
            let heartbeat = Packet::command(0x7000_0000);
            assert_eq!(driven.send(c2p, Kind::Business, &heartbeat), []);
            assert_eq!(
                driven.send(control, Kind::Control, &Packet::command(0x0040)),
                []
            );
        }
        assert_eq!(driven.replies(c2p, Kind::Business).len(), 1024);
        assert_eq!(driven.replies(control, Kind::Control).len(), 1024);
    }
}

#[test]
fn a_frame_larger_than_the_limit_of_unread_replies_waiting_on_the_video_connection_ends_nothing() {
    let mut driven = Driven::new();
    let (_c2p, _p2c, _control) = driven.linked(1280, 720);
    let video = driven.connect(VIDEO);
    driven.command(SinkRequest::Start(picture_plan()));
    let large = vec![0x55; MOST_UNSENT + 1];
    let large = frame(&large, true, driven.now);
    driven.command(SinkRequest::Content(Content::Video(large)));

    // 视频连接上待发送的是一帧画面，不是应答：它尚未被取走时车机再次请求，投屏不结束。
    let first = Output::Above(SinkNotice::Progress(Progress::FirstPicture));
    assert_eq!(driven.send(video, Kind::Control, &pull()), [first]);
    assert_eq!(driven.send(video, Kind::Control, &pull()), []);

    let bodies = driven.bodies(video);
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].len() > MOST_UNSENT);
}
