//! 虚拟主机：按 usbmuxd 在设备接入之后所做的预检实现的主机一侧，供仿真与用例使用，不用于设备。
//!
//! 下方与上方均是字节流。上层发起连接时，它先连接同一地址上配对服务的端口并完成预检；预检通过之后
//! 才把上层的连接下达，没有通过时上层的连接一律失败：主机上的程序无从连接没有通过预检的设备。
//!
//! 预检的各步按主机一侧的做法另行实现，不借用设备一侧的代码：
//!
//! 1. 询问服务的类型。应答中没有类型时预检失败；类型不是配对服务时直接通过。
//! 2. 主机保存有配对记录时要求开始会话：设备接受则通过；设备答复主机的标识无效时丢弃记录，按没有记录继续；
//!    其他的拒绝使预检失败。应答要求加密的会话时预检失败：虚拟主机不建立加密的会话。
//!    应答中有会话的编号时，先要求结束会话再通过。
//! 3. 读取系统的版本：须是文字，主版本不低于 7，否则预检失败。
//! 4. 写入主机的标识，应答的内容不被查看。
//! 5. 读取设备的公钥：须是一把可以读出的公钥，否则预检失败。读取无线网络的硬件地址，应答的内容不被查看。
//! 6. 要求配对：设备接受则保存配对记录并通过，拒绝则预检失败。
//!
//! 每个请求的应答须在 [`REPLY_WITHIN`] 之内到达，正文须以 XML 的声明开头。配对的请求中三份证书的
//! 内容是填充的字节，长度与真实的证书相近。
//!
//! 虚拟主机无从得知线缆是否被重新接入：上层的任何一条连接未能建立或断开之后，下一次连接之前重新预检。

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::SocketAddr;
use core::time::Duration;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::BytesMut;

use crate::key;
use crate::message;
use crate::plist::{self, Value, Writer};
use crate::wire::{self, Decoder, PORT};

/// 每个请求的应答须在该时长之内到达。
pub const REPLY_WITHIN: Duration = Duration::from_secs(10);
/// 一个应答的正文的字节数上限。
pub const MAX_REPLY: usize = 64 * 1024;
/// 等待预检的与已下达而尚无结果的连接各自的个数上限，超出时新的连接立即失败。
pub const MAX_WAITING: usize = 16;
/// 设备须报告的最低的主版本。
pub const OLDEST_MAJOR: u32 = 7;

const LABEL: &str = "usbmuxd";
const HOST_ID: &str = "7B6D1C4E-2A0F-4C55-9E21-5D0A3B8F1C02";
const SYSTEM_BUID: &str = "3F2504E0-4F89-41D3-9A0C-0305E82C3301";
/// 每份填充的证书的字节数，与真实的证书写成文本之后相近。
const CERTIFICATE: usize = 1_200;

/// 预检如何通过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// 设备提供的不是配对服务。
    Foreign,
    /// 设备接受了保存的配对记录。
    Session,
    /// 设备接受了配对。
    Paired,
}

/// 预检为何失败。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 配对服务的端口无法连接。
    Unreachable,
    /// 连接在预检完成之前断开。
    Disconnected,
    /// 应答没有在时限之内到达。
    Silent,
    /// 应答无法读出、不是对该请求的应答，或其中没有类型。
    Unreadable,
    /// 设备拒绝开始会话，或要求加密的会话。
    Session,
    /// 系统的版本无法取得、不是文字，或主版本过低。
    Version,
    /// 设备的公钥无法取得，或不是一把可以读出的公钥。
    Key,
    /// 设备拒绝配对。
    Pairing,
}

/// 预检的结果。
pub type Outcome = Result<Exit, Failure>;

#[derive(Clone, Copy)]
enum Step {
    QueryType,
    Session,
    Version,
    Buid,
    Key,
    Wifi,
    Pair,
    /// 会话已开始并带有编号：要求结束之后以给定的方式通过。
    Stop(Exit),
}

/// 应答中的值。
enum Held {
    Text(String),
    Data(Vec<u8>),
    Other,
}

/// 一个应答中主机查看的各项。
#[derive(Default)]
struct Reply {
    request: Option<String>,
    kind: Option<String>,
    error: Option<String>,
    result: Option<String>,
    value: Option<Held>,
    session: Option<String>,
    secured: bool,
}

