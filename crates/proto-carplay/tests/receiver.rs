//! 直接驱动 CarPlay 扮演车机的会话状态机：呼叫建立时报告能力、等待计划、配对与验证、建立会话与打开画面流、
//! 画面与各路声音向上层交付、车机麦克风的声音发送给手机、车机的回馈发送给手机、主声音的接管与归还、
//! 向手机请求关键帧、时间同步、呼叫的取代、计划变更后等待手机重新接入，以及各种结束情形。

mod support;

use std::collections::VecDeque;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{Bounds, MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input as Entered, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::Rng;
use box_types::datagram;
use box_types::identity;
use box_types::stream::{ConnId, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Job, Machine, Output, Pool, Segments, Strict, Top,
};
use bytes::{BufMut, Bytes, BytesMut};
use proto_carplay::audio;
use proto_carplay::events::MOST_WAITING;
use proto_carplay::hid::{self, Contact, Device};
use proto_carplay::keyframes::{FIRST_PICTURE_CHECKS, MOST_REQUESTS, RETRY, SPACING};
use proto_carplay::modes::{self, Entity};
use proto_carplay::pairing::{phone, Identity, Phones};
use proto_carplay::plist::{self, Value};
use proto_carplay::receiver::{
    sound_ports, Receiver, Task, ALIVE, ATTEST_WINDOW, BRIEF, CONTROL, EVENTS, MOST_ATTESTING,
    MOST_ATTESTS, MOST_LEAVERS, MOST_SETUPS, MOST_UNSENT, MOST_UNVERIFIED, QUIET_LIMIT,
    RECORD_LIMIT, RETURN_AFTER, RETURN_LIMIT, SCREEN, SCREEN_LIMIT, SETUP_WINDOW, TENURE, TIMING,
};
use proto_carplay::rtsp::{self, Response, Version};
use proto_carplay::screen::{self, Writer};
use proto_carplay::secure::Channel;
use proto_carplay::streams::{self, Heard, Kind, Microphone, Opened};
use proto_carplay::timing::{self, Clock, Stamp};
use support::{
    accessory, annex_b, assert_tone, avc_record, capabilities, counting, force_keyframe,
    hevc_record, knowing, length_prefixed, night_mode, owner, passenger, plan, plan_of, plist_of,
    report, request_siri, response, settings, sounding_plan, tone, written, Sealed, ALL_INPUTS,
    EPOCH, IDR, PIN, PPS, SIZE, SLICE, SPEECH, SPS, STEREO, WIDE,
};

/// 手机的地址。
const PHONE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 50, 7));
/// 乘客的手机的地址。
const RIDER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 50, 8));
/// 同一网络中的另一台设备。
const BYSTANDER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 50, 8));
/// 手机的时间同步端口。
const PHONE_TIMING: u16 = 52_000;
/// 另一份图像参数集，编号与 [`PPS`] 相同。
const OTHER_PPS: &[u8] = &[0x68, 0xCE, 0x06, 0xE2];

const HEVC_VPS: &[u8] = &[0x40, 0x01, 0x0C, 0x01];
const HEVC_SPS: &[u8] = &[0x42, 0x01, 0x01, 0x21];
const HEVC_PPS: &[u8] = &[0x44, 0x01, 0xC1, 0x72];
const HEVC_IDR: &[u8] = &[0x26, 0x01, 0xAF, 0x08];
const HEVC_TRAILING: &[u8] = &[0x02, 0x01, 0xD0, 0x09];

/// 配件从时间同步端口发往手机 `port` 端口的一份报文。
fn timed(port: u16, packet: &[u8]) -> datagram::Request {
    datagram::Request::Send {
        port: TIMING,
        to: SocketAddr::new(PHONE, port),
        payload: Bytes::copy_from_slice(packet),
    }
}

/// 表示这些格式的标志位。
const STEREO_BIT: u64 = 0x8000;
const WIDE_BIT: u64 = 0x40;
const SPEECH_BIT: u64 = 0x10;

/// 手机在 `SETUP` 中请求打开的一路主声音，并请求把车机麦克风的声音发送到它的 `port` 端口。
fn microphone_asked(purpose: &str, bit: u64, connection: u64, port: u16) -> Value {
    Value::dict([
        ("type", Value::integer(100)),
        ("audioType", Value::string(purpose)),
        ("audioFormat", Value::uint64(bit)),
        ("streamConnectionID", Value::uint64(connection)),
        ("dataPort", Value::integer(port)),
        ("input", Value::Bool(true)),
    ])
}

/// 车机麦克风的一段声音，低字节在前。
fn voice(data: &[u8]) -> SourceRequest {
    SourceRequest::Feedback(Feedback::Microphone(MicrophoneAudio {
        data: Bytes::copy_from_slice(data),
        received: Instant::ORIGIN,
    }))
}

fn microphone_opened(format: Format) -> SourceNotice {
    SourceNotice::Content(Content::MicrophoneOpen { format })
}

fn microphone_closed() -> SourceNotice {
    SourceNotice::Content(Content::MicrophoneClose)
}

/// 手机在 `SETUP` 中请求打开的一路声音。
fn sound_asked(kind: Kind, purpose: &str, bit: u64, connection: u64) -> Value {
    Value::dict([
        ("type", Value::integer(kind.number())),
        ("audioType", Value::string(purpose)),
        ("audioFormat", Value::uint64(bit)),
        ("streamConnectionID", Value::uint64(connection)),
    ])
}

/// 配件对一路声音的应答。
fn sound_answered(kind: Kind, connection: u64) -> Value {
    let (data, control) = sound_ports(kind);
    Value::dict([
        ("type", Value::integer(kind.number())),
        ("dataPort", Value::integer(data)),
        ("controlPort", Value::integer(control)),
        ("streamConnectionID", Value::uint64(connection)),
    ])
}

fn sound_started(lane: Lane, format: Format) -> SourceNotice {
    SourceNotice::Content(Content::AudioStart { lane, format })
}

/// 向上层交付的一段声音：低字节在前。
fn sound(lane: Lane, data: &[u8], received: Instant) -> SourceNotice {
    SourceNotice::Content(Content::Audio(AudioFrame {
        lane,
        data: Bytes::copy_from_slice(data),
        received,
    }))
}

fn sound_stopped(lane: Lane) -> SourceNotice {
    SourceNotice::Content(Content::AudioStop { lane })
}

/// 线上的两个双声道采样帧（高字节在前），及其向上层交付时的形式。
const WIRE: &[u8] = &[0x12, 0x34, 0xAB, 0xCD, 0x00, 0x01, 0xFF, 0xFE];
const HEARD: &[u8] = &[0x34, 0x12, 0xCD, 0xAB, 0x01, 0x00, 0xFE, 0xFF];

fn offer() -> SourceNotice {
    SourceNotice::Offer(SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264, Codec::H265],
            sizes: Sizes::Within(Bounds {
                smallest: Size {
                    width: 320,
                    height: 320,
                },
                largest: Size {
                    width: 3840,
                    height: 3840,
                },
                most_pixels: 3840 * 2160,
                even: true,
            }),
            max_frame_rate: 60,
        }),
        audio: PerLane {
            media: vec![STEREO, pcm(44_100, 2)],
            guidance: vec![STEREO, pcm(44_100, 2)],
            voice: vec![WIDE, SPEECH],
            call: vec![SPEECH, WIDE, pcm(8_000, 1)],
        },
        microphone: MicrophoneAccepted::SameAsSpeech,
        inputs: ALL_INPUTS,
    })
}

fn pcm(sample_rate: u32, channels: u8) -> Format {
    Format {
        sample_rate,
        channels,
    }
}

/// 车机上一根手指的一次变化，位置是画面内的比例。
fn touch(pointer: u8, phase: Phase, x: u16, y: u16) -> SourceRequest {
    SourceRequest::Feedback(Feedback::Input(Entered::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio(x),
            y: Ratio(y),
        },
    })))
}

fn key(key: Key, pressed: bool) -> SourceRequest {
    SourceRequest::Feedback(Feedback::Input(Entered::Key { key, pressed }))
}

fn turn(turn: Turn) -> SourceRequest {
    SourceRequest::Feedback(Feedback::Input(Entered::Rotary(turn)))
}

fn appearance(appearance: Appearance) -> SourceRequest {
    SourceRequest::Feedback(Feedback::Appearance(appearance))
}

fn keyframe_needed() -> SourceRequest {
    SourceRequest::Feedback(Feedback::KeyframeNeeded)
}

/// 事件连接上的一条命令：一份输入设备的报告。
/// 触控屏的一份报告：两个触点各自的像素位置与是否按下。
fn touches(contacts: [Option<(u16, u16, bool)>; 2]) -> Value {
    let contacts = contacts.map(|contact| contact.map(|(x, y, down)| Contact { x, y, down }));
    report(Device::Touch.uuid(), &hid::touch_report(&contacts))
}

/// 一次按键或旋钮转动一格对应的两份报告：按下，随即归位。
fn clicked(click: hid::Click) -> [Value; 2] {
    [
        report(click.device.uuid(), click.pressed),
        report(click.device.uuid(), click.released),
    ]
}

fn listen(port: u16) -> Request {
    Request::Listen { port }
}

fn close(conn: ConnId) -> Request {
    Request::Close { conn }
}

fn config(sets: &[&[u8]]) -> SourceNotice {
    SourceNotice::Content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: annex_b(sets).into(),
    }))
}

fn picture(units: &[&[u8]], keyframe: bool, received: Instant) -> SourceNotice {
    SourceNotice::Content(Content::Video(VideoFrame {
        data: annex_b(units).into(),
        keyframe,
        received,
    }))
}

/// 被直接驱动的状态机，以及用例中代替其相邻各层的部分。
struct Driven {
    receiver: Strict<Receiver>,
    now: Instant,
    next: u32,
    /// 向上层报告的内容，按先后顺序。
    reported: Vec<SourceNotice>,
    /// 向下层对连接与端口提出的要求，按先后顺序。
    asked: Vec<Request>,
    /// 向下层对数据报提出的要求，按先后顺序。
    datagrams: Vec<datagram::Request>,
    /// 交给下层保存的配对记录，按先后顺序。
    kept: Vec<Phones>,
    /// 向配件身份提出的要求，按先后顺序。
    attests: Vec<identity::Request>,
    /// 等待执行的计算。
    tasks: VecDeque<Task>,
    /// 计算不立即执行，保留在 `tasks` 中。
    holding: bool,
}

impl Driven {
    /// 刚构造的状态机，持有给定的配对记录。它在构造时即在三个端口上监听，并绑定时间同步端口与各种声音的端口。
    fn new(phones: Phones) -> Self {
        let mut driven = Driven {
            receiver: Strict::new(Receiver::new(settings(), phones)),
            now: Instant::from_origin(Duration::from_secs(3)),
            next: 0,
            reported: Vec::new(),
            asked: Vec::new(),
            datagrams: Vec::new(),
            kept: Vec::new(),
            attests: Vec::new(),
            tasks: VecDeque::new(),
            holding: false,
        };
        driven.settle();
        assert_eq!(
            driven.asked(),
            [listen(CONTROL), listen(SCREEN), listen(EVENTS)]
        );
        let bound = [TIMING, 7300, 7301, 7302, 7303, 7304, 7305];
        assert_eq!(
            driven.datagrams(),
            bound.map(|port| datagram::Request::Bind { port })
        );
        driven
    }

    /// 车主的手机已构成呼叫、会话已按报告的能力下达给定计划的状态机，以及该手机。
    fn started(phones: Phones, plan: Plan) -> (Self, Phone) {
        let mut driven = Driven::new(phones);
        let phone = Phone::calling(&mut driven);
        assert_eq!(driven.reported(), [offer()]);
        driven.command(SourceRequest::Start(plan));
        assert_eq!(driven.asked(), []);
        (driven, phone)
    }

    /// 已有车主手机配对记录的状态机：车主的手机已构成呼叫，计划也已下达。
    fn ready() -> (Self, Phone) {
        Driven::started(knowing(&[owner()]), plan())
    }

    /// 经过一段时间，并触发定时唤醒。
    fn pass(&mut self, time: Duration) {
        self.now = self.now + time;
        self.feed(Input::Tick);
    }

    /// 手机最近一次有字节到达是在 `heard` 时，等待它的字节到达的时限距此刻的时长。
    fn quiet_in(&self, heard: Instant) -> Option<Duration> {
        Some(QUIET_LIMIT - self.now.saturating_duration_since(heard))
    }

    /// 状态机要求的唤醒时刻距此刻的时长。
    fn wakes_in(&self) -> Option<Duration> {
        let wake = self.receiver.next_wake()?;
        Some(wake.saturating_duration_since(self.now))
    }

    /// 执行当前应执行的全部动作；计算立即算出并送回，除非要求保留。
    fn settle(&mut self) {
        loop {
            while let Some(output) = self.receiver.poll_output(self.now) {
                match output {
                    Output::Above(notice) => self.reported.push(notice),
                    Output::Below(Either::Left(Either::Left(request))) => self.asked.push(request),
                    Output::Below(Either::Left(Either::Right(request))) => {
                        self.datagrams.push(request);
                    }
                    Output::Below(Either::Right(Either::Left(phones))) => self.kept.push(phones),
                    Output::Below(Either::Right(Either::Right(request))) => {
                        self.attests.push(request);
                    }
                    Output::Job(task) => self.tasks.push_back(task),
                }
            }
            if self.holding {
                return;
            }
            let Some(task) = self.tasks.pop_front() else {
                return;
            };
            self.receiver.handle(self.now, Input::Done(task.run()));
        }
    }

    fn feed(&mut self, input: InputOf<Receiver>) {
        self.receiver.handle(self.now, input);
        self.settle();
    }

    fn command(&mut self, command: SourceRequest) {
        self.feed(Input::Above(command));
    }

    fn below(&mut self, notice: Notice) {
        self.feed(Input::Below(Either::Left(Either::Left(notice))));
    }

    /// 配件身份给出一项答复。
    fn identified(&mut self, notice: identity::Notice) {
        self.feed(Input::Below(Either::Right(Either::Right(notice))));
    }

    /// 向配件身份提出的、尚未被用例取走的要求。
    fn attests(&mut self) -> Vec<identity::Request> {
        mem::take(&mut self.attests)
    }

    /// 车主的手机在某个端口上建立连接，给出连接的编号。
    fn connect(&mut self, port: u16) -> ConnId {
        self.connect_from(PHONE, port)
    }

    /// 地址为 `address` 的手机在某个端口上建立连接，给出连接的编号。
    fn connect_from(&mut self, address: IpAddr, port: u16) -> ConnId {
        self.next += 1;
        let conn = ConnId(self.next);
        self.below(Notice::Accepted {
            port,
            conn,
            from: SocketAddr::new(address, 49_152),
        });
        conn
    }

    /// 手机在一条连接上发来字节。
    fn send(&mut self, conn: ConnId, bytes: &[u8]) {
        self.below(Notice::Data {
            conn,
            bytes: BytesMut::from(bytes),
        });
    }

    /// 手机关闭一条连接。
    fn hang_up(&mut self, conn: ConnId) {
        self.below(Notice::Closed { conn });
    }

    /// 配件当前要在该连接上发送的字节，至多 `budget` 个。
    fn sent_within(&mut self, conn: ConnId, budget: usize) -> Vec<u8> {
        let mut out = Segments::new();
        self.receiver.poll_transmit(
            self.now,
            Either::Left(Either::Left(conn)),
            budget,
            &mut out,
            &mut Top,
        );
        self.settle();
        out.parts().concat()
    }

    /// 配件当前要在该连接上发送的全部字节。
    fn sent(&mut self, conn: ConnId) -> Vec<u8> {
        self.sent_within(conn, usize::MAX)
    }

    /// 取走至此向上层报告的内容。
    fn reported(&mut self) -> Vec<SourceNotice> {
        mem::take(&mut self.reported)
    }

    /// 取走至此向下层提出的要求。
    fn asked(&mut self) -> Vec<Request> {
        mem::take(&mut self.asked)
    }

    /// 取走至此向下层对数据报提出的要求。
    fn datagrams(&mut self) -> Vec<datagram::Request> {
        mem::take(&mut self.datagrams)
    }

    /// 数据报端口 `port` 上收到 `from` 发来的一份数据报。
    fn datagram(&mut self, port: u16, from: SocketAddr, payload: &[u8]) {
        let received = datagram::Notice::Received {
            port,
            from,
            payload: BytesMut::from(payload),
        };
        self.feed(Input::Below(Either::Left(Either::Right(received))));
    }
}

/// 手机一侧：一条控制连接。
struct Phone {
    identity: Identity,
    conn: ConnId,
    cseq: u32,
    /// 验证通过之后才有。
    sealed: Option<Sealed>,
    /// 验证得到的共享值。
    shared: Vec<u8>,
}

impl Phone {
    /// 一部手机在控制端口上建立连接。乘客的手机另有它的地址。
    fn connect(driven: &mut Driven, identity: Identity) -> Phone {
        let riding = identity.id() == passenger().id();
        let address = if riding { RIDER } else { PHONE };
        Phone::connect_at(driven, identity, address)
    }

    /// 一部手机自地址 `address` 在控制端口上建立连接。
    fn connect_at(driven: &mut Driven, identity: Identity, address: IpAddr) -> Phone {
        Phone {
            identity,
            conn: driven.connect_from(address, CONTROL),
            cseq: 0,
            sealed: None,
            shared: Vec::new(),
        }
    }

    /// 车主的手机建立连接并通过验证：构成当前呼叫。
    fn calling(driven: &mut Driven) -> Phone {
        let mut phone = Phone::connect(driven, owner());
        assert!(phone.verify(driven));
        phone
    }

    /// 一条请求在线上的字节：验证通过之后是加密的。
    fn wire(&mut self, method: &str, uri: &str, body: &[u8]) -> Vec<u8> {
        self.cseq += 1;
        let plain = written(method, uri, Some(self.cseq), body, Version::Rtsp);
        match &mut self.sealed {
            Some(sealed) => sealed.seal(&plain),
            None => plain,
        }
    }

    /// 配件当前在该连接上发来的各条应答。
    fn replies(&mut self, driven: &mut Driven) -> Vec<Response> {
        let wire = driven.sent(self.conn);
        let plain = match &mut self.sealed {
            Some(sealed) => sealed.open(&wire),
            None => wire,
        };
        support::responses(&plain)
    }

    /// 发送一条请求，不等待应答。
    fn send(&mut self, driven: &mut Driven, method: &str, uri: &str, body: &[u8]) {
        let wire = self.wire(method, uri, body);
        driven.send(self.conn, &wire);
    }

    /// 发送一条请求，给出其应答。
    fn ask(&mut self, driven: &mut Driven, method: &str, uri: &str, body: &[u8]) -> Response {
        let wire = self.wire(method, uri, body);
        driven.send(self.conn, &wire);
        let wire = driven.sent(self.conn);
        let plain = match &mut self.sealed {
            Some(sealed) => sealed.open(&wire),
            None => wire,
        };
        response(&plain)
    }

    /// 发送一条正文为属性列表的请求，给出应答中的属性列表。
    fn ask_about(&mut self, driven: &mut Driven, method: &str, uri: &str, body: &Value) -> Value {
        let body = plist::serialize(body).expect("可以序列化");
        plist_of(&self.ask(driven, method, uri, &body))
    }

    /// 完成配对的六步。
    fn pair(&mut self, driven: &mut Driven) {
        let mut pairing = phone::Setup::new(self.identity.clone(), PIN, counting(0x30));
        let second = self.ask(driven, "POST", "/pair-setup", &pairing.first());
        let third = pairing.third(&second.body).expect("第 2 步的应答可以解析");
        let fourth = self.ask(driven, "POST", "/pair-setup", &third);
        let fifth = pairing.fifth(&fourth.body).expect("口令相同");
        let sixth = self.ask(driven, "POST", "/pair-setup", &fifth);
        let paired = pairing.sixth(&sixth.body).expect("配对完成");
        assert_eq!(paired.key, accessory().public());
    }

    /// 一部手机自地址 `address` 建立连接，提出验证的第 1 步，不等待应答。
    fn knocking(
        driven: &mut Driven,
        identity: Identity,
        address: IpAddr,
    ) -> (Phone, phone::Verify) {
        let mut phone = Phone::connect_at(driven, identity, address);
        let verifying =
            phone::Verify::new(phone.identity.clone(), accessory().public(), counting(0x40));
        phone.send(driven, "POST", "/pair-verify", &verifying.first());
        (phone, verifying)
    }

    /// 车主的手机建立连接并通过验证。它的验证被推迟时，等到约定的时刻。
    fn calling_in_time(driven: &mut Driven) -> Phone {
        let (mut phone, verifying) = Phone::knocking(driven, owner(), PHONE);
        let mut replies = phone.replies(driven);
        while replies.is_empty() {
            let wait = driven.wakes_in().expect("推迟的验证约定了开始的时刻");
            driven.pass(wait);
            replies = phone.replies(driven);
        }
        assert!(phone.verified(driven, &verifying, &replies[0]));
        phone
    }

    /// 完成验证的四步。通过之后，该连接加密。
    fn verify(&mut self, driven: &mut Driven) -> bool {
        let verifying =
            phone::Verify::new(self.identity.clone(), accessory().public(), counting(0x40));
        let second = self.ask(driven, "POST", "/pair-verify", &verifying.first());
        self.verified(driven, &verifying, &second)
    }

    /// 验证的后两步：`second` 是配件对第 1 步的应答。
    fn verified(
        &mut self,
        driven: &mut Driven,
        verifying: &phone::Verify,
        second: &Response,
    ) -> bool {
        let Some((third, shared)) = verifying.third(&second.body) else {
            return false;
        };
        let fourth = self.ask(driven, "POST", "/pair-verify", &third);
        if !phone::accepted(&fourth.body, 4) {
            return false;
        }
        self.shared = shared.as_bytes().to_vec();
        self.sealed = Some(Sealed::new(&self.shared, Channel::Control));
        true
    }

    /// 完成验证，不等待最后一步的应答：用于通过验证之后随即被关闭的连接。
    fn verify_unanswered(&mut self, driven: &mut Driven) {
        let verifying =
            phone::Verify::new(self.identity.clone(), accessory().public(), counting(0x40));
        let second = self.ask(driven, "POST", "/pair-verify", &verifying.first());
        let (third, _) = verifying
            .third(&second.body)
            .expect("第 2 步的应答可以解析");
        self.send(driven, "POST", "/pair-verify", &third);
    }

    /// 建立会话：不带流的 `SETUP`，列出手机提议的功能，不给出时间同步端口。给出配件的应答。
    fn open_session(&mut self, driven: &mut Driven, proposed: &[&str]) -> Value {
        let proposed = proposed.iter().map(|name| Value::string(name)).collect();
        let request = Value::dict([("features", Value::Array(proposed))]);
        self.ask_about(driven, "SETUP", "rtsp://box/1", &request)
    }

    /// 建立会话，并给出手机的时间同步端口。给出配件的应答。
    fn open_session_timed(&mut self, driven: &mut Driven, timing_port: u16) -> Value {
        let request = Value::dict([("timingPort", Value::integer(timing_port))]);
        self.ask_about(driven, "SETUP", "rtsp://box/1", &request)
    }

    /// 打开若干路流：每一路给出种类与流的编号。给出配件的应答。
    fn open_streams(&mut self, driven: &mut Driven, asked: &[(i64, u64)]) -> Value {
        let stream = |(kind, connection): &(i64, u64)| {
            Value::dict([
                ("type", Value::integer(*kind)),
                ("streamConnectionID", Value::uint64(*connection)),
            ])
        };
        let request = Value::dict([("streams", Value::Array(asked.iter().map(stream).collect()))]);
        self.ask_about(driven, "SETUP", "rtsp://box/1", &request)
    }

    /// 关闭若干路流，或（未指明时）整个会话。
    fn tear_down(&mut self, driven: &mut Driven, kinds: Option<&[i64]>) -> Response {
        let body = kinds.map(|kinds| {
            let stream = |kind: &i64| Value::dict([("type", Value::integer(*kind))]);
            let request =
                Value::dict([("streams", Value::Array(kinds.iter().map(stream).collect()))]);
            plist::serialize(&request).expect("可以序列化").to_vec()
        });
        self.ask(
            driven,
            "TEARDOWN",
            "rtsp://box/1",
            &body.unwrap_or_default(),
        )
    }

    /// 打开一路声音：流的种类、用途、表示格式的标志位、流的编号。给出手机一侧该路声音的发送端。
    fn open_sound(
        &mut self,
        driven: &mut Driven,
        kind: Kind,
        purpose: &str,
        bit: u64,
        connection: u64,
    ) -> Speaker {
        let asked = Value::Array(vec![sound_asked(kind, purpose, bit, connection)]);
        let reply = self.ask_about(
            driven,
            "SETUP",
            "rtsp://box/1",
            &Value::dict([("streams", asked)]),
        );
        assert_eq!(
            reply,
            streams::streams_reply(vec![sound_answered(kind, connection)])
        );
        self.speaker(kind, connection)
    }

    /// 在控制连接上声明主声音当前的持有方与长期归属。
    fn say_main_audio(&mut self, driven: &mut Driven, entity: Entity, permanent: Entity) {
        let said = modes::modes_changed(entity, permanent);
        let body = plist::serialize(&said).expect("可以序列化");
        let reply = self.ask(driven, "POST", "/command", &body);
        assert_eq!((reply.status, reply.body.len()), (200, 0));
    }

    /// 打开一路主声音并请求车机麦克风的声音。给出配件的应答。
    fn open_microphone(
        &mut self,
        driven: &mut Driven,
        purpose: &str,
        bit: u64,
        connection: u64,
        port: u16,
    ) -> Value {
        let asked = Value::Array(vec![microphone_asked(purpose, bit, connection, port)]);
        self.ask_about(
            driven,
            "SETUP",
            "rtsp://box/1",
            &Value::dict([("streams", asked)]),
        )
    }

    /// 手机一侧麦克风声音的接收端：密钥按该流的编号派生。
    fn listener(&self, connection: u64) -> audio::Receiver {
        audio::Receiver::phone(&self.shared, connection)
    }

    /// 手机一侧一路声音的发送端：目的端口为该种流的数据端口，密钥按该流的编号派生。
    fn speaker(&self, kind: Kind, connection: u64) -> Speaker {
        Speaker {
            port: sound_ports(kind).0,
            sender: audio::Sender::phone(&self.shared, connection),
        }
    }

    /// 查询各路声音的近况，给出应答。
    fn feedback(&mut self, driven: &mut Driven) -> Response {
        self.ask(driven, "POST", "/feedback", b"")
    }

