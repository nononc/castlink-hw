//! 一个虚拟的浏览器，用于仿真与联调：连接转接盒的浏览器接收端，像接收页面那样升级为 WebSocket、
//! 报告就绪，接收画面与声音，并按命令回传触控。
//!
//! 下方是字节流；上方是命令（[`Command`]）与事件（[`Event`]）。它不解码：画面与声音原样上报，
//! 由用例核对。就绪之后每隔 [`PING`] 探询一次，转接盒据此得知它仍在。连接断开时上报 [`Event::Gone`]，
//! 不自行重新连接。

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::SocketAddr;
use core::time::Duration;

use box_model::video::Size;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};
use link_http::websocket::{self, Message, Opcode, Role};
use serde_json::{json, Value};

use crate::wire::{self, Decoder};

/// 就绪之后相邻两次探询的间隔，与接收页面相同。
pub const PING: Duration = Duration::from_secs(1);
/// 握手所用的密钥：虚拟的浏览器每次使用同一个。
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
/// 转接盒发来的一条消息的字节数上限。
const MOST_MESSAGE: usize = 32 * 1024 * 1024;
/// 握手的应答的字节数上限。
const MOST_ANSWER: usize = 4096;

/// 虚拟浏览器的做法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manner {
    /// 解码的途径。
    pub decoder: Decoder,
    /// 窗口的大小，以像素计；不报告时为 `None`。
    pub view: Option<Size>,
}

/// 下达给虚拟浏览器的命令。
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// 连接 `to` 处的浏览器接收端。
    Open { to: SocketAddr },
    /// 报告此刻处于按下状态的全部触点：各自的编号与在画面内所占的比例。
    Touch(Vec<(i64, f64, f64)>),
    /// 请求一个关键帧。
    Refresh,
    /// 关闭连接。
    Close,
}

/// 虚拟浏览器上报的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 转接盒的问候：其中是页面的版本。
    Greeted { page: String },
    /// 转接盒告知了画面的格式。
    Format {
        decoder: String,
        codec: String,
        size: Size,
    },
    /// 一帧画面（逐帧解码时）：时刻之后的字节。
    Picture { keyframe: bool, data: Bytes },
    /// 分片的 MP4 的初始化段。
    Init(Bytes),
    /// 分片的 MP4 的一个片段：时刻之后的字节。
    Fragment { keyframe: bool, data: Bytes },
    /// 一段声音：采样率、声道数、所属一路的编号，以及采样。
    Sound {
        sample_rate: u32,
        channels: u8,
        stream: u8,
        data: Bytes,
    },
    /// 转接盒告知本次投屏已经结束。
    Ended { code: String },
    /// 连接已断开，或未能建立。
    Gone,
}

/// 一条已建立的连接。
struct Open {
    conn: ConnId,
    unsent: Segments,
    /// 握手的应答尚未到齐时已到达的字节；到齐之后为 `None`。
    answer: Option<BytesMut>,
    frames: websocket::Decoder,
    /// 下一次探询的时刻；尚未就绪时没有。
    ping_at: Option<Instant>,
}

/// 虚拟的浏览器。
pub struct Viewer {
    manner: Manner,
    host: String,
    outputs: VecDeque<OutputOf<Viewer>>,
    open: Option<Open>,
    /// 下一条帧所用的掩码。
    mask: u32,
}

impl Viewer {
    pub fn new(manner: Manner) -> Self {
        Viewer {
            manner,
            host: String::new(),
            outputs: VecDeque::new(),
            open: None,
            mask: 0x1234_5678,
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    /// 发出一条文本消息。连接尚未建立时不发。
    fn say(&mut self, message: &Value) {
        let Some(open) = &mut self.open else {
            return;
        };
        self.mask = self
            .mask
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let text = message.to_string();
        let frame = websocket::masked(Opcode::Text, text.as_bytes(), self.mask.to_be_bytes());
        open.unsent.push(frame);
    }

    /// 连接不复存在。
    fn gone(&mut self) {
        if self.open.take().is_some() {
            self.report(Event::Gone);
        }
    }

    /// 关闭连接。
    fn close(&mut self) {
        if let Some(open) = &self.open {
            let close = Request::Close { conn: open.conn };
            self.outputs.push_back(Output::Below(close));
        }
        self.gone();
    }

    /// 转接盒发来的一条文本消息。
    fn told(&mut self, text: &str) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return self.close();
        };
        let field = |name: &str| message.get(name).and_then(Value::as_str);
        let side = |name: &str| {
            let side = message.get(name).and_then(Value::as_u64);
            side.and_then(|side| u16::try_from(side).ok())
        };
        let event = match field("type") {
            Some("hello") => field("page").map(|page| Event::Greeted {
                page: page.to_string(),
            }),
            Some("format") => (|| {
                Some(Event::Format {
                    decoder: field("decoder")?.to_string(),
                    codec: field("codec")?.to_string(),
                    size: Size {
                        width: side("width")?,
                        height: side("height")?,
                    },
                })
            })(),
            Some("end") => field("code").map(|code| Event::Ended {
                code: code.to_string(),
            }),
            // 对探询的应答等其他消息不上报。
            _ => return,
        };
        match event {
            Some(event) => self.report(event),
            None => self.close(),
        }
    }

