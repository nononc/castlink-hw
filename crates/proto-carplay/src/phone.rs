//! 虚拟 iPhone：按手机一侧的行为实现的对端，供仿真与用例使用，不用于设备。
//!
//! 它按真实手机的顺序接入转接盒，每一步收到应答之后才进行下一步：
//!
//! 1. 连接控制端口。未配对时先按口令配对，再验证；验证通过之后该连接加密。
//! 2. 建立会话（不带流的 `SETUP`），给出它的时间同步端口；按应答中的事件端口建立事件连接。
//! 3. 请求能力表，发送 `RECORD`，再发送三条命令（`modesChanged`、`disableBluetooth`、`modesChanged`，参数均为空）。
//! 4. 打开画面流（带流的 `SETUP`），按应答中的端口建立画面连接。至此视为连通。
//!
//! 连通之后，上层交来的配置记录与画面经画面连接发送；上层要求打开一路声音、关闭一路声音、发送一条命令、
//! 查询各路声音的近况时，它在控制连接上提出请求。控制连接上同一时刻只有一条请求等待应答，其后的请求排队。
//! 连通期间，它每隔 [`FEEDBACK`] 在控制连接上查询一次各路声音的近况，不上报所得的应答：真实的手机在投屏期间
//! 即如此，扮演车机的一侧据此判断手机是否仍在。已有请求在等待应答或排队时，该次查询略过。
//! 一路声音打开之后，上层交来的声音被封包，从它的声音发送端口（[`SOUND`]）发送到配件应答的数据端口。
//! 它在一路声音上请求了车机麦克风的声音时，配件发送到它的声音接收端口（[`VOICE`]）的包经解密后上报。
//!
//! 对事件连接上配件发来的每条命令，它回复一个空的应答并上报一次。配件在它的时间同步端口（[`TIMING`]）上
//! 询问时间时，它给出应答。数据报只接受来自转接盒地址的。
//!
//! 任一连接未能建立或断开、任一步的应答不是成功或无法解析时，它关闭其余连接，并上报一次结束。
//!
//! 封包的编解码、配对与验证的算法与扮演车机的一侧共用（各有对照参照字节的用例）；连接的顺序与每一步发送的
//! 内容另行实现，不借用扮演车机一侧的代码：两侧使用同一段代码时，两侧共有的错误无法由用例发现。
//!
//! 各协议的虚拟手机共用的命令与事件（见 [`box_model::peer`]）由叠在它之上的 [`Interpreter`] 转换。
//!
//! 参照 CastLink 的 `Sources/Simulation/VirtualCarPlayPhone.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

mod interpreter;

pub use interpreter::Interpreter;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::convert::Infallible;
use core::mem;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use box_entropy::{Entropy, Random};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
};
use bytes::{Bytes, BytesMut};

use crate::audio;
use crate::pairing::{phone, Identity, Shared, KEY};
use crate::plist::{self, Value};
use crate::receiver::CONTROL;
use crate::rtsp::{self, encode_request, encode_response, Headers, Message, Response, Version};
use crate::screen::{self, Writer};
use crate::secure::{self, Channel, Opener, Sealer};
use crate::srp;
use crate::streams::Kind;
use crate::timing::{Clock, Stamp};

/// 它的时间同步端口。
pub const TIMING: u16 = 50_010;
/// 它的声音发送端口。
pub const SOUND: u16 = 50_020;
/// 它接收车机麦克风声音的端口。
pub const VOICE: u16 = 50_021;
/// 画面流的编号。
pub const SCREEN_STREAM: u64 = 1;

/// 连通期间每隔该时长在控制连接上查询一次各路声音的近况。
pub const FEEDBACK: Duration = Duration::from_secs(2);
const PLIST: &str = "application/x-apple-binary-plist";
const TLV8: &str = "application/pairing+tlv8";
const PAIR: &str = "/pair-setup";
const VERIFY: &str = "/pair-verify";
/// 画面流的类型号。
const SCREEN: i64 = 110;
/// 配置记录的类型号。
const CONFIGURATION: u8 = 1;

/// 建立会话时提议的功能。
const FEATURES: [&str; 14] = [
    "uiContext",
    "viewAreas",
    "cornerMasks",
    "focusTransfer",
    "h.264Level5.1",
    "mainBuffered",
    "altScreen",
    "enhancedSiri",
    "hevc",
    "vehicleStateProtocol",
    "sessionManagement",
    "videoPlayback",
    "logTransfer",
    "iAPChannel",
];