    /// 建立事件连接。
    fn events(&self, driven: &mut Driven) -> Events {
        Events {
            conn: driven.connect(EVENTS),
            sealed: Sealed::new(&self.shared, Channel::Events),
            commands: rtsp::Decoder::new(),
        }
    }

    /// 打开画面流，并建立画面连接。
    fn show(&mut self, driven: &mut Driven, connection: u64) -> Screen {
        let reply = self.open_streams(driven, &[(110, connection)]);
        assert_eq!(
            reply,
            streams::streams_reply(vec![streams::screen_reply(SCREEN)])
        );
        self.screen(driven, connection)
    }

    /// 建立画面连接，按编号为 `connection` 的流的密钥发送画面。
    fn screen(&self, driven: &mut Driven, connection: u64) -> Screen {
        Screen {
            conn: driven.connect(SCREEN),
            writer: Writer::new(&screen::Key::derive(&self.shared, connection)),
        }
    }
}

/// 手机一侧：事件端口上的连接。
struct Events {
    conn: ConnId,
    sealed: Sealed,
    commands: rtsp::Decoder,
}

impl Events {
    /// 配件当前在该连接上发来的明文，至多取 `budget` 个字节的密文。
    fn plain(&mut self, driven: &mut Driven, budget: usize) -> Vec<u8> {
        let wire = driven.sent_within(self.conn, budget);
        self.sealed.open(&wire)
    }

    /// 配件当前在该连接上发来的各条命令的正文。
    fn said(&mut self, driven: &mut Driven) -> Vec<Value> {
        let plain = self.plain(driven, usize::MAX);
        self.commands.push(&plain);
        let mut said = Vec::new();
        while let Some(command) = self.commands.poll_request().expect("可以解析") {
            assert_eq!(
                (command.method.as_str(), command.uri.as_str()),
                ("POST", "/command")
            );
            said.push(plist::parse(&command.body).expect("可以解析"));
        }
        said
    }
}

/// 手机一侧：一路声音的发送端。
struct Speaker {
    /// 配件接收该路声音的端口。
    port: u16,
    sender: audio::Sender,
}

impl Speaker {
    /// 发送一包：线上的字节，占 `frames` 个采样帧。
    fn play(&mut self, driven: &mut Driven, samples: &[u8], frames: u32) {
        let packet = self
            .sender
            .seal(samples, frames, &mut BytesMut::new())
            .expect("可以封装");
        driven.datagram(self.port, SocketAddr::new(PHONE, 60_000), &packet);
    }
}

/// 手机一侧：画面端口上的连接。
struct Screen {
    conn: ConnId,
    writer: Writer,
}

impl Screen {
    /// 一个访问单元在线上的一条记录。
    fn record(&mut self, units: &[&[u8]]) -> BytesMut {
        let mut wire = BytesMut::new();
        self.writer
            .frame(&length_prefixed(units), &mut wire)
            .expect("长度未超出上限");
        wire
    }

    /// 发送一条配置记录。
    fn configure(&mut self, driven: &mut Driven, record: &[u8]) {
        let mut wire = BytesMut::new();
        self.writer
            .plain(1, record, &mut wire)
            .expect("长度未超出上限");
        driven.send(self.conn, &wire);
    }

    /// 发送一个访问单元。
    fn frame(&mut self, driven: &mut Driven, units: &[&[u8]]) {
        let wire = self.record(units);
        driven.send(self.conn, &wire);
    }
}

/// 当前呼叫建立会话，并建立事件连接与画面连接。此前向下层提出的要求均已取走。
fn projecting(driven: &mut Driven, phone: &mut Phone) -> (Events, Screen) {
    phone.open_session(driven, &["viewAreas"]);
    let events = phone.events(driven);
    let screen = phone.show(driven, 77);
    assert_eq!(driven.asked(), []);
    (events, screen)
}

/// 有呼叫正在投屏的状态机：车主的手机，及其事件连接与画面连接。
fn projection() -> (Driven, Phone, Events, Screen) {
    let (mut driven, mut phone) = Driven::ready();
    let (events, screen) = projecting(&mut driven, &mut phone);
    (driven, phone, events, screen)
}

/// 有呼叫正在输出画面的投屏：事件连接开头的命令已取走，画面连接上已收到参数集与一个关键帧，
/// 此后又经过两秒；待触发的定时唤醒只有等待手机的字节到达的一项。
fn showing() -> (Driven, Phone, Events, Screen) {
    let (mut driven, phone, mut events, mut screen) = projection();
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    screen.frame(&mut driven, &[IDR]);
    assert_eq!(driven.reported().len(), 2);
    driven.pass(Duration::from_secs(2));
    assert_eq!(
        driven.wakes_in(),
        Some(QUIET_LIMIT - Duration::from_secs(2))
    );
    (driven, phone, events, screen)
}

/// 小于 [`SIZE`] 的另一种画面尺寸。
const SMALLER: Size = Size {
    width: 800,
    height: 480,
};

#[test]
fn the_offer_is_reported_when_a_phone_becomes_a_call() {
    let mut driven = Driven::new(knowing(&[owner(), passenger()]));
    assert_eq!(driven.reported(), []);
    assert_eq!((CONTROL, SCREEN, EVENTS), (7000, 7100, 7200));

    // 已建立连接但尚未通过验证的手机，不视为已有呼叫。
    let mut phone = Phone::connect(&mut driven, owner());
    assert_eq!(phone.ask(&mut driven, "OPTIONS", "*", b"").status, 200);
    assert_eq!(driven.reported(), []);

    assert!(phone.verify(&mut driven));
    assert_eq!(driven.reported(), [offer()]);

    // 又一次呼叫取代当前呼叫：会话已知该端点的能力，不再报告。
    // 先前的手机满 `ALIVE` 没有字节到达：另一部手机可以取代它。
    driven.pass(ALIVE);
    let mut newer = Phone::connect(&mut driven, passenger());
    assert!(newer.verify(&mut driven));
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), [close(phone.conn)]);
}

#[test]
fn the_call_s_requests_that_need_the_plan_wait_for_it() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut phone = Phone::calling(&mut driven);
    driven.reported();

    phone.send(&mut driven, "GET", "/info", b"");
    phone.send(&mut driven, "OPTIONS", "*", b"");
    assert_eq!(
        phone.replies(&mut driven).len(),
        0,
        "计划尚未下达，暂不应答；其后的请求也暂不处理"
    );

    driven.command(SourceRequest::Start(plan()));

    let told = phone.replies(&mut driven);
    assert_eq!(told.len(), 2, "等待中的请求已应答，其后的请求继续处理");
    assert_eq!(
        plist_of(&told[0]),
        capabilities(&plan_of(Codec::H264, SIZE))
    );
    assert_eq!(told[1].body.len(), 0);
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);

    // 计划已下达，此后的请求立即应答。
    let again = plist_of(&phone.ask(&mut driven, "GET", "/info", b""));
    assert_eq!(again, capabilities(&plan_of(Codec::H264, SIZE)));
}

#[test]
fn a_session_asked_for_before_the_plan_waits_for_it_too() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut phone = Phone::calling(&mut driven);
    let request = Value::dict([("features", Value::Array(vec![Value::string("viewAreas")]))]);
    let request = plist::serialize(&request).expect("可以序列化");

    phone.send(&mut driven, "SETUP", "rtsp://box/1", &request);
    assert_eq!(phone.replies(&mut driven).len(), 0);

    driven.command(SourceRequest::Start(plan()));
    let told = phone.replies(&mut driven);
    assert_eq!(told.len(), 1);
    assert_eq!(
        plist_of(&told[0]),
        streams::session_reply(EVENTS, TIMING, &["viewAreas"])
    );
}

#[test]
fn requests_that_need_no_plan_are_answered_before_it_arrives() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut phone = Phone::calling(&mut driven);
    driven.reported();
    let command =
        plist::serialize(&Value::dict([("type", Value::string("x"))])).expect("可以序列化");

    for (method, uri, body) in [
        ("RECORD", "rtsp://box/1", &b""[..]),
        ("POST", "/feedback", &b""[..]),
        ("POST", "/command", &command[..]),
        ("TEARDOWN", "rtsp://box/1", &b""[..]),
    ] {
        let reply = phone.ask(&mut driven, method, uri, body);
        assert_eq!((reply.status, reply.body.len()), (200, 0), "{method} {uri}");
    }

    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);
}

#[test]
fn the_capability_list_is_told_only_to_the_call() {
    // 没有呼叫：未通过验证的连接请求能力表时，关闭该连接；不为它报告能力。
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut stranger = Phone::connect(&mut driven, passenger());
    stranger.send(&mut driven, "GET", "/info", b"");
    assert_eq!(driven.asked(), [close(stranger.conn)]);
    assert_eq!(driven.reported(), []);

    // 有呼叫且计划已下达：其他连接请求能力表时，同样关闭该连接。
    let (mut driven, mut phone) = Driven::ready();
    let mut stranger = Phone::connect(&mut driven, passenger());
    stranger.send(&mut driven, "GET", "/info", b"");
    assert_eq!(driven.asked(), [close(stranger.conn)]);
    assert_eq!(driven.sent(stranger.conn), []);
    assert_eq!(driven.reported(), []);
    assert_eq!(phone.ask(&mut driven, "GET", "/info", b"").status, 200);
}

#[test]
fn a_plan_that_arrives_while_no_call_is_on_is_ignored() {
    // 尚未有过呼叫。
    let mut driven = Driven::new(knowing(&[owner()]));
    driven.command(SourceRequest::Start(plan()));
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);
    let mut phone = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), [offer()]);
    phone.send(&mut driven, "GET", "/info", b"");
    assert_eq!(phone.replies(&mut driven).len(), 0, "该计划未被保留");

    // 呼叫已结束，会话为它下达的计划此时才到达。
    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    driven.command(SourceRequest::Start(plan()));
    // 手机来了就走：它再来时，验证推迟到约定的时刻才开始。
    driven.pass(RETURN_AFTER[0]);
    let mut back = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), [offer()]);
    back.send(&mut driven, "GET", "/info", b"");
    assert_eq!(back.replies(&mut driven).len(), 0);

    // 没有呼叫时，尺寸不可用的计划同样被忽略。
    driven.hang_up(back.conn);
    driven.reported();
    let no_picture = Plan {
        video: None,
        ..plan()
    };
    driven.command(SourceRequest::Start(no_picture));
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_same_plan_again_changes_nothing() {
    let (mut driven, phone, _events, _screen) = projection();

    driven.command(SourceRequest::Start(plan()));

    assert_eq!(driven.asked(), []);
    assert_eq!(driven.reported(), []);
    assert_eq!(
        driven.wakes_in(),
        Some(FIRST_PICTURE_CHECKS[0]),
        "只有等待第一幅画面的定时唤醒"
    );
    assert_eq!(driven.kept, [], "已配对的手机再次接入，记录未变时不再保存");
    assert_eq!(phone.conn, ConnId(1));
}

#[test]
fn a_changed_plan_hangs_up_on_the_call_and_waits_for_the_phone_to_return() {
    let (mut driven, phone, events, screen) = projection();
    let mut waiting = Phone::connect(&mut driven, passenger());

    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));

    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(driven.reported(), [], "不视为结束");
    assert_eq!(driven.wakes_in(), Some(RETURN_LIMIT));
    assert_eq!(
        waiting.ask(&mut driven, "OPTIONS", "*", b"").status,
        200,
        "未通过验证的连接不属于当前呼叫，予以保留"
    );

    // 手机在时限之内重新接入：继续投屏，不再报告能力；新的计划已经下达。
    driven.pass(RETURN_LIMIT - Duration::from_millis(1));
    assert_eq!(driven.reported(), []);
    let mut again = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), []);
    assert_eq!(
        driven.wakes_in(),
        Some(SCREEN_LIMIT),
        "此后等待的是它打开画面流"
    );
    let told = plist_of(&again.ask(&mut driven, "GET", "/info", b""));
    assert_eq!(told, capabilities(&plan_of(Codec::H264, SMALLER)));

    driven.pass(RETURN_LIMIT);
    assert_eq!(driven.reported(), [], "手机重新接入之后不再按该时限计时");
    assert_eq!(driven.asked(), []);
    assert_eq!(RETURN_LIMIT, Duration::from_secs(15));
}

#[test]
fn a_phone_that_does_not_return_after_a_changed_plan_is_given_up() {
    let (mut driven, _phone, _events, _screen) = projection();
    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
    driven.asked();

    // 等待期间计划再次变更：时限不重新计算，也没有连接需要关闭。
    driven.pass(Duration::from_secs(10));
    driven.command(SourceRequest::Start(plan()));
    assert_eq!(driven.asked(), []);
    assert_eq!(
        driven.wakes_in(),
        Some(RETURN_LIMIT - Duration::from_secs(10))
    );

    driven.pass(RETURN_LIMIT - Duration::from_secs(10) - Duration::from_millis(1));
    assert_eq!(driven.reported(), []);
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(driven.asked(), []);

    // 计划已作废：手机再次接入时重新报告能力，它请求的能力表等待新的计划。
    let mut back = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), [offer()]);
    back.send(&mut driven, "GET", "/info", b"");
    assert_eq!(back.replies(&mut driven).len(), 0);
}

#[test]
fn only_the_phone_that_was_hung_up_on_can_return_after_a_changed_plan() {
    let (mut driven, mut phone) = Driven::started(knowing(&[owner(), passenger()]), plan());
    projecting(&mut driven, &mut phone);
    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
    driven.asked();
    driven.reported();

    // 另一部手机在等待期间通过验证：予以关闭，等待继续，时限不变。
    driven.pass(Duration::from_secs(10));
    turned_away(&mut driven);
    assert_eq!(
        driven.wakes_in(),
        Some(RETURN_LIMIT - Duration::from_secs(10))
    );

    // 被关闭的手机随即再来：它的验证推迟到约定的时刻才开始。
    let (mut knocking, _) = Phone::knocking(&mut driven, passenger(), RIDER);
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    driven.pass(RETURN_AFTER[0] - Duration::from_millis(1));
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    driven.pass(Duration::from_millis(1));
    assert_eq!(knocking.replies(&mut driven).len(), 1);
    driven.hang_up(knocking.conn);

    // 等待期间计划再次变更之后，等待的仍是原先的手机。
    driven.command(SourceRequest::Start(plan()));
    turned_away(&mut driven);

    // 原先的手机重新接入：继续投屏，不再报告能力。
    let mut again = Phone::connect(&mut driven, owner());
    assert!(again.verify(&mut driven));
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);
    assert_eq!(driven.wakes_in(), Some(SCREEN_LIMIT));
}

#[test]
fn once_the_wait_for_the_return_is_given_up_another_phone_is_admitted() {
    let (mut driven, mut phone) = Driven::started(knowing(&[owner(), passenger()]), plan());
    projecting(&mut driven, &mut phone);
    driven.reported();
    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
    driven.pass(RETURN_LIMIT);
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    driven.asked();

    let mut other = Phone::connect(&mut driven, passenger());
    assert!(other.verify(&mut driven));
    assert_eq!(driven.reported(), [offer()]);
    assert_eq!(driven.asked(), []);
}

#[test]
fn a_phone_that_never_opens_the_screen_stream_is_given_up() {
    let (mut driven, mut phone) = Driven::ready();
    assert_eq!(driven.wakes_in(), Some(SCREEN_LIMIT));

    // 手机建立会话、取得能力表、应答各项请求，只是不打开画面流：时限不因此推迟。
    phone.open_session(&mut driven, &["viewAreas"]);
    let events = phone.events(&mut driven);
    phone.ask(&mut driven, "GET", "/info", b"");
    assert_eq!(phone.feedback(&mut driven).status, 200);
    driven.asked();
    driven.pass(SCREEN_LIMIT - Duration::from_millis(1));
    assert_eq!(driven.reported(), []);

    driven.pass(Duration::from_millis(1));

    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    assert_eq!(driven.asked(), [close(phone.conn), close(events.conn)]);
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(SCREEN_LIMIT, Duration::from_secs(20));
}

#[test]
fn once_the_screen_stream_was_opened_the_phone_may_close_it_and_stay() {
    let (mut driven, mut phone, _events, screen) = showing();
    assert_eq!(
        driven.wakes_in(),
        Some(QUIET_LIMIT - Duration::from_secs(2)),
        "画面流已经打开：不再按等待画面流的时限计时"
    );

    // 手机关闭画面流而保留呼叫，此后仍按时有字节到达：等待画面流的时限不重新计时。
    assert_eq!(phone.tear_down(&mut driven, Some(&[110])).status, 200);
    assert_eq!(driven.asked(), [close(screen.conn)]);
    assert_eq!(driven.wakes_in(), Some(QUIET_LIMIT));
    for _ in 0..=SCREEN_LIMIT.as_secs() / 2 {
        driven.pass(Duration::from_secs(2));
        let reply = phone.ask(&mut driven, "POST", "/feedback", b"");
        assert_eq!(reply.status, 200);
    }
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_phone_that_goes_quiet_after_opening_the_screen_stream_is_given_up() {
    let (mut driven, phone, events, screen) = showing();
    let since = Duration::from_secs(2);

    driven.pass(QUIET_LIMIT - since - Duration::from_millis(1));
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);

    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(QUIET_LIMIT, Duration::from_secs(15));
}

#[test]
fn bytes_on_any_connection_of_the_call_put_off_giving_the_phone_up() {
    for arriving in 0..3 {
        let (mut driven, mut phone, mut events, mut screen) = showing();
        driven.pass(Duration::from_secs(10));
        match arriving {
            0 => {
                let reply = phone.ask(&mut driven, "POST", "/feedback", b"");
                assert_eq!(reply.status, 200);
            }
            1 => {
                let asking = written("POST", "/command", Some(9), b"", Version::Rtsp);
                let asking = events.sealed.seal(&asking);
                driven.send(events.conn, &asking);
            }
            _ => screen.frame(&mut driven, &[SLICE]),
        }
        driven.reported();
        assert_eq!(driven.wakes_in(), Some(QUIET_LIMIT), "第 {arriving} 种");

        driven.pass(QUIET_LIMIT - Duration::from_millis(1));
        assert_eq!(driven.reported(), [], "第 {arriving} 种");
        driven.pass(Duration::from_millis(1));
        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::Timeout)],
            "第 {arriving} 种"
        );
    }
}

#[test]
fn the_wait_for_the_screen_stream_runs_from_the_later_of_the_call_and_the_plan() {
    // 呼叫先于计划：计划下达之前不计时，自计划下达起计时。
    let mut driven = Driven::new(knowing(&[owner()]));
    let _phone = Phone::calling(&mut driven);
    assert_eq!(driven.wakes_in(), None);
    driven.pass(SCREEN_LIMIT);
    assert_eq!(driven.reported(), [offer()]);
    driven.command(SourceRequest::Start(plan()));
    assert_eq!(driven.wakes_in(), Some(SCREEN_LIMIT));

    // 同一份计划再次下达：不重新计时。
    driven.pass(Duration::from_secs(5));
    driven.command(SourceRequest::Start(plan()));
    assert_eq!(
        driven.wakes_in(),
        Some(SCREEN_LIMIT - Duration::from_secs(5))
    );

    // 手机重新建立呼叫，取代先前的呼叫：自新的呼叫建立起重新计时。
    let _newer = Phone::calling(&mut driven);
    assert_eq!(driven.wakes_in(), Some(SCREEN_LIMIT));
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_wait_for_the_screen_stream_ends_with_the_call() {
    let (mut driven, phone) = Driven::ready();

    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    assert_eq!(driven.wakes_in(), None);

    // 会话要求停止时同样不再计时。
    let (mut driven, _phone) = Driven::ready();
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.wakes_in(), None);
    driven.pass(SCREEN_LIMIT);
    assert_eq!(driven.reported(), []);
}

#[test]
fn of_the_waits_for_the_screen_stream_and_the_next_time_question_the_earlier_wakes_the_machine() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    assert_eq!(driven.wakes_in(), Some(timing::INTERVAL));

    // 距时限不足一次询问的间隔时，先到的是时限。
    driven.pass(SCREEN_LIMIT - Duration::from_millis(400));
    assert_eq!(driven.wakes_in(), Some(Duration::from_millis(400)));
    assert_eq!(driven.reported(), []);
    driven.pass(Duration::from_millis(400));
    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
}

#[test]
fn the_wait_for_the_phone_is_noticed_as_over_by_whatever_comes_next() {
    let (mut driven, _phone, _events, _screen) = projection();
    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
    driven.asked();

    // 时限已过，首先到来的不是定时唤醒，而是一条新建立的连接。
    driven.now = driven.now + RETURN_LIMIT;
    driven.connect(CONTROL);

    assert_eq!(driven.reported(), [SourceNotice::Ended(EndReason::Timeout)]);
}

#[test]
fn a_plan_the_phone_cannot_draw_ends_as_a_failed_negotiation() {
    let no_picture = Plan {
        video: None,
        ..plan()
    };
    let odd = plan_of(
        Codec::H264,
        Size {
            width: 1281,
            height: 720,
        },
    );
    for refused in [no_picture, odd] {
        // 第一份计划的画面尺寸即不可用。
        let mut driven = Driven::new(knowing(&[owner()]));
        let mut asking = Phone::calling(&mut driven);
        asking.send(&mut driven, "GET", "/info", b"");
        driven.reported();
        driven.command(SourceRequest::Start(refused.clone()));
        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::NegotiationFailed)]
        );
        assert_eq!(driven.asked(), [close(asking.conn)]);

        // 投屏期间变更为画面尺寸不可用的计划。
        let (mut driven, phone, events, screen) = projection();
        driven.command(SourceRequest::Start(refused.clone()));
        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::NegotiationFailed)]
        );
        assert_eq!(
            driven.asked(),
            [close(phone.conn), close(events.conn), close(screen.conn)]
        );
        Phone::calling(&mut driven);
        assert_eq!(driven.reported(), [offer()], "下一次呼叫重新报告能力");

        // 等待手机重新接入期间变更为画面尺寸不可用的计划。
        let (mut driven, _phone, _events, _screen) = projection();
        driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
        driven.command(SourceRequest::Start(refused));
        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::NegotiationFailed)]
        );
        assert_eq!(driven.wakes_in(), None);
    }
}

#[test]
fn the_capability_list_describes_the_planned_screen() {
    for codec in [Codec::H264, Codec::H265] {
        let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), plan_of(codec, SIZE));

        let told = plist_of(&phone.ask(&mut driven, "GET", "/info", b""));

        assert_eq!(told, capabilities(&plan_of(codec, SIZE)), "{codec:?}");
    }
    assert_ne!(
        capabilities(&plan_of(Codec::H264, SIZE)),
        capabilities(&plan_of(Codec::H265, SIZE))
    );
}

#[test]
fn a_phone_that_pairs_is_handed_down_to_be_kept_and_then_gets_through_verification() {
    let mut driven = Driven::new(Phones::new());
    let mut phone = Phone::connect(&mut driven, owner());

    phone.pair(&mut driven);
    assert_eq!(driven.kept, [knowing(&[owner()])]);
    assert_eq!(driven.reported(), [], "配对完成并不构成呼叫");

    assert!(phone.verify(&mut driven));
    assert_eq!(driven.kept.len(), 1, "它已排在最后，记录未变");
    assert_eq!(driven.reported(), [offer()]);
    driven.command(SourceRequest::Start(plan()));
    let reply = phone.open_session(&mut driven, &["viewAreas"]);
    assert_eq!(
        reply,
        streams::session_reply(EVENTS, TIMING, &["viewAreas"])
    );
}

#[test]
fn a_phone_seen_again_moves_to_the_end_of_the_record() {
    let mut driven = Driven::new(knowing(&[owner(), passenger()]));

    let mut first = Phone::connect(&mut driven, owner());
    assert!(first.verify(&mut driven));
    assert_eq!(driven.kept, [knowing(&[passenger(), owner()])]);

    // 先前的手机满 `ALIVE` 没有字节到达：另一部手机可以取代它。
    driven.pass(ALIVE);
    let mut second = Phone::connect(&mut driven, passenger());
    assert!(second.verify(&mut driven));
    assert_eq!(driven.kept.len(), 2);
    assert_eq!(driven.kept[1], knowing(&[owner(), passenger()]));
}

/// 一部没有配对的手机在一条新的连接上提出配对的第 1 步。给出该连接，以及应答的状态码；连接被关闭时没有应答。
fn setting_up(driven: &mut Driven) -> (ConnId, Option<u16>) {
    let mut stranger = Phone::connect(driven, passenger());
    let pairing = phone::Setup::new(stranger.identity.clone(), PIN, counting(0x30));
    stranger.send(driven, "POST", "/pair-setup", &pairing.first());
    let replies = support::responses(&driven.sent(stranger.conn));
    (stranger.conn, replies.first().map(|reply| reply.status))
}

#[test]
fn pairing_can_be_started_only_so_many_times_in_a_while() {
    let mut driven = Driven::new(knowing(&[owner()]));

    // 相隔 4 秒的四次均得到应答。每次之后手机断开，未通过验证的连接因此不会超出上限。
    for _ in 0..MOST_SETUPS {
        let (conn, status) = setting_up(&mut driven);
        assert_eq!(status, Some(200));
        driven.hang_up(conn);
        driven.pass(Duration::from_secs(4));
    }
    assert_eq!(driven.asked(), []);

    // 第一次开始之后不足 `SETUP_WINDOW`：提出配对的连接被关闭，没有应答。
    driven.pass(SETUP_WINDOW - Duration::from_secs(16) - Duration::from_millis(1));
    let (conn, status) = setting_up(&mut driven);
    assert_eq!(status, None);
    assert_eq!(driven.asked(), [close(conn)]);

    // 已配对的手机的验证不受此限。
    let mut known = Phone::connect(&mut driven, owner());
    assert!(known.verify(&mut driven));
    driven.hang_up(known.conn);
    driven.reported();

    // 满 `SETUP_WINDOW`：最早的一次不再计入，可以再开始一次；其后的一次仍被关闭。
    driven.pass(Duration::from_millis(1));
    let (conn, status) = setting_up(&mut driven);
    assert_eq!(status, Some(200));
    driven.hang_up(conn);
    let (conn, status) = setting_up(&mut driven);
    assert_eq!(status, None);
    assert_eq!(driven.asked(), [close(conn)]);

    assert_eq!(MOST_SETUPS, 4);
    assert_eq!(SETUP_WINDOW, Duration::from_secs(20));
}