impl Reply {
    /// 读取一个应答的正文。正文不以 XML 的声明开头、不是顶层为字典的属性列表时返回 `None`。
    fn read(body: &[u8]) -> Option<Reply> {
        if !body.starts_with(b"<?xml") {
            return None;
        }
        let mut reply = Reply::default();
        for entry in plist::entries(body).ok()? {
            let (key, value) = entry.ok()?;
            let written = match value {
                Value::String(raw) => plist::text(raw),
                _ => None,
            };
            match core::str::from_utf8(key).ok()? {
                message::REQUEST => reply.request = written,
                message::TYPE => reply.kind = written,
                message::ERROR => reply.error = written,
                message::RESULT => reply.result = written,
                message::SESSION_ID => reply.session = written,
                message::ENABLE_SESSION_SSL => reply.secured = value == Value::Bool(true),
                message::VALUE => {
                    reply.value = Some(match value {
                        Value::String(raw) => Held::Text(plist::text(raw)?),
                        Value::Data(raw) => Held::Data(plist::data(raw)?),
                        _ => Held::Other,
                    });
                }
                _ => {}
            }
        }
        Some(reply)
    }

    /// 设备对名为 `name` 的请求的答复：接受时为 `Ok`，拒绝时给出它说明的错误。
    /// 应答不是对该请求的应答时返回 `None`。
    fn verdict(&self, name: &str) -> Option<Result<(), &str>> {
        if self.request.as_deref() != Some(name) {
            return None;
        }
        Some(match (self.result.as_deref(), self.error.as_deref()) {
            (Some("Success"), _) | (None, None) => Ok(()),
            (Some(result), _) => Err(result),
            (None, Some(error)) => Err(error),
        })
    }
}

/// 版本的文字开头的整数。
fn major(version: &str) -> Option<u32> {
    let end = version
        .find(|letter: char| !letter.is_ascii_digit())
        .unwrap_or(version.len());
    version.get(..end)?.parse().ok()
}

/// 名为 `name` 的请求的开头：主机的标签与请求的名称。
fn request(name: &str) -> Writer {
    let mut request = Writer::new();
    request
        .string("Label", LABEL)
        .string(message::REQUEST, name);
    request
}

/// 一次正在进行的预检。
struct Preflight {
    /// 连接配对服务的请求在下方的编号。
    dial: ConnectRequest,
    conn: Option<ConnId>,
    step: Step,
    decoder: Decoder,
    unsent: Segments,
    /// 当前请求的应答最迟到达的时刻。
    due: Option<Instant>,
}

impl Preflight {
    /// 发出一个请求，此后等待它的应答。
    fn ask(&mut self, now: Instant, step: Step, request: Writer) {
        if let Some(message) = wire::frame(&request.finish()) {
            self.unsent.push(message);
        }
        self.step = step;
        self.due = Some(now + REPLY_WITHIN);
    }

    fn get(&mut self, now: Instant, step: Step, key: &str) {
        let mut asked = request(message::GET_VALUE);
        asked.string(message::KEY, key);
        self.ask(now, step, asked);
    }

    fn start_session(&mut self, now: Instant) {
        let mut asked = request(message::START_SESSION);
        asked
            .string("HostID", HOST_ID)
            .string("SystemBUID", SYSTEM_BUID);
        self.ask(now, Step::Session, asked);
    }

    fn pair(&mut self, now: Instant) {
        let certificate = [0x5A; CERTIFICATE];
        let mut asked = request(message::PAIR);
        asked
            .begin("PairRecord")
            .data("DeviceCertificate", &certificate)
            .data("HostCertificate", &certificate)
            .string("HostID", HOST_ID)
            .data("RootCertificate", &certificate)
            .string("SystemBUID", SYSTEM_BUID)
            .end()
            .begin("PairingOptions")
            .boolean("ExtendedPairingErrors", true)
            .end()
            .string("ProtocolVersion", "2");
        self.ask(now, Step::Pair, asked);
    }
}

/// 虚拟主机的状态机。
#[derive(Default)]
pub struct Host {
    outputs: VecDeque<OutputOf<Host>>,
    /// 保存有与设备的配对记录。
    record: bool,
    /// 设备已通过预检，上层的连接可以下达。
    visible: bool,
    running: Option<Preflight>,
    /// 等待预检结果的连接。
    waiting: VecDeque<(ConnectRequest, SocketAddr)>,
    /// 已下达而尚无结果的连接：下方的请求编号对应的上层的请求编号。
    dialing: BTreeMap<ConnectRequest, ConnectRequest>,
    next_dial: u32,
    last: Option<Outcome>,
    runs: u32,
}

