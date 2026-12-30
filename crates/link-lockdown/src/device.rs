//! 配对服务的设备一侧：在字节流上占用配对服务的端口，应答主机在连接其他端口之前提出的各项请求。
//!
//! 下方与上方均是字节流（[`Streams`]）：配对服务的端口上的连接由此处办理，其余的要求、报告与数据原样通过，
//! 上层并不了解该端口的存在。它叠在提供连接的一层与使用其余端口的一层之间。
//!
//! 主机的请求与此处的应答：
//!
//! | 请求 | 应答 |
//! | --- | --- |
//! | 询问服务的类型 | 配对服务的类型 |
//! | 读取系统的版本 | [`PRODUCT_VERSION`] |
//! | 读取设备的公钥 | 构造时给出的公钥 |
//! | 读取其他的值、某个域中的值 | 没有该值 |
//! | 写入主机的标识 | 接受，内容不保留 |
//! | 写入其他的值 | 不允许写入 |
//! | 配对、核对配对 | 接受，主机给出的配对记录不被查看、不保留 |
//! | 开始会话 | 接受任何主机，会话不加密，没有会话的编号 |
//! | 结束会话 | 接受 |
//! | 启动一项服务 | 没有该服务 |
//! | 其他 | 请求无效 |
//!
//! 主机因此无须使用者确认即完成配对，此后不建立加密的会话即可连接设备上的其他端口。
//!
//! 主机的核对进行到何处可供查看（[`Device::preflight`]）：最近一条提出请求的连接上，主机最近的请求属于哪一步，
//! 以及该连接上的核对如何结束。设备一侧接受配对、核对配对或开始会话时，认定核对通过。
//!
//! 数据来自对端，占用的内存有上限：同时办理的连接至多 [`MAX_CONNECTIONS`] 条，已满时新建立的连接
//! 取代最早的一条；一个请求的正文至多 [`MAX_REQUEST`] 字节；一条连接上尚未被取走的应答至多
//! [`MOST_UNSENT`] 字节。请求超出上限、无法读出，或主机不取走应答而接连请求时，该连接被关闭。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;

use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::key::PublicKey;
use crate::message::{self, Name};
use crate::plist::Writer;
use crate::wire::{self, Decoder, HEADER, PORT};

/// 同时办理的连接数的上限。
pub const MAX_CONNECTIONS: usize = 4;
/// 一个请求的正文的字节数上限。配对的请求带有三份证书，约数千字节。
pub const MAX_REQUEST: usize = 64 * 1024;
/// 一条连接上尚未被下层取走的应答的字节数上限。
pub const MOST_UNSENT: usize = 16 * 1024;
/// 向主机报告的系统版本。主版本不低于 7 的设备，主机按无须预先建立会话的方式配对。
pub const PRODUCT_VERSION: &str = "17.0";

/// 主机的请求所属的步骤。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 询问服务的类型。
    Type,
    /// 开始会话。
    Session,
    /// 读取系统的版本。
    Version,
    /// 写入主机的标识。
    HostId,
    /// 读取设备的公钥。
    Key,
    /// 配对。
    Pair,
    /// 核对配对。
    Validate,
    /// 其余的请求。
    Other,
}

impl Step {
    fn of(request: &message::Request) -> Step {
        let value = match (request.domain, request.key.map(Name::as_str)) {
            (false, Some(key)) => Some(key),
            _ => None,
        };
        match (request.name.as_str(), value) {
            (message::QUERY_TYPE, _) => Step::Type,
            (message::START_SESSION, _) => Step::Session,
            (message::GET_VALUE, Some(message::PRODUCT_VERSION)) => Step::Version,
            (message::SET_VALUE, Some(message::UNTRUSTED_HOST_BUID)) => Step::HostId,
            (message::GET_VALUE, Some(message::DEVICE_PUBLIC_KEY)) => Step::Key,
            (message::PAIR, _) => Step::Pair,
            (message::VALIDATE_PAIR, _) => Step::Validate,
            _ => Step::Other,
        }
    }