#[test]
fn a_pairing_that_was_refused_for_being_one_too_many_does_not_count() {
    let mut driven = Driven::new(knowing(&[owner()]));
    for _ in 0..MOST_SETUPS {
        let (conn, status) = setting_up(&mut driven);
        assert_eq!(status, Some(200));
        driven.hang_up(conn);
    }

    // 被关闭的各次不推迟下一次可以开始的时刻。
    for _ in 0..3 {
        driven.pass(Duration::from_secs(5));
        let (conn, status) = setting_up(&mut driven);
        assert_eq!(status, None);
        assert_eq!(driven.asked(), [close(conn)]);
    }
    driven.pass(Duration::from_secs(5));
    let (_, status) = setting_up(&mut driven);
    assert_eq!(status, Some(200));
}

/// 车主的手机构成呼叫之后随即断开控制连接。
fn gone_at_once(driven: &mut Driven, phone: &Phone) {
    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [offer(), SourceNotice::Ended(EndReason::PeerClosed)]
    );
}

#[test]
fn a_phone_whose_calls_end_at_once_has_its_next_verification_put_off_longer_each_time() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let first = Phone::calling(&mut driven);
    gone_at_once(&mut driven, &first);

    let longest = RETURN_AFTER[RETURN_AFTER.len() - 1];
    for wait in RETURN_AFTER.into_iter().chain([longest, longest]) {
        // 手机随即再来：验证的第 1 步直到约定的时刻才得到应答。
        let (mut phone, verifying) = Phone::knocking(&mut driven, owner(), PHONE);
        assert_eq!(phone.replies(&mut driven).len(), 0);
        assert_eq!(driven.wakes_in(), Some(wait));
        driven.pass(wait - Duration::from_millis(1));
        assert_eq!(phone.replies(&mut driven).len(), 0);
        driven.pass(Duration::from_millis(1));
        let replies = phone.replies(&mut driven);
        assert_eq!(replies.len(), 1);
        assert_eq!(driven.wakes_in(), None);

        // 其后的各步随即得到应答。它构成呼叫之后又随即断开。
        assert!(phone.verified(&mut driven, &verifying, &replies[0]));
        gone_at_once(&mut driven, &phone);
    }
    assert_eq!(
        RETURN_AFTER.map(|wait| wait.as_secs()),
        [1, 2, 4, 8, 16, 30]
    );
}

#[test]
fn a_call_that_lasted_lets_the_phone_back_at_once_and_starts_the_count_over() {
    let mut driven = Driven::new(knowing(&[owner()]));
    for _ in 0..2 {
        let phone = Phone::calling_in_time(&mut driven);
        driven.hang_up(phone.conn);
    }

    // 呼叫存续差 1 毫秒满 `BRIEF`：仍计入其中，是接连的第三次。
    let phone = Phone::calling_in_time(&mut driven);
    driven.pass(BRIEF - Duration::from_millis(1));
    driven.hang_up(phone.conn);
    let (knocking, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[2]));
    driven.hang_up(knocking.conn);
    driven.pass(RETURN_AFTER[2]);

    // 呼叫存续满 `BRIEF`：手机再来时随即得到应答。
    let phone = Phone::calling(&mut driven);
    driven.pass(BRIEF);
    driven.hang_up(phone.conn);
    let back = Phone::calling(&mut driven);

    // 此后又随即断开：推迟的时长从头算起。
    driven.hang_up(back.conn);
    let (mut knocking, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[0]));
    assert_eq!(BRIEF, Duration::from_secs(10));
}

#[test]
fn a_call_that_lasted_starts_the_count_over_for_its_own_address_only() {
    let mut driven = Driven::new(knowing(&[owner(), passenger()]));
    let older = Phone::calling(&mut driven);
    driven.reported();
    // 乘客的手机被关闭一次。
    turned_away(&mut driven);

    // 车主的手机的呼叫存续满 `BRIEF` 之后结束：乘客的手机的次数不受影响。
    driven.pass(BRIEF);
    driven.hang_up(older.conn);
    let mut other = Phone::connect(&mut driven, passenger());
    assert!(other.verify(&mut driven));
    driven.hang_up(other.conn);
    let (mut knocking, _) = Phone::knocking(&mut driven, passenger(), RIDER);
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[1]), "接连的第二次");
}

#[test]
fn a_call_the_session_stops_is_not_held_against_the_phone() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let first = Phone::calling(&mut driven);
    driven.hang_up(first.conn);
    driven.pass(RETURN_AFTER[0]);

    // 会话要求停止：呼叫被转接盒关闭。手机随即再来时随即得到应答。
    let stopped = Phone::calling(&mut driven);
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.asked(), [close(stopped.conn)]);
    let back = Phone::calling(&mut driven);

    // 此前的次数并不因此从头算起：手机又随即断开时，是接连的第二次。
    driven.hang_up(back.conn);
    let (mut knocking, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[1]));
}

#[test]
fn a_call_that_breaks_the_rules_at_once_is_held_against_the_phone() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let record = hevc_record(&[(32, &[HEVC_VPS]), (33, &[HEVC_SPS]), (34, &[HEVC_PPS])]);
    screen.configure(&mut driven, &record);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );

    let (mut knocking, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(knocking.replies(&mut driven).len(), 0);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[0]));
}

#[test]
fn a_phone_turned_away_after_verifying_has_its_next_verification_put_off() {
    let (mut driven, mut older) = Driven::started(knowing(&[owner(), passenger()]), plan());
    driven.reported();
    turned_away(&mut driven);

    for wait in &RETURN_AFTER[..3] {
        // 乘客的手机随即再来：验证的第 1 步直到约定的时刻才得到应答。
        let (mut knocking, verifying) = Phone::knocking(&mut driven, passenger(), RIDER);
        assert_eq!(knocking.replies(&mut driven).len(), 0);
        driven.pass(*wait - Duration::from_millis(1));
        assert_eq!(knocking.replies(&mut driven).len(), 0);

        // 车主的手机的请求随即得到应答。
        let reply = older.ask(&mut driven, "POST", "/feedback", b"");
        assert_eq!(reply.status, 200);

        driven.pass(Duration::from_millis(1));
        let replies = knocking.replies(&mut driven);
        assert_eq!(replies.len(), 1);

        // 车主的手机仍在：乘客的手机通过验证之后再次被关闭。
        let (third, _) = verifying
            .third(&replies[0].body)
            .expect("第 2 步的应答可以解析");
        knocking.send(&mut driven, "POST", "/pair-verify", &third);
        assert_eq!(driven.asked(), [close(knocking.conn)]);
        assert_eq!(driven.reported(), []);
    }
}

#[test]
fn a_verification_is_put_off_only_for_the_address_it_was_earned_by() {
    let mut driven = Driven::new(knowing(&[owner(), passenger()]));
    let first = Phone::calling(&mut driven);
    driven.hang_up(first.conn);

    let (mut held, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(held.replies(&mut driven).len(), 0);

    // 另一个地址上的手机随即得到应答，并构成呼叫。
    let mut other = Phone::connect(&mut driven, passenger());
    assert!(other.verify(&mut driven));
}

#[test]
fn only_the_first_step_of_a_verification_is_put_off() {
    let mut driven = Driven::new(knowing(&[owner()]));
    // 一条连接上的验证已进行到第 2 步。
    let (mut early, verifying) = Phone::knocking(&mut driven, owner(), PHONE);
    let second = support::response(&driven.sent(early.conn));
    let quick = Phone::calling(&mut driven);
    driven.hang_up(quick.conn);
    driven.reported();

    // 配对的第 1 步不在推迟之列。
    let mut stranger = Phone::connect_at(&mut driven, passenger(), PHONE);
    let pairing = phone::Setup::new(stranger.identity.clone(), PIN, counting(0x30));
    stranger.send(&mut driven, "POST", "/pair-setup", &pairing.first());
    assert_eq!(stranger.replies(&mut driven).len(), 1);

    // 已开始的验证的后一步随即得到应答。
    assert!(early.verified(&mut driven, &verifying, &second));
    assert_eq!(driven.reported(), [offer()]);
}

#[test]
fn a_connection_that_goes_while_its_verification_is_put_off_is_forgotten() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let first = Phone::calling(&mut driven);
    driven.hang_up(first.conn);
    let (knocking, _) = Phone::knocking(&mut driven, owner(), PHONE);
    assert_eq!(driven.wakes_in(), Some(RETURN_AFTER[0]));
    driven.reported();

    driven.hang_up(knocking.conn);
    assert_eq!(driven.wakes_in(), None);
    driven.pass(RETURN_AFTER[0]);
    assert_eq!(driven.asked(), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn only_so_many_addresses_are_remembered_and_the_earliest_makes_room() {
    let address = |index: usize| IpAddr::V4(Ipv4Addr::new(192, 168, 50, 100 + index as u8));
    let mut driven = Driven::new(knowing(&[owner()]));
    for index in 0..=MOST_LEAVERS {
        let mut phone = Phone::connect_at(&mut driven, owner(), address(index));
        assert!(phone.verify(&mut driven));
        driven.hang_up(phone.conn);
        driven.pass(Duration::from_millis(1));
    }

    // 约定的时刻最早的一个地址已不在记录之中：来自它的验证随即开始。
    let (mut earliest, _) = Phone::knocking(&mut driven, owner(), address(0));
    assert_eq!(earliest.replies(&mut driven).len(), 1);
    for index in [1, MOST_LEAVERS] {
        let (mut held, _) = Phone::knocking(&mut driven, owner(), address(index));
        assert_eq!(held.replies(&mut driven).len(), 0, "第 {index} 个地址");
    }
    assert_eq!(MOST_LEAVERS, 8);
}

#[test]
fn a_verification_put_off_for_an_address_no_longer_remembered_starts_at_once() {
    let address = |index: usize| IpAddr::V4(Ipv4Addr::new(192, 168, 50, 100 + index as u8));
    let mut driven = Driven::new(knowing(&[owner()]));
    // 第一个地址上的手机接入之后随即断开，随即再来：它的验证推迟开始。
    let mut first = Phone::connect_at(&mut driven, owner(), address(0));
    assert!(first.verify(&mut driven));
    driven.hang_up(first.conn);
    let (mut held, _) = Phone::knocking(&mut driven, owner(), address(0));

    // 其后各个地址上的手机同样如此。记录已满时，约定的时刻最早的第一个地址被移除：
    // 它被推迟的验证随即开始，不再等待约定的时刻。
    for index in 1..=MOST_LEAVERS {
        assert_eq!(held.replies(&mut driven).len(), 0, "第 {index} 个地址之前");
        driven.pass(Duration::from_millis(1));
        let mut phone = Phone::connect_at(&mut driven, owner(), address(index));
        assert!(phone.verify(&mut driven));
        driven.hang_up(phone.conn);
    }
    assert_eq!(held.replies(&mut driven).len(), 1);
}

#[test]
fn a_phone_that_never_paired_does_not_become_a_call() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut stranger = Phone::connect(&mut driven, passenger());

    assert!(!stranger.verify(&mut driven));
    assert_eq!(driven.kept, []);
    assert_eq!(driven.reported(), []);

    // 未通过验证即请求建立会话：请求不应在当前阶段出现，只关闭该连接。
    stranger.send(&mut driven, "SETUP", "rtsp://box/1", b"");
    assert_eq!(driven.asked(), [close(stranger.conn)]);
    assert_eq!(driven.reported(), []);
    let events = driven.connect(EVENTS);
    assert_eq!(driven.asked(), [close(events)], "没有呼叫");
}

#[test]
fn opening_the_session_names_the_event_port_and_the_features_in_use() {
    let large = Size {
        width: 2560,
        height: 1440,
    };
    let cases: [(Codec, Size, &[&str], &[&str]); 4] = [
        (
            Codec::H264,
            SIZE,
            &["viewAreas", "hevc", "h.264Level5.1"],
            &["viewAreas"],
        ),
        (
            Codec::H265,
            SIZE,
            &["viewAreas", "hevc", "h.264Level5.1"],
            &["hevc", "viewAreas"],
        ),
        (
            Codec::H264,
            large,
            &["viewAreas", "hevc", "h.264Level5.1"],
            &["viewAreas", "h.264Level5.1"],
        ),
        (Codec::H265, SIZE, &["hevc"], &["hevc"]),
    ];
    for (codec, size, proposed, enabled) in cases {
        let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), plan_of(codec, size));

        let reply = phone.open_session(&mut driven, proposed);

        assert_eq!(reply, streams::session_reply(EVENTS, TIMING, enabled));
    }
}

#[test]
fn the_event_connection_opens_with_the_time_of_day_and_the_phone_is_answered_on_it() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session(&mut driven, &[]);
    let mut events = phone.events(&mut driven);
    assert_eq!(driven.asked(), []);

    // 每次只允许发送几个字节：分多次发送完毕，合并之后仍是同一条命令。
    let mut plain = events.plain(&mut driven, 7);
    assert_eq!(plain, [], "一帧尚未到齐");
    plain.extend(events.plain(&mut driven, usize::MAX));
    let mut requests = rtsp::Decoder::new();
    requests.push(&plain);
    let command = requests
        .poll_request()
        .expect("可以解析")
        .expect("一条命令");
    assert_eq!(
        (command.method.as_str(), command.uri.as_str()),
        ("POST", "/command")
    );
    assert_eq!(command.headers.get("CSeq"), Some("1"));
    assert_eq!(
        plist::parse(&command.body).expect("可以解析"),
        Value::dict([
            ("type", Value::string("setNightMode")),
            ("params", Value::dict([("nightMode", Value::Bool(false))])),
        ])
    );
    assert_eq!(requests.poll_request(), Ok(None));
    assert_eq!(
        events.plain(&mut driven, usize::MAX),
        [],
        "没有其他待发送的内容"
    );

    // 手机在该连接上发来请求：回复一个空的应答。
    let asking = written("POST", "/command", Some(9), b"", Version::Rtsp);
    let asking = events.sealed.seal(&asking);
    driven.send(events.conn, &asking);
    let reply = response(&events.plain(&mut driven, usize::MAX));
    assert_eq!((reply.status, reply.headers.get("CSeq")), (200, Some("9")));
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_connection_on_a_port_the_call_has_not_opened_is_closed_at_once() {
    let mut driven = Driven::new(knowing(&[owner()]));
    for port in [EVENTS, SCREEN] {
        let conn = driven.connect(port);
        assert_eq!(driven.asked(), [close(conn)], "尚无呼叫");
    }

    let mut phone = Phone::calling(&mut driven);
    driven.command(SourceRequest::Start(plan()));
    let early = driven.connect(SCREEN);
    assert_eq!(driven.asked(), [close(early)], "当前呼叫尚未打开画面流");
    let elsewhere = driven.connect(7001);
    assert_eq!(
        driven.asked(),
        [close(elsewhere)],
        "不是任何一个已监听的端口"
    );

    phone.show(&mut driven, 5);
    assert_eq!(driven.asked(), []);
    assert_eq!(driven.reported(), [offer()]);
}

#[test]
fn pictures_reach_the_layer_above_from_the_first_keyframe_on() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let now = driven.now;

    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    assert_eq!(driven.reported(), [config(&[SPS, PPS])]);

    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), [], "关键帧之前的画面不向上层交付");

    screen.frame(&mut driven, &[IDR]);
    assert_eq!(driven.reported(), [picture(&[IDR], true, now)]);

    driven.now = now + Duration::from_millis(20);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(
        driven.reported(),
        [picture(&[SLICE], false, now + Duration::from_millis(20))]
    );
    assert_eq!(driven.asked(), []);
}

#[test]
fn parameter_sets_carried_inside_a_frame_make_the_configuration_too() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let now = driven.now;

    screen.frame(&mut driven, &[PPS, IDR]);
    assert_eq!(driven.reported(), [], "只有图像参数集，尚不能解码");

    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );

    // 片之前带有一个更换过的参数集：配置随之更新，该帧自身带有参数集，正常向上层交付。
    screen.frame(&mut driven, &[OTHER_PPS, SLICE]);
    assert_eq!(
        driven.reported(),
        [
            config(&[SPS, OTHER_PPS]),
            picture(&[OTHER_PPS, SLICE], false, now)
        ]
    );
}

#[test]
fn after_parameter_sets_change_on_their_own_the_next_picture_must_be_a_keyframe() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let now = driven.now;
    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    screen.frame(&mut driven, &[IDR]);
    driven.reported();

    // 相同的参数集再次到达，无论是单独一条记录还是不带画面的一帧：没有任何变化。
    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    screen.frame(&mut driven, &[SPS, PPS]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), [picture(&[SLICE], false, now)]);

    // 单独到达一个更换过的参数集，没有画面。
    screen.frame(&mut driven, &[OTHER_PPS]);
    assert_eq!(driven.reported(), [config(&[SPS, OTHER_PPS])]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), [], "等待关键帧");
    screen.frame(&mut driven, &[IDR]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(
        driven.reported(),
        [picture(&[IDR], true, now), picture(&[SLICE], false, now)]
    );
}

#[test]
fn pictures_that_arrive_before_the_parameter_sets_wait_for_a_keyframe_after_them() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let now = driven.now;

    screen.frame(&mut driven, &[IDR]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), []);

    // 参数集随一帧非关键帧的画面到齐：该帧同样不向上层交付。
    screen.frame(&mut driven, &[SPS, PPS, SLICE]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), [config(&[SPS, PPS])]);

    screen.frame(&mut driven, &[IDR]);
    assert_eq!(driven.reported(), [picture(&[IDR], true, now)]);
}

#[test]
fn an_hevc_plan_brings_hevc_pictures() {
    let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), plan_of(Codec::H265, SIZE));
    let (_events, mut screen) = projecting(&mut driven, &mut phone);
    let now = driven.now;
    let record = hevc_record(&[(32, &[HEVC_VPS]), (33, &[HEVC_SPS]), (34, &[HEVC_PPS])]);

    screen.configure(&mut driven, &record);
    screen.frame(&mut driven, &[HEVC_TRAILING]);
    screen.frame(&mut driven, &[HEVC_IDR]);
    screen.frame(&mut driven, &[HEVC_TRAILING]);

    assert_eq!(
        driven.reported(),
        [
            SourceNotice::Content(Content::VideoConfig(VideoConfig {
                codec: Codec::H265,
                parameter_sets: annex_b(&[HEVC_VPS, HEVC_SPS, HEVC_PPS]).into(),
            })),
            picture(&[HEVC_IDR], true, now),
            picture(&[HEVC_TRAILING], false, now),
        ]
    );
}

#[test]
fn pictures_in_another_codec_than_planned_end_the_projection() {
    let (mut driven, _phone, _events, mut screen) = projection();
    let record = hevc_record(&[(32, &[HEVC_VPS]), (33, &[HEVC_SPS]), (34, &[HEVC_PPS])]);

    screen.configure(&mut driven, &record);

    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn a_second_connection_on_a_port_takes_the_place_of_the_first() {
    let (mut driven, phone, events, mut screen) = projection();
    let now = driven.now;
    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    screen.frame(&mut driven, &[IDR]);
    driven.reported();

    let mut newer = phone.screen(&mut driven, 77);
    assert_eq!(driven.asked(), [close(screen.conn)]);
    // 新的连接从头开始：密钥的计数、参数集、等待关键帧的状态，均不延续先前的连接。
    newer.frame(&mut driven, &[SLICE]);
    assert_eq!(driven.reported(), []);
    newer.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );

    let mut newer = phone.events(&mut driven);
    assert_eq!(driven.asked(), [close(events.conn)]);
    assert!(
        !newer.plain(&mut driven, usize::MAX).is_empty(),
        "开头的命令重新发送一次"
    );
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_connection_from_another_address_cannot_take_the_place_of_the_call_s() {
    let (mut driven, phone, mut events, mut screen) = projection();
    let now = driven.now;
    events.plain(&mut driven, usize::MAX);

    for port in [EVENTS, SCREEN] {
        let stranger = driven.connect_from(BYSTANDER, port);
        assert_eq!(driven.asked(), [close(stranger)], "端口 {port}");
        driven.send(stranger, b"not from the phone");
        assert_eq!(driven.asked(), []);
    }
    assert_eq!(driven.reported(), []);

    // 当前呼叫的两条连接不受影响。
    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );
    driven.command(appearance(Appearance::Night));
    assert!(!events.plain(&mut driven, usize::MAX).is_empty());
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
}

#[test]
fn opening_the_screen_again_closes_the_connection_of_the_earlier_one() {
    let (mut driven, mut phone, _events, screen) = projection();
    let now = driven.now;

    let mut again = phone.show(&mut driven, 78);
    assert_eq!(driven.asked(), [close(screen.conn)]);

    again.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)],
        "按新的编号派生密钥"
    );
}

#[test]
fn tearing_the_screen_down_closes_its_connection_and_keeps_the_call() {
    for named in [Some(&[110][..]), Some(&[100, 110][..]), None] {
        let (mut driven, mut phone, events, screen) = projection();

        let reply = phone.tear_down(&mut driven, named);

        assert_eq!((reply.status, reply.body.len()), (200, 0));
        assert_eq!(driven.asked(), [close(screen.conn)], "{named:?}");
        assert_eq!(driven.reported(), []);
        let refused = phone.screen(&mut driven, 77);
        assert_eq!(driven.asked(), [close(refused.conn)], "画面流已关闭");
        // 事件连接保留，呼叫仍然存在：再次打开画面流时正常处理。
        phone.show(&mut driven, 79);
        assert_eq!(driven.asked(), []);
        assert_ne!(events.conn, screen.conn);
    }
}

#[test]
fn a_teardown_that_does_not_name_the_screen_or_comes_from_elsewhere_leaves_it() {
    let (mut driven, mut phone, _events, mut screen) = projection();
    let now = driven.now;

    let reply = phone.tear_down(&mut driven, Some(&[100, 102]));
    assert_eq!(reply.status, 200);

    let mut other = Phone::connect(&mut driven, passenger());
    let reply = other.tear_down(&mut driven, None);
    assert_eq!(reply.status, 200);

    assert_eq!(driven.asked(), []);
    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );
}

#[test]
fn requests_with_nothing_to_tell_get_an_empty_reply() {
    let (mut driven, mut phone) = Driven::ready();
    let command =
        plist::serialize(&Value::dict([("type", Value::string("x"))])).expect("可以序列化");

    for (method, uri, body) in [
        ("RECORD", "rtsp://box/1", &b""[..]),
        ("POST", "/feedback", &b""[..]),
        ("POST", "/command", &command[..]),
    ] {
        let reply = phone.ask(&mut driven, method, uri, body);
        assert_eq!((reply.status, reply.body.len()), (200, 0), "{method} {uri}");
    }

    // 正文不是字典的 `SETUP` 应答一个空字典；只请求了声音的，一路都不应答。
    let not_a_dictionary = Value::Array(vec![Value::integer(1)]);
    assert_eq!(
        phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &not_a_dictionary),
        Value::dict([])
    );
    assert_eq!(
        phone.open_streams(&mut driven, &[(100, 3), (102, 4)]),
        streams::streams_reply(Vec::new())
    );
    assert_eq!(driven.asked(), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_phone_closing_its_control_connection_ends_the_projection() {
    let (mut driven, phone, events, screen) = projection();
    let mut waiting = Phone::connect(&mut driven, passenger());

    driven.hang_up(phone.conn);

    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    assert_eq!(
        driven.asked(),
        [close(events.conn), close(screen.conn)],
        "手机自行关闭的连接不再关闭"
    );
    assert_eq!(
        waiting.ask(&mut driven, "OPTIONS", "*", b"").status,
        200,
        "未通过验证的连接不属于当前呼叫，予以保留"
    );

    // 手机重新接入并构成新的呼叫：重新报告能力，它请求的能力表等待新的计划。
    // 手机来了就走：它再来时，验证推迟到约定的时刻才开始。
    driven.pass(RETURN_AFTER[0]);
    let mut back = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), [offer()]);
    back.send(&mut driven, "GET", "/info", b"");
    assert_eq!(back.replies(&mut driven).len(), 0);
    driven.command(SourceRequest::Start(plan()));
    assert_eq!(back.replies(&mut driven).len(), 1);
    assert_eq!(driven.asked(), []);
}

#[test]
fn the_phone_closing_any_other_connection_does_not_end_the_projection() {
    let (mut driven, phone, events, screen) = projection();
    let now = driven.now;
    let waiting = driven.connect(CONTROL);

    for conn in [waiting, events.conn, screen.conn] {
        driven.hang_up(conn);
    }
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), [], "手机关闭的连接不再关闭");

    // 两个端口均已空闲：再次建立连接时正常处理。
    let mut events = phone.events(&mut driven);
    assert!(!events.plain(&mut driven, usize::MAX).is_empty());
    let mut screen = phone.screen(&mut driven, 77);
    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );
    assert_eq!(driven.asked(), []);

    // 结束时只关闭仍未断开的连接。
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
}

#[test]
fn bytes_against_the_rules_on_any_connection_of_the_call_end_the_projection() {
    for which in 0..3 {
        let (mut driven, phone, events, screen) = projection();
        let conn = [phone.conn, events.conn, screen.conn][which];

        // 长度字段为 4 个字节的一帧，校验值不符；在画面端口上则是一条无法解析的记录。
        driven.send(conn, &[4, 0, 0, 0, 0, 0xAA, 0xBB, 0xCC, 0xDD]);
        driven.send(conn, &[0x55; 160]);

        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::Internal)],
            "{which}"
        );
        assert_eq!(
            driven.asked(),
            [close(phone.conn), close(events.conn), close(screen.conn)],
            "{which}"
        );
    }
}

#[test]
fn bytes_against_the_rules_on_an_unverified_connection_close_only_that_connection() {
    let (mut driven, mut phone, _events, _screen) = projection();
    let stranger = driven.connect(CONTROL);

    driven.send(stranger, b"not a request at all\r\n\r\n");

    assert_eq!(driven.asked(), [close(stranger)]);
    assert_eq!(driven.reported(), []);
    // 此后到达的字节无人接收。
    driven.send(stranger, b"OPTIONS * RTSP/1.0\r\n\r\n");
    assert_eq!(driven.sent(stranger), []);
    assert_eq!(driven.asked(), []);
    assert_eq!(
        phone.ask(&mut driven, "RECORD", "rtsp://box/1", b"").status,
        200
    );
}