impl Host {
    /// 一台没有保存配对记录的主机。
    pub fn new() -> Self {
        Host::default()
    }

    /// 一台保存有与设备的配对记录的主机。
    pub fn paired() -> Self {
        Host {
            record: true,
            ..Host::default()
        }
    }

    /// 最近一次预检的结果。尚未完成过预检时为 `None`。
    pub fn last(&self) -> Option<Outcome> {
        self.last
    }

    /// 至此完成的预检的次数。
    pub fn runs(&self) -> u32 {
        self.runs
    }

    /// 是否保存有与设备的配对记录。
    pub fn has_record(&self) -> bool {
        self.record
    }

    fn above(&mut self, notice: Notice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn below(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    /// 下方的一个新的请求编号。
    fn fresh(&mut self) -> ConnectRequest {
        let dial = ConnectRequest(self.next_dial);
        self.next_dial = self.next_dial.wrapping_add(1);
        dial
    }

    /// 把上层的一条连接下达。
    fn dial(&mut self, request: ConnectRequest, to: SocketAddr) {
        if self.dialing.len() >= MAX_WAITING {
            return self.above(Notice::ConnectFailed { request });
        }
        let dial = self.fresh();
        self.dialing.insert(dial, request);
        self.below(Request::Connect { request: dial, to });
    }

    /// 上层要求连接 `to`：设备尚未通过预检时，连接等待预检的结果；没有正在进行的预检时开始一次。
    fn wanted(&mut self, request: ConnectRequest, to: SocketAddr) {
        if self.visible {
            return self.dial(request, to);
        }
        if self.waiting.len() >= MAX_WAITING {
            return self.above(Notice::ConnectFailed { request });
        }
        self.waiting.push_back((request, to));
        if self.running.is_none() {
            let dial = self.fresh();
            self.running = Some(Preflight {
                dial,
                conn: None,
                step: Step::QueryType,
                decoder: Decoder::new(MAX_REPLY),
                unsent: Segments::new(),
                due: None,
            });
            let to = SocketAddr::new(to.ip(), PORT);
            self.below(Request::Connect { request: dial, to });
        }
    }

    /// 预检到此结束：关闭它的连接，等待它的各条连接随之下达或失败。
    fn finish(&mut self, conn: Option<ConnId>, outcome: Outcome) {
        if let Some(conn) = conn {
            self.below(Request::Close { conn });
        }
        self.last = Some(outcome);
        self.runs = self.runs.wrapping_add(1);
        self.visible = outcome.is_ok();
        let waiting = core::mem::take(&mut self.waiting);
        for (request, to) in waiting {
            if self.visible {
                self.dial(request, to);
            } else {
                self.above(Notice::ConnectFailed { request });
            }
        }
    }

    /// 预检的当前一步得到了应答：进行下一步，或给出预检的结果。
    fn advance(&mut self, now: Instant, run: &mut Preflight, body: &[u8]) -> Option<Outcome> {
        let Some(reply) = Reply::read(body) else {
            return Some(Err(Failure::Unreadable));
        };
        let verdict = |name| reply.verdict(name).ok_or(Failure::Unreadable);
        match run.step {
            Step::QueryType => match reply.kind.as_deref() {
                None => return Some(Err(Failure::Unreadable)),
                Some(message::LOCKDOWN) if self.record => run.start_session(now),
                Some(message::LOCKDOWN) => run.get(now, Step::Version, message::PRODUCT_VERSION),
                Some(_) => return Some(Ok(Exit::Foreign)),
            },
            Step::Session => match verdict(message::START_SESSION) {
                Err(failure) => return Some(Err(failure)),
                Ok(Ok(())) if reply.secured => return Some(Err(Failure::Session)),
                Ok(Ok(())) => match &reply.session {
                    Some(session) => {
                        let mut asked = request(message::STOP_SESSION);
                        asked.string(message::SESSION_ID, session);
                        run.ask(now, Step::Stop(Exit::Session), asked);
                    }
                    None => return Some(Ok(Exit::Session)),
                },
                Ok(Err(message::INVALID_HOST_ID)) => {
                    self.record = false;
                    run.get(now, Step::Version, message::PRODUCT_VERSION);
                }
                Ok(Err(_)) => return Some(Err(Failure::Session)),
            },
            Step::Version => {
                let recent = match (verdict(message::GET_VALUE), &reply.value) {
                    (Err(failure), _) => return Some(Err(failure)),
                    (Ok(Ok(())), Some(Held::Text(version))) => {
                        major(version).is_some_and(|major| major >= OLDEST_MAJOR)
                    }
                    _ => false,
                };
                if !recent {
                    return Some(Err(Failure::Version));
                }
                let mut asked = request(message::SET_VALUE);
                asked
                    .string(message::KEY, message::UNTRUSTED_HOST_BUID)
                    .string(message::VALUE, SYSTEM_BUID);
                run.ask(now, Step::Buid, asked);
            }
            Step::Buid => run.get(now, Step::Key, message::DEVICE_PUBLIC_KEY),
            Step::Key => {
                let usable = match (verdict(message::GET_VALUE), &reply.value) {
                    (Err(failure), _) => return Some(Err(failure)),
                    (Ok(Ok(())), Some(Held::Data(pem))) => key::modulus(pem).is_some(),
                    _ => false,
                };
                if !usable {
                    return Some(Err(Failure::Key));
                }
                run.get(now, Step::Wifi, message::WIFI_ADDRESS);
            }
            Step::Wifi => run.pair(now),
            Step::Pair => match verdict(message::PAIR) {
                Err(failure) => return Some(Err(failure)),
                Ok(Ok(())) => {
                    self.record = true;
                    return Some(Ok(Exit::Paired));
                }
                Ok(Err(_)) => return Some(Err(Failure::Pairing)),
            },
            Step::Stop(exit) => return Some(Ok(exit)),
        }
        None
    }

    /// 预检的连接上到达一段字节。
    fn received(&mut self, now: Instant, mut run: Preflight, bytes: BytesMut) {
        run.decoder.push(bytes);
        let outcome = loop {
            match run.decoder.cut() {
                Ok(None) => break None,
                Err(_) => break Some(Err(Failure::Unreadable)),
                Ok(Some(body)) => {
                    if let Some(outcome) = self.advance(now, &mut run, &body) {
                        break Some(outcome);
                    }
                }
            }
        };
        match outcome {
            Some(outcome) => self.finish(run.conn, outcome),
            None => self.running = Some(run),
        }
    }

    fn notice(&mut self, now: Instant, notice: Notice) {
        let preflight = self.running.as_ref().map(|run| (run.dial, run.conn));
        match notice {
            Notice::Connected { request, conn } => match self.running.as_mut() {
                Some(run) if run.dial == request && run.conn.is_none() => {
                    run.conn = Some(conn);
                    run.ask(now, Step::QueryType, self::request(message::QUERY_TYPE));
                }
                _ => {
                    if let Some(request) = self.dialing.remove(&request) {
                        self.above(Notice::Connected { request, conn });
                    }
                }
            },
            Notice::ConnectFailed { request } => {
                if preflight == Some((request, None)) {
                    self.running = None;
                    self.finish(None, Err(Failure::Unreachable));
                } else if let Some(request) = self.dialing.remove(&request) {
                    self.visible = false;
                    self.above(Notice::ConnectFailed { request });
                }
            }
            Notice::Data { conn, bytes } => match self.running.take() {
                Some(run) if run.conn == Some(conn) => self.received(now, run, bytes),
                other => {
                    self.running = other;
                    self.above(Notice::Data { conn, bytes });
                }
            },
            Notice::Closed { conn } => {
                if preflight.is_some_and(|(_, held)| held == Some(conn)) {
                    self.running = None;
                    self.finish(None, Err(Failure::Disconnected));
                } else {
                    self.visible = false;
                    self.above(notice);
                }
            }
            Notice::Accepted { .. } => self.above(notice),
        }
    }
}

impl Machine for Host {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.notice(now, notice),
            Input::Above(Request::Connect { request, to }) => self.wanted(request, to),
            Input::Above(request) => self.below(request),
            Input::Tick => {
                let overdue = |run: &Preflight| run.due.is_some_and(|due| due <= now);
                if let Some(run) = self.running.take_if(|run| overdue(run)) {
                    self.finish(run.conn, Err(Failure::Silent));
                }
            }
        }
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
        above: &mut dyn Supply<ConnId>,
    ) {
        match self.running.as_mut() {
            Some(run) if run.conn == Some(lane) => {
                run.unsent.transfer(budget, out);
            }
            _ => above.pull(lane, budget, out),
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.running.as_ref()?.due
    }
}