    /// 设备一侧对该步骤的应答使主机的核对通过。
    fn passes(self) -> bool {
        matches!(self, Step::Session | Step::Pair | Step::Validate)
    }
}

/// 一条连接上的核对如何结束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 设备一侧接受了配对、核对配对或开始会话。
    Passed,
    /// 主机在核对通过之前断开了连接。
    Left,
    /// 请求超出上限、无法读出，或主机不取走应答：设备一侧关闭了连接。
    Refused,
}

/// 主机的核对进行到何处。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preflight {
    /// 至今提出过请求的连接的条数。以下两项属于其中最近的一条。
    pub round: u32,
    /// 主机最近的请求所属的步骤。第一个请求即无法读出时没有。
    pub reached: Option<Step>,
    /// 核对如何结束。尚未结束时没有。
    pub outcome: Option<Outcome>,
}

struct Conn {
    id: ConnId,
    decoder: Decoder,
    unsent: Segments,
    /// 主机在该连接上最近的请求所属的步骤。
    reached: Option<Step>,
    /// 该连接上的核对已通过。
    passed: bool,
}

/// 配对服务设备一侧的状态机。
pub struct Device {
    outputs: VecDeque<OutputOf<Device>>,
    key: PublicKey,
    /// 正在办理的各条连接，最早建立的在前。
    conns: Vec<Conn>,
    preflight: Preflight,
    /// `preflight` 所说明的连接。
    checking: Option<ConnId>,
}

/// 对一个请求的应答，连同长度。`step` 是该请求所属的步骤。
fn answer(request: &message::Request, step: Step, key: &PublicKey) -> Option<Bytes> {
    let mut reply = Writer::new();
    reply.string(message::REQUEST, request.name.as_str());
    if let Some(key) = request.key {
        reply.string(message::KEY, key.as_str());
    }
    match step {
        Step::Type => reply.string(message::TYPE, message::LOCKDOWN),
        Step::Version => reply.string(message::VALUE, PRODUCT_VERSION),
        Step::Key => reply.data(message::VALUE, key.pem()),
        Step::Session => reply.boolean(message::ENABLE_SESSION_SSL, false),
        Step::HostId | Step::Pair | Step::Validate => &mut reply,
        Step::Other => match request.name.as_str() {
            message::GET_VALUE => reply.string(message::ERROR, message::MISSING_VALUE),
            message::SET_VALUE => reply.string(message::ERROR, message::SET_PROHIBITED),
            message::STOP_SESSION => &mut reply,
            message::START_SERVICE => reply.string(message::ERROR, message::INVALID_SERVICE),
            _ => reply.string(message::ERROR, message::INVALID_REQUEST),
        },
    };
    wire::frame(&reply.finish())
}

impl Conn {
    /// 办理到达的一段字节：每个完整的请求各得到一个应答。该连接须关闭时返回 `false`。
    fn received(&mut self, bytes: BytesMut, key: &PublicKey) -> bool {
        self.decoder.push(bytes);
        loop {
            let body = match self.decoder.cut() {
                Ok(Some(body)) => body,
                Ok(None) => return true,
                Err(_) => return false,
            };
            let Ok(request) = message::Request::parse(&body) else {
                return false;
            };
            let step = Step::of(&request);
            self.reached = Some(step);
            match answer(&request, step, key) {
                Some(reply) if self.unsent.bytes() + reply.len() <= MOST_UNSENT => {
                    self.unsent.push(reply);
                    self.passed |= step.passes();
                }
                _ => return false,
            }
        }
    }
}

impl Device {
    /// `key` 是主机索取设备的公钥时给出的公钥。
    pub fn new(key: PublicKey) -> Self {
        Device {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            key,
            conns: Vec::new(),
            preflight: Preflight::default(),
            checking: None,
        }
    }

    /// 主机的核对进行到何处。
    pub fn preflight(&self) -> Preflight {
        self.preflight
    }