/// `RECORD` 之后发送的三条命令。
const OPENING: [&str; 3] = ["modesChanged", "disableBluetooth", "modesChanged"];

/// 手机的身份，以及它是否已与配件配对。
#[derive(Clone)]
pub struct Manner {
    pub identity: Identity,
    /// 配对时记录的配件长期公钥。未配对时没有：连接建立之后先按 `pin` 配对。
    pub accessory: Option<[u8; KEY]>,
    pub pin: String,
    /// 配对与验证所用的随机数由它生成。
    pub seed: [u8; 32],
    /// 它的时钟在时间起点对应的时刻。
    pub epoch: Stamp,
}

/// 请求打开的一路声音。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sound {
    pub kind: Kind,
    /// 用途的名称。
    pub purpose: String,
    pub format: audio::Format,
    /// 流的编号。
    pub connection: u64,
    /// 在该路上请求车机麦克风的声音。
    pub microphone: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// 接入转接盒，直至连通。正在接入或已经接入时不处理。
    Dial,
    /// 经画面连接发送配置记录。
    Configure(Bytes),
    /// 经画面连接发送一帧画面。
    Picture(Bytes),
    /// 打开一路声音。格式没有对应的标志位时不提出请求。
    OpenSound(Sound),
    /// 在已打开的一路声音上发送一包：载荷（未压缩的格式是采样，Opus 是一个包），及其占的采样帧数。
    Play {
        kind: Kind,
        samples: Bytes,
        frames: u32,
    },
    /// 关闭一路声音。
    CloseSound(Kind),
    /// 在控制连接上发送一条命令。
    Say(Value),
    /// 查询各路声音的近况。
    AskFeedback,
    /// 断开。
    HangUp,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// 配对完成：配件的长期公钥。
    Paired([u8; KEY]),
    /// 配件应答的能力表。
    Informed(Value),
    /// 已连通：画面连接已建立。
    Linked,
    /// 配件在事件连接上发来的一条命令。
    Commanded(Value),
    /// 一路声音已打开。
    SoundOpened(Kind),
    /// 配件的应答中没有该路。
    SoundRefused(Kind),
    /// 车机麦克风的一包声音。
    Voice(audio::Packet),
    /// 配件应答的各路声音的近况；应答没有正文时没有。
    Heard(Option<Value>),
    /// 连接已断开。
    Ended,
}

/// 控制连接上已提出、正在等待应答的请求的种类。
enum Asking {
    PairSecond,
    PairFourth,
    PairSixth,
    VerifySecond,
    VerifyFourth,
    Session,
    Info,
    Record,
    /// `RECORD` 之后三条命令中的第几条。
    Opening(usize),
    Screen,
    Sound(Sound),
    Feedback,
    /// 应答中没有需要读取的内容。
    Plain,
}

/// 排队中的一条请求：种类、方法、路径、正文的内容类型与正文。
struct Planned {
    asking: Asking,
    method: &'static str,
    uri: String,
    body: Option<(&'static str, Vec<u8>)>,
}

/// 正在建立的连接的用途。
#[derive(Clone, Copy)]
enum Dialed {
    Control,
    Events,
    Screen,
}

/// 控制连接或事件连接。
struct Wire {
    conn: ConnId,
    /// 加密之后才有：发送一侧与接收一侧。
    sealed: Option<(Sealer, Opener)>,
    messages: rtsp::Decoder,
    outbox: Segments,
}

impl Wire {
    fn new(conn: ConnId, sealed: Option<(Sealer, Opener)>) -> Self {
        Wire {
            conn,
            sealed,
            messages: rtsp::Decoder::new(),
            outbox: Segments::new(),
        }
    }

    /// 发送一条报文；连接已加密时先加密。
    fn send(&mut self, plain: BytesMut) {
        let wire = match &mut self.sealed {
            Some((sealer, _)) => {
                let mut frames = BytesMut::new();
                // 只有帧计数耗尽时才无法加密，虚拟手机发送的帧数达不到该数量。
                let sealed = sealer.seal(&plain, &mut frames);
                debug_assert!(sealed.is_ok());
                frames
            }
            None => plain,
        };
        self.outbox.push(wire.freeze());
    }

