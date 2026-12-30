//! 虚拟亿连车机：按车机一侧的行为实现的对端，供仿真与用例使用，不用于设备。
//!
//! 它分阶段接入转接盒：先在业务端口上先后建立两条连接（请求通道、下行通道），再连接控制端口，最后连接视频端口。
//! 每条连接建立之后进行该阶段的握手，收到应答之后才建立下一条。连通之后，上层每要求拉取一帧，它在视频连接上
//! 发送一个 `0x72`，收到的每一帧上报一次。应答是空帧（长度为零）时不上报：它等待 [`EMPTY_BACKOFF`] 之后
//! 自行再次请求，直到得到一帧。请求发出之后经过 [`Manner::patience`] 仍未得到任何应答时，它断开全部连接，
//! 本次投屏到此结束。上层交来的触控与按键，它在控制连接上发送。下行通道上收到的声音
//! （开始、数据、停止）各上报一次，可解析的开始与停止回复一个「命令号加一」的回执，数据不回复。手机请求它
//! 开始、停止录制麦克风时同样各上报一次并回执；录到的声音由上层用 [`Command::Ask`] 在请求通道上发送。
//!
//! 它向手机报告的内容与提出的要求由 [`Manner`] 决定：各台车机在这些方面各不相同。其中对各条音轨的要求，
//! 在下行通道建立之后经请求通道提出一次，手机的应答与其他应答一样上报。
//!
//! 连接保持期间它持续发送心跳：请求通道上按 [`Manner::beat`] 的间隔，控制连接保持时每 [`CONTROL_BEAT`] 一个。
//! 收到 [`Command::FallSilent`] 之后，它不再发送任何数据，也不处理收到的任何数据，但不关闭连接。
//!
//! 驾驶员切换到其他界面时（[`Command::Leave`]），它关闭视频连接与控制连接，保留业务端口的两条连接；
//! 回到投屏页面时（[`Command::Return`]），按原来的顺序重新建立控制连接与视频连接。前后台状态的两条通知
//! 由上层用 [`Command::Ask`] 发送。
//!
//! 它建立连接的时机：上层要求它连接（[`Command::Dial`]，对应有线连接时车机主动连接的情形），或手机在它的
//! 邀请端口（[`invite::PORT`]）上发出邀请。它对邀请一律应答，但不一定接受：邀请中的手机种类不是 iPhone 所用的
//! 写法，或它仍有一次尚未结束的投屏时，只应答而不建立连接。
//!
//! 封包的编解码与扮演手机的一侧共用（编解码各有对照参照字节的用例）；连接的顺序与每一步发送的内容另行实现，
//! 不借用扮演手机一侧的代码：两侧使用同一段代码时，两侧共有的错误无法由用例发现。
//!
//! 各协议的虚拟车机共用的命令与事件（见 [`box_model::peer`]）由叠在它之上的 [`Interpreter`] 转换。

mod interpreter;

pub use interpreter::Interpreter;

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::audio::{self, Routing, Start, Track};
use crate::business::{self, pull, Kind, Packet};
use crate::capture::Config;
use crate::command::{c2p, p2c, sys};
use crate::invite;
use crate::microphone::Recording;
use crate::sink::{BUSINESS, CONTROL, VIDEO};
use crate::touch;

/// 请求通道上发送心跳的通常间隔。
pub const BEAT: Duration = Duration::from_secs(3);
/// 控制连接上发送心跳的间隔。
pub const CONTROL_BEAT: Duration = Duration::from_secs(1);
/// 请求一帧而得到空帧之后，再次请求之前等待的时长。
pub const EMPTY_BACKOFF: Duration = Duration::from_millis(30);
/// 请求一帧之后等待应答的通常时限。
pub const PATIENCE: Duration = Duration::from_secs(10);

/// 握手之外，请求通道上的心跳与手机对它的应答。
const HEARTBEAT: u32 = 0x7000_0000;
const HEARTBEAT_REPLY: u32 = 0x7000_0001;
/// 控制连接上的心跳。
const CONTROL_HEARTBEAT: u32 = 0x0040;

/// 一台车机的做法：它向手机报告的内容与提出的要求。各台车机在这些方面各不相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manner {
    /// 在控制端口上给出的视频配置：屏区的宽与高、要求的帧率等。
    pub capture: Config,
    /// 握手中报告给手机的 JSON，原样发送。
    pub capability: Bytes,
    /// 握手之后在请求通道上对各条音轨的声音经何处传输提出的要求。`None` 时不提出。
    pub routing: Option<Routing>,
    /// 请求通道上发送心跳的间隔。
    pub beat: Duration,
    /// 请求一帧之后等待应答的时限：至此仍未得到一帧或空帧时，断开全部连接。
    pub patience: Duration,
}

