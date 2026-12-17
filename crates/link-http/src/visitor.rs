//! 虚拟的浏览器：按命令连接服务一侧并发出一个请求，读取应答直至连接关闭，然后报告读到的应答。
//!
//! 用于仿真与联调。每次访问各用一条连接，可以同时进行几次；访问按下达的先后自 0 起编号。
//! 读到的应答超出 [`MOST_REPLY`] 字节时关闭连接，按没有读到应答报告。

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::SocketAddr;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

/// 一份应答至多读取的字节数。
pub const MOST_REPLY: usize = 1024 * 1024;

/// 读到的一份应答。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// 状态码。
    pub status: u16,
    /// 各个头：名称为小写，取值两端的空白已除去。
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Reply {
    /// 读出一份完整的应答：状态行、各个头与正文。正文的长度与声明的不一致时没有。
    pub fn parse(wire: &[u8]) -> Option<Reply> {
        let end = wire.windows(4).position(|window| window == b"\r\n\r\n")?;
        let (head, body) = wire.split_at_checked(end)?;
        let body = body.get(4..)?;
        let mut lines = core::str::from_utf8(head).ok()?.split("\r\n");
        let status = lines.next()?.strip_prefix("HTTP/1.1 ")?;
        let status = status.split(' ').next()?.parse().ok()?;
        let header = |line: &str| {
            let (name, value) = line.split_once(':')?;
            Some((name.to_ascii_lowercase(), String::from(value.trim())))
        };
        let headers = lines.map(header).collect::<Option<Vec<_>>>()?;
        let reply = Reply {
            status,
            headers,
            body: Bytes::copy_from_slice(body),
        };
        let declared = reply.header("content-length")?.parse::<usize>().ok()?;
        (declared == reply.body.len()).then_some(reply)
    }

    /// 名为 `name`（小写）的头的取值。
    pub fn header(&self, name: &str) -> Option<&str> {
        let named = self.headers.iter().find(|(known, _)| known == name);
        named.map(|(_, value)| value.as_str())
    }

    /// 正文，按文字显示。
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// 打开路径 `path` 的请求。`host` 是地址栏中的主机。
pub fn get(host: &str, path: &str) -> Bytes {
    Bytes::from(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"))
}

/// 向路径 `path` 提交表单的请求，`form` 是表单的内容。`host` 是地址栏中的主机。
pub fn post(host: &str, path: &str, form: &str) -> Bytes {
    Bytes::from(format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    ))
}

/// 下达给虚拟浏览器的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 连接 `to` 并发出 `request` 中的字节。
    Visit { to: SocketAddr, request: Bytes },
}

/// 虚拟浏览器上报的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 连接已关闭，读到了一份完整的应答。
    Answered { visit: u32, reply: Reply },
    /// 未能连接，或连接关闭时没有读到完整的应答。
    Unanswered { visit: u32 },
}

/// 一次已连接的访问。
struct Open {
    visit: u32,
    unsent: Segments,
    received: BytesMut,
}

/// 虚拟的浏览器。
#[derive(Default)]
pub struct Visitor {
    outputs: VecDeque<OutputOf<Visitor>>,
    /// 尚未连接的各次访问待发出的字节。
    dialing: BTreeMap<u32, Bytes>,
    open: BTreeMap<ConnId, Open>,
    /// 下一次访问的编号。
    next: u32,
}

impl Visitor {
    pub fn new() -> Self {
        Visitor::default()
    }

    /// 尚未结束的访问的次数。
    pub fn pending(&self) -> usize {
        self.dialing.len() + self.open.len()
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }
}

impl Machine for Visitor {
    type Down = Streams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Visit { to, request }) => {
                let visit = self.next;
                self.next = self.next.wrapping_add(1);
                self.dialing.insert(visit, request);
                let request = ConnectRequest(visit);
                let connect = Request::Connect { request, to };
                self.outputs.push_back(Output::Below(connect));
            }
            Input::Below(Notice::Connected { request, conn }) => {
                let visit = request.0;
                let mut unsent = Segments::new();
                unsent.extend(self.dialing.remove(&visit));
                let received = BytesMut::new();
                let open = Open {
                    visit,
                    unsent,
                    received,
                };
                self.open.insert(conn, open);
            }
            Input::Below(Notice::ConnectFailed { request }) => {
                let visit = request.0;
                self.dialing.remove(&visit);
                self.report(Event::Unanswered { visit });
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                let Some(open) = self.open.get_mut(&conn) else {
                    return;
                };
                open.received.extend_from_slice(&bytes);
                if open.received.len() > MOST_REPLY {
                    let visit = open.visit;
                    self.open.remove(&conn);
                    let close = Request::Close { conn };
                    self.outputs.push_back(Output::Below(close));
                    self.report(Event::Unanswered { visit });
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                let Some(open) = self.open.remove(&conn) else {
                    return;
                };
                let visit = open.visit;
                let event = match Reply::parse(&open.received) {
                    Some(reply) => Event::Answered { visit, reply },
                    None => Event::Unanswered { visit },
                };
                self.report(event);
            }
            Input::Below(Notice::Accepted { .. }) | Input::Tick => {}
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
        _above: &mut dyn Supply<Infallible>,
    ) {
        if let Some(open) = self.open.get_mut(&lane) {
            open.unsent.transfer(budget, out);
        }
    }
}