    /// 转接盒发来的一条二进制消息。
    fn media(&mut self, body: &Bytes) {
        let after = |skip: usize| body.get(skip..).map(|rest| body.slice_ref(rest));
        let event = match body.first().copied() {
            Some(kind @ (wire::VIDEO_KEY | wire::VIDEO_DELTA)) => after(9).map(|data| {
                let keyframe = kind == wire::VIDEO_KEY;
                Event::Picture { keyframe, data }
            }),
            Some(wire::INIT) => after(1).map(Event::Init),
            Some(kind @ (wire::FRAGMENT_KEY | wire::FRAGMENT_DELTA)) => after(9).map(|data| {
                let keyframe = kind == wire::FRAGMENT_KEY;
                Event::Fragment { keyframe, data }
            }),
            Some(wire::AUDIO) => (|| {
                let rate = body.get(9..13)?.try_into().ok()?;
                Some(Event::Sound {
                    sample_rate: u32::from_be_bytes(rate),
                    channels: *body.get(13)?,
                    stream: *body.get(14)?,
                    data: after(15)?,
                })
            })(),
            _ => None,
        };
        match event {
            Some(event) => self.report(event),
            None => self.close(),
        }
    }

    /// 连接上到达了字节。
    fn received(&mut self, now: Instant, bytes: &[u8]) {
        let Some(open) = &mut self.open else {
            return;
        };
        if let Some(answer) = &mut open.answer {
            answer.extend_from_slice(bytes);
            let end = answer.windows(4).position(|window| window == b"\r\n\r\n");
            let Some(end) = end else {
                if answer.len() > MOST_ANSWER {
                    self.close();
                }
                return;
            };
            let rest = answer.split_off(end + 4);
            let switched = answer.starts_with(b"HTTP/1.1 101 ");
            open.answer = None;
            if !switched {
                return self.close();
            }
            open.frames.push(&rest);
            let mut ready = json!({ "type": "ready", "decoder": self.manner.decoder.name() });
            if let (Some(view), Some(fields)) = (self.manner.view, ready.as_object_mut()) {
                fields.insert("viewW".to_string(), json!(view.width));
                fields.insert("viewH".to_string(), json!(view.height));
            }
            open.ping_at = Some(now + PING);
            self.say(&ready);
        } else {
            open.frames.push(bytes);
        }
        loop {
            let Some(open) = &mut self.open else {
                return;
            };
            match open.frames.take() {
                Ok(None) => return,
                Ok(Some(Message::Text(text))) => self.told(&text),
                Ok(Some(Message::Binary(body))) => self.media(&body),
                Ok(Some(Message::Ping(_) | Message::Pong(_))) => {}
                Ok(Some(Message::Close)) | Err(_) => return self.close(),
            }
        }
    }
}

impl Machine for Viewer {
    type Down = Streams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Open { to }) => {
                self.host = to.to_string();
                let request = ConnectRequest(0);
                let connect = Request::Connect { request, to };
                self.outputs.push_back(Output::Below(connect));
            }
            Input::Above(Command::Touch(points)) => {
                let point = |(id, x, y): &(i64, f64, f64)| json!({"id": id, "x": x, "y": y});
                let points: Vec<Value> = points.iter().map(point).collect();
                self.say(&json!({"type": "touches", "points": points}));
            }
            Input::Above(Command::Refresh) => self.say(&json!({"type": "keyframe"})),
            Input::Above(Command::Close) => self.close(),
            Input::Below(Notice::Connected { conn, .. }) => {
                let upgrade = alloc::format!(
                    "GET /stream HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\n\
                     Connection: Upgrade\r\nSec-WebSocket-Key: {KEY}\r\n\
                     Sec-WebSocket-Version: 13\r\nOrigin: http://{host}\r\n\r\n",
                    host = self.host
                );
                let mut unsent = Segments::new();
                unsent.push(Bytes::from(upgrade));
                self.open = Some(Open {
                    conn,
                    unsent,
                    answer: Some(BytesMut::new()),
                    frames: websocket::Decoder::new(Role::Client, MOST_MESSAGE),
                    ping_at: None,
                });
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.report(Event::Gone),
            Input::Below(Notice::Data { bytes, .. }) => self.received(now, &bytes),
            Input::Below(Notice::Closed { .. }) => self.gone(),
            Input::Below(Notice::Accepted { .. }) | Input::Tick => {}
        }
        // 探询的时刻已到：带上此刻距时刻起点的毫秒数。
        let due = self.open.as_mut().and_then(|open| {
            let at = open.ping_at.filter(|at| *at <= now)?;
            open.ping_at = Some(at + PING);
            Some(now.since_origin().as_millis())
        });
        if let Some(millis) = due {
            let millis = u64::try_from(millis).unwrap_or(u64::MAX);
            self.say(&json!({"type": "ping", "t0": millis}));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.open.as_ref().and_then(|open| open.ping_at)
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
        if let Some(open) = self.open.as_mut().filter(|open| open.conn == lane) {
            open.unsent.transfer(budget, out);
        }
    }
}