#[test]
fn a_newer_call_takes_over_from_the_older_one_without_an_end() {
    let (mut driven, mut older) = Driven::started(knowing(&[owner()]), plan());
    let (events, mut screen) = projecting(&mut driven, &mut older);
    let now = driven.now;
    let mut newer = Phone::connect(&mut driven, owner());

    assert!(newer.verify(&mut driven));

    assert_eq!(
        driven.asked(),
        [close(older.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(driven.reported(), []);

    // 被取代的呼叫的连接上再次收到字节：无人接收。
    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(driven.reported(), []);

    newer.open_session(&mut driven, &[]);
    let mut screen = newer.show(&mut driven, 12);
    screen.frame(&mut driven, &[SPS, PPS, IDR]);
    assert_eq!(
        driven.reported(),
        [config(&[SPS, PPS]), picture(&[SPS, PPS, IDR], true, now)]
    );
    assert_eq!(driven.asked(), []);

    // 被取代的呼叫的连接已经关闭，结束时不再关闭一次。
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.asked(), [close(newer.conn), close(screen.conn)]);
}

#[test]
fn a_connection_that_arrived_before_the_call_s_cannot_take_over_from_it() {
    let mut driven = Driven::new(knowing(&[owner()]));
    let mut given_up = Phone::connect(&mut driven, owner());
    let mut phone = Phone::calling(&mut driven);
    driven.command(SourceRequest::Start(plan()));
    let (events, screen) = projecting(&mut driven, &mut phone);
    driven.reported();

    // 已被手机放弃的连接，此时才完成验证。
    given_up.verify_unanswered(&mut driven);

    assert_eq!(driven.asked(), [close(given_up.conn)]);
    assert_eq!(driven.reported(), []);
    assert_eq!(
        phone.ask(&mut driven, "RECORD", "rtsp://box/1", b"").status,
        200
    );
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
}

/// 乘客的手机接入并通过验证，其连接随即被关闭，不向上层报告。
fn turned_away(driven: &mut Driven) {
    refused(driven, passenger());
}

/// 一部已配对的手机接入并通过验证，其连接随即被关闭：不向上层报告，配对记录不变。
fn refused(driven: &mut Driven, identity: Identity) {
    let kept = driven.kept.len();
    let mut other = Phone::connect(driven, identity);
    other.verify_unanswered(driven);
    assert_eq!(driven.asked(), [close(other.conn)]);
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.kept.len(), kept, "被关闭的连接不改变配对记录");
}

#[test]
fn another_phone_cannot_take_over_from_a_phone_that_is_still_heard_from() {
    // 车主的手机正在投屏，它最近一次有字节到达之后又经过 `quiet`。
    let after = |quiet: Duration| {
        let (mut driven, mut older) = Driven::started(knowing(&[owner(), passenger()]), plan());
        let (events, screen) = projecting(&mut driven, &mut older);
        driven.reported();
        driven.pass(quiet);
        (driven, older, events, screen)
    };

    let (mut driven, mut older, ..) = after(Duration::ZERO);
    turned_away(&mut driven);
    assert_eq!(
        older.ask(&mut driven, "RECORD", "rtsp://box/1", b"").status,
        200,
        "当前呼叫不受影响"
    );

    // 乘客的手机在不足 `ALIVE` 时提出验证，恰满 `ALIVE` 时通过：取代当前呼叫。
    // 乘客的手机此前发来的字节不计为车主的手机的字节。
    let (mut driven, older, events, screen) = after(ALIVE - Duration::from_millis(1));
    let (mut newer, verifying) = Phone::knocking(&mut driven, passenger(), RIDER);
    let second = support::response(&driven.sent(newer.conn));
    driven.pass(Duration::from_millis(1));
    assert!(newer.verified(&mut driven, &verifying, &second));
    assert_eq!(
        driven.asked(),
        [close(older.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(driven.reported(), []);

    // 不足 `ALIVE` 时通过验证：被关闭。
    let (mut driven, ..) = after(ALIVE - Duration::from_millis(1));
    turned_away(&mut driven);
    assert_eq!(ALIVE, Duration::from_secs(6));
}

#[test]
fn a_call_that_has_just_been_made_is_not_taken_over_by_another_phone() {
    let (mut driven, _older) = Driven::started(knowing(&[owner(), passenger()]), plan());
    driven.reported();

    // 呼叫建立之后尚无字节到达：自建立的时刻起计。
    driven.pass(ALIVE - Duration::from_millis(1));
    turned_away(&mut driven);
}

#[test]
fn bytes_on_any_connection_of_the_call_count_as_hearing_from_its_phone() {
    for arriving in 0..3 {
        let (mut driven, mut older) = Driven::started(knowing(&[owner(), passenger()]), plan());
        let (mut events, mut screen) = projecting(&mut driven, &mut older);
        driven.pass(ALIVE - Duration::from_millis(1));
        events.said(&mut driven);

        match arriving {
            0 => {
                let reply = older.ask(&mut driven, "POST", "/feedback", b"");
                assert_eq!(reply.status, 200);
            }
            1 => {
                let asking = written("POST", "/command", Some(9), b"", Version::Rtsp);
                let asking = events.sealed.seal(&asking);
                driven.send(events.conn, &asking);
            }
            _ => screen.frame(&mut driven, &[SLICE]),
        }
        driven.pass(Duration::from_millis(1));
        driven.reported();

        turned_away(&mut driven);
    }
}

/// 车主的手机构成呼叫而不再发送字节，满 `ALIVE` 之后乘客的手机取代它。给出乘客的手机。
fn taken_over(driven: &mut Driven) -> Phone {
    let mut first = Phone::connect(driven, owner());
    assert!(first.verify(driven));
    driven.pass(ALIVE);
    let mut second = Phone::connect(driven, passenger());
    assert!(second.verify(driven));
    assert_eq!(driven.asked(), [close(first.conn)]);
    driven.reported();
    second
}

#[test]
fn a_phone_that_took_the_call_from_another_keeps_it_for_a_while() {
    // 乘客的手机取代了车主的手机，此后没有字节到达，又经过 `waited`。
    let after = |waited: Duration| {
        let mut driven = Driven::new(knowing(&[owner(), passenger()]));
        let second = taken_over(&mut driven);
        driven.pass(waited);
        (driven, second)
    };

    // 满 `ALIVE` 时车主的手机仍不能取代它：它取代车主的手机尚不足 `TENURE`。
    let (mut driven, _) = after(ALIVE);
    refused(&mut driven, owner());
    let (mut driven, _) = after(TENURE - Duration::from_millis(1));
    refused(&mut driven, owner());

    let (mut driven, second) = after(TENURE);
    let mut back = Phone::connect(&mut driven, owner());
    assert!(back.verify(&mut driven));
    assert_eq!(driven.asked(), [close(second.conn)]);
    assert_eq!(
        driven.kept.last(),
        Some(&knowing(&[passenger(), owner()])),
        "构成呼叫时记入配对记录"
    );
    assert_eq!(TENURE, Duration::from_secs(45));
}

#[test]
fn the_time_a_phone_keeps_the_call_it_took_carries_over_when_it_calls_again() {
    // 乘客的手机取代车主的手机 10 秒之后再次接入，取代它先前的呼叫；自它取代车主的手机起共经过 `waited`。
    let after = |waited: Duration| {
        let mut driven = Driven::new(knowing(&[owner(), passenger()]));
        let second = taken_over(&mut driven);
        driven.pass(Duration::from_secs(10));
        let mut again = Phone::connect(&mut driven, passenger());
        assert!(again.verify(&mut driven));
        assert_eq!(driven.asked(), [close(second.conn)]);
        driven.pass(waited - Duration::from_secs(10));
        (driven, again)
    };

    // 余下的期限不因再次接入而作废，也不重新计算。
    let (mut driven, _) = after(TENURE - Duration::from_millis(1));
    refused(&mut driven, owner());
    let (mut driven, again) = after(TENURE);
    let mut back = Phone::connect(&mut driven, owner());
    assert!(back.verify(&mut driven));
    assert_eq!(driven.asked(), [close(again.conn)]);
}

#[test]
fn a_call_that_took_nothing_over_is_kept_only_while_it_is_heard_from() {
    let mut driven = Driven::new(knowing(&[owner(), passenger()]));
    let mut first = Phone::connect(&mut driven, owner());
    assert!(first.verify(&mut driven));
    // 同一部手机再次接入不是取代另一部手机。
    driven.pass(Duration::from_secs(1));
    let mut again = Phone::connect(&mut driven, owner());
    assert!(again.verify(&mut driven));
    driven.asked();

    driven.pass(ALIVE);
    let mut other = Phone::connect(&mut driven, passenger());
    assert!(other.verify(&mut driven));
    assert_eq!(driven.asked(), [close(again.conn)]);
}

#[test]
fn the_same_phone_takes_over_from_its_own_call_at_any_time() {
    let (mut driven, mut older) = Driven::started(knowing(&[owner(), passenger()]), plan());
    let (events, screen) = projecting(&mut driven, &mut older);
    assert_eq!(
        older.ask(&mut driven, "RECORD", "rtsp://box/1", b"").status,
        200
    );

    let mut again = Phone::connect(&mut driven, owner());
    assert!(again.verify(&mut driven));
    assert_eq!(
        driven.asked(),
        [close(older.conn), close(events.conn), close(screen.conn)]
    );
}

#[test]
fn unverified_connections_beyond_the_limit_push_out_the_oldest() {
    let (mut driven, mut phone) = Driven::ready();
    let waiting: Vec<ConnId> = (0..MOST_UNVERIFIED)
        .map(|_| driven.connect(CONTROL))
        .collect();
    assert_eq!(driven.asked(), [], "当前呼叫的控制连接不计入其中");

    let one_more = driven.connect(CONTROL);
    assert_eq!(driven.asked(), [close(waiting[0])]);

    let another = driven.connect(CONTROL);
    assert_eq!(driven.asked(), [close(waiting[1])]);

    assert_eq!(
        phone.ask(&mut driven, "RECORD", "rtsp://box/1", b"").status,
        200
    );
    assert_ne!(one_more, another);
    assert_eq!(MOST_UNVERIFIED, 4);
}

#[test]
fn stopping_closes_the_call_without_reporting_an_end() {
    let (mut driven, phone, events, screen) = projection();
    let mut waiting = Phone::connect(&mut driven, passenger());

    driven.command(SourceRequest::Stop(EndReason::Requested));

    assert_eq!(driven.reported(), [], "不报告结束");
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(
        waiting.ask(&mut driven, "OPTIONS", "*", b"").status,
        200,
        "未通过验证的连接不属于当前呼叫，予以保留"
    );

    // 计划作废，会话也不再保留该端点的能力：下一次呼叫重新报告能力，它请求的能力表等待新的计划。
    let mut back = Phone::calling(&mut driven);
    assert_eq!(driven.reported(), [offer()]);
    back.send(&mut driven, "GET", "/info", b"");
    assert_eq!(back.replies(&mut driven).len(), 0);

    // 等待手机重新接入期间要求停止：不再等待。
    driven.command(SourceRequest::Start(plan()));
    driven.command(SourceRequest::Start(plan_of(Codec::H264, SMALLER)));
    assert_eq!(driven.wakes_in(), Some(RETURN_LIMIT));
    driven.asked();
    driven.command(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.wakes_in(), None);
    driven.pass(RETURN_LIMIT);
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);
}

#[test]
fn a_computation_goes_back_to_the_connection_it_came_from() {
    let mut driven = Driven::new(knowing(&[owner()]));
    driven.holding = true;
    let mut gone = Phone::connect(&mut driven, owner());
    let mut first = Phone::connect(&mut driven, owner());
    let mut second = Phone::connect(&mut driven, owner());
    let verifying = phone::Verify::new(owner(), accessory().public(), counting(0x40));
    for phone in [&mut gone, &mut first, &mut second] {
        phone.send(&mut driven, "POST", "/pair-verify", &verifying.first());
    }
    assert_eq!(driven.tasks.len(), 3);
    driven.hang_up(gone.conn);

    // 后交出的计算先完成。
    while let Some(task) = driven.tasks.pop_back() {
        driven.feed(Input::Done(task.run()));
    }

    for phone in [&mut first, &mut second] {
        let replies = phone.replies(&mut driven);
        assert_eq!(replies.len(), 1);
        assert!(verifying.third(&replies[0].body).is_some());
    }
    assert_eq!(driven.sent(gone.conn), [], "连接已不存在的计算结果无处送达");
    assert_eq!(driven.asked(), []);
}

#[test]
fn replies_the_call_does_not_take_pile_up_only_to_a_limit() {
    let (mut driven, mut phone) = Driven::ready();
    phone.send(&mut driven, "GET", "/info", b"");
    let shortest = driven.sent(phone.conn).len();
    // 序号的位数增加时，应答相应增加几个字节。
    let longest = shortest + 8;

    let mut sent = 0;
    let ended = loop {
        phone.send(&mut driven, "GET", "/info", b"");
        sent += 1;
        let reported = driven.reported();
        if !reported.is_empty() {
            break reported;
        }
        assert!(sent <= MOST_UNSENT / shortest, "应当已经达到上限");
    };

    assert_eq!(ended, [SourceNotice::Ended(EndReason::Internal)]);
    assert!(sent > MOST_UNSENT / longest, "过早达到上限：{sent}");
    assert_eq!(driven.asked(), [close(phone.conn)]);
    assert_eq!(MOST_UNSENT, 1 << 20);
}

#[test]
fn a_touch_reaches_the_phone_as_a_report_in_pixels_of_the_planned_screen() {
    let (mut driven, _phone, mut events, _screen) = showing();

    driven.command(touch(0, Phase::Began, 0, u16::MAX));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((0, 719, true)), None])],
        "比例的终点是最后一个像素"
    );

    // 第二根手指按下时，报告中包含两根手指。
    driven.command(touch(1, Phase::Began, u16::MAX, 0));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((0, 719, true)), Some((1279, 0, true))])]
    );

    driven.command(touch(0, Phase::Ended, 0x8000, 0x8000));
    driven.command(touch(1, Phase::Cancelled, u16::MAX, 0));
    assert_eq!(
        events.said(&mut driven),
        [
            touches([Some((640, 360, false)), Some((1279, 0, true))]),
            touches([Some((640, 360, false)), Some((1279, 0, false))]),
        ]
    );
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.asked(), []);
}

#[test]
fn moves_the_phone_has_not_taken_yet_are_replaced_by_the_latest() {
    let (mut driven, _phone, mut events, _screen) = showing();

    driven.command(touch(0, Phase::Began, 0, 0));
    driven.command(touch(0, Phase::Moved, 0x4000, 0));
    driven.command(touch(0, Phase::Moved, 0x8000, 0));
    assert_eq!(
        events.said(&mut driven),
        [
            touches([Some((0, 0, true)), None]),
            touches([Some((640, 0, true)), None]),
        ]
    );

    // 已被取走的报告无法替换：再次移动时生成新的一份。
    driven.command(touch(0, Phase::Moved, u16::MAX, 0));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((1279, 0, true)), None])]
    );
}

#[test]
fn a_drag_out_and_back_the_phone_has_not_taken_yet_keeps_its_far_point() {
    let (mut driven, _phone, mut events, _screen) = showing();

    driven.command(touch(0, Phase::Began, 0, 0));
    driven.command(touch(0, Phase::Moved, 0x8000, 0));
    driven.command(touch(0, Phase::Moved, 0, 0));

    assert_eq!(
        events.said(&mut driven),
        [
            touches([Some((0, 0, true)), None]),
            touches([Some((640, 0, true)), None]),
            touches([Some((0, 0, true)), None]),
        ],
        "若只保留最后一份，手机看到的是在同一位置的一次点击"
    );

    // 手机取走过它离开按下位置的一份报告之后，拖出再返回时无需保留：排队中的移动报告只剩最新的一份。
    driven.command(touch(0, Phase::Moved, 0x8000, 0));
    assert_eq!(events.said(&mut driven).len(), 1);
    driven.command(touch(0, Phase::Moved, 0, 0));
    driven.command(touch(0, Phase::Moved, u16::MAX, 0));
    driven.command(touch(0, Phase::Moved, 0, 0));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((0, 0, true)), None])]
    );
}

#[test]
fn a_key_or_a_turn_of_the_knob_goes_out_as_a_press_and_a_release_at_once() {
    let (mut driven, _phone, mut events, _screen) = showing();

    for pressed in [Key::Home, Key::Next] {
        let click = hid::click(pressed).expect("该键有对应的报告");
        driven.command(key(pressed, true));
        assert_eq!(events.said(&mut driven), clicked(click), "{pressed:?}");
        driven.command(key(pressed, false));
        assert_eq!(events.said(&mut driven), [], "抬起时不再发送");
    }
    for turned in [Turn::Clockwise, Turn::CounterClockwise] {
        driven.command(turn(turned));
        assert_eq!(events.said(&mut driven), clicked(hid::turned(turned)));
    }

    // 手机一侧没有对应报告的键不发送。
    assert!(hid::click(Key::VolumeUp).is_none());
    driven.command(key(Key::VolumeUp, true));
    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_voice_key_goes_out_as_a_command_when_pressed_and_when_released() {
    let (mut driven, _phone, mut events, _screen) = showing();

    driven.command(key(Key::Voice, true));
    assert_eq!(events.said(&mut driven), [request_siri(2)]);

    driven.command(key(Key::Voice, false));
    assert_eq!(events.said(&mut driven), [request_siri(3)]);
}

#[test]
fn a_change_of_day_and_night_is_told_once_and_every_event_connection_opens_with_it() {
    let (mut driven, phone, mut events, _screen) = showing();

    driven.command(appearance(Appearance::Night));
    assert_eq!(events.said(&mut driven), [night_mode(true)]);
    driven.command(appearance(Appearance::Night));
    assert_eq!(events.said(&mut driven), [], "没有变化时不再发送");

    // 更换事件连接：开头发送的是当前的昼夜模式。
    let mut newer = phone.events(&mut driven);
    assert_eq!(newer.said(&mut driven), [night_mode(true)]);
    driven.command(appearance(Appearance::Day));
    assert_eq!(newer.said(&mut driven), [night_mode(false)]);

    // 没有事件连接、没有呼叫期间发生的变化同样被记录：下一次呼叫的事件连接开头发送该模式。
    driven.command(appearance(Appearance::Night));
    driven.hang_up(phone.conn);
    driven.command(appearance(Appearance::Day));
    driven.command(appearance(Appearance::Night));
    // 手机来了就走：它再来时，验证推迟到约定的时刻才开始。
    driven.pass(RETURN_AFTER[0]);
    let mut back = Phone::calling(&mut driven);
    driven.command(SourceRequest::Start(plan()));
    back.open_session(&mut driven, &[]);
    let mut events = back.events(&mut driven);
    assert_eq!(events.said(&mut driven), [night_mode(true)]);
}

#[test]
fn whether_the_car_shows_the_projection_is_not_told_to_the_phone() {
    let (mut driven, _phone, mut events, _screen) = showing();

    for presence in [Presence::Hidden, Presence::Shown] {
        driven.command(SourceRequest::Feedback(Feedback::Presence(presence)));
    }

    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn feedback_with_no_call_or_no_plan_to_send_it_under_goes_nowhere() {
    let every = || {
        [
            touch(0, Phase::Began, 0, 0),
            key(Key::Home, true),
            key(Key::Voice, true),
            turn(Turn::Clockwise),
            keyframe_needed(),
        ]
    };
    // 没有呼叫。
    let mut driven = Driven::new(knowing(&[owner()]));
    for feedback in every() {
        driven.command(feedback);
    }
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.wakes_in(), None);

    // 有呼叫且已建立事件连接，计划尚未下达：画面尺寸尚未确定。
    let mut phone = Phone::calling(&mut driven);
    let mut events = phone.events(&mut driven);
    for feedback in every() {
        driven.command(feedback);
    }
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
    assert_eq!(driven.wakes_in(), None);

    // 计划下达之后正常处理：先前的手指没有留下任何状态。
    driven.command(SourceRequest::Start(plan()));
    driven.command(touch(0, Phase::Began, 0, 0));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((0, 0, true)), None])]
    );
    assert_eq!(phone.ask(&mut driven, "OPTIONS", "*", b"").status, 200);
}

#[test]
fn a_finger_that_went_down_while_no_event_connection_was_up_is_ignored_until_it_lifts() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session(&mut driven, &[]);

    driven.command(touch(0, Phase::Began, 0, 0));
    let mut events = phone.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false)],
        "手机未见到它按下，无需报告它抬起"
    );

    driven.command(touch(0, Phase::Moved, 0x8000, 0));
    driven.command(touch(0, Phase::Ended, 0x8000, 0));
    assert_eq!(events.said(&mut driven), [], "中途不接纳该手指");

    driven.command(touch(0, Phase::Began, 0, 0));
    assert_eq!(
        events.said(&mut driven),
        [touches([Some((0, 0, true)), None])]
    );
}

#[test]
fn fingers_held_when_the_event_connection_goes_are_lifted_on_the_next_one() {
    for replaced in [false, true] {
        let (mut driven, phone, mut events, _screen) = showing();
        driven.command(touch(0, Phase::Began, 0, 0));
        assert_eq!(events.said(&mut driven).len(), 1);

        // 事件连接被手机关闭，或被新建立的事件连接取代。
        if !replaced {
            driven.hang_up(events.conn);
            driven.command(touch(0, Phase::Moved, 0x4000, 0));
        }
        let mut newer = phone.events(&mut driven);
        assert_eq!(
            newer.said(&mut driven),
            [night_mode(false), touches([None, None])],
            "{replaced}"
        );

        // 作废的手指直到其抬起为止均被忽略，重新按下之后才重新计入。
        driven.command(touch(0, Phase::Moved, 0x8000, 0));
        driven.command(touch(0, Phase::Ended, 0x8000, 0));
        assert_eq!(newer.said(&mut driven), []);
        driven.command(touch(0, Phase::Began, u16::MAX, u16::MAX));
        assert_eq!(
            newer.said(&mut driven),
            [touches([Some((1279, 719, true)), None])]
        );

        // 没有手指处于按下状态时更换事件连接：没有需要补发的内容。
        driven.command(touch(0, Phase::Ended, u16::MAX, u16::MAX));
        newer.said(&mut driven);
        let mut last = phone.events(&mut driven);
        assert_eq!(last.said(&mut driven), [night_mode(false)]);
    }
}

#[test]
fn the_lift_owed_to_the_phone_stays_owed_while_fingers_come_and_go_unconnected() {
    let (mut driven, phone, mut events, _screen) = showing();
    driven.command(touch(0, Phase::Began, 0, 0));
    events.said(&mut driven);
    driven.hang_up(events.conn);

    // 没有事件连接期间又有一根手指按下：该手指作废，先前待发送的抬起报告仍然待发送。
    driven.command(touch(1, Phase::Began, 0, 0));

    let mut newer = phone.events(&mut driven);
    assert_eq!(
        newer.said(&mut driven),
        [night_mode(false), touches([None, None])]
    );
}

#[test]
fn a_keyframe_the_car_needs_is_asked_of_the_phone_and_asked_again_until_it_comes() {
    let (mut driven, _phone, mut events, mut screen) = showing();

    driven.command(keyframe_needed());
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
    assert_eq!(driven.wakes_in(), Some(RETRY));

    // 关键帧尚未到达时再次请求：合并。
    driven.command(keyframe_needed());
    assert_eq!(events.said(&mut driven), []);

    driven.pass(RETRY);
    assert_eq!(
        events.said(&mut driven),
        [force_keyframe()],
        "一秒之内未到达，再次请求"
    );

    screen.frame(&mut driven, &[IDR]);
    assert_eq!(
        driven.wakes_in(),
        Some(QUIET_LIMIT),
        "到达之后不再请求：只余等待手机的字节到达的一项"
    );

    // 关键帧刚到达又有请求：满一秒时才发送。
    driven.command(keyframe_needed());
    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.wakes_in(), Some(SPACING));
    driven.pass(SPACING);
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
    assert_eq!(driven.reported().len(), 1, "其间只向上层交付过一个关键帧");
}

#[test]
fn a_keyframe_asked_for_while_no_event_connection_is_up_is_asked_when_one_comes() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session(&mut driven, &[]);

    driven.command(keyframe_needed());
    let mut events = phone.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false), force_keyframe()]
    );

    // 已发送之后不再记为待发送。
    let mut newer = phone.events(&mut driven);
    assert_eq!(newer.said(&mut driven), [night_mode(false)]);
}

#[test]
fn a_picture_that_cannot_be_used_makes_the_machine_ask_the_phone_for_a_keyframe() {
    let (mut driven, _phone, mut events, mut screen) = projection();
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
    screen.configure(&mut driven, &avc_record(&[SPS], &[PPS]));
    driven.reported();

    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(events.said(&mut driven), [], "同一个关键帧只请求一次");
    let heard = driven.now;

    // 关键帧始终未到达：每秒再请求一次，连同第一次共八次，此后不再请求。
    for again in 1..MOST_REQUESTS {
        driven.pass(RETRY);
        assert_eq!(events.said(&mut driven), [force_keyframe()], "{again}");
    }
    driven.pass(RETRY);
    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.wakes_in(), driven.quiet_in(heard));
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(
        events.said(&mut driven),
        [],
        "再次收到无法解码的画面时也不再请求"
    );
    assert_eq!(driven.reported(), []);

    // 关键帧到达之后参数集又单独更换：重新等待关键帧并再次请求。关键帧刚到达，因此满一秒时才发送。
    screen.frame(&mut driven, &[IDR]);
    screen.frame(&mut driven, &[OTHER_PPS]);
    screen.frame(&mut driven, &[SLICE]);
    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.wakes_in(), Some(SPACING));
    driven.pass(SPACING);
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
}