    /// 连接 `conn` 上办理过一段字节之后，记录主机的核对进行到何处。`kept` 为假时该连接已被关闭。
    /// 该连接尚未提出过完整的请求、也没有被关闭时不作记录。
    fn checked(&mut self, conn: ConnId, reached: Option<Step>, passed: bool, kept: bool) {
        if reached.is_none() && kept {
            return;
        }
        if self.checking != Some(conn) {
            self.checking = Some(conn);
            self.preflight = Preflight {
                round: self.preflight.round.wrapping_add(1),
                ..Preflight::default()
            };
        }
        self.preflight.reached = reached;
        if !kept {
            self.preflight.outcome = Some(Outcome::Refused);
        } else if passed {
            self.preflight.outcome = Some(Outcome::Passed);
        }
    }

    /// 正在办理的连接数。
    pub fn serving(&self) -> usize {
        self.conns.len()
    }

    fn position(&self, conn: ConnId) -> Option<usize> {
        self.conns.iter().position(|state| state.id == conn)
    }

    fn accepted(&mut self, conn: ConnId) {
        if self.conns.len() >= MAX_CONNECTIONS {
            let earliest = self.conns.remove(0);
            let conn = earliest.id;
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
        self.conns.push(Conn {
            id: conn,
            decoder: Decoder::new(MAX_REQUEST),
            unsent: Segments::new(),
            reached: None,
            passed: false,
        });
    }

    fn below(&mut self, notice: Notice) {
        match notice {
            Notice::Accepted {
                port: PORT, conn, ..
            } => self.accepted(conn),
            Notice::Data { conn, bytes } => match self.position(conn) {
                Some(index) => {
                    let key = &self.key;
                    let state = self.conns.get_mut(index);
                    let (kept, reached, passed) = state.map_or((false, None, false), |state| {
                        let kept = state.received(bytes, key);
                        (kept, state.reached, state.passed)
                    });
                    self.checked(conn, reached, passed, kept);
                    if !kept {
                        self.conns.remove(index);
                        self.outputs
                            .push_back(Output::Below(Request::Close { conn }));
                    }
                }
                None => {
                    let notice = Notice::Data { conn, bytes };
                    self.outputs.push_back(Output::Above(notice));
                }
            },
            Notice::Closed { conn } => match self.position(conn) {
                Some(index) => {
                    self.conns.remove(index);
                    if self.checking == Some(conn) && self.preflight.outcome.is_none() {
                        self.preflight.outcome = Some(Outcome::Left);
                    }
                }
                None => self.outputs.push_back(Output::Above(notice)),
            },
            Notice::Accepted { .. } | Notice::Connected { .. } | Notice::ConnectFailed { .. } => {
                self.outputs.push_back(Output::Above(notice));
            }
        }
    }
}

impl Machine for Device {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.below(notice),
            // 配对服务的端口由此处占用：上层对它的监听与停止监听均不下达。
            Input::Above(Request::Listen { port: PORT } | Request::Unlisten { port: PORT })
            | Input::Tick => {}
            Input::Above(request) => self.outputs.push_back(Output::Below(request)),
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
        match self.conns.iter_mut().find(|state| state.id == lane) {
            Some(state) => {
                state.unsent.transfer(budget, out);
            }
            None => above.pull(lane, budget, out),
        }
    }

    /// 连接数、每条连接上缓存的请求与待取走的应答均在上限之内。
    fn check(&self) -> Result<(), String> {
        if self.conns.len() > MAX_CONNECTIONS {
            return Err(format!("正在办理 {} 条连接，超出上限", self.conns.len()));
        }
        for state in &self.conns {
            if state.decoder.pending() >= HEADER + MAX_REQUEST {
                return Err(String::from("缓存的请求超出上限"));
            }
            if state.unsent.bytes() > MOST_UNSENT {
                return Err(String::from("待取走的应答超出上限"));
            }
        }
        Ok(())
    }
}
