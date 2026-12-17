//! 服务一侧的状态机：在一个端口上接受连接，自每条连接读取一个请求交给上层，写出上层给出的应答之后关闭连接。
//!
//! 下方是字节流；上方是问答的边界（[`Serving`]）：状态机报告到达的请求（[`Asked`]），上层给出应答
//! （[`Answer`]）。
//!
//! - 构造之后即在给定的端口上监听。没有给出端口时不监听：此后没有连接，状态机不做任何事。
//! - 请求不予采用时由状态机自行应答相应的状态（见 [`Status`](crate::response::Status) 的转换），不交给上层。
//! - 应答的字节被取尽之后关闭连接；请求到齐之后该连接上到达的字节不予处理。
//! - 上层给出应答之前连接已不存在时，该应答不予处理。
//!
//! 连接来自网络上的任意设备，占用因此有上限：
//!
//! - 同时办理至多 [`MOST_CONNECTIONS`] 条连接。已满时，新建立的连接取代其中尚未交出任何字节的最早一条：
//!   浏览器会预先建立暂不使用的连接，它们不应当妨碍随后的请求。没有这样的连接时，新建立的连接当即关闭。
//! - 一条连接自建立起经过 [`PATIENCE`] 仍未办理完毕（请求到齐、应答被取尽）时关闭。

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::time::Duration;

use box_types::stream::{self, ConnId, Notice, Streams};
use box_types::{Boundary, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};

use crate::request::{Decoder, Request};
use crate::response::Response;

/// 同时办理的连接数上限。
pub const MOST_CONNECTIONS: usize = 8;
/// 一条连接自建立起至多保留的时长。
pub const PATIENCE: Duration = Duration::from_secs(10);

/// 问答的边界：下层报告到达的请求，上层给出应答。
pub enum Serving {}

impl Boundary for Serving {
    type Request = Answer;
    type Notice = Asked;
    type Lane = Infallible;
}

/// 一次问答的编号。由报告请求的一层分配，同一实例内不重复使用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Exchange(pub u32);

/// 到达了一个请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub exchange: Exchange,
    pub request: Request,
}

/// 对一个请求的应答。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub exchange: Exchange,
    pub response: Response,
}

/// 一条连接所处的步骤。
enum Stage {
    /// 请求尚未到齐。
    Reading(Decoder),
    /// 请求已交给上层，应答尚未给出。
    Asked,
    /// 应答尚未被取尽。
    Answering(Segments),
}

/// 一条正在办理的连接。
struct Visit {
    stage: Stage,
    /// 到该时刻仍未办理完毕时关闭。
    until: Instant,
}

/// 服务一侧的状态机。
pub struct Server {
    outputs: VecDeque<OutputOf<Server>>,
    visits: BTreeMap<ConnId, Visit>,
}

/// 待写出的应答。
fn wire(response: &Response) -> Stage {
    let mut unsent = Segments::new();
    unsent.push(response.encode());
    Stage::Answering(unsent)
}

impl Server {
    /// 在端口 `port` 上提供服务；没有给出端口时不提供。
    pub fn new(port: Option<u16>) -> Self {
        let listen = port.map(|port| Output::Below(stream::Request::Listen { port }));
        Server {
            outputs: listen.into_iter().collect(),
            visits: BTreeMap::new(),
        }
    }

    /// 正在办理的连接数。
    pub fn visits(&self) -> usize {
        self.visits.len()
    }

    fn close(&mut self, conn: ConnId) {
        let close = stream::Request::Close { conn };
        self.outputs.push_back(Output::Below(close));
    }

    fn received(&mut self, conn: ConnId, bytes: &[u8]) {
        let Some(visit) = self.visits.get_mut(&conn) else {
            return;
        };
        let Stage::Reading(decoder) = &mut visit.stage else {
            return;
        };
        match decoder.push(bytes) {
            Ok(None) => {}
            Ok(Some(request)) => {
                visit.stage = Stage::Asked;
                let exchange = Exchange(conn.0);
                let asked = Asked { exchange, request };
                self.outputs.push_back(Output::Above(asked));
            }
            Err(refusal) => visit.stage = wire(&Response::bare(refusal.into())),
        }
    }

    /// 连接数已满时为新建立的连接腾出位置：关闭尚未交出任何字节的各条连接中最早建立的一条。
    /// 没有这样的连接时为 `false`。
    fn vacate(&mut self) -> bool {
        let idle =
            |visit: &Visit| matches!(&visit.stage, Stage::Reading(decoder) if decoder.idle());
        let waiting = self.visits.iter().filter(|(_, visit)| idle(visit));
        let earliest = waiting.min_by_key(|(_, visit)| visit.until);
        let Some(conn) = earliest.map(|(conn, _)| *conn) else {
            return false;
        };
        self.visits.remove(&conn);
        self.close(conn);
        true
    }

    /// 关闭已到期限的各条连接。
    fn expire(&mut self, now: Instant) {
        let late = |(conn, visit): (&ConnId, &Visit)| (visit.until <= now).then_some(*conn);
        let late: Vec<ConnId> = self.visits.iter().filter_map(late).collect();
        for conn in late {
            self.visits.remove(&conn);
            self.close(conn);
        }
    }
}

impl Machine for Server {
    type Down = Streams;
    type Up = Serving;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => {
                if self.visits.len() >= MOST_CONNECTIONS && !self.vacate() {
                    self.close(conn);
                } else {
                    let visit = Visit {
                        stage: Stage::Reading(Decoder::new()),
                        until: now + PATIENCE,
                    };
                    self.visits.insert(conn, visit);
                }
            }
            Input::Below(Notice::Data { conn, bytes }) => self.received(conn, &bytes),
            Input::Below(Notice::Closed { conn }) => {
                self.visits.remove(&conn);
            }
            Input::Above(Answer { exchange, response }) => {
                let asked = self.visits.get_mut(&ConnId(exchange.0));
                let asked = asked.filter(|visit| matches!(visit.stage, Stage::Asked));
                if let Some(visit) = asked {
                    visit.stage = wire(&response);
                }
            }
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
        }
        self.expire(now);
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
        let Some(visit) = self.visits.get_mut(&lane) else {
            return;
        };
        let Stage::Answering(unsent) = &mut visit.stage else {
            return;
        };
        unsent.transfer(budget, out);
        if unsent.is_empty() {
            self.visits.remove(&lane);
            self.close(lane);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.visits.values().map(|visit| visit.until).min()
    }

    /// 正在办理的连接数不超出上限。
    fn check(&self) -> Result<(), String> {
        if self.visits.len() > MOST_CONNECTIONS {
            return Err(String::from("正在办理的连接数超出上限"));
        }
        Ok(())
    }
}