impl Default for Manner {
    fn default() -> Self {
        Manner {
            capture: Config::h264(1908, 672),
            capability: Bytes::from_static(br#"{"HUID":"HU-TEST","supportScreenTouch":true}"#),
            routing: None,
            beat: BEAT,
            patience: PATIENCE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 接入转接盒。
    Dial,
    /// 向手机请求一帧。
    Pull,
    /// 在控制连接上报告一次触控或按键。控制连接尚未建立时不发送。
    Enter(touch::Event),
    /// 在请求通道上向手机发送一条请求。手机的应答上报一次（[`Event::Answered`]）。请求通道尚未建立时不发送。
    Ask(Packet),
    /// 切换到其他界面：先关闭视频连接，再关闭控制连接，保留业务端口的连接。只在四条连接均已建立时有效。
    Leave,
    /// 回到投屏页面：重新建立控制连接与视频连接。只在切换到其他界面之后有效。
    Return,
    /// 自此保持静默：不再发送任何数据，不处理收到的任何数据，也不关闭连接。
    FallSilent,
    /// 断开。
    HangUp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 四条连接均已建立，握手全部完成。
    Linked,
    /// 手机应答的客户端信息。
    PhoneInfo(Bytes),
    /// 控制连接上协商出的码流尺寸（手机应答的编码器、宽、高）。
    Negotiated { width: u16, height: u16 },
    /// 收到一帧画面（不含长度前缀）。
    Picture(Bytes),
    /// 连接已断开。
    Ended,
    /// 应答了一次邀请。`comes` 为真时接受邀请，随即建立连接；`package` 是邀请中报告的应用包名。
    Invited {
        comes: bool,
        package: Option<String>,
    },
    /// 手机声明一条音轨开始出声。
    SoundStarted(Start),
    /// 一条音轨上收到一段声音。
    Sound { track: Track, data: Bytes },
    /// 手机要求一条音轨停止。
    SoundStopped(Track),
    /// 手机在请求通道上应答的一个包，握手的两个应答除外。
    Answered(Packet),
    /// 手机请求它按该格式录制麦克风。
    Recording(Recording),
    /// 手机请求它停止录制。
    RecordingStopped,
}

/// 连接的进度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Idle,
    C2P,
    P2C,
    Control,
    Video,
    Linked,
    /// 已切换到其他界面：业务端口的两条连接保持，控制连接与视频连接已关闭。
    Away,
}

/// 一条连接。
struct Wire {
    conn: ConnId,
    decoder: business::Decoder,
    frames: pull::Decoder,
    outbox: Segments,
}

impl Wire {
    fn new(conn: ConnId, kind: Kind) -> Self {
        Wire {
            conn,
            decoder: business::Decoder::new(kind),
            frames: pull::Decoder::new(),
            outbox: Segments::new(),
        }
    }

    fn send(&mut self, kind: Kind, packet: &Packet) {
        let mut wire = BytesMut::new();
        if business::encode(kind, packet, &mut wire).is_ok() {
            self.outbox.push(wire.freeze());
        }
    }
}

/// 虚拟亿连车机。
pub struct Car {
    /// 转接盒的地址。各条连接使用它的不同端口。
    boxed: IpAddr,
    manner: Manner,
    outputs: VecDeque<OutputOf<Car>>,
    step: Step,
    requests: u32,
    dialing: Option<ConnectRequest>,
    c2p: Option<Wire>,
    p2c: Option<Wire>,
    control: Option<Wire>,
    video: Option<Wire>,
    /// 上层已要求拉取、尚未发出的次数（连接尚未进行到视频端口阶段时先累计）。
    pending_pulls: u32,
    /// 已发出、尚未得到应答的请求的个数。
    unanswered: u32,
    /// 有请求尚未得到应答时，开始等待的时刻：最早的一个请求发出的时刻，或最近一次得到应答的时刻。
    waiting_since: Option<Instant>,
    /// 得到空帧之后须再次发出的请求的个数，以及发出它们的时刻。
    backing_off: Option<(u32, Instant)>,
    /// 邀请端口上的连接。再建立一条时，新连接取代它。
    inviter: Option<Wire>,
    /// 请求通道、控制连接上下一个心跳的时刻。
    beat: Option<Instant>,
    control_beat: Option<Instant>,
    silent: bool,
}

impl Car {
    /// `boxed` 是转接盒的地址。
    pub fn new(boxed: IpAddr, manner: Manner) -> Self {
        Car {
            boxed,
            manner,
            outputs: VecDeque::from([Output::Below(Request::Listen { port: invite::PORT })]),
            step: Step::Idle,
            requests: 0,
            dialing: None,
            c2p: None,
            p2c: None,
            control: None,
            video: None,
            pending_pulls: 0,
            unanswered: 0,
            waiting_since: None,
            backing_off: None,
            inviter: None,
            beat: None,
            control_beat: None,
            silent: false,
        }
    }

    /// 心跳。请求通道完成握手之后才有，控制连接发送过视频配置之后才有；到达其时刻时发送一个，并确定下一个的时刻。
    fn beats(&mut self, now: Instant) {
        let linked = !matches!(self.step, Step::Idle | Step::C2P);
        Car::beat(
            now,
            linked.then_some(self.c2p.as_mut()).flatten(),
            &mut self.beat,
            (Kind::Business, HEARTBEAT, self.manner.beat),
        );
        let showing = matches!(self.step, Step::Video | Step::Linked);
        Car::beat(
            now,
            showing.then_some(self.control.as_mut()).flatten(),
            &mut self.control_beat,
            (Kind::Control, CONTROL_HEARTBEAT, CONTROL_BEAT),
        );
    }

    fn beat(
        now: Instant,
        wire: Option<&mut Wire>,
        due: &mut Option<Instant>,
        how: (Kind, u32, Duration),
    ) {
        let (kind, command, every) = how;
        let Some(wire) = wire else {
            *due = None;
            return;
        };
        match *due {
            Some(at) if now < at => {}
            Some(_) => {
                wire.send(kind, &Car::business(command, Bytes::new()));
                *due = Some(now + every);
            }
            None => *due = Some(now + every),
        }
    }

    /// 邀请端口上建立了一条连接。
    fn inviter(&mut self, conn: ConnId) {
        if let Some(old) = self.inviter.replace(Wire::new(conn, Kind::Business)) {
            self.outputs
                .push_back(Output::Below(Request::Close { conn: old.conn }));
        }
    }

    /// 邀请端口上的连接发来了一个包。是邀请时应答，手机收到应答之后自行关闭连接；不是邀请时关闭该连接。
    fn invited(&mut self, packet: &Packet) {
        if packet.command != sys::INVITE {
            if let Some(wire) = self.inviter.take() {
                self.outputs
                    .push_back(Output::Below(Request::Close { conn: wire.conn }));
            }
            return;
        }
        let comes = invite::names_an_iphone(&packet.body) && self.step == Step::Idle;
        if let Some(wire) = self.inviter.as_mut() {
            let body = Bytes::from_static(br#"{"status":true}"#);
            wire.send(Kind::Business, &Car::business(sys::INVITE_ACK, body));
        }
        let package = invite::package(&packet.body);
        self.report(Event::Invited { comes, package });
        if comes {
            self.dial(Step::C2P);
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn dial(&mut self, step: Step) {
        let port = match step {
            Step::C2P | Step::P2C => BUSINESS,
            Step::Control => CONTROL,
            Step::Video => VIDEO,
            Step::Idle | Step::Linked | Step::Away => return,
        };
        self.requests += 1;
        let request = ConnectRequest(self.requests);
        self.dialing = Some(request);
        self.step = step;
        self.outputs.push_back(Output::Below(Request::Connect {
            request,
            to: SocketAddr::new(self.boxed, port),
        }));
    }

    fn business(command: u32, body: Bytes) -> Packet {
        Packet {
            command,
            body,
            extra: 0,
        }
    }

    fn connected(&mut self, now: Instant, conn: ConnId) {
        match self.step {
            Step::C2P => {
                let mut wire = Wire::new(conn, Kind::Business);
                wire.send(Kind::Business, &Car::business(0x0001_0000, Bytes::new()));
                self.c2p = Some(wire);
            }
            Step::P2C => {
                let mut wire = Wire::new(conn, Kind::Business);
                wire.send(Kind::Business, &Car::business(0x0002_0000, Bytes::new()));
                self.p2c = Some(wire);
            }
            Step::Control => {
                let mut wire = Wire::new(conn, Kind::Control);
                let body = self.manner.capture.encode();
                wire.send(Kind::Control, &Car::business(0x0010, body));
                self.control = Some(wire);
            }
            Step::Video => {
                let wire = Wire::new(conn, Kind::Control);
                self.video = Some(wire);
                self.step = Step::Linked;
                self.report(Event::Linked);
                self.drain_pulls(now);
            }
            Step::Idle | Step::Linked | Step::Away => {}
        }
    }

    /// 视频连接上到达了一份应答：一帧上报一次；空帧不上报，等待 [`EMPTY_BACKOFF`] 之后再次请求。
    fn answered(&mut self, now: Instant, frame: Bytes) {
        self.unanswered = self.unanswered.saturating_sub(1);
        self.waiting_since = (self.unanswered > 0).then_some(now);
        if !frame.is_empty() {
            return self.report(Event::Picture(frame));
        }
        let (owed, at) = self.backing_off.unwrap_or((0, now + EMPTY_BACKOFF));
        self.backing_off = Some((owed.saturating_add(1), at));
    }

    /// 请求画面的节奏：得到空帧之后等待的时长已满时再次请求；请求等待应答的时限已到时断开全部连接。
    fn pace(&mut self, now: Instant) {
        if let Some((owed, _)) = self.backing_off.take_if(|(_, at)| now >= *at) {
            self.pending_pulls = self.pending_pulls.saturating_add(owed);
            self.drain_pulls(now);
        }
        let limit = self.manner.patience;
        if self.waiting_since.is_some_and(|since| now >= since + limit) {
            self.hang_up();
        }
    }

    /// 画面的请求全部作废：视频连接已不在。
    fn forget_pulls(&mut self) {
        self.pending_pulls = 0;
        self.unanswered = 0;
        self.waiting_since = None;
        self.backing_off = None;
    }

    /// 读取一条连接上到达的字节。
    fn received(&mut self, now: Instant, conn: ConnId, bytes: BytesMut) {
        if self.video.as_ref().is_some_and(|wire| wire.conn == conn) {
            if let Some(video) = self.video.as_mut() {
                video.frames.push(bytes);
            }
            loop {
                let frame = self
                    .video
                    .as_mut()
                    .and_then(|v| v.frames.poll().ok().flatten());
                match frame {
                    Some(frame) => self.answered(now, frame),
                    None => break,
                }
            }
            return;
        }
        let invited = self.inviter.as_ref().is_some_and(|wire| wire.conn == conn);
        let Some(wire) = self.wire_mut(conn) else {
            return;
        };
        wire.decoder.push(bytes);
        while let Some(packet) = self
            .wire_mut(conn)
            .and_then(|wire| wire.decoder.poll().ok().flatten())
        {
            if invited {
                self.invited(&packet);
            } else {
                self.reply(conn, packet);
            }
        }
    }

    /// 下行通道上手机发来的请求。识别声音的三种包与麦克风的开始、停止录制：声音的数据不回复，其余可解析的回复一个回执。
    fn asked(&mut self, packet: Packet) {
        if let Some(track) = audio::track_of(packet.command) {
            return self.report(Event::Sound {
                track,
                data: packet.body,
            });
        }
        let heard = match packet.command {
            p2c::AUDIO_START => Start::parse(&packet.body).ok().map(Event::SoundStarted),
            p2c::AUDIO_STOP => audio::parse_stop(&packet.body).map(Event::SoundStopped),
            p2c::CAR_RECORD_START => Recording::parse(&packet.body).ok().map(Event::Recording),
            p2c::CAR_RECORD_STOP => Some(Event::RecordingStopped),
            _ => None,
        };
        let Some(heard) = heard else {
            return;
        };
        if let Some(wire) = self.p2c.as_mut() {
            let receipt = Car::business(packet.command.wrapping_add(1), Bytes::new());
            wire.send(Kind::Business, &receipt);
        }
        self.report(heard);
    }

    fn reply(&mut self, conn: ConnId, packet: Packet) {
        let downlink = self.p2c.as_ref().is_some_and(|wire| wire.conn == conn);
        if downlink && packet.command != 0x0002_0001 {
            return self.asked(packet);
        }
        match (self.step, packet.command) {
            (Step::C2P, 0x0001_0001) => {
                if let Some(wire) = self.c2p.as_mut() {
                    let body = self.manner.capability.clone();
                    wire.send(Kind::Business, &Car::business(0x0001_0010, body));
                }
            }
            (Step::C2P, 0x0001_0011) => {
                self.report(Event::PhoneInfo(packet.body));
                self.dial(Step::P2C);
            }
            (Step::P2C, 0x0002_0001) => {
                if let (Some(routing), Some(wire)) = (self.manner.routing, self.c2p.as_mut()) {
                    let asked = Car::business(c2p::AUDIO_CONFIG, routing.encode());
                    wire.send(Kind::Business, &asked);
                }
                self.dial(Step::Control);
            }
            (_, HEARTBEAT_REPLY) => {}
            _ if self.c2p.as_ref().is_some_and(|wire| wire.conn == conn) => {
                self.report(Event::Answered(packet));
            }
            (Step::Control, 0x0011) => {
                if let Some([_, _, _, _, w0, w1, h0, h1]) = packet.body.get(..8) {
                    self.report(Event::Negotiated {
                        width: u16::from_le_bytes([*w0, *w1]),
                        height: u16::from_le_bytes([*h0, *h1]),
                    });
                }
                self.dial(Step::Video);
            }
            _ => {}
        }
    }

    fn drain_pulls(&mut self, now: Instant) {
        while self.pending_pulls > 0 && self.step == Step::Linked {
            self.pending_pulls -= 1;
            if let Some(wire) = self.video.as_mut() {
                wire.send(Kind::Control, &Car::business(0x0072, Bytes::new()));
                self.unanswered = self.unanswered.saturating_add(1);
                self.waiting_since.get_or_insert(now);
            }
        }
    }

    fn wire_mut(&mut self, conn: ConnId) -> Option<&mut Wire> {
        [
            &mut self.c2p,
            &mut self.p2c,
            &mut self.control,
            &mut self.video,
        ]
        .into_iter()
        .flatten()
        .chain(&mut self.inviter)
        .find(|wire| wire.conn == conn)
    }

    /// 把对端已关闭的连接从活动集合中移除，返回它此前是否在其中。
    fn drop_wire(&mut self, conn: ConnId) -> bool {
        for slot in [
            &mut self.c2p,
            &mut self.p2c,
            &mut self.control,
            &mut self.video,
        ] {
            if slot.as_ref().is_some_and(|wire| wire.conn == conn) {
                *slot = None;
                return true;
            }
        }
        false
    }

    fn hang_up(&mut self) {
        for wire in [
            self.c2p.take(),
            self.p2c.take(),
            self.control.take(),
            self.video.take(),
        ]
        .into_iter()
        .flatten()
        {
            self.outputs
                .push_back(Output::Below(Request::Close { conn: wire.conn }));
        }
        let linked = self.step != Step::Idle;
        self.step = Step::Idle;
        self.forget_pulls();
        if linked {
            self.report(Event::Ended);
        }
    }
}

impl Machine for Car {
    type Down = Streams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        self.silent |= matches!(input, Input::Above(Command::FallSilent));
        if self.silent {
            return;
        }
        match input {
            Input::Above(Command::FallSilent) => {}
            Input::Above(Command::Dial) => {
                if self.step == Step::Idle {
                    self.dial(Step::C2P);
                }
            }
            Input::Above(Command::Pull) => {
                self.pending_pulls = self.pending_pulls.saturating_add(1);
                self.drain_pulls(now);
            }
            Input::Above(Command::Enter(event)) => {
                if let Some(wire) = self.control.as_mut() {
                    wire.send(
                        Kind::Control,
                        &Car::business(touch::COMMAND, event.encode()),
                    );
                }
            }
            Input::Above(Command::Ask(packet)) => {
                if let Some(wire) = self.c2p.as_mut() {
                    wire.send(Kind::Business, &packet);
                }
            }
            Input::Above(Command::Leave) => {
                if self.step == Step::Linked {
                    for wire in [self.video.take(), self.control.take()]
                        .into_iter()
                        .flatten()
                    {
                        self.outputs
                            .push_back(Output::Below(Request::Close { conn: wire.conn }));
                    }
                    self.step = Step::Away;
                    self.forget_pulls();
                }
            }
            Input::Above(Command::Return) => {
                if self.step == Step::Away {
                    self.dial(Step::Control);
                }
            }
            Input::Above(Command::HangUp) => self.hang_up(),
            Input::Below(Notice::Connected { request, conn }) => {
                if self.dialing == Some(request) {
                    self.dialing = None;
                    self.connected(now, conn);
                } else {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                }
            }
            Input::Below(Notice::ConnectFailed { request }) => {
                if self.dialing == Some(request) {
                    self.dialing = None;
                    self.hang_up();
                }
            }
            Input::Below(Notice::Data { conn, bytes }) => self.received(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => {
                self.inviter.take_if(|wire| wire.conn == conn);
                if self.drop_wire(conn) {
                    self.hang_up();
                }
            }
            Input::Below(Notice::Accepted { conn, .. }) => self.inviter(conn),
            Input::Tick => {}
        }
        self.pace(now);
        self.beats(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        let again = self.backing_off.map(|(_, at)| at);
        let give_up = self.waiting_since.map(|since| since + self.manner.patience);
        [self.beat, self.control_beat, again, give_up]
            .into_iter()
            .flatten()
            .min()
            .filter(|_| !self.silent)
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if let Some(wire) = self.wire_mut(lane) {
            wire.outbox.transfer(budget, out);
        }
    }
}