#[test]
fn a_screen_connection_that_brings_no_picture_is_asked_for_a_keyframe_twice() {
    let (mut driven, phone, mut events, screen) = projection();
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
    let [first, second] = FIRST_PICTURE_CHECKS;
    let heard = driven.now;

    assert_eq!(driven.wakes_in(), Some(first));
    driven.pass(first);
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
    assert_eq!(driven.wakes_in(), Some(second));
    driven.pass(second);
    assert_eq!(events.said(&mut driven), [force_keyframe()]);
    assert_eq!(driven.wakes_in(), driven.quiet_in(heard));

    // 更换画面连接：重新等待它的第一幅画面。画面连接断开之后不再等待。
    let newer = phone.screen(&mut driven, 77);
    assert_eq!(driven.asked(), [close(screen.conn)]);
    assert_eq!(driven.wakes_in(), Some(first));
    driven.hang_up(newer.conn);
    assert_eq!(driven.wakes_in(), driven.quiet_in(heard));
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_record_of_the_screen_stream_that_does_not_complete_in_time_ends_the_call() {
    let (mut driven, phone, events, mut screen) = showing();
    let record = screen.record(&[SLICE]);
    let moment = Duration::from_millis(1);

    // 记录只到达了一部分：自它开始到达起计时。
    driven.send(screen.conn, &record[..40]);
    assert_eq!(driven.wakes_in(), Some(RECORD_LIMIT));
    // 此后到达的字节仍未使它到齐：期限不变。
    driven.pass(Duration::from_secs(2));
    driven.send(screen.conn, &record[40..60]);
    assert_eq!(
        driven.wakes_in(),
        Some(RECORD_LIMIT - Duration::from_secs(2))
    );
    driven.pass(RECORD_LIMIT - Duration::from_secs(2) - moment);
    assert_eq!((driven.reported(), driven.asked()), (vec![], vec![]));

    driven.pass(moment);

    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
    assert_eq!(driven.wakes_in(), None);
}

#[test]
fn each_record_of_the_screen_stream_has_its_own_time_to_complete() {
    let (mut driven, _phone, _events, mut screen) = showing();
    let (first, second) = (screen.record(&[SLICE]), screen.record(&[SLICE]));

    // 第一条记录分两次到齐：到齐之后不再计时。
    driven.send(screen.conn, &first[..40]);
    driven.pass(Duration::from_secs(3));
    driven.send(screen.conn, &first[40..]);
    assert_eq!(driven.reported().len(), 1);
    assert_eq!(driven.wakes_in(), Some(QUIET_LIMIT));

    // 第二条记录的开头到达，3 秒之后余下的部分与第三条记录的开头同时到达：
    // 第三条记录自此刻起计时，不沿用第二条的起始时刻。
    let third = screen.record(&[SLICE]);
    driven.send(screen.conn, &second[..40]);
    driven.pass(Duration::from_secs(3));
    driven.send(screen.conn, &[&second[40..], &third[..40]].concat());
    assert_eq!(driven.reported().len(), 1);
    assert_eq!(driven.wakes_in(), Some(RECORD_LIMIT));

    // 画面连接关闭之后不再计时。
    driven.hang_up(screen.conn);
    assert_eq!(driven.wakes_in(), Some(QUIET_LIMIT));
    driven.pass(RECORD_LIMIT);
    assert_eq!(driven.reported(), []);
}

#[test]
fn tearing_the_screen_down_stops_the_asking_for_keyframes() {
    let (mut driven, mut phone, mut events, _screen) = showing();
    driven.command(keyframe_needed());
    assert_eq!(driven.wakes_in(), Some(RETRY));

    phone.tear_down(&mut driven, Some(&[110]));

    assert_eq!(driven.wakes_in(), Some(QUIET_LIMIT));
    driven.pass(RETRY);
    assert_eq!(events.said(&mut driven), [force_keyframe()], "只有第一次");
}

#[test]
fn commands_the_phone_does_not_take_pile_up_only_to_a_limit() {
    let (mut driven, phone, events, screen) = projection();
    // 除开头的一条之外，一次按键对应两条命令。
    let most = (MOST_WAITING - 1) / 2;

    for _ in 0..most {
        driven.command(key(Key::Home, true));
    }
    assert_eq!(driven.reported(), []);

    driven.command(key(Key::Home, true));
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::Internal)]
    );
    assert_eq!(
        driven.asked(),
        [close(phone.conn), close(events.conn), close(screen.conn)]
    );
}

#[test]
fn a_keyframe_request_that_finds_no_room_ends_the_projection() {
    // 到达再次请求的时刻、等待关键帧期间收到无法解码的画面：队列已满时结果相同。
    for which in 0..2 {
        let (mut driven, _phone, mut events, mut screen) = showing();
        if which == 0 {
            driven.command(keyframe_needed());
            assert_eq!(events.said(&mut driven), [force_keyframe()]);
        }
        for _ in 0..MOST_WAITING / 2 {
            driven.command(key(Key::Home, true));
        }
        assert_eq!(driven.reported(), [], "队列恰好排满");

        if which == 0 {
            driven.pass(RETRY);
        } else {
            screen.frame(&mut driven, &[OTHER_PPS]);
            driven.reported();
            screen.frame(&mut driven, &[SLICE]);
        }

        assert_eq!(
            driven.reported(),
            [SourceNotice::Ended(EndReason::Internal)],
            "{which}"
        );
    }
}

#[test]
fn the_phone_s_timing_port_is_asked_the_time_at_once_and_then_every_second() {
    let (mut driven, mut phone) = Driven::ready();
    let mut clock = Clock::new(EPOCH, Instant::ORIGIN);
    assert_eq!(
        driven.wakes_in(),
        Some(SCREEN_LIMIT),
        "给出时间同步端口之前不询问"
    );

    let reply = phone.open_session_timed(&mut driven, PHONE_TIMING);
    assert_eq!(
        reply,
        streams::session_reply(EVENTS, TIMING, &["viewAreas"])
    );
    assert_eq!(
        driven.datagrams(),
        [timed(PHONE_TIMING, &clock.ask(driven.now))]
    );
    assert_eq!(driven.wakes_in(), Some(timing::INTERVAL));

    driven.pass(timing::INTERVAL - Duration::from_millis(1));
    assert_eq!(driven.datagrams(), []);
    driven.pass(Duration::from_millis(1));
    assert_eq!(
        driven.datagrams(),
        [timed(PHONE_TIMING, &clock.ask(driven.now))]
    );
    assert_eq!(driven.wakes_in(), Some(timing::INTERVAL));
    assert_eq!(TIMING, 7010);
}

#[test]
fn the_phone_asking_the_time_is_answered() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    driven.datagrams();
    let mut clock = Clock::new(EPOCH, Instant::ORIGIN);
    let mut theirs = Clock::new(Stamp(77 << 32), Instant::ORIGIN);
    let question = theirs.ask(driven.now);

    driven.datagram(TIMING, SocketAddr::new(PHONE, PHONE_TIMING), &question);

    let answer = clock.receive(driven.now, &question).expect("是询问");
    assert_eq!(driven.datagrams(), [timed(PHONE_TIMING, &answer)]);
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_phone_s_answer_sets_the_clock_of_this_call_only() {
    let (mut driven, mut phone) = Driven::ready();
    let mut clock = Clock::new(EPOCH, Instant::ORIGIN);
    // 手机的时钟比配件的时钟快一小时。
    let mut theirs = Clock::new(Stamp(EPOCH.0 + (3600 << 32)), Instant::ORIGIN);
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    let question = clock.ask(driven.now);
    assert_eq!(driven.datagrams(), [timed(PHONE_TIMING, &question)]);

    let answer = theirs.receive(driven.now, &question).expect("是询问");
    driven.datagram(TIMING, SocketAddr::new(PHONE, PHONE_TIMING), &answer);
    assert_eq!(driven.datagrams(), [], "应答无需再应答");

    // 下一次询问的报文中，时刻已按手机的时钟校正。
    assert_eq!(clock.receive(driven.now, &answer), None);
    driven.pass(timing::INTERVAL);
    let adjusted = clock.ask(driven.now);
    assert_eq!(driven.datagrams(), [timed(PHONE_TIMING, &adjusted)]);
    let unadjusted = Clock::new(EPOCH, Instant::ORIGIN).ask(driven.now);
    assert_ne!(adjusted, unadjusted);

    // 下一次呼叫的时钟从起点重新计时。
    let mut newer = Phone::calling(&mut driven);
    assert_eq!(
        driven.wakes_in(),
        Some(SCREEN_LIMIT),
        "给出时间同步端口之前不询问"
    );
    newer.open_session_timed(&mut driven, PHONE_TIMING);
    let fresh = Clock::new(EPOCH, Instant::ORIGIN).ask(driven.now);
    assert_eq!(driven.datagrams(), [timed(PHONE_TIMING, &fresh)]);
}

#[test]
fn timing_packets_are_taken_only_from_the_phone_of_the_call() {
    let question = Clock::new(Stamp(77 << 32), Instant::ORIGIN).ask(Instant::ORIGIN);
    let from_phone = SocketAddr::new(PHONE, PHONE_TIMING);

    // 没有呼叫。
    let mut driven = Driven::new(knowing(&[owner()]));
    driven.datagram(TIMING, from_phone, &question);
    assert_eq!(driven.datagrams(), []);

    // 有呼叫，手机尚未给出它的时间同步端口：来自手机地址的询问均予应答，应答发往询问所来自的端口；配件自身不询问。
    let mut phone = Phone::calling(&mut driven);
    for port in [PHONE_TIMING, 40_000] {
        driven.datagram(TIMING, SocketAddr::new(PHONE, port), &question);
        let sent = driven.datagrams();
        assert!(
            matches!(sent.as_slice(), [datagram::Request::Send { to, .. }] if to.port() == port),
            "{sent:?}"
        );
    }
    assert_eq!(driven.wakes_in(), None);
    driven.datagram(TIMING, SocketAddr::new(BYSTANDER, PHONE_TIMING), &question);
    assert_eq!(driven.datagrams(), [], "来自其他地址的不处理");

    // 给出之后只处理来自该端口的报文。
    driven.command(SourceRequest::Start(plan()));
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    driven.datagrams();
    driven.datagram(TIMING, SocketAddr::new(PHONE, 40_000), &question);
    driven.datagram(TIMING, SocketAddr::new(BYSTANDER, PHONE_TIMING), &question);
    assert_eq!(driven.datagrams(), []);
    driven.datagram(TIMING, from_phone, &question);
    assert_eq!(driven.datagrams().len(), 1);

    // 不是时间同步的报文，或不是时间同步端口上收到的：不处理。
    driven.datagram(TIMING, from_phone, &question[1..]);
    driven.datagram(TIMING + 1, from_phone, &question);
    assert_eq!(driven.datagrams(), []);
    assert_eq!(driven.reported(), [offer()]);
}

#[test]
fn opening_the_session_again_moves_or_stops_the_asking() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    driven.datagrams();
    driven.pass(Duration::from_millis(300));

    // 更换端口：立即向新的端口询问，此后只处理来自新端口的报文。
    phone.open_session_timed(&mut driven, 53_000);
    let sent = driven.datagrams();
    assert!(
        matches!(sent.as_slice(), [datagram::Request::Send { to, .. }] if to.port() == 53_000),
        "{sent:?}"
    );
    assert_eq!(driven.wakes_in(), Some(timing::INTERVAL));

    // 不再给出端口：不再询问，余下的只有等待画面流的时限。
    phone.open_session(&mut driven, &[]);
    assert_eq!(
        driven.wakes_in(),
        Some(SCREEN_LIMIT - Duration::from_millis(300))
    );
    driven.pass(timing::INTERVAL);
    assert_eq!(driven.datagrams(), []);
}

#[test]
fn the_machine_asks_to_be_woken_for_whichever_of_its_timers_comes_first() {
    let (mut driven, mut phone, _events, _screen) = showing();
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    driven.pass(Duration::from_millis(400));

    // 再次请求关键帧的时刻在一秒之后，再次询问时间的时刻在 600 毫秒之后。
    driven.command(keyframe_needed());
    assert_eq!(driven.wakes_in(), Some(Duration::from_millis(600)));

    // 询问时间之后，先到达的是再次请求关键帧的时刻。
    driven.pass(Duration::from_millis(600));
    assert_eq!(driven.wakes_in(), Some(Duration::from_millis(400)));
}

#[test]
fn the_asking_stops_with_the_call() {
    let (mut driven, mut phone) = Driven::ready();
    phone.open_session_timed(&mut driven, PHONE_TIMING);
    driven.datagrams();

    driven.hang_up(phone.conn);

    assert_eq!(driven.wakes_in(), None);
    driven.pass(timing::INTERVAL);
    assert_eq!(driven.datagrams(), []);
}

/// 有声音的计划下的一次呼叫：车主的手机，会话已经建立。
fn sounding() -> (Driven, Phone) {
    let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), sounding_plan());
    phone.open_session(&mut driven, &[]);
    assert_eq!(driven.reported(), []);
    (driven, phone)
}

#[test]
fn the_capability_list_tells_the_planned_sound() {
    let (mut driven, mut phone) = sounding();

    let told = plist_of(&phone.ask(&mut driven, "GET", "/info", b""));

    assert_eq!(told, capabilities(&sounding_plan()));
    assert!(told.get("audioFormats").is_some());
    assert_ne!(told, capabilities(&plan()));
}

#[test]
fn a_sound_stream_is_answered_with_the_ports_of_its_kind() {
    let (mut driven, mut phone) = sounding();
    let asked = Value::Array(vec![
        sound_asked(Kind::MainHigh, "media", STEREO_BIT, 5),
        Value::dict([
            ("type", Value::integer(110)),
            ("streamConnectionID", Value::integer(6)),
        ]),
        sound_asked(Kind::Main, "telephony", SPEECH_BIT, 1 << 63),
        // 表示格式的标志位无法识别（两位同时置位）：该路不打开。
        sound_asked(Kind::Alternate, "default", STEREO_BIT | 0x800, 8),
    ]);

    let reply = phone.ask_about(
        &mut driven,
        "SETUP",
        "rtsp://box/1",
        &Value::dict([("streams", asked)]),
    );

    assert_eq!(
        reply,
        streams::streams_reply(vec![
            sound_answered(Kind::MainHigh, 5),
            streams::screen_reply(SCREEN),
            sound_answered(Kind::Main, 1 << 63),
        ])
    );
    assert_eq!(
        Kind::ALL.map(sound_ports),
        [(7300, 7301), (7302, 7303), (7304, 7305)]
    );
    assert_eq!(driven.reported(), []);
}

#[test]
fn sound_reaches_the_layer_above_low_byte_first_after_the_lane_was_said_to_start() {
    let (mut driven, mut phone) = sounding();
    let mut music = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    assert_eq!(driven.reported(), [], "尚未收到声音，不视为开始");
    let now = driven.now;

    music.play(&mut driven, WIRE, 2);
    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Media, STEREO),
            sound(Lane::Media, HEARD, now)
        ]
    );

    driven.now = now + Duration::from_millis(20);
    music.play(&mut driven, &WIRE[..4], 1);
    assert_eq!(
        driven.reported(),
        [sound(
            Lane::Media,
            &HEARD[..4],
            now + Duration::from_millis(20)
        )],
        "开始只报告一次"
    );
    assert_eq!(driven.datagrams(), []);
}

#[test]
fn each_kind_and_use_of_sound_goes_to_its_lane() {
    let uses = [
        (Kind::Main, "media", STEREO_BIT, Lane::Media, STEREO),
        (Kind::Main, "default", STEREO_BIT, Lane::Media, STEREO),
        (Kind::MainHigh, "media", STEREO_BIT, Lane::Media, STEREO),
        (Kind::Main, "alert", STEREO_BIT, Lane::Guidance, STEREO),
        (
            Kind::Alternate,
            "default",
            STEREO_BIT,
            Lane::Guidance,
            STEREO,
        ),
        (Kind::Main, "speechRecognition", WIDE_BIT, Lane::Voice, WIDE),
        (Kind::Main, "telephony", SPEECH_BIT, Lane::Call, SPEECH),
    ];
    for (kind, purpose, bit, lane, format) in uses {
        let (mut driven, mut phone) = sounding();
        let mut speaker = phone.open_sound(&mut driven, kind, purpose, bit, 3);
        let now = driven.now;

        speaker.play(&mut driven, WIRE, 2);

        assert_eq!(
            driven.reported(),
            [sound_started(lane, format), sound(lane, HEARD, now)],
            "{kind:?} {purpose}"
        );
    }
}

#[test]
fn sound_in_another_format_than_planned_is_taken_but_not_passed_on() {
    let unplanned = [
        // 计划中媒体是 48 kHz：44.1 kHz 不相符。
        (Kind::Main, "media", 0x800),
        // 压缩格式。
        (Kind::MainHigh, "media", 0x80_0000),
        // 计划中语音助手是 24 kHz 单声道。
        (Kind::Main, "speechRecognition", SPEECH_BIT),
    ];
    for (kind, purpose, bit) in unplanned {
        let (mut driven, mut phone) = sounding();
        let mut speaker = phone.open_sound(&mut driven, kind, purpose, bit, 3);

        speaker.play(&mut driven, WIRE, 2);
        speaker.play(&mut driven, WIRE, 2);

        assert_eq!(driven.reported(), [], "{kind:?} {purpose}");
        // 包仍然被接收：近况中有它的时间戳。
        let told = plist_of(&phone.feedback(&mut driven));
        let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
        assert_eq!(entry.get("sampleTime"), Some(&Value::integer(2)));
    }

    // 计划中没有的一路同样如此。
    let no_call = Plan {
        audio: PerLane {
            call: None,
            ..sounding_plan().audio
        },
        ..plan()
    };
    let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), no_call);
    let mut speaker = phone.open_sound(&mut driven, Kind::Main, "telephony", SPEECH_BIT, 3);
    speaker.play(&mut driven, &WIRE[..2], 1);
    assert_eq!(driven.reported(), []);
}

#[test]
fn packets_that_are_late_repeated_or_not_whole_frames_are_not_passed_on() {
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let now = driven.now;
    // 先封装四包，时间戳依次为 0、2、4、6，再打乱顺序发送。
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    let packets: Vec<BytesMut> = [1u8, 2, 3, 4]
        .iter()
        .map(|mark| {
            sender
                .seal(&[*mark, 0, 0, 0], 2, &mut BytesMut::new())
                .expect("可以封装")
        })
        .collect();
    let from = SocketAddr::new(PHONE, 60_000);
    let port = sound_ports(Kind::Main).0;

    for at in [0, 2, 1, 2, 3] {
        driven.datagram(port, from, &packets[at]);
    }

    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Media, STEREO),
            sound(Lane::Media, &[0, 1, 0, 0], now),
            sound(Lane::Media, &[0, 3, 0, 0], now),
            sound(Lane::Media, &[0, 4, 0, 0], now),
        ],
        "早于上一包的包与重复的包均被丢弃"
    );

    // 时间戳与上一包相同的另一包：丢弃。
    let same = sender
        .seal_at(6, &[5, 0, 0, 0], &mut BytesMut::new())
        .expect("可以封装");
    driven.datagram(port, from, &same);
    assert_eq!(driven.reported(), []);

    // 不是整数个采样帧的包：不向上层交付；时间戳仍然记录。
    let odd = sender
        .seal(&[9, 9, 9], 2, &mut BytesMut::new())
        .expect("可以封装");
    driven.datagram(port, from, &odd);
    assert_eq!(driven.reported(), []);
    let told = plist_of(&phone.feedback(&mut driven));
    let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
    assert_eq!(entry.get("sampleTime"), Some(&Value::integer(8)));
}

#[test]
fn an_empty_packet_does_not_start_a_lane() {
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    let empty = sender
        .seal_at(100, &[], &mut BytesMut::new())
        .expect("可以封装");

    driven.datagram(
        sound_ports(Kind::Main).0,
        SocketAddr::new(PHONE, 60_000),
        &empty,
    );

    assert_eq!(driven.reported(), []);
}

#[test]
fn the_time_stamp_may_wrap_around() {
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let now = driven.now;
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    // 四包的时间戳依次为 0、2^31 − 1、2^32 − 2、2：最后一步发生了回绕。
    let steps = [i32::MAX as u32, i32::MAX as u32, 4, 1];
    let packets = steps.map(|frames| {
        sender
            .seal(&[1, 0, 0, 0], frames, &mut BytesMut::new())
            .expect("可以封装")
    });
    let from = SocketAddr::new(PHONE, 60_000);

    for packet in &packets {
        driven.datagram(sound_ports(Kind::Main).0, from, packet);
    }

    assert_eq!(driven.reported().len(), 5, "开始一次，四包均被接收");
    let told = plist_of(&phone.feedback(&mut driven));
    let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
    assert_eq!(entry.get("sampleTime"), Some(&Value::integer(2)));
    assert_eq!(driven.now, now);
}

#[test]
fn sound_packets_are_taken_only_from_the_phone_on_the_port_of_an_open_stream() {
    let (mut driven, mut phone) = sounding();
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    let packet = sender
        .seal(WIRE, 2, &mut BytesMut::new())
        .expect("可以封装");
    let from = SocketAddr::new(PHONE, 60_000);
    let (data, control) = sound_ports(Kind::Main);

    // 该种流尚未打开。
    driven.datagram(data, from, &packet);
    assert_eq!(driven.reported(), []);

    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    // 来自其他地址的；控制端口上收到的；另一种流的端口上收到的；无法解密的。
    driven.datagram(data, SocketAddr::new(BYSTANDER, 60_000), &packet);
    driven.datagram(control, from, &packet);
    driven.datagram(sound_ports(Kind::Alternate).0, from, &packet);
    let mut altered = packet.clone();
    altered[20] ^= 1;
    driven.datagram(data, from, &altered);
    assert_eq!(driven.reported(), []);

    driven.datagram(data, from, &packet);
    assert_eq!(driven.reported().len(), 2, "原来的一包未被此前的包占用");

    // 没有呼叫。
    let mut idle = Driven::new(knowing(&[owner()]));
    idle.datagram(data, from, &packet);
    assert_eq!(idle.reported(), []);
}

#[test]
fn tearing_a_sound_stream_down_stops_its_lane_if_it_was_sounding() {
    let (mut driven, mut phone) = sounding();
    let mut music = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 10);
    music.play(&mut driven, WIRE, 2);
    driven.reported();

    // 指明的一种：正在出声的一路停止；未出过声的不报告。
    phone.tear_down(&mut driven, Some(&[101]));
    assert_eq!(driven.reported(), []);
    phone.tear_down(&mut driven, Some(&[100]));
    assert_eq!(driven.reported(), [sound_stopped(Lane::Media)]);

    // 关闭之后到达的包无人接收。
    music.play(&mut driven, WIRE, 2);
    prompt.play(&mut driven, WIRE, 2);
    assert_eq!(driven.reported(), []);
    assert_eq!(
        phone.feedback(&mut driven).body.len(),
        0,
        "没有任何一路处于打开状态"
    );

    // 未指明：全部关闭。
    let mut music = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 11);
    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 12);
    music.play(&mut driven, WIRE, 2);
    prompt.play(&mut driven, WIRE, 2);
    driven.reported();
    phone.tear_down(&mut driven, None);
    assert_eq!(
        driven.reported(),
        [sound_stopped(Lane::Media), sound_stopped(Lane::Guidance)]
    );
    assert_eq!(driven.asked(), []);
}

#[test]
fn opening_a_kind_of_sound_again_replaces_the_earlier_stream() {
    let (mut driven, mut phone) = sounding();
    let mut earlier = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    earlier.play(&mut driven, WIRE, 2);
    earlier.play(&mut driven, WIRE, 2);
    driven.reported();
    let now = driven.now;

    // 同种流更换用途之后再次打开：先前的一路停止。
    let mut newer = phone.open_sound(&mut driven, Kind::Main, "alert", STEREO_BIT, 10);
    assert_eq!(driven.reported(), [sound_stopped(Lane::Media)]);

    // 先前一路的包已无法解密；新的一路从头开始：时间戳从零开始同样接收，第一包之前再次报告开始。
    earlier.play(&mut driven, WIRE, 2);
    assert_eq!(driven.reported(), []);
    newer.play(&mut driven, WIRE, 2);
    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Guidance, STEREO),
            sound(Lane::Guidance, HEARD, now)
        ]
    );
}

#[test]
fn a_stream_asked_for_in_a_format_that_is_not_recognised_leaves_the_earlier_one_alone() {
    let (mut driven, mut phone) = sounding();
    let mut music = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    music.play(&mut driven, WIRE, 2);
    driven.reported();
    let now = driven.now;
    let unrecognised = sound_asked(Kind::Main, "media", STEREO_BIT | 0x800, 10);
    let asked = Value::dict([("streams", Value::Array(vec![unrecognised]))]);

    let reply = phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);

    assert_eq!(reply, streams::streams_reply(Vec::new()), "该路不打开");
    assert_eq!(driven.reported(), [], "先前的一路未停止");
    music.play(&mut driven, WIRE, 2);
    assert_eq!(driven.reported(), [sound(Lane::Media, HEARD, now)]);
}

#[test]
fn two_kinds_on_one_lane_do_not_sound_at_once() {
    let (mut driven, mut phone) = sounding();
    let mut alert = phone.open_sound(&mut driven, Kind::Main, "alert", STEREO_BIT, 9);
    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 10);
    let now = driven.now;

    prompt.play(&mut driven, WIRE, 2);
    alert.play(&mut driven, &WIRE[..4], 1);
    prompt.play(&mut driven, WIRE, 2);
    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Guidance, STEREO),
            sound(Lane::Guidance, HEARD, now),
            sound(Lane::Guidance, HEARD, now),
        ],
        "先出声的一种占用该路"
    );

    // 未占用该路的一种流关闭：该路不受影响。
    phone.tear_down(&mut driven, Some(&[100]));
    assert_eq!(driven.reported(), []);
    let mut alert = phone.open_sound(&mut driven, Kind::Main, "alert", STEREO_BIT, 11);

    // 占用该路的一种流关闭：该路停止，另一种流的下一包重新开始。
    phone.tear_down(&mut driven, Some(&[101]));
    assert_eq!(driven.reported(), [sound_stopped(Lane::Guidance)]);
    alert.play(&mut driven, &WIRE[..4], 1);
    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Guidance, STEREO),
            sound(Lane::Guidance, &HEARD[..4], now)
        ]
    );
}

#[test]
fn a_call_that_goes_away_stops_the_lanes_it_was_sounding_on() {
    // 手机关闭了控制连接：先报告各路停止，再报告结束。
    let (mut driven, mut phone) = sounding();
    let mut music = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 10);
    let _silent = phone.open_sound(&mut driven, Kind::MainHigh, "media", STEREO_BIT, 11);
    prompt.play(&mut driven, WIRE, 2);
    music.play(&mut driven, WIRE, 2);
    driven.reported();
    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [
            sound_stopped(Lane::Media),
            sound_stopped(Lane::Guidance),
            SourceNotice::Ended(EndReason::PeerClosed)
        ]
    );

    // 被新的呼叫取代：只报告各路停止。
    let (mut driven, mut older) = Driven::started(knowing(&[owner()]), sounding_plan());
    let mut music = older.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    music.play(&mut driven, WIRE, 2);
    driven.reported();
    let mut newer = Phone::connect(&mut driven, owner());
    assert!(newer.verify(&mut driven));
    assert_eq!(driven.reported(), [sound_stopped(Lane::Media)]);

    // 新的呼叫中各路从头开始：先前一路的包无人接收，新打开的正常开始。
    music.play(&mut driven, WIRE, 2);
    assert_eq!(driven.reported(), []);
    let mut music = newer.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    music.play(&mut driven, WIRE, 2);
    assert_eq!(driven.reported().len(), 2);
}