    /// 送入收到的字节，给出读出的各条报文。无法解析或无法解密时为 `None`。
    fn receive(&mut self, bytes: BytesMut) -> Option<Vec<Message>> {
        match &mut self.sealed {
            Some((_, opener)) => {
                opener.push(bytes);
                while let Some(plain) = opener.poll().ok()? {
                    self.messages.push(&plain);
                }
            }
            None => self.messages.push(&bytes),
        }
        let mut read = Vec::new();
        while let Some(message) = self.messages.poll_message().ok()? {
            read.push(message);
        }
        Some(read)
    }
}

/// 画面连接。
struct Showing {
    conn: ConnId,
    writer: Writer,
    outbox: Segments,
}

/// 已打开的一路声音：配件接收它的端口，以及封包的一侧。
struct Speaking {
    kind: Kind,
    to: u16,
    sender: audio::Sender,
}

fn port(value: Option<&Value>) -> Option<u16> {
    u16::try_from(value?.as_i64()?).ok()
}

/// 打开流的应答中配件为该种流给出的数据端口。应答中没有该种流时没有。
fn granted(reply: &Value, number: i64) -> Option<u16> {
    let streams = reply.get("streams")?.as_array()?.iter();
    streams
        .filter(|stream| stream.get("type").and_then(Value::as_i64) == Some(number))
        .find_map(|stream| port(stream.get("dataPort")))
}

/// 一次接入：各条连接，以及只在本次接入中有效的状态。断开时一并丢弃。
#[derive(Default)]
struct Line {
    control: Option<Wire>,
    events: Option<Wire>,
    screen: Option<Showing>,
    pairing: Option<phone::Setup>,
    verifying: Option<phone::Verify>,
    /// 验证得到的共享值。
    shared: Option<Shared>,
    /// 控制连接上已经提过几条请求。
    cseq: u32,
    waiting: Option<Asking>,
    queue: VecDeque<Planned>,
    sounds: Vec<Speaking>,
    /// 正在请求麦克风的一路：流的种类，以及解包的一侧。
    listening: Option<(Kind, audio::Receiver)>,
    /// 连通期间下一次查询各路声音的近况的时刻。
    feedback_due: Option<Instant>,
}

/// 虚拟 iPhone。
pub struct Phone {
    /// 转接盒的地址。各条连接使用它的不同端口。
    boxed: IpAddr,
    manner: Manner,
    entropy: Entropy,
    clock: Clock,
    outputs: VecDeque<OutputOf<Phone>>,
    requests: u32,
    dialing: Option<(ConnectRequest, Dialed)>,
    line: Line,
}

impl Phone {
    /// `boxed` 是转接盒的地址。
    pub fn new(boxed: IpAddr, manner: Manner) -> Self {
        let bind = |port| Output::Below(Either::Right(datagram::Request::Bind { port }));
        Phone {
            boxed,
            entropy: Entropy::new(manner.seed),
            clock: Clock::new(manner.epoch, Instant::ORIGIN),
            manner,
            outputs: VecDeque::from([bind(TIMING), bind(SOUND), bind(VOICE)]),
            requests: 0,
            dialing: None,
            line: Line::default(),
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn below(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(Either::Left(request)));
    }

    fn send(&mut self, port: u16, to: SocketAddr, payload: Bytes) {
        let request = datagram::Request::Send { port, to, payload };
        self.outputs
            .push_back(Output::Below(Either::Right(request)));
    }

    fn dial(&mut self, what: Dialed, port: u16) {
        self.requests += 1;
        let request = ConnectRequest(self.requests);
        self.dialing = Some((request, what));
        self.below(Request::Connect {
            request,
            to: SocketAddr::new(self.boxed, port),
        });
    }

    /// 与流有关的各种请求所用的地址。
    fn session(&self) -> String {
        format!("rtsp://{}/1", self.boxed)
    }

    /// 把一条请求加入队列。
    fn ask(
        &mut self,
        asking: Asking,
        method: &'static str,
        uri: String,
        body: Option<(&'static str, Vec<u8>)>,
    ) {
        self.line.queue.push_back(Planned {
            asking,
            method,
            uri,
            body,
        });
    }

    /// 把一条正文为属性列表的请求加入队列。
    fn ask_about(&mut self, asking: Asking, method: &'static str, uri: String, body: &Value) {
        if let Ok(body) = plist::serialize(body) {
            self.ask(asking, method, uri, Some((PLIST, body.to_vec())));
        }
    }

    /// 没有请求在等待应答时，发送队列中最前的一条。
    fn pump(&mut self) {
        let line = &mut self.line;
        let Some(control) = line.control.as_mut().filter(|_| line.waiting.is_none()) else {
            return;
        };
        let Some(planned) = line.queue.pop_front() else {
            return;
        };
        line.cseq += 1;
        let mut headers = Headers::new();
        headers.add("CSeq", &line.cseq.to_string());
        let (kind, body) = planned.body.unzip();
        if let Some(kind) = kind {
            headers.add("Content-Type", kind);
        }
        let request = rtsp::Request {
            method: planned.method.to_string(),
            uri: planned.uri,
            headers,
            body: Bytes::from(body.unwrap_or_default()),
            version: Version::Rtsp,
        };
        let mut plain = BytesMut::new();
        encode_request(&request, &mut plain);
        line.waiting = Some(planned.asking);
        control.send(plain);
    }

    fn pair(&mut self) {
        let mut secret = [0; srp::SECRET];
        self.entropy.fill(&mut secret);
        let pairing = phone::Setup::new(self.manner.identity.clone(), &self.manner.pin, secret);
        self.exchange(Asking::PairSecond, PAIR, pairing.first());
        self.line.pairing = Some(pairing);
    }

    /// 把配对或验证的一步加入队列。
    fn exchange(&mut self, asking: Asking, path: &str, body: Vec<u8>) {
        self.ask(asking, "POST", String::from(path), Some((TLV8, body)));
    }

    fn verify(&mut self, accessory: [u8; KEY]) {
        let mut secret = [0; KEY];
        self.entropy.fill(&mut secret);
        let verifying = phone::Verify::new(self.manner.identity.clone(), accessory, secret);
        self.exchange(Asking::VerifySecond, VERIFY, verifying.first());
        self.line.verifying = Some(verifying);
    }

    /// 建立会话的 `SETUP`：手机自身的若干项信息、提议的功能、它的时间同步端口。
    fn open_session(&mut self) {
        let features = FEATURES.iter().map(|name| Value::string(name));
        let session = Value::dict([
            ("deviceID", Value::string("02:00:00:00:00:01")),
            ("macAddress", Value::string("02:00:00:00:00:01")),
            ("model", Value::string("iPhone")),
            ("name", Value::string("iPhone")),
            ("features", Value::Array(features.collect())),
            ("keepAliveLowPower", Value::Bool(true)),
            ("statsCollectionEnabled", Value::Bool(false)),
            ("timingPort", Value::integer(TIMING)),
        ]);
        self.ask_about(Asking::Session, "SETUP", self.session(), &session);
    }

    /// 发送 `RECORD` 之后三条命令中的第 `index` 条；三条发送完毕后请求打开画面流。
    fn open(&mut self, index: usize) {
        let Some(name) = OPENING.get(index) else {
            let stream = Value::dict([
                ("type", Value::integer(SCREEN)),
                ("streamConnectionID", Value::uint64(SCREEN_STREAM)),
            ]);
            let streams = Value::dict([("streams", Value::Array(Vec::from([stream])))]);
            return self.ask_about(Asking::Screen, "SETUP", self.session(), &streams);
        };
        let command = Value::dict([("type", Value::string(name)), ("params", Value::dict([]))]);
        let uri = String::from("/command");
        self.ask_about(Asking::Opening(index), "POST", uri, &command);
    }

    /// 正在建立的连接已建立。
    fn connected(&mut self, what: Dialed, conn: ConnId) -> Option<()> {
        match what {
            Dialed::Control => {
                self.line.control = Some(Wire::new(conn, None));
                match self.manner.accessory {
                    Some(accessory) => self.verify(accessory),
                    None => self.pair(),
                }
            }
            Dialed::Events => {
                let shared = self.line.shared.as_ref()?;
                let sealed = secure::phone(shared.as_bytes(), Channel::Events);
                self.line.events = Some(Wire::new(conn, Some(sealed)));
                self.ask(Asking::Info, "GET", String::from("/info"), None);
            }
            Dialed::Screen => {
                let shared = self.line.shared.as_ref()?;
                let key = screen::Key::derive(shared.as_bytes(), SCREEN_STREAM);
                self.line.screen = Some(Showing {
                    conn,
                    writer: Writer::new(&key),
                    outbox: Segments::new(),
                });
                self.report(Event::Linked);
            }
        }
        Some(())
    }

    /// 按一条成功的应答进行下一步。应答无法解析或与预期不符时为 `None`。
    fn follow(&mut self, asking: Asking, body: &[u8]) -> Option<()> {
        match asking {
            Asking::PairSecond => {
                let third = self.line.pairing.as_mut()?.third(body)?;
                self.exchange(Asking::PairFourth, PAIR, third);
            }
            Asking::PairFourth => {
                let fifth = self.line.pairing.as_ref()?.fifth(body)?;
                self.exchange(Asking::PairSixth, PAIR, fifth);
            }
            Asking::PairSixth => {
                let paired = self.line.pairing.take()?.sixth(body)?;
                self.manner.accessory = Some(paired.key);
                self.report(Event::Paired(paired.key));
                self.verify(paired.key);
            }
            Asking::VerifySecond => {
                let (third, shared) = self.line.verifying.as_ref()?.third(body)?;
                self.line.shared = Some(shared);
                self.exchange(Asking::VerifyFourth, VERIFY, third);
            }
            Asking::VerifyFourth => {
                self.line.verifying = None;
                let shared = self
                    .line
                    .shared
                    .as_ref()
                    .filter(|_| phone::accepted(body, 4))?;
                let sealed = secure::phone(shared.as_bytes(), Channel::Control);
                self.line.control.as_mut()?.sealed = Some(sealed);
                self.open_session();
            }
            Asking::Session => {
                let reply = plist::parse(body).ok()?;
                self.dial(Dialed::Events, port(reply.get("eventPort"))?);
            }
            Asking::Info => {
                self.report(Event::Informed(plist::parse(body).ok()?));
                self.ask(Asking::Record, "RECORD", self.session(), None);
            }
            Asking::Record => self.open(0),
            Asking::Opening(index) => self.open(index + 1),
            Asking::Screen => {
                let reply = plist::parse(body).ok()?;
                self.dial(Dialed::Screen, granted(&reply, SCREEN)?);
            }
            Asking::Sound(sound) => {
                let reply = plist::parse(body).ok()?;
                match granted(&reply, sound.kind.number()) {
                    Some(to) => self.opened(&sound, to)?,
                    None => self.report(Event::SoundRefused(sound.kind)),
                }
            }
            Asking::Feedback => {
                let heard = match body {
                    [] => None,
                    body => Some(plist::parse(body).ok()?),
                };
                self.report(Event::Heard(heard));
            }
            Asking::Plain => {}
        }
        Some(())
    }

    /// 一路声音已打开：配件在端口 `to` 上接收它。同种流先前打开的一路被替换。
    fn opened(&mut self, sound: &Sound, to: u16) -> Option<()> {
        self.forget(sound.kind);
        let shared = self.line.shared.as_ref()?.as_bytes();
        self.line.sounds.push(Speaking {
            kind: sound.kind,
            to,
            sender: audio::Sender::phone(shared, sound.connection),
        });
        if sound.microphone {
            let listener = audio::Receiver::phone(shared, sound.connection);
            self.line.listening = Some((sound.kind, listener));
        }
        self.report(Event::SoundOpened(sound.kind));
        Some(())
    }

    /// 该种流的声音不再处于打开状态。
    fn forget(&mut self, kind: Kind) {
        self.line.sounds.retain(|speaking| speaking.kind != kind);
        self.line
            .listening
            .take_if(|(listening, _)| *listening == kind);
    }

    /// 控制连接上收到一条应答。
    fn replied(&mut self, response: &Response) -> Option<()> {
        let asking = self.line.waiting.take()?;
        if response.status != 200 {
            return None;
        }
        self.follow(asking, &response.body)
    }

    /// 事件连接上收到配件的一条命令：回复一个空的应答，并上报。
    fn commanded(&mut self, command: &rtsp::Request) -> Option<()> {
        let mut headers = Headers::new();
        if let Some(cseq) = command.headers.get("CSeq") {
            headers.add("CSeq", cseq);
        }
        let response = Response {
            status: 200,
            reason: String::from("OK"),
            headers,
            body: Bytes::new(),
            version: command.version,
        };
        let mut plain = BytesMut::new();
        encode_response(&response, &mut plain);
        self.line.events.as_mut()?.send(plain);
        self.report(Event::Commanded(plist::parse(&command.body).ok()?));
        Some(())
    }

    /// 一条连接上收到字节。配件不在画面连接上发送内容，收到的字节不作处理。
    fn received(&mut self, conn: ConnId, bytes: BytesMut) -> Option<()> {
        let on_control = self
            .line
            .control
            .as_ref()
            .is_some_and(|wire| wire.conn == conn);
        let wires = [self.line.control.as_mut(), self.line.events.as_mut()];
        let Some(wire) = wires.into_iter().flatten().find(|wire| wire.conn == conn) else {
            return Some(());
        };
        for message in wire.receive(bytes)? {
            match (on_control, message) {
                (true, Message::Response(response)) => self.replied(&response)?,
                (false, Message::Request(command)) => self.commanded(&command)?,
                _ => return None,
            }
        }
        Some(())
    }

    /// 经画面连接发送一条记录。
    fn show(
        &mut self,
        write: impl FnOnce(&mut Writer, &mut BytesMut) -> Result<(), screen::Error>,
    ) {
        let Some(showing) = self.line.screen.as_mut() else {
            return;
        };
        let mut record = BytesMut::new();
        if write(&mut showing.writer, &mut record).is_ok() {
            showing.outbox.push(record.freeze());
        }
    }

    /// 上层的一条命令。除断开之外，其余命令均须在连通之后才执行。
    fn command(&mut self, command: Command) {
        match command {
            Command::Dial => {
                if self.dialing.is_none() && self.line.control.is_none() {
                    self.dial(Dialed::Control, CONTROL);
                }
            }
            Command::HangUp => self.hang_up(),
            _ if self.line.screen.is_none() => {}
            Command::Configure(record) => {
                self.show(|writer, out| writer.plain(CONFIGURATION, &record, out));
            }
            Command::Picture(picture) => self.show(|writer, out| writer.frame(&picture, out)),
            Command::OpenSound(sound) => {
                let Some(bit) = sound.format.bit() else {
                    return;
                };
                let mut stream = Value::dict([
                    ("type", Value::integer(sound.kind.number())),
                    ("audioType", Value::string(&sound.purpose)),
                    ("audioFormat", Value::uint64(bit)),
                    ("streamConnectionID", Value::uint64(sound.connection)),
                ]);
                if let (true, Value::Dict(fields)) = (sound.microphone, &mut stream) {
                    fields.insert(String::from("input"), Value::Bool(true));
                    fields.insert(String::from("dataPort"), Value::integer(VOICE));
                }
                let streams = Value::dict([("streams", Value::Array(Vec::from([stream])))]);
                self.ask_about(Asking::Sound(sound), "SETUP", self.session(), &streams);
            }
            Command::Play {
                kind,
                samples,
                frames,
            } => {
                let mut sounds = self.line.sounds.iter_mut();
                let speaking = sounds.find(|speaking| speaking.kind == kind);
                let packet = speaking.and_then(|speaking| {
                    let mut out = BytesMut::new();
                    let packet = speaking.sender.seal(&samples, frames, &mut out)?;
                    Some((speaking.to, packet.freeze()))
                });
                if let Some((to, packet)) = packet {
                    self.send(SOUND, SocketAddr::new(self.boxed, to), packet);
                }
            }
            Command::CloseSound(kind) => {
                self.forget(kind);
                let stream = Value::dict([("type", Value::integer(kind.number()))]);
                let streams = Value::dict([("streams", Value::Array(Vec::from([stream])))]);
                self.ask_about(Asking::Plain, "TEARDOWN", self.session(), &streams);
            }
            Command::Say(command) => {
                self.ask_about(Asking::Plain, "POST", String::from("/command"), &command);
            }
            Command::AskFeedback => {
                self.ask(Asking::Feedback, "POST", String::from("/feedback"), None);
            }
        }
    }

    /// 某个端口上收到一份数据报。
    fn datagram(&mut self, now: Instant, port: u16, from: SocketAddr, payload: BytesMut) {
        if from.ip() != self.boxed {
            return;
        }
        if port == TIMING {
            if let Some(answer) = self.clock.receive(now, &payload) {
                self.send(TIMING, from, Bytes::copy_from_slice(&answer));
            }
        }
        if port == VOICE {
            let listener = self.line.listening.as_mut();
            let voice = listener.and_then(|(_, listener)| listener.open(payload).ok());
            if let Some(voice) = voice {
                self.report(Event::Voice(voice));
            }
        }
    }

    /// 对端已关闭该连接：不再保留它。返回该连接此前是否属于本次接入。
    fn dropped(&mut self, conn: ConnId) -> bool {
        let control = self.line.control.take_if(|wire| wire.conn == conn);
        let events = self.line.events.take_if(|wire| wire.conn == conn);
        let screen = self.line.screen.take_if(|showing| showing.conn == conn);
        control.is_some() || events.is_some() || screen.is_some()
    }

    /// 关闭已建立的全部连接，回到未接入的状态。返回此前是否正在接入或已经接入。
    fn release(&mut self) -> bool {
        let line = mem::take(&mut self.line);
        let wires = [line.control, line.events];
        let wires = wires.into_iter().flatten().map(|wire| wire.conn);
        let showing = line.screen.map(|showing| showing.conn);
        let open: Vec<ConnId> = wires.chain(showing).collect();
        let busy = self.dialing.take().is_some() || !open.is_empty();
        for conn in open {
            self.below(Request::Close { conn });
        }
        busy
    }

    /// 连通期间按时查询各路声音的近况；画面连接不在时不查询。
    fn keep_alive(&mut self, now: Instant) {
        if self.line.screen.is_none() {
            self.line.feedback_due = None;
            return;
        }
        let due = *self.line.feedback_due.get_or_insert(now + FEEDBACK);
        if now < due {
            return;
        }
        self.line.feedback_due = Some(now + FEEDBACK);
        if self.line.waiting.is_none() && self.line.queue.is_empty() {
            self.ask(Asking::Plain, "POST", String::from("/feedback"), None);
        }
    }

    /// 上层要求断开。此前正在接入或已经接入时，上报一次结束。
    fn hang_up(&mut self) {
        if self.release() {
            self.report(Event::Ended);
        }
    }
}

impl Machine for Phone {
    type Down = Both<Streams, Datagrams>;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        let went = match input {
            Input::Above(command) => {
                self.command(command);
                Some(())
            }
            Input::Below(Either::Left(Notice::Connected { request, conn })) => {
                match self.dialing.take_if(|(dialing, _)| *dialing == request) {
                    Some((_, what)) => self.connected(what, conn),
                    None => {
                        self.below(Request::Close { conn });
                        Some(())
                    }
                }
            }
            Input::Below(Either::Left(Notice::ConnectFailed { request })) => {
                let ours = self.dialing.is_some_and(|(dialing, _)| dialing == request);
                (!ours).then_some(())
            }
            Input::Below(Either::Left(Notice::Data { conn, bytes })) => self.received(conn, bytes),
            Input::Below(Either::Left(Notice::Closed { conn })) => {
                (!self.dropped(conn)).then_some(())
            }
            Input::Below(Either::Left(Notice::Accepted { conn, .. })) => {
                self.below(Request::Close { conn });
                Some(())
            }
            Input::Below(Either::Right(datagram::Notice::Received {
                port,
                from,
                payload,
            })) => {
                self.datagram(now, port, from, payload);
                Some(())
            }
            Input::Tick => Some(()),
        };
        self.keep_alive(now);
        match went {
            Some(()) => self.pump(),
            // 本次接入无法继续。断开的可能正是仅有的一条连接：此时已没有连接可关闭，结束同样要上报。
            None => {
                self.release();
                self.report(Event::Ended);
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.line.feedback_due
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: Either<ConnId, Infallible>,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Either::Left(conn) = lane;
        let wires = [self.line.control.as_mut(), self.line.events.as_mut()];
        let wires = wires.into_iter().flatten();
        let wires = wires.map(|wire| (wire.conn, &mut wire.outbox));
        let showing = self.line.screen.as_mut();
        let showing = showing.map(|showing| (showing.conn, &mut showing.outbox));
        if let Some((_, outbox)) = wires.chain(showing).find(|(open, _)| *open == conn) {
            outbox.transfer(budget, out);
        }
    }
}