#[test]
fn the_state_of_the_sound_streams_is_told_when_the_phone_asks() {
    let (mut driven, mut phone) = sounding();
    assert_eq!(phone.feedback(&mut driven).body.len(), 0, "没有打开的声音");

    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 1 << 63);
    let mut speech = phone.open_sound(&mut driven, Kind::Main, "speechRecognition", WIDE_BIT, 7);
    prompt.play(&mut driven, WIRE, 480);
    prompt.play(&mut driven, WIRE, 480);
    driven.reported();
    driven.now = driven.now + Duration::from_millis(1500);

    let told = plist_of(&phone.feedback(&mut driven));

    let now = Clock::new(EPOCH, Instant::ORIGIN).now(driven.now);
    let heard = [
        Heard {
            kind: Kind::Alternate,
            sample_rate: 48_000,
            connection: 1 << 63,
            sample_time: Some(480),
        },
        Heard {
            kind: Kind::Main,
            sample_rate: 24_000,
            connection: 7,
            sample_time: None,
        },
    ];
    assert_eq!(Some(told), streams::feedback(now, &heard), "按打开的顺序");

    // 其他连接查询：没有内容。
    let mut other = Phone::connect(&mut driven, passenger());
    assert_eq!(other.feedback(&mut driven).body.len(), 0);
    speech.play(&mut driven, &WIRE[..2], 1);
    assert_eq!(driven.reported().len(), 2);

    // 三路处于打开状态，关闭最先打开的一路：其余两路仍按打开的顺序排列。
    let _ = phone.open_sound(&mut driven, Kind::MainHigh, "media", STEREO_BIT, 9);
    phone.tear_down(&mut driven, Some(&[101]));
    let told = plist_of(&phone.feedback(&mut driven));
    let kinds: Vec<Option<i64>> = (told.get("streams").and_then(Value::as_array))
        .expect("两路")
        .iter()
        .map(|entry| entry.get("type").and_then(Value::as_i64))
        .collect();
    assert_eq!(kinds, [Some(100), Some(102)]);
}

/// 手机接收车机麦克风声音的端口。
const PHONE_VOICE: u16 = 61_000;

/// 配件当前发出的数据报中，从主声音的数据端口发往手机 `port` 端口的各包。不应有其他数据报。
fn spoken(driven: &mut Driven, port: u16) -> Vec<Bytes> {
    let sent = driven.datagrams();
    let payload = |request: datagram::Request| match request {
        datagram::Request::Send {
            port: from,
            to,
            payload,
        } if from == sound_ports(Kind::Main).0 && to == SocketAddr::new(PHONE, port) => payload,
        other => panic!("不是发送给手机的麦克风声音：{other:?}"),
    };
    sent.into_iter().map(payload).collect()
}

#[test]
fn the_phone_asking_for_the_microphone_is_reported_and_the_car_s_voice_is_sent_to_its_port() {
    let (mut driven, mut phone) = sounding();

    let reply = phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    assert_eq!(
        reply,
        streams::streams_reply(vec![sound_answered(Kind::Main, 9)])
    );
    assert_eq!(driven.reported(), [microphone_opened(SPEECH)]);

    // 车机的声音低字节在前，线上高字节在前；时间戳按采样数递增。
    driven.command(voice(&[0x34, 0x12, 0xCD, 0xAB, 0x01, 0x00]));
    driven.command(voice(&[0xFE, 0xFF]));
    let packets = spoken(&mut driven, PHONE_VOICE);
    let mut listener = phone.listener(9);
    let heard: Vec<audio::Packet> = packets
        .iter()
        .map(|packet| listener.open(packet[..].into()).expect("手机可以解密"))
        .collect();
    assert_eq!(
        heard,
        [
            audio::Packet {
                timestamp: 0,
                payload: [0x12, 0x34, 0xAB, 0xCD, 0x00, 0x01][..].into()
            },
            audio::Packet {
                timestamp: 3,
                payload: [0xFF, 0xFE][..].into()
            },
        ]
    );
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_microphone_is_opened_only_for_a_stream_in_one_of_the_planned_microphone_formats() {
    let unsuitable = [
        // 计划中麦克风只有 16 kHz：24 kHz 不相符。
        microphone_asked("speechRecognition", WIDE_BIT, 9, PHONE_VOICE),
        // 转接盒不编码的压缩格式。
        microphone_asked("telephony", 0x80_0000, 9, PHONE_VOICE),
        // 未给出接收声音的端口：不视为请求。
        sound_asked(Kind::Main, "telephony", SPEECH_BIT, 9),
    ];
    for asked in unsuitable {
        let (mut driven, mut phone) = sounding();
        let asked = Value::dict([("streams", Value::Array(vec![asked.clone()]))]);

        let reply = phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);

        assert_eq!(
            reply,
            streams::streams_reply(vec![sound_answered(Kind::Main, 9)]),
            "该路仍然打开"
        );
        assert_eq!(driven.reported(), []);
        driven.command(voice(&[1, 2]));
        assert_eq!(driven.datagrams(), [], "没有任何一路在请求：不发送");
    }

    // 计划中没有麦克风。
    let (mut driven, mut phone) = Driven::started(
        knowing(&[owner()]),
        Plan {
            microphone: Vec::new(),
            ..sounding_plan()
        },
    );
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    assert_eq!(driven.reported(), []);
}

#[test]
fn with_several_planned_formats_the_microphone_is_reported_in_the_format_of_the_stream() {
    let several = || {
        let plan = Plan {
            microphone: vec![SPEECH, WIDE],
            ..sounding_plan()
        };
        Driven::started(knowing(&[owner()]), plan)
    };

    let (mut driven, mut phone) = several();
    phone.open_microphone(&mut driven, "speechRecognition", WIDE_BIT, 9, PHONE_VOICE);
    assert_eq!(driven.reported(), [microphone_opened(WIDE)]);

    // 同种流再次打开，仍在请求，格式更换为计划中的另一种：先报告停止，再按新的格式报告开始。
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 10, PHONE_VOICE);
    assert_eq!(
        driven.reported(),
        [microphone_closed(), microphone_opened(SPEECH)]
    );
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams().len(), 1, "按新的一路发送");
}

#[test]
fn voice_that_is_not_whole_samples_or_has_nowhere_to_go_is_not_sent() {
    let (mut driven, mut phone) = sounding();
    // 手机尚未请求。
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams(), []);

    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.command(voice(&[1, 2, 3]));
    driven.command(voice(&[]));
    assert_eq!(driven.datagrams(), []);
    driven.command(voice(&[1, 2]));
    assert_eq!(spoken(&mut driven, PHONE_VOICE).len(), 1);

    // 没有呼叫。
    let mut idle = Driven::new(knowing(&[owner()]));
    idle.command(voice(&[1, 2]));
    assert_eq!(idle.datagrams(), []);
}

#[test]
fn the_microphone_is_closed_when_its_stream_goes() {
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    let mut speaker = phone.speaker(Kind::Main, 9);
    speaker.play(&mut driven, &WIRE[..2], 1);
    let _ = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 8);
    driven.reported();

    // 关闭其他流：不受影响。
    phone.tear_down(&mut driven, Some(&[101, 110]));
    assert_eq!(driven.reported(), []);
    driven.command(voice(&[1, 2]));
    assert_eq!(spoken(&mut driven, PHONE_VOICE).len(), 1);

    // 先报告该路声音停止，再报告麦克风停止使用。
    phone.tear_down(&mut driven, Some(&[100]));
    assert_eq!(
        driven.reported(),
        [sound_stopped(Lane::Call), microphone_closed()]
    );
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams(), []);

    // 呼叫结束：顺序相同，最后报告结束。
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 10, PHONE_VOICE);
    phone
        .speaker(Kind::Main, 10)
        .play(&mut driven, &WIRE[..2], 1);
    driven.reported();
    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [
            sound_stopped(Lane::Call),
            microphone_closed(),
            SourceNotice::Ended(EndReason::PeerClosed)
        ]
    );
}

#[test]
fn asking_again_in_the_same_format_is_not_reported_again_and_moves_the_voice() {
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.command(voice(&[1, 2, 3, 4]));
    driven.datagrams();
    driven.reported();

    // 同种流再次打开：流的编号与端口已更换，请求的格式相同。
    phone.open_microphone(&mut driven, "speechRecognition", SPEECH_BIT, 10, 62_000);
    assert_eq!(driven.reported(), [], "上层已知的状态未变");

    driven.command(voice(&[5, 6]));
    let packets = spoken(&mut driven, 62_000);
    let heard = phone
        .listener(10)
        .open(packets[0][..].into())
        .expect("按新的编号");
    assert_eq!(
        heard,
        audio::Packet {
            timestamp: 0,
            payload: [6, 5][..].into()
        },
        "时间戳从头开始"
    );
}

#[test]
fn the_microphone_is_given_up_when_the_phone_stops_asking_or_changes_the_format() {
    // 再次打开时不再请求。
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.reported();
    let _ = phone.open_sound(&mut driven, Kind::Main, "telephony", SPEECH_BIT, 10);
    assert_eq!(driven.reported(), [microphone_closed()]);

    // 再次打开时更换了格式：计划中的麦克风不是该格式。
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.reported();
    phone.open_microphone(&mut driven, "telephony", WIDE_BIT, 10, PHONE_VOICE);
    assert_eq!(driven.reported(), [microphone_closed()]);
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams(), []);

    // 明确撤回请求，而本次的格式无法识别、流无法打开：原来的一路保留，麦克风同样停止使用。
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    let mut speaker = phone.speaker(Kind::Main, 9);
    driven.reported();
    let withdrawn = Value::dict([
        ("type", Value::integer(100)),
        ("audioType", Value::string("telephony")),
        ("audioFormat", Value::uint64(SPEECH_BIT | WIDE_BIT)),
        ("input", Value::Bool(false)),
    ]);
    let asked = Value::dict([("streams", Value::Array(vec![withdrawn]))]);
    let reply = phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
    assert_eq!(reply, streams::streams_reply(Vec::new()));
    assert_eq!(driven.reported(), [microphone_closed()]);
    speaker.play(&mut driven, &WIRE[..2], 1);
    assert_eq!(driven.reported().len(), 2, "下行的一路仍然存在");

    // 明确撤回的是另一种流：不受影响。
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.reported();
    let other = Value::dict([
        ("type", Value::integer(101)),
        ("audioFormat", Value::uint64(STEREO_BIT)),
        ("input", Value::Bool(false)),
    ]);
    let asked = Value::dict([("streams", Value::Array(vec![other]))]);
    phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
    assert_eq!(driven.reported(), []);
}

/// 手机请求麦克风的声音，并以名为 `key` 的一项指定每包的采样帧数。
fn microphone_asked_in_packets(bit: u64, connection: u64, key: &str, frames: i64) -> Value {
    let stream = Value::dict([
        ("type", Value::integer(100)),
        ("audioType", Value::string("telephony")),
        ("audioFormat", Value::uint64(bit)),
        ("streamConnectionID", Value::uint64(connection)),
        ("dataPort", Value::integer(PHONE_VOICE)),
        ("input", Value::Bool(true)),
        (key, Value::integer(frames)),
    ]);
    Value::dict([("streams", Value::Array(vec![stream]))])
}

#[test]
fn where_the_phone_names_the_frames_in_a_packet_the_uncompressed_voice_goes_in_packets_of_that_size(
) {
    let packet = |timestamp, payload: &[u8]| audio::Packet {
        timestamp,
        payload: payload.into(),
    };
    // 手机以两种写法之一指定每包 4 个采样帧：16 千赫、单声道、16 位，每包 8 字节。
    for key in ["spf", "framesPerPacket"] {
        let (mut driven, mut phone) = sounding();
        let asked = microphone_asked_in_packets(SPEECH_BIT, 9, key, 4);
        phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
        let mut listener = phone.listener(9);
        let mut heard = |driven: &mut Driven| -> Vec<audio::Packet> {
            let packets = spoken(driven, PHONE_VOICE);
            let opened = packets
                .iter()
                .map(|packet| listener.open(packet[..].into()));
            opened.map(|packet| packet.expect("可以打开")).collect()
        };

        // 车机的各段长短不一。不足一包时不发送。
        driven.command(voice(&[1, 2, 3, 4, 5, 6]));
        assert_eq!(heard(&mut driven), [], "{key}");
        // 每满一包发送一次，各包转换为线上的字节序，时间戳按每包的采样帧数递增；余下的留待下一段。
        driven.command(voice(&[
            7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
        ]));
        assert_eq!(
            heard(&mut driven),
            [
                packet(0, &[2, 1, 4, 3, 6, 5, 8, 7]),
                packet(4, &[10, 9, 12, 11, 14, 13, 16, 15]),
            ],
            "{key}"
        );
        driven.command(voice(&[21, 22, 23, 24]));
        assert_eq!(
            heard(&mut driven),
            [packet(8, &[18, 17, 20, 19, 22, 21, 24, 23])],
            "{key}"
        );
        // 不是整数个采样帧的一段不采用，留待下一段的采样不受影响。
        driven.command(voice(&[25]));
        driven.command(voice(&[25, 26, 27, 28, 29, 30, 31, 32]));
        assert_eq!(
            heard(&mut driven),
            [packet(12, &[26, 25, 28, 27, 30, 29, 32, 31])],
            "{key}"
        );
    }

    // 指定的帧数为零、或使一包超出上限：按没有指定处理，一段声音封装为一包。
    for frames in [0, 40_000] {
        let (mut driven, mut phone) = sounding();
        let asked = microphone_asked_in_packets(SPEECH_BIT, 9, "spf", frames);
        phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
        driven.command(voice(&[1, 2]));
        let packets = spoken(&mut driven, PHONE_VOICE);
        let heard = phone
            .listener(9)
            .open(packets[0][..].into())
            .expect("可以打开");
        assert_eq!(heard, packet(0, &[2, 1]), "{frames}");
    }

    // 手机指定的格式是 Opus 时该项不起作用：仍然每满 20 毫秒编码为一包。
    let (mut driven, mut phone) = sounding();
    let asked = microphone_asked_in_packets(OPUS[0].0, 9, "spf", 4);
    phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
    driven.command(voice(&[0; 320]));
    assert_eq!(driven.datagrams().len(), 0);
    driven.command(voice(&[0; 320]));
    assert_eq!(driven.datagrams().len(), 1);
}

#[test]
fn a_newer_call_closes_the_microphone_of_the_older_one() {
    let (mut driven, mut older) = Driven::started(knowing(&[owner()]), sounding_plan());
    older.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    driven.reported();

    let mut newer = Phone::connect(&mut driven, owner());
    assert!(newer.verify(&mut driven));

    assert_eq!(driven.reported(), [microphone_closed()]);
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams(), []);
}

/// 表示 Opus 的三种格式的标志位，及其采样率：均为单声道。
const OPUS: [(u64, u32); 3] = [
    (0x1000_0000, 16_000),
    (0x2000_0000, 24_000),
    (0x4000_0000, 48_000),
];

/// 手机一侧：把一段正弦波按 `sample_rate` 编码为 Opus，给出各个包，每包 20 毫秒。
fn in_opus(sample_rate: u32, packets: usize) -> Vec<Vec<u8>> {
    let bitrate = audio::opus_bitrate(sample_rate);
    let mut encoder = audio_coding::Encoder::new(sample_rate, 1, bitrate).expect("有编码器");
    let each = usize::try_from(sample_rate / 50).expect("在范围之内");
    let packet = |index: usize| {
        let mut packet = Vec::new();
        encoder
            .encode(&tone(sample_rate, index * each, each), &mut packet)
            .expect("可以编码");
        packet
    };
    (0..packets).map(packet).collect()
}

/// 向上层报告的内容：该路开始出声一次，其后全部是该路的声音。给出各段声音相接的结果。
fn sounded_on(reported: Vec<SourceNotice>, lane: Lane, format: Format) -> Vec<u8> {
    let mut reported = reported.into_iter();
    assert_eq!(reported.next(), Some(sound_started(lane, format)));
    let each = usize::try_from(format.sample_rate / 50).expect("在范围之内");
    let mut heard = Vec::new();
    for notice in reported {
        let SourceNotice::Content(Content::Audio(frame)) = notice else {
            panic!("不是一段声音：{notice:?}");
        };
        assert_eq!(frame.lane, lane);
        assert_eq!(
            frame.data.len(),
            each * usize::from(format.channels) * 2,
            "每包解出 20 毫秒"
        );
        heard.extend_from_slice(&frame.data);
    }
    heard
}

#[test]
fn sound_in_opus_reaches_the_layer_above_decoded_into_the_format_of_its_lane() {
    let uses = [
        (Kind::Main, "telephony", Lane::Call, SPEECH),
        (Kind::Main, "speechRecognition", Lane::Voice, WIDE),
        (Kind::Main, "default", Lane::Media, STEREO),
        (Kind::Main, "alert", Lane::Guidance, STEREO),
        (Kind::Alternate, "default", Lane::Guidance, STEREO),
    ];
    for (kind, purpose, lane, format) in uses {
        // 手机编码时的采样率与该路的格式无关。
        for (bit, sample_rate) in OPUS {
            let (mut driven, mut phone) = sounding();
            let mut speaker = phone.open_sound(&mut driven, kind, purpose, bit, 3);
            assert_eq!(driven.reported(), [], "尚未收到声音，不视为开始");

            for packet in in_opus(sample_rate, 25) {
                speaker.play(&mut driven, &packet, sample_rate / 50);
            }

            let heard = sounded_on(driven.reported(), lane, format);
            let each = usize::try_from(format.sample_rate / 50).expect("在范围之内");
            assert_eq!(heard.len(), 25 * each * usize::from(format.channels) * 2);
            assert_tone(&heard, format.sample_rate, format.channels);
            if format.channels == 2 {
                // 手机的声音是单声道的：两个声道相同。
                let (frames, _) = heard.as_chunks::<4>();
                assert!(frames.iter().all(|frame| frame[..2] == frame[2..]));
            }
            // 近况中的时间戳按手机指定的采样率计。
            let told = plist_of(&phone.feedback(&mut driven));
            let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
            assert_eq!(
                entry.get("sampleTime"),
                Some(&Value::integer(24 * (sample_rate / 50)))
            );
            assert_eq!(entry.get("sampleRate"), Some(&Value::integer(sample_rate)));
        }
    }
}

#[test]
fn an_opus_packet_that_cannot_be_decoded_is_dropped_and_what_follows_is_passed_on() {
    let (mut driven, mut phone) = sounding();
    let mut speaker = phone.open_sound(&mut driven, Kind::Main, "telephony", OPUS[0].0, 3);
    // 帧数为零的包、第一帧的长度超出余下字节数的包：不符合 Opus 的规定。
    let broken: [&[u8]; 2] = [&[0x4b, 0x00], &[0x4a, 200, 1, 2]];

    // 无法解码的包不使该路开始出声。
    for packet in broken {
        speaker.play(&mut driven, packet, 320);
    }
    assert_eq!(driven.reported(), []);
    // 包仍然被接收：近况中有它的时间戳。
    let told = plist_of(&phone.feedback(&mut driven));
    let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
    assert_eq!(entry.get("sampleTime"), Some(&Value::integer(320)));

    let packets = in_opus(16_000, 30);
    for (index, packet) in packets.iter().enumerate() {
        speaker.play(&mut driven, packet, 320);
        if index == 4 {
            // 已在出声时同样如此。
            speaker.play(&mut driven, broken[0], 320);
        }
    }

    let heard = sounded_on(driven.reported(), Lane::Call, SPEECH);
    assert_eq!(heard.len(), 30 * 640);
    assert_tone(&heard, 16_000, 1);
}

#[test]
fn a_packet_of_one_byte_in_an_opus_stream_is_passed_on_as_the_silence_it_stands_for() {
    let (mut driven, mut phone) = sounding();
    let mut speaker = phone.open_sound(&mut driven, Kind::Main, "telephony", OPUS[0].0, 3);

    // 该字节指明一帧 20 毫秒：手机在该段时间内没有声音需要传送。
    speaker.play(&mut driven, &[0x48], 320);

    let heard = sounded_on(driven.reported(), Lane::Call, SPEECH);
    assert_eq!(heard, [0; 640]);
}

#[test]
fn sound_in_opus_is_not_passed_on_where_the_lane_is_missing_or_no_decoder_gives_its_format() {
    let other = Format {
        sample_rate: 44_100,
        channels: 2,
    };
    let plans = [
        // 计划中没有通话一路。
        (
            "telephony",
            PerLane {
                call: None,
                ..sounding_plan().audio
            },
        ),
        // 解码器无法给出 44.1 kHz。
        (
            "alert",
            PerLane {
                guidance: Some(other),
                ..sounding_plan().audio
            },
        ),
    ];
    for (purpose, audio) in plans {
        let plan = Plan {
            audio,
            ..sounding_plan()
        };
        let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), plan);
        let mut speaker = phone.open_sound(&mut driven, Kind::Main, purpose, OPUS[2].0, 3);

        for packet in in_opus(48_000, 3) {
            speaker.play(&mut driven, &packet, 960);
        }

        assert_eq!(driven.reported(), [], "{purpose}");
        let told = plist_of(&phone.feedback(&mut driven));
        let entry = &told.get("streams").and_then(Value::as_array).expect("一路")[0];
        assert_eq!(entry.get("sampleTime"), Some(&Value::integer(1920)));
    }
}

#[test]
fn an_opus_stream_that_replaces_an_uncompressed_one_of_its_kind_is_decoded_and_the_other_way() {
    let (mut driven, mut phone) = sounding();
    let mut plain = phone.open_sound(&mut driven, Kind::Main, "telephony", SPEECH_BIT, 3);
    plain.play(&mut driven, &WIRE[..4], 2);
    assert_eq!(driven.reported().len(), 2);

    // 同种流再次打开，格式更换为 Opus：先前的一路停止，新的一路解码之后交付。
    let mut compressed = phone.open_sound(&mut driven, Kind::Main, "telephony", OPUS[1].0, 4);
    assert_eq!(driven.reported(), [sound_stopped(Lane::Call)]);
    for packet in in_opus(24_000, 25) {
        compressed.play(&mut driven, &packet, 480);
    }
    let heard = sounded_on(driven.reported(), Lane::Call, SPEECH);
    assert_tone(&heard, 16_000, 1);

    // 再换回未压缩的格式：各包不经解码。
    let mut plain = phone.open_sound(&mut driven, Kind::Main, "telephony", SPEECH_BIT, 5);
    assert_eq!(driven.reported(), [sound_stopped(Lane::Call)]);
    let now = driven.now;
    plain.play(&mut driven, &WIRE[..4], 2);
    assert_eq!(
        driven.reported(),
        [
            sound_started(Lane::Call, SPEECH),
            sound(Lane::Call, &HEARD[..4], now)
        ]
    );
}

/// 手机一侧：解密配件发来的各包麦克风声音，给出各包的时间戳，以及按 `sample_rate` 解码所得的声音。
fn voice_heard(
    listener: &mut audio::Receiver,
    packets: &[Bytes],
    sample_rate: u32,
) -> (Vec<u32>, Vec<u8>) {
    let mut decoder = audio_coding::Decoder::new(sample_rate, 1).expect("有解码器");
    let each = usize::try_from(sample_rate / 50).expect("在范围之内");
    let (mut stamps, mut heard) = (Vec::new(), Vec::new());
    for packet in packets {
        let packet = listener.open(packet[..].into()).expect("手机可以解密");
        stamps.push(packet.timestamp);
        assert_eq!(decoder.decode(&packet.payload, &mut heard), Ok(each));
    }
    (stamps, heard)
}

#[test]
fn for_a_stream_in_opus_the_car_s_voice_is_coded_a_packet_at_a_time_however_it_arrives() {
    for (bit, sample_rate) in OPUS {
        let (mut driven, mut phone) = sounding();
        let reply = phone.open_microphone(&mut driven, "telephony", bit, 9, PHONE_VOICE);
        assert_eq!(
            reply,
            streams::streams_reply(vec![sound_answered(Kind::Main, 9)])
        );
        // 向车机索取的是计划中通话一路的格式，与手机编码时的采样率无关。
        assert_eq!(driven.reported(), [microphone_opened(SPEECH)]);

        // 车机的声音每段 7 毫秒（112 个采样帧）：每满 20 毫秒发送一包。
        let spoken_pcm = tone(16_000, 0, 25 * 320);
        let mut packets = Vec::new();
        for (index, piece) in spoken_pcm.chunks(224).enumerate() {
            driven.command(voice(piece));
            packets.extend(spoken(&mut driven, PHONE_VOICE));
            assert_eq!(packets.len(), (index + 1) * 112 / 320, "第 {index} 段之后");
        }
        // 一段之中有若干包时，各包依次发送。
        driven.command(voice(&tone(16_000, 25 * 320, 3 * 320)));
        packets.extend(spoken(&mut driven, PHONE_VOICE));
        assert_eq!(packets.len(), 28);

        let (stamps, heard) = voice_heard(&mut phone.listener(9), &packets, 16_000);
        // 时间戳按手机指定的采样率计，每包 20 毫秒。
        let step = sample_rate / 50;
        assert_eq!(stamps, (0..28).map(|at| at * step).collect::<Vec<u32>>());
        assert_tone(&heard, 16_000, 1);
        assert_eq!(driven.reported(), []);
        // 码率按手机指定的采样率取：各包连同封装的 36 个字节，合计与之相符。
        let bits = 8 * packets
            .iter()
            .map(|packet| packet.len() - 36)
            .sum::<usize>();
        let aimed =
            usize::try_from(audio::opus_bitrate(sample_rate)).expect("在范围之内") * 28 / 50;
        assert!(
            (aimed * 3 / 4..aimed * 5 / 4).contains(&bits),
            "{sample_rate}：{bits} 与 {aimed}"
        );
    }
}

#[test]
fn for_a_stream_in_opus_voice_that_is_not_whole_samples_is_dropped_and_a_new_stream_starts_over() {
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", OPUS[0].0, 9, PHONE_VOICE);
    let spoken_pcm = tone(16_000, 0, 320);

    // 不是整数个采样的一段不计入：其后的声音仍然满一包才发送。
    driven.command(voice(&spoken_pcm[..600]));
    driven.command(voice(&[1, 2, 3]));
    driven.command(voice(&[]));
    assert_eq!(driven.datagrams(), []);
    driven.command(voice(&spoken_pcm[600..638]));
    assert_eq!(driven.datagrams(), []);
    driven.command(voice(&spoken_pcm[638..]));
    assert_eq!(spoken(&mut driven, PHONE_VOICE).len(), 1);

    // 留下不足一包的采样之后，同种流再次打开：留下的采样作废，时间戳从头开始。
    driven.command(voice(&spoken_pcm[..600]));
    phone.open_microphone(&mut driven, "telephony", OPUS[0].0, 10, PHONE_VOICE);
    driven.command(voice(&spoken_pcm[..40]));
    assert_eq!(driven.datagrams(), []);
    driven.command(voice(&spoken_pcm[40..]));
    let packets = spoken(&mut driven, PHONE_VOICE);
    let (stamps, _) = voice_heard(&mut phone.listener(10), &packets, 16_000);
    assert_eq!(stamps, [0]);
    assert_eq!(
        driven.reported(),
        [microphone_opened(SPEECH)],
        "格式未变，只报告一次"
    );
}

#[test]
fn the_voice_asked_of_the_car_for_an_opus_stream_is_in_the_format_of_the_lane_or_the_first_usable()
{
    let narrow = Format {
        sample_rate: 8_000,
        channels: 1,
    };
    let planned = |call: Format, microphone: Vec<Format>| {
        let audio = PerLane {
            call: Some(call),
            ..sounding_plan().audio
        };
        Plan {
            audio,
            microphone,
            ..sounding_plan()
        }
    };
    // 计划中语音助手是 24 kHz、媒体是 48 kHz 双声道；通话与麦克风可用的格式逐项给出。
    let cases = [
        // 该路的格式是麦克风可用的格式之一：取该路的格式，不论它在其中的位置。
        (
            planned(SPEECH, vec![WIDE, SPEECH]),
            "telephony",
            Some(SPEECH),
        ),
        (
            planned(SPEECH, vec![SPEECH, WIDE]),
            "speechRecognition",
            Some(WIDE),
        ),
        (
            planned(narrow, vec![SPEECH, narrow]),
            "telephony",
            Some(narrow),
        ),
        // 该路的格式不是麦克风可用的格式：取麦克风可用的第一种。
        (
            planned(SPEECH, vec![SPEECH]),
            "speechRecognition",
            Some(SPEECH),
        ),
        (planned(SPEECH, vec![WIDE, SPEECH]), "default", Some(WIDE)),
        // 双声道的格式与手机指定的单声道不符，没有编码器接受 44.1 kHz：均不取。
        (
            planned(SPEECH, vec![STEREO, pcm(44_100, 1), SPEECH]),
            "default",
            Some(SPEECH),
        ),
        (
            planned(SPEECH, vec![STEREO, pcm(44_100, 1)]),
            "telephony",
            None,
        ),
        // 计划中没有麦克风。
        (planned(SPEECH, Vec::new()), "telephony", None),
    ];
    for (plan, purpose, format) in cases {
        let (mut driven, mut phone) = Driven::started(knowing(&[owner()]), plan.clone());

        phone.open_microphone(&mut driven, purpose, OPUS[1].0, 9, PHONE_VOICE);

        let opened: Vec<SourceNotice> = format.map(microphone_opened).into_iter().collect();
        assert_eq!(driven.reported(), opened, "{purpose} {:?}", plan.microphone);
        // 按该格式交来的一包声音：编码之后发送给手机。
        let rate = format.map_or(16_000, |format| format.sample_rate);
        let each = usize::try_from(rate / 50).expect("在范围之内");
        driven.command(voice(&tone(rate, 0, each)));
        let sent = driven.datagrams().len();
        assert_eq!(sent, usize::from(format.is_some()), "{purpose}");
    }
}

#[test]
fn the_microphone_of_an_opus_stream_is_closed_and_reopened_like_that_of_an_uncompressed_one() {
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", OPUS[0].0, 9, PHONE_VOICE);
    assert_eq!(driven.reported(), [microphone_opened(SPEECH)]);

    // 同种流再次打开，格式由 Opus 更换为未压缩的同一种：上层已知的状态未变，此后的声音不再编码。
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 10, PHONE_VOICE);
    assert_eq!(driven.reported(), []);
    driven.command(voice(&[1, 2]));
    let packets = spoken(&mut driven, PHONE_VOICE);
    let heard = phone
        .listener(10)
        .open(packets[0][..].into())
        .expect("按新的编号");
    assert_eq!(heard.payload[..], [2, 1]);

    // 再更换为 Opus，其后关闭该路：报告停止使用。
    phone.open_microphone(&mut driven, "telephony", OPUS[2].0, 11, PHONE_VOICE);
    assert_eq!(driven.reported(), []);
    phone.tear_down(&mut driven, Some(&[100]));
    assert_eq!(driven.reported(), [microphone_closed()]);
    driven.command(voice(&tone(16_000, 0, 320)));
    assert_eq!(driven.datagrams(), []);
}

#[test]
fn the_sound_streams_the_phone_has_opened_can_be_looked_at() {
    let wire = |codec, sample_rate, channels| audio::Format {
        codec,
        sample_rate,
        channels,
    };
    let (mut driven, mut phone) = sounding();
    assert_eq!(driven.receiver.inner().sounds().count(), 0);

    // 未压缩且与计划相符的一路；Opus 的一路并请求麦克风；转接盒不解码的一路。
    let _ = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 3);
    phone.open_microphone(&mut driven, "telephony", OPUS[1].0, 9, PHONE_VOICE);
    let _ = phone.open_sound(&mut driven, Kind::MainHigh, "media", 0x40_0000, 5);

    let prompt = Opened {
        kind: Kind::Alternate,
        lane: Lane::Guidance,
        wire: wire(audio::Codec::Pcm, 48_000, 2),
        forward: Some(STEREO),
        microphone: Microphone::Unasked,
        arrived: false,
        delivered: false,
        returned: false,
    };
    let call = Opened {
        kind: Kind::Main,
        lane: Lane::Call,
        wire: wire(audio::Codec::Opus, 24_000, 1),
        forward: Some(SPEECH),
        microphone: Microphone::Asked(SPEECH),
        arrived: false,
        delivered: false,
        returned: false,
    };
    let buffered = Opened {
        kind: Kind::MainHigh,
        lane: Lane::Media,
        wire: wire(audio::Codec::AacLc, 44_100, 2),
        forward: None,
        microphone: Microphone::Unasked,
        arrived: false,
        delivered: false,
        returned: false,
    };
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [prompt, call, buffered], "按打开的顺序");

    // 同种流再次打开而不再请求麦克风：取代先前的一路，排在最后。
    let _ = phone.open_sound(&mut driven, Kind::Main, "speechRecognition", WIDE_BIT, 10);
    let spoken = Opened {
        kind: Kind::Main,
        lane: Lane::Voice,
        wire: wire(audio::Codec::Pcm, 24_000, 1),
        forward: Some(WIDE),
        microphone: Microphone::Unasked,
        arrived: false,
        delivered: false,
        returned: false,
    };
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [prompt, buffered, spoken]);

    // 再次打开并请求麦克风，而手机指定的格式不是车机麦克风的格式：该路仍然打开，其上的请求未获接受。
    phone.open_microphone(&mut driven, "speechRecognition", WIDE_BIT, 11, PHONE_VOICE);
    let unheard = Opened {
        microphone: Microphone::Unusable,
        ..spoken
    };
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [prompt, buffered, unheard]);
    // 手机明确撤回请求，而本次的格式无法识别、流无法打开：原来的一路保留。撤回的是另一种流时，
    // 该路上未获接受的请求不受影响；撤回的是该种流时，其上不再有请求。
    let withdrawn = |kind: i64| {
        let stream = Value::dict([
            ("type", Value::integer(kind)),
            ("audioType", Value::string("speechRecognition")),
            ("audioFormat", Value::uint64(SPEECH_BIT | WIDE_BIT)),
            ("input", Value::Bool(false)),
        ]);
        Value::dict([("streams", Value::Array(vec![stream]))])
    };
    let reply = phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &withdrawn(101));
    assert_eq!(reply, streams::streams_reply(Vec::new()));
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [prompt, buffered, unheard]);
    let reply = phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &withdrawn(100));
    assert_eq!(reply, streams::streams_reply(Vec::new()));
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [prompt, buffered, spoken]);

    // 关闭其中一路；呼叫结束之后没有任何一路。
    phone.tear_down(&mut driven, Some(&[101]));
    let opened: Vec<Opened> = driven.receiver.inner().sounds().collect();
    assert_eq!(opened, [buffered, spoken]);
    driven.hang_up(phone.conn);
    assert_eq!(driven.receiver.inner().sounds().count(), 0);
}

#[test]
fn whether_sound_has_arrived_on_a_stream_and_is_passed_on_can_be_looked_at() {
    let (mut driven, mut phone) = sounding();
    // 依次为：未压缩并向上层交付的一路；Opus 的一路；转接盒不解码的一路。
    let mut prompt = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 3);
    let mut call = phone.open_sound(&mut driven, Kind::Main, "telephony", OPUS[0].0, 9);
    let mut media = phone.open_sound(&mut driven, Kind::MainHigh, "media", 0x40_0000, 5);
    // 各路依次为：是否已有包到达，是否已开始向上层交付。
    let progress = |driven: &Driven| -> Vec<(bool, bool)> {
        let sounds = driven.receiver.inner().sounds();
        sounds
            .map(|sound| (sound.arrived, sound.delivered))
            .collect()
    };
    assert_eq!(progress(&driven), [(false, false); 3]);

    // 未通过验证的包不计为到达。
    let forged = [
        0x80, 0x60, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9,
    ];
    let (port, _) = sound_ports(Kind::Alternate);
    driven.datagram(port, SocketAddr::new(PHONE, 60_000), &forged);
    assert_eq!(progress(&driven), [(false, false); 3]);

    // 未压缩的一路：第一包到达即交付。
    prompt.play(&mut driven, &WIRE[..4], 1);
    assert_eq!(
        progress(&driven),
        [(true, true), (false, false), (false, false)]
    );
    // Opus 的一路：无法解码的包到达而不交付，此后可以解码的包交付。
    call.play(&mut driven, &[0x4b, 0x00], 320);
    assert_eq!(
        progress(&driven),
        [(true, true), (true, false), (false, false)]
    );
    call.play(&mut driven, &in_opus(16_000, 1)[0], 320);
    assert_eq!(
        progress(&driven),
        [(true, true), (true, true), (false, false)]
    );
    // 转接盒不解码的一路：到达而不交付。
    media.play(&mut driven, &[1, 2, 3], 1024);
    assert_eq!(
        progress(&driven),
        [(true, true), (true, true), (true, false)]
    );

    // 与另一种流对应同一路声音、而该路已由另一种流占用的一路：到达而不交付。它排在最后。
    let mut alert = phone.open_sound(&mut driven, Kind::Main, "alert", STEREO_BIT, 10);
    alert.play(&mut driven, &WIRE[..4], 1);
    assert_eq!(
        progress(&driven),
        [(true, true), (true, false), (true, false)]
    );
    // 占用该路的一种流再次打开：新的一路排在最后，重新计起；此后到达的包由先到的一种流交付。
    let _ = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 4);
    assert_eq!(
        progress(&driven),
        [(true, false), (true, false), (false, false)]
    );
    alert.play(&mut driven, &WIRE[..4], 1);
    assert_eq!(
        progress(&driven),
        [(true, false), (true, true), (false, false)]
    );
}

#[test]
fn whether_the_voice_from_the_car_has_gone_back_to_the_phone_can_be_looked_at() {
    // 各路依次为：车机麦克风的声音是否已开始在该路上发送给手机。
    let returned = |driven: &Driven| -> Vec<bool> {
        let sounds = driven.receiver.inner().sounds();
        sounds.map(|sound| sound.returned).collect()
    };

    // 未压缩的一路：车机的第一段声音发送给手机之后记为已送回；另一路不受影响。
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Alternate, "default", STEREO_BIT, 3);
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 9, PHONE_VOICE);
    assert_eq!(returned(&driven), [false, false]);
    // 不是整数个采样帧的一段、空的一段不发送。
    for silent in [&[1][..], &[]] {
        driven.command(voice(silent));
        assert_eq!(driven.datagrams().len(), 0);
        assert_eq!(returned(&driven), [false, false]);
    }
    driven.command(voice(&[1, 2]));
    assert_eq!(driven.datagrams().len(), 1);
    assert_eq!(returned(&driven), [false, true]);
    // 同种流再次打开：重新计起。
    phone.open_microphone(&mut driven, "telephony", SPEECH_BIT, 10, PHONE_VOICE);
    assert_eq!(returned(&driven), [false, false]);

    // Opus 的一路：车机的声音不足一包时尚未发送，满一包之后才记为已送回。
    let (mut driven, mut phone) = sounding();
    phone.open_microphone(&mut driven, "telephony", OPUS[0].0, 9, PHONE_VOICE);
    driven.command(voice(&[0; 320]));
    assert_eq!(driven.datagrams().len(), 0);
    assert_eq!(returned(&driven), [false]);
    driven.command(voice(&[0; 320]));
    assert_eq!(driven.datagrams().len(), 1);
    assert_eq!(returned(&driven), [true]);
}

/// 车机能否播放媒体声音。
fn media_output(available: bool) -> SourceRequest {
    SourceRequest::Feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available,
    })
}

/// 一次有声音的投屏及其事件连接，开头的命令已取走。
fn heard() -> (Driven, Phone, Events) {
    let (mut driven, phone) = sounding();
    let mut events = phone.events(&mut driven);
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
    (driven, phone, events)
}

#[test]
fn media_the_car_cannot_play_takes_the_main_audio_from_the_phone_until_it_can_again() {
    let (mut driven, _phone, mut events) = heard();

    driven.command(media_output(true));
    assert_eq!(events.said(&mut driven), [], "原本并未持有");

    driven.command(media_output(false));
    assert_eq!(events.said(&mut driven), [modes::take_main_audio()]);
    driven.command(media_output(false));
    assert_eq!(events.said(&mut driven), [], "没有变化时不再发送");

    driven.command(media_output(true));
    assert_eq!(events.said(&mut driven), [modes::untake_main_audio()]);
    driven.command(media_output(true));
    assert_eq!(events.said(&mut driven), [], "没有变化时不再发送");

    // 其他各路能否播放，不通知手机。
    for lane in [Lane::Guidance, Lane::Voice, Lane::Call] {
        for available in [false, true] {
            driven.command(SourceRequest::Feedback(Feedback::AudioOutput {
                lane,
                available,
            }));
        }
    }
    assert_eq!(events.said(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn every_event_connection_opens_by_taking_the_main_audio_while_it_is_held() {
    let (mut driven, phone) = sounding();
    // 尚无事件连接。
    driven.command(media_output(false));

    let mut events = phone.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false), modes::take_main_audio()]
    );
    let mut newer = phone.events(&mut driven);
    assert_eq!(
        newer.said(&mut driven),
        [night_mode(false), modes::take_main_audio()]
    );

    // 归还之后新建立的事件连接：当前呼叫中发送过「接管」，先前连接上的「归还」未必已送达手机，再发送一次。
    driven.command(media_output(true));
    assert_eq!(newer.said(&mut driven), [modes::untake_main_audio()]);
    let mut newest = phone.events(&mut driven);
    assert_eq!(
        newest.said(&mut driven),
        [night_mode(false), modes::untake_main_audio()]
    );
}

#[test]
fn the_main_audio_given_back_while_no_event_connection_was_up_is_told_on_the_next_one() {
    let (mut driven, phone, mut events) = heard();
    driven.command(media_output(false));
    assert_eq!(events.said(&mut driven), [modes::take_main_audio()]);

    driven.hang_up(events.conn);
    driven.command(media_output(true));

    let mut newer = phone.events(&mut driven);
    assert_eq!(
        newer.said(&mut driven),
        [night_mode(false), modes::untake_main_audio()]
    );
}

#[test]
fn the_main_audio_taken_and_given_back_before_any_event_connection_is_not_mentioned() {
    let (mut driven, phone) = sounding();

    driven.command(media_output(false));
    driven.command(media_output(true));

    let mut events = phone.events(&mut driven);
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
}

#[test]
fn the_phone_taking_the_main_audio_back_after_agreeing_ends_the_hold() {
    let (mut driven, mut phone, mut events) = heard();
    driven.command(media_output(false));
    assert_eq!(events.said(&mut driven), [modes::take_main_audio()]);

    phone.say_main_audio(&mut driven, Entity::Accessory, Entity::Accessory);
    // 来电、语音助手借用：长期归属仍为配件，不视为收回。
    phone.say_main_audio(&mut driven, Entity::Phone, Entity::Accessory);
    let mut newer = phone.events(&mut driven);
    assert_eq!(
        newer.said(&mut driven),
        [night_mode(false), modes::take_main_audio()],
        "仍然持有"
    );

    phone.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);

    driven.command(media_output(true));
    assert_eq!(
        newer.said(&mut driven),
        [],
        "手机自行收回之后，不再发送归还"
    );
    assert_eq!(driven.reported(), []);

    // 此后车机又无法播放：重新接管。
    driven.command(media_output(false));
    assert_eq!(newer.said(&mut driven), [modes::take_main_audio()]);
}

#[test]
fn the_phone_saying_the_main_audio_is_its_own_before_agreeing_does_not_end_the_hold() {
    let (mut driven, mut phone, mut events) = heard();
    driven.command(media_output(false));
    events.said(&mut driven);

    // 发送「接管」的同时，手机因其他原因发来的声明中主声音仍归手机：无论发来几次，均不视为确认，也不视为收回。
    phone.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    phone.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    // 与主声音无关的命令。
    let other = plist::serialize(&force_keyframe()).expect("可以序列化");
    assert_eq!(
        phone.ask(&mut driven, "POST", "/command", &other).status,
        200
    );

    driven.command(media_output(true));
    assert_eq!(events.said(&mut driven), [modes::untake_main_audio()]);

    // 未持有期间手机声明归配件：不视为确认；此后接管，手机声明归手机，不视为收回。
    phone.say_main_audio(&mut driven, Entity::Accessory, Entity::Accessory);
    driven.command(media_output(false));
    phone.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    driven.command(media_output(true));
    assert_eq!(
        events.said(&mut driven),
        [modes::take_main_audio(), modes::untake_main_audio()]
    );
}

#[test]
fn a_newer_call_is_told_to_give_up_the_main_audio_and_has_to_agree_again() {
    let (mut driven, mut older) = Driven::started(knowing(&[owner()]), sounding_plan());
    older.open_session(&mut driven, &[]);
    let mut events = older.events(&mut driven);
    driven.command(media_output(false));
    events.said(&mut driven);
    older.say_main_audio(&mut driven, Entity::Accessory, Entity::Accessory);

    let mut newer = Phone::connect(&mut driven, owner());
    assert!(newer.verify(&mut driven));
    // 新的呼叫开头声明主声音归手机：它尚未收到「接管」，不视为收回。
    newer.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    newer.open_session(&mut driven, &[]);

    let mut events = newer.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false), modes::take_main_audio()]
    );

    // 手机确认之后再收回，才视为收回。
    newer.say_main_audio(&mut driven, Entity::Accessory, Entity::Accessory);
    newer.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    driven.command(media_output(true));
    assert_eq!(events.said(&mut driven), []);
}

#[test]
fn the_hold_on_the_main_audio_outlives_a_changed_plan() {
    let (mut driven, mut phone, mut events) = heard();
    driven.command(media_output(false));
    events.said(&mut driven);
    phone.say_main_audio(&mut driven, Entity::Accessory, Entity::Accessory);

    driven.command(SourceRequest::Start(Plan {
        video: plan_of(Codec::H264, SMALLER).video,
        ..sounding_plan()
    }));
    let mut back = Phone::calling(&mut driven);
    // 重新接入的呼叫开头声明主声音归手机：不视为收回。
    back.say_main_audio(&mut driven, Entity::Phone, Entity::Phone);
    back.open_session(&mut driven, &[]);
    let mut events = back.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false), modes::take_main_audio()]
    );
    assert_eq!(driven.reported(), []);
}

#[test]
fn what_the_car_can_play_is_followed_while_waiting_for_the_phone_to_return() {
    let (mut driven, _phone, _events) = heard();
    driven.command(SourceRequest::Start(Plan {
        video: plan_of(Codec::H264, SMALLER).video,
        ..sounding_plan()
    }));

    driven.command(media_output(false));

    let mut back = Phone::calling(&mut driven);
    back.open_session(&mut driven, &[]);
    let mut events = back.events(&mut driven);
    assert_eq!(
        events.said(&mut driven),
        [night_mode(false), modes::take_main_audio()]
    );
}

#[test]
fn the_hold_on_the_main_audio_is_not_carried_into_the_next_projection() {
    let (mut driven, phone, mut events) = heard();
    driven.command(media_output(false));
    events.said(&mut driven);
    driven.hang_up(phone.conn);
    assert_eq!(
        driven.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );

    // 没有计划期间的通知同样不记录。
    driven.command(media_output(false));
    // 手机来了就走：它再来时，验证推迟到约定的时刻才开始。
    driven.pass(RETURN_AFTER[0]);
    let mut next = Phone::calling(&mut driven);
    driven.command(media_output(false));
    driven.command(SourceRequest::Start(sounding_plan()));
    next.open_session(&mut driven, &[]);

    let mut events = next.events(&mut driven);
    assert_eq!(events.said(&mut driven), [night_mode(false)]);
}

#[test]
fn whatever_the_phone_does_the_machine_stays_within_its_rules() {
    for seed in 0..60 {
        let mut rng = Rng::new(seed);
        // 每三个种子中有一个自正在输出画面的投屏开始，其余自没有任何连接开始。
        let (mut driven, mut live, mut phones, mut screens) = if seed % 3 == 0 {
            let (driven, phone, events, screen) = showing();
            let live = vec![phone.conn, events.conn, screen.conn];
            (driven, live, vec![phone], vec![screen])
        } else {
            let driven = Driven::new(knowing(&[owner()]));
            (driven, Vec::new(), Vec::new(), Vec::new())
        };
        // 最近一次向上层报告能力之后，既没有报告结束，也没有被会话要求停止。
        let mut offered = seed % 3 == 0;
        for step in 0..300 {
            match rng.below(22) {
                0 => {
                    let size = Size {
                        width: 640 + 2 * rng.below(3) as u16,
                        height: 480 + rng.below(2) as u16,
                    };
                    driven.command(SourceRequest::Start(plan_of(Codec::H264, size)));
                }
                1 => {
                    driven.command(SourceRequest::Stop(EndReason::Requested));
                    offered = false;
                }
                2 | 3 => {
                    let port = [CONTROL, EVENTS, SCREEN, 9][rng.below(4) as usize];
                    live.push(driven.connect(port));
                }
                19 | 20 if !screens.is_empty() => {
                    let at = rng.below(screens.len() as u64) as usize;
                    let screen: &mut Screen = &mut screens[at];
                    if live.contains(&screen.conn) {
                        match rng.below(4) {
                            0 => screen.configure(&mut driven, &avc_record(&[SPS], &[PPS])),
                            1 => screen.frame(&mut driven, &[IDR]),
                            2 => screen.frame(&mut driven, &[SLICE]),
                            _ => screen.frame(&mut driven, &[&rng.bytes(5)]),
                        }
                    }
                }
                21 if !phones.is_empty() => {
                    let at = rng.below(phones.len() as u64) as usize;
                    if live.contains(&phones[at].conn) && phones[at].sealed.is_some() {
                        let screen = phones[at].screen(&mut driven, 77);
                        live.push(screen.conn);
                        screens.push(screen);
                    }
                }
                4 => {
                    let mut phone = Phone::connect(&mut driven, owner());
                    live.push(phone.conn);
                    let verifying =
                        phone::Verify::new(owner(), accessory().public(), counting(0x40));
                    phone.send(&mut driven, "POST", "/pair-verify", &verifying.first());
                    phones.push(phone);
                }
                5 | 6 if !driven.holding => {
                    let phone = Phone::calling_in_time(&mut driven);
                    live.push(phone.conn);
                    phones.push(phone);
                }
                7 if !phones.is_empty() => {
                    let at = rng.below(phones.len() as u64) as usize;
                    let phone = &mut phones[at];
                    if live.contains(&phone.conn) {
                        let owner = [Entity::Phone, Entity::Accessory][rng.below(2) as usize];
                        let said = modes::modes_changed(owner, owner);
                        let said = plist::serialize(&said).expect("可以序列化");
                        let (method, uri, body) = [
                            ("GET", "/info", &b""[..]),
                            ("SETUP", "rtsp://box/1", b""),
                            ("TEARDOWN", "rtsp://box/1", b""),
                            ("OPTIONS", "*", b""),
                            ("POST", "/command", &said),
                        ][rng.below(5) as usize];
                        phone.send(&mut driven, method, uri, body);
                    }
                }
                8 | 9 if !live.is_empty() => {
                    let conn = live[rng.below(live.len() as u64) as usize];
                    let length = rng.below(200) as usize;
                    driven.send(conn, &rng.bytes(length));
                }
                10 if !live.is_empty() => {
                    let conn = live.swap_remove(rng.below(live.len() as u64) as usize);
                    driven.hang_up(conn);
                }
                11 if !live.is_empty() => {
                    let conn = live[rng.below(live.len() as u64) as usize];
                    driven.sent_within(conn, rng.below(4000) as usize);
                }
                12 => driven.holding = !driven.holding,
                13 | 14 => {
                    let phase = [Phase::Began, Phase::Moved, Phase::Ended][rng.below(3) as usize];
                    let finger = rng.below(3) as u8;
                    let at = rng.below(1 << 16) as u16;
                    let feedback = [
                        touch(finger, phase, at, at),
                        key(Key::Home, true),
                        keyframe_needed(),
                        appearance(Appearance::Night),
                        voice(&[1, 2, 3, 4][..finger as usize + 1]),
                        media_output(finger == 0),
                    ];
                    driven.command(feedback[rng.below(6) as usize].clone());
                }
                15 | 16 => {
                    let from = [PHONE, BYSTANDER][rng.below(2) as usize];
                    let from = SocketAddr::new(from, PHONE_TIMING + rng.below(2) as u16);
                    let length = [timing::LENGTH, rng.below(40) as usize][rng.below(2) as usize];
                    let mut payload = rng.bytes(length);
                    if let [first, kind, ..] = payload.as_mut_slice() {
                        (*first, *kind) = (0x80, 210 + rng.below(2) as u8);
                    }
                    driven.datagram(TIMING, from, &payload);
                }
                17 | 18 if !phones.is_empty() => {
                    let at = rng.below(phones.len() as u64) as usize;
                    let phone = &mut phones[at];
                    let kind = Kind::ALL[rng.below(3) as usize];
                    let purpose = ["media", "alert", "telephony"][rng.below(3) as usize];
                    if live.contains(&phone.conn) && phone.sealed.is_some() {
                        let asked = [
                            sound_asked(kind, purpose, STEREO_BIT, 4),
                            microphone_asked(purpose, SPEECH_BIT, 4, PHONE_VOICE),
                        ];
                        let asked = Value::Array(vec![asked[rng.below(2) as usize].clone()]);
                        let asked = Value::dict([("streams", asked)]);
                        let body = plist::serialize(&asked).expect("可以序列化");
                        phone.send(&mut driven, "SETUP", "rtsp://box/1", &body);
                    }
                    let mut speaker = phones[at].speaker(kind, 4);
                    let length = 4 * rng.below(3) as usize + 4;
                    speaker.play(&mut driven, &rng.bytes(length), 1);
                }
                _ => driven.pass(Duration::from_secs(rng.below(9))),
            }
            // 状态机向下层只要求关闭连接，且只关闭已建立而尚未关闭的连接；被关闭的连接上不再有事件。
            for request in driven.asked() {
                let Request::Close { conn } = request else {
                    panic!("种子 {seed} 第 {step} 步：不应当提出该要求：{request:?}");
                };
                let before = live.len();
                live.retain(|open| *open != conn);
                assert_eq!(
                    live.len() + 1,
                    before,
                    "种子 {seed} 第 {step} 步：{conn:?} 不是一条已建立而尚未关闭的连接"
                );
            }
            // 数据报只发往手机的地址。
            for request in driven.datagrams() {
                let datagram::Request::Send { to, .. } = request else {
                    panic!("种子 {seed} 第 {step} 步：不应当提出该要求：{request:?}");
                };
                assert_eq!(to.ip(), PHONE, "种子 {seed} 第 {step} 步");
            }
            // 结束与内容只在报告过能力之后出现；报告结束之后须重新报告能力。
            for notice in driven.reported() {
                match notice {
                    SourceNotice::Offer(_) => offered = true,
                    SourceNotice::Ended(_) => {
                        assert!(
                            offered,
                            "种子 {seed} 第 {step} 步：没有报告过能力，却报告了结束"
                        );
                        offered = false;
                    }
                    SourceNotice::Content(_) => {
                        assert!(
                            offered,
                            "种子 {seed} 第 {step} 步：没有报告过能力，却报告了内容"
                        );
                    }
                    SourceNotice::Liveness(_) => {}
                }
            }
        }
    }
}

/// 随机用例中手机为一路声音指定的格式：未压缩的三种，Opus 的三种，转接盒不解码的一种，以及无法识别的两种。
const SOUND_BITS: [u64; 9] = [
    STEREO_BIT,
    WIDE_BIT,
    SPEECH_BIT,
    0x1000_0000,
    0x2000_0000,
    0x4000_0000,
    0x40_0000,
    0,
    STEREO_BIT | SPEECH_BIT,
];

#[test]
fn whatever_a_phone_does_with_its_sound_streams_what_is_told_and_what_can_be_looked_at_agree() {
    // 各个种子合计：向上层交付的声音的段数，其中经过解码的段数，发送给手机的麦克风声音的包数，
    // 以及请求未获接受的次数。各项均不为零时，用例确实到达了这些情形。
    let mut reached = [0_usize; 4];
    let coded: Vec<Vec<Vec<u8>>> = OPUS.iter().map(|(_, rate)| in_opus(*rate, 3)).collect();
    let (mine, _) = sound_ports(Kind::Main);
    for seed in 0..40 {
        let mut rng = Rng::new(0x50_0000 + seed);
        let (mut driven, mut phone) = sounding();
        // 上层已知的状态：正在出声的各路，以及手机是否正在使用麦克风。
        let mut sounding: Vec<Lane> = Vec::new();
        let mut listening = false;
        // 手机一侧各种流的发送端，按最近一次请求所用的编号。
        let mut speakers: [Option<Speaker>; 3] = [None, None, None];
        for step in 0..400 {
            let kind = Kind::ALL[rng.below(3) as usize];
            let slot = Kind::ALL.iter().position(|known| *known == kind);
            let slot = slot.expect("是三种流之一");
            match rng.below(12) {
                0..=3 => {
                    let purposes = [
                        "media",
                        "alert",
                        "telephony",
                        "speechRecognition",
                        "default",
                        "compatibility",
                    ];
                    let purpose = purposes[rng.below(6) as usize];
                    let bit = SOUND_BITS[rng.below(9) as usize];
                    let connection = 1 + rng.below(4);
                    let mut fields = vec![
                        ("type", Value::integer(kind.number())),
                        ("audioType", Value::string(purpose)),
                        ("audioFormat", Value::uint64(bit)),
                        ("streamConnectionID", Value::uint64(connection)),
                    ];
                    if rng.below(2) == 0 {
                        fields.push(("dataPort", Value::integer(PHONE_VOICE)));
                    }
                    match rng.below(4) {
                        0 => fields.push(("input", Value::Bool(true))),
                        1 => fields.push(("input", Value::Bool(false))),
                        _ => {}
                    }
                    let frames = [0, 4, 320, 40_000][rng.below(4) as usize];
                    match rng.below(4) {
                        0 => fields.push(("spf", Value::integer(frames))),
                        1 => fields.push(("framesPerPacket", Value::integer(frames))),
                        _ => {}
                    }
                    let stream = fields
                        .into_iter()
                        .map(|(key, value)| (key.to_string(), value));
                    let stream = Value::Dict(stream.collect());
                    let asked = Value::dict([("streams", Value::Array(vec![stream]))]);
                    phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
                    speakers[slot] = Some(phone.speaker(kind, connection));
                }
                4 => {
                    let kinds: [&[i64]; 4] = [&[100], &[101], &[102], &[100, 101, 102]];
                    phone.tear_down(&mut driven, Some(kinds[rng.below(4) as usize]));
                }
                5..=8 => {
                    let rate = rng.below(3) as usize;
                    let (whole, odd) = (1 + rng.below(8) as usize, 1 + rng.below(60) as usize);
                    let payload = match rng.below(5) {
                        0 => coded[rate][rng.below(3) as usize].clone(),
                        1 => rng.bytes(4 * whole),
                        2 => rng.bytes(odd),
                        3 => vec![0x48],
                        _ => vec![0x4b, 0x00],
                    };
                    match &mut speakers[slot] {
                        Some(speaker) => speaker.play(&mut driven, &payload, 320),
                        // 该种流尚未请求过：数据报无从通过验证。
                        None => {
                            let (port, _) = sound_ports(kind);
                            driven.datagram(port, SocketAddr::new(PHONE, 60_000), &payload);
                        }
                    }
                }
                9 | 10 => {
                    let lengths = [0, 1, 2, 3, 8, 320, 640, 641, 1000];
                    let length = lengths[rng.below(9) as usize];
                    driven.command(voice(&rng.bytes(length)));
                }
                _ => {
                    phone.feedback(&mut driven);
                }
            }
            let at = format!("种子 {seed} 第 {step} 步");

            // 向上层报告的内容前后一致：一路声音先开始、后有声音、再停止；麦克风的开始与停止使用交替出现，
            // 索取的格式是计划中麦克风的格式。
            let mut heard = Vec::new();
            for notice in driven.reported() {
                let SourceNotice::Content(content) = notice else {
                    panic!("{at}：不应当报告该项：{notice:?}");
                };
                match content {
                    Content::AudioStart { lane, .. } => {
                        assert!(!sounding.contains(&lane), "{at}：{lane:?} 已在出声");
                        sounding.push(lane);
                    }
                    Content::Audio(frame) => {
                        assert!(sounding.contains(&frame.lane), "{at}：{:?}", frame.lane);
                        heard.push(frame.lane);
                    }
                    Content::AudioStop { lane } => {
                        assert!(sounding.contains(&lane), "{at}：{lane:?} 没有在出声");
                        sounding.retain(|known| *known != lane);
                    }
                    Content::MicrophoneOpen { format } => {
                        assert!(!listening, "{at}：麦克风已在使用");
                        assert!(sounding_plan().microphone.contains(&format), "{at}");
                        listening = true;
                    }
                    Content::MicrophoneClose => {
                        assert!(listening, "{at}：麦克风没有在使用");
                        listening = false;
                    }
                    other => panic!("{at}：不应当报告该项：{other:?}"),
                }
            }
            // 麦克风的声音只在上层已知手机正在使用麦克风时发送，只发往手机的地址。
            let mut spoken = 0;
            for request in driven.datagrams() {
                let datagram::Request::Send { port, to, .. } = request else {
                    panic!("{at}：不应当提出该要求：{request:?}");
                };
                assert_eq!(to.ip(), PHONE, "{at}");
                if port == mine {
                    assert!(listening, "{at}：麦克风没有在使用，却发送了它的声音");
                    spoken += 1;
                }
            }
            reached[2] += spoken;

            // 供运行环境查看的各路声音与上述内容一致。
            let shown: Vec<Opened> = driven.receiver.inner().sounds().collect();
            for (index, sound) in shown.iter().enumerate() {
                let same = |other: &Opened| other.kind == sound.kind;
                assert_eq!(
                    shown.iter().position(same),
                    Some(index),
                    "{at}：同种流有两路"
                );
                let passed_on = sound.arrived && sound.forward.is_some();
                assert!(!sound.delivered || passed_on, "{at}：{sound:?}");
                assert_eq!(
                    sound.delivered && sounding.contains(&sound.lane),
                    sound.delivered,
                    "{at}：{sound:?}"
                );
                let asked = matches!(sound.microphone, Microphone::Asked(_));
                assert!(!sound.returned || asked, "{at}：{sound:?}");
            }
            for lane in &sounding {
                let delivering = |sound: &&Opened| sound.delivered && sound.lane == *lane;
                assert_eq!(shown.iter().filter(delivering).count(), 1, "{at}：{lane:?}");
            }
            let asking = |sound: &&Opened| matches!(sound.microphone, Microphone::Asked(_));
            assert_eq!(
                shown.iter().filter(asking).count(),
                usize::from(listening),
                "{at}"
            );
            // 本步发送过麦克风的声音时，请求它的一路记有已开始送回。
            let returned = shown.iter().any(|sound| sound.returned);
            assert!(spoken == 0 || returned, "{at}：发送了 {spoken} 包");

            let opus = |lane: Lane| {
                let delivering = |sound: &&Opened| sound.delivered && sound.lane == lane;
                let by = shown.iter().find(delivering);
                by.is_some_and(|sound| sound.wire.codec == audio::Codec::Opus)
            };
            reached[0] += heard.len();
            reached[1] += heard.iter().filter(|lane| opus(**lane)).count();
            let unusable = |sound: &&Opened| sound.microphone == Microphone::Unusable;
            reached[3] += shown.iter().filter(unusable).count();
        }
    }
    assert!(reached.iter().all(|count| *count > 0), "{reached:?}");
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

#[test]
fn a_projection_that_is_showing_and_has_nothing_to_do_allocates_nothing() {
    let (mut driven, _phone, _events, _screen) = showing();
    let now = driven.now;

    // 驱动在每次调用之后核对状态机内部的条件：核对不另行列出各条连接。
    let ((), usage) = box_budget::measure(|| {
        for _ in 0..1000 {
            assert!(driven.receiver.poll_output(now).is_none());
            let _ = driven.receiver.next_wake();
        }
    });

    assert_eq!(usage.allocations, 0);
}

/// 把 `next` 给出的各项输入依次交给状态机，取走它的各项输出并随即释放；给出向上层交付的与向手机发送的
/// 声音的字节数。前 `warm` 项不计入，其后 `count` 项处理期间的内存用量一并给出。
fn churned(
    driven: &mut Driven,
    mut next: impl FnMut() -> InputOf<Receiver>,
    warm: usize,
    count: usize,
) -> (usize, box_budget::Usage) {
    let now = driven.now;
    let mut run = |count: usize| {
        let mut bytes = 0;
        for _ in 0..count {
            driven.receiver.handle(now, next());
            while let Some(output) = driven.receiver.poll_output(now) {
                bytes += match output {
                    Output::Above(SourceNotice::Content(Content::Audio(frame))) => frame.data.len(),
                    Output::Below(Either::Left(Either::Right(datagram::Request::Send {
                        payload,
                        ..
                    }))) => payload.len(),
                    _ => 0,
                };
            }
        }
        bytes
    };
    assert!(run(warm) > 0);
    box_budget::measure(|| run(count))
}

/// 声音的数据端口上依次到达 `packets` 中的各个数据报：与读取套接字相同，每个数据报读入池中的缓冲区。
fn arriving(port: u16, mut packets: Vec<BytesMut>) -> impl FnMut() -> InputOf<Receiver> {
    let mut pool = Pool::new(64 * 1024);
    packets.reverse();
    move || {
        let packet = packets.pop().expect("数据报的数量足够");
        let buffer = pool.reserve(packet.len());
        buffer.put_slice(&packet);
        Input::Below(Either::Left(Either::Right(datagram::Notice::Received {
            port,
            from: SocketAddr::new(PHONE, 60_000),
            payload: buffer.split(),
        })))
    }
}

#[test]
fn uncompressed_sound_reaches_the_layer_above_without_allocating_once_under_way() {
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    let port = sound_ports(Kind::Main).0;
    let samples = tone(48_000, 0, 2 * 960);
    let packets = (0..300).map(|_| {
        let sealed = sender.seal(&samples, 960, &mut BytesMut::new());
        sealed.expect("可以封装")
    });

    let (bytes, usage) = churned(&mut driven, arriving(port, packets.collect()), 50, 250);

    assert_eq!(bytes, 250 * samples.len());
    assert_eq!(usage.allocations, 0);
}

#[test]
fn uncompressed_sound_is_handed_up_where_its_datagram_lies() {
    let (mut driven, mut phone) = sounding();
    let _ = phone.open_sound(&mut driven, Kind::Main, "media", STEREO_BIT, 9);
    let mut sender = audio::Sender::phone(&phone.shared, 9);
    let sealed = sender.seal(WIRE, 2, &mut BytesMut::new());
    let sealed = sealed.expect("可以封装");
    let lies = sealed.as_ptr() as usize;
    let received = datagram::Notice::Received {
        port: sound_ports(Kind::Main).0,
        from: SocketAddr::new(PHONE, 60_000),
        payload: sealed,
    };

    driven.feed(Input::Below(Either::Left(Either::Right(received))));

    let reported = driven.reported();
    let [_, SourceNotice::Content(Content::Audio(frame))] = reported.as_slice() else {
        panic!("应当交付一段声音：{reported:?}");
    };
    assert_eq!(frame.data, HEARD);
    assert_eq!(frame.data.as_ptr() as usize, lies + 12);
}

#[test]
fn sound_in_opus_reaches_the_layer_above_without_allocating_once_under_way() {
    let (mut driven, mut phone) = sounding();
    let (bit, sample_rate) = OPUS[0];
    let _ = phone.open_sound(&mut driven, Kind::Main, "telephony", bit, 3);
    let mut sender = audio::Sender::phone(&phone.shared, 3);
    let port = sound_ports(Kind::Main).0;
    let packets = in_opus(sample_rate, 300).into_iter().map(|packet| {
        let sealed = sender.seal(&packet, sample_rate / 50, &mut BytesMut::new());
        sealed.expect("可以封装")
    });

    let (bytes, usage) = churned(&mut driven, arriving(port, packets.collect()), 50, 250);

    assert_eq!(bytes, 250 * 320 * 2);
    assert_eq!(usage.allocations, 0);
}

#[test]
fn the_car_s_voice_goes_to_the_phone_without_allocating_once_under_way() {
    let whole = microphone_asked("telephony", SPEECH_BIT, 9, PHONE_VOICE);
    let whole = Value::dict([("streams", Value::Array(vec![whole]))]);
    let in_packets = microphone_asked_in_packets(SPEECH_BIT, 9, "spf", 320);
    let in_opus = microphone_asked("telephony", OPUS[0].0, 9, PHONE_VOICE);
    let in_opus = Value::dict([("streams", Value::Array(vec![in_opus]))]);
    // 车机的声音每段 7 毫秒：整段封装为一包时每段一包，否则每满 20 毫秒一包。
    let pieces = 600;
    let piece = tone(16_000, 0, 112);
    for (asked, packets) in [(whole, pieces), (in_packets, 210), (in_opus, 210)] {
        let (mut driven, mut phone) = sounding();
        phone.ask_about(&mut driven, "SETUP", "rtsp://box/1", &asked);
        driven.reported();
        let mut inputs: Vec<_> = (0..pieces).map(|_| Input::Above(voice(&piece))).collect();
        let next = || inputs.pop().expect("各段的数量足够");

        let (bytes, usage) = churned(&mut driven, next, 100, pieces - 100);

        assert!(bytes > (packets - 40) * audio::SMALLEST, "{asked:?}");
        assert_eq!(usage.allocations, 0, "{asked:?}");
    }
}

/// 手机在一次配件认证中的临时私钥。
const ATTESTING_SECRET: [u8; 32] = [0x5A; 32];

/// 手机要求配件认证的请求正文：版本 1 与它的临时公钥。
fn attest_request() -> Vec<u8> {
    let secret = x25519_dalek::StaticSecret::from(ATTESTING_SECRET);
    let mut body = vec![1];
    body.extend_from_slice(x25519_dalek::PublicKey::from(&secret).as_bytes());
    body
}

/// 按手机一侧的做法读出一份配件认证的应答：配件的临时公钥、证书，以及解密之后的签名。
fn attested(body: &[u8]) -> ([u8; 32], Vec<u8>, Vec<u8>) {
    use aes::cipher::{BlockCipherEncrypt, KeyInit};
    use sha2::Digest;

    let accessory: [u8; 32] = body[..32].try_into().expect("32 字节");
    let length =
        |at: usize| u32::from_be_bytes(body[at..at + 4].try_into().expect("4 字节")) as usize;
    let certificate = body[36..36 + length(32)].to_vec();
    let sealed_at = 36 + certificate.len() + 4;
    let sealed = &body[sealed_at..];
    assert_eq!(
        length(sealed_at - 4),
        sealed.len(),
        "密文的长度与其后的字节相符"
    );

    let secret = x25519_dalek::StaticSecret::from(ATTESTING_SECRET);
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(accessory));
    let derived = |label: &[u8]| -> [u8; 16] {
        let digest = sha1::Sha1::new()
            .chain_update(label)
            .chain_update(shared.as_bytes());
        digest.finalize()[..16].try_into().expect("16 字节")
    };
    let cipher = aes::Aes128::new(&derived(b"AES-KEY").into());
    let first = u128::from_be_bytes(derived(b"AES-IV"));
    let mut signature = Vec::new();
    for (counter, group) in (first..).zip(sealed.chunks(16)) {
        let mut pad = aes::Block::from(counter.to_be_bytes());
        cipher.encrypt_block(&mut pad);
        signature.extend(group.iter().zip(pad).map(|(byte, pad)| byte ^ pad));
    }
    (accessory, certificate, signature)
}

/// 交给配件身份签名的摘要：配件的临时公钥与手机的临时公钥相接之后的 SHA-256。
fn attest_digest(accessory: [u8; 32]) -> Vec<u8> {
    use sha2::Digest;
    let phone = attest_request();
    let both = sha2::Sha256::new()
        .chain_update(accessory)
        .chain_update(&phone[1..]);
    both.finalize().to_vec()
}

/// 向配件身份提出的两项要求：证书，以及对一份三十二个字节的摘要的签名。给出该摘要。
fn certificate_then_signature(asked: &[identity::Request]) -> Bytes {
    match asked {
        [identity::Request::Certificate, identity::Request::Sign { challenge }] => {
            assert_eq!(challenge.len(), 32);
            challenge.clone()
        }
        other => panic!("应当先后要求证书与签名，却是 {other:?}"),
    }
}

#[test]
fn a_phone_asking_for_attestation_is_answered_with_what_the_accessory_identity_gives() {
    let (mut driven, mut phone) = Driven::ready();
    phone.send(&mut driven, "POST", "/auth-setup", &attest_request());
    let challenge = certificate_then_signature(&driven.attests());
    // 两项答复到齐之前不应答。
    assert_eq!(phone.replies(&mut driven).len(), 0);
    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"chain")));
    assert_eq!(phone.replies(&mut driven).len(), 0);
    let signed = Bytes::from(vec![0xC3; 64]);
    driven.identified(identity::Notice::Signature(signed.clone()));

    let replies = phone.replies(&mut driven);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].status, 200);
    let (accessory, certificate, signature) = attested(&replies[0].body);
    assert_eq!(certificate, b"chain");
    assert_eq!(signature, signed);
    assert_eq!(challenge.to_vec(), attest_digest(accessory));
    assert_eq!(driven.attests(), []);

    // 该连接此后继续使用；每次认证各用一把新的临时密钥。
    phone.send(&mut driven, "POST", "/auth-setup", &attest_request());
    let again = certificate_then_signature(&driven.attests());
    assert_ne!(again, challenge);
    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"chain")));
    driven.identified(identity::Notice::Signature(signed));
    assert_eq!(phone.replies(&mut driven)[0].status, 200);
    assert_eq!(driven.reported(), []);
}

#[test]
fn when_the_accessory_identity_cannot_give_either_part_the_attestation_is_unsupported() {
    let chain = || identity::Notice::Certificate(Bytes::from_static(b"chain"));
    let signed = || identity::Notice::Signature(Bytes::from_static(b"signed"));
    let unavailable = || identity::Notice::Unavailable;
    for (first, second) in [
        (unavailable(), signed()),
        (chain(), unavailable()),
        (unavailable(), unavailable()),
        // 答复的种类与要求不符。
        (signed(), signed()),
        (chain(), chain()),
    ] {
        let (mut driven, mut phone) = Driven::ready();
        phone.send(&mut driven, "POST", "/auth-setup", &attest_request());
        driven.identified(first);
        assert_eq!(phone.replies(&mut driven).len(), 0);
        driven.identified(second);
        let replies = phone.replies(&mut driven);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].status, 501);
        // 该连接没有被关闭。
        assert_eq!(phone.ask(&mut driven, "OPTIONS", "*", b"").status, 200);
    }
}

#[test]
fn answers_of_the_accessory_identity_go_to_the_attestation_they_were_asked_for() {
    let (mut driven, mut owner) = Driven::ready();
    // 一部尚未验证的手机先要求认证，随后断开；车主的手机在其后要求认证。
    let mut other = Phone::connect(&mut driven, passenger());
    other.send(&mut driven, "POST", "/auth-setup", &attest_request());
    owner.send(&mut driven, "POST", "/auth-setup", &attest_request());
    assert_eq!(driven.attests().len(), 4);
    driven.hang_up(other.conn);

    // 前两项答复属于已断开的连接：不发给任何一方。
    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"first")));
    driven.identified(identity::Notice::Signature(Bytes::from_static(b"first")));
    assert_eq!(owner.replies(&mut driven).len(), 0);

    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"second")));
    driven.identified(identity::Notice::Signature(Bytes::from_static(b"second")));
    let replies = owner.replies(&mut driven);
    assert_eq!(replies.len(), 1);
    let (_, certificate, signature) = attested(&replies[0].body);
    assert_eq!(
        (&certificate[..], &signature[..]),
        (&b"second"[..], &b"second"[..])
    );

    // 没有在等待的认证时，配件身份的答复不作处理。
    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"stray")));
    driven.identified(identity::Notice::Unavailable);
    assert_eq!(owner.replies(&mut driven).len(), 0);
    assert_eq!(driven.attests(), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn no_more_attestations_wait_for_the_accessory_identity_than_the_limit() {
    let (mut driven, mut owner) = Driven::ready();
    let mut others: Vec<Phone> = (0..MOST_ATTESTING)
        .map(|_| Phone::connect(&mut driven, passenger()))
        .collect();
    for other in &mut others {
        other.send(&mut driven, "POST", "/auth-setup", &attest_request());
    }
    assert_eq!(driven.attests().len(), 2 * MOST_ATTESTING);

    // 已到上限：不再向配件身份提出要求，当即按无法认证应答。
    owner.send(&mut driven, "POST", "/auth-setup", &attest_request());
    assert_eq!(driven.attests(), []);
    let replies = owner.replies(&mut driven);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].status, 501);

    // 最早的一次答复完毕之后又可以提出。
    driven.identified(identity::Notice::Certificate(Bytes::from_static(b"chain")));
    driven.identified(identity::Notice::Signature(Bytes::from_static(b"signed")));
    assert_eq!(others[0].replies(&mut driven)[0].status, 200);
    owner.send(&mut driven, "POST", "/auth-setup", &attest_request());
    assert_eq!(driven.attests().len(), 2);
}

/// 一条新的连接要求一次配件认证，配件身份随即答复。给出应答的状态。
fn attesting_once(driven: &mut Driven) -> u16 {
    let mut other = Phone::connect(driven, passenger());
    other.send(driven, "POST", "/auth-setup", &attest_request());
    if !driven.attests().is_empty() {
        driven.identified(identity::Notice::Certificate(Bytes::from_static(b"chain")));
        driven.identified(identity::Notice::Signature(Bytes::from_static(b"signed")));
    }
    let replies = other.replies(driven);
    assert_eq!(replies.len(), 1);
    driven.hang_up(other.conn);
    replies[0].status
}

#[test]
fn attestation_is_admitted_only_so_many_times_in_a_while_across_connections() {
    let mut driven = Driven::new(knowing(&[owner()]));

    // 相隔 2 秒的八次均得到认证。
    for _ in 0..MOST_ATTESTS {
        assert_eq!(attesting_once(&mut driven), 200);
        driven.pass(Duration::from_secs(2));
    }

    // 第一次受理之后不足 `ATTEST_WINDOW`：不向配件身份提出要求，按无法认证应答，连接不被关闭。
    driven.pass(ATTEST_WINDOW - Duration::from_secs(16) - Duration::from_millis(1));
    let mut late = Phone::connect(&mut driven, passenger());
    late.send(&mut driven, "POST", "/auth-setup", &attest_request());
    assert_eq!(driven.attests(), []);
    assert_eq!(late.replies(&mut driven)[0].status, 501);
    assert_eq!(late.ask(&mut driven, "OPTIONS", "*", b"").status, 200);
    driven.hang_up(late.conn);
    // 未受理的一次不计入。
    assert_eq!(attesting_once(&mut driven), 501);

    // 满 `ATTEST_WINDOW`：最早的一次不再计入，可以再受理一次；其后的一次仍不受理。
    driven.pass(Duration::from_millis(1));
    assert_eq!(attesting_once(&mut driven), 200);
    assert_eq!(attesting_once(&mut driven), 501);

    assert_eq!(MOST_ATTESTS, 8);
    assert_eq!(ATTEST_WINDOW, Duration::from_secs(20));
    assert_eq!(driven.reported(), []);
}
