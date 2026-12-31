use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;

use box_types::bonding::{self, Bonding};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::Bytes;

/// 名称的字节数上限。
const MOST_NAME: usize = 248;
/// 名称的结尾。
const END: u8 = b'\n';
/// 配对完成时的答复。
const DONE: u8 = 1;

/// 把仿真中的连接作为配对所用的无线电，转接盒一端：上方是配对的边界。
///
/// 加入仿真时即报告可用；给出了与本机保持配对的设备的台数时（[`Pairable::keeping`]），在此之前报告该台数。配对窗口开启期间在一个端口上等待 [`Suitor`] 接入：对方交出名称，
/// 它即报告与对方完成了配对，并答复对方。窗口关闭期间不监听，尚未交出名称的连接随窗口关闭而关闭。
/// 这两个适配器之间的格式只在二者之间使用。
pub struct Pairable {
    outputs: VecDeque<OutputOf<Pairable>>,
    port: u16,
    open: bool,
    /// 窗口开启期间接入、尚未交出名称的各条连接已交出的字节。
    arriving: BTreeMap<ConnId, Vec<u8>>,
    /// 待发出的答复。
    answers: BTreeMap<ConnId, Bytes>,
}

impl Pairable {
    /// 同 [`Pairable::new`]，另在报告可用之前报告有 `bonds` 台设备与本机保持配对。
    pub fn keeping(port: u16, bonds: usize) -> Self {
        let mut pairable = Pairable::new(port);
        let kept = Output::Above(bonding::Notice::Bonds(bonds));
        pairable.outputs.push_front(kept);
        pairable
    }

    /// `port` 是窗口开启期间等待对方接入的端口。
    pub fn new(port: u16) -> Self {
        let usable = Output::Above(bonding::Notice::Usable(true));
        Pairable {
            outputs: VecDeque::from([usable]),
            port,
            open: false,
            arriving: BTreeMap::new(),
            answers: BTreeMap::new(),
        }
    }

    fn below(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    fn received(&mut self, conn: ConnId, bytes: &[u8]) {
        let Some(given) = self.arriving.get_mut(&conn) else {
            return;
        };
        given.extend_from_slice(bytes);
        let Some(end) = given.iter().position(|byte| *byte == END) else {
            if given.len() > MOST_NAME {
                self.arriving.remove(&conn);
                self.below(Request::Close { conn });
            }
            return;
        };
        let name = String::from_utf8_lossy(&given[..end]).into_owned();
        self.arriving.remove(&conn);
        self.answers.insert(conn, Bytes::from_static(&[DONE]));
        self.outputs
            .push_back(Output::Above(bonding::Notice::Bonded { name }));
    }
}

impl Machine for Pairable {
    type Down = Streams;
    type Up = Bonding;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(bonding::Request::Open) => {
                if !self.open {
                    self.open = true;
                    self.below(Request::Listen { port: self.port });
                }
            }
            Input::Above(bonding::Request::Close) => {
                if self.open {
                    self.open = false;
                    self.below(Request::Unlisten { port: self.port });
                    for conn in std::mem::take(&mut self.arriving).into_keys() {
                        self.below(Request::Close { conn });
                    }
                }
            }
            // 只在窗口开启期间监听：建立的连接均属于开启期间。
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.arriving.insert(conn, Vec::new());
            }
            Input::Below(Notice::Data { conn, bytes }) => self.received(conn, &bytes),
            Input::Below(Notice::Closed { conn }) => {
                self.arriving.remove(&conn);
                self.answers.remove(&conn);
            }
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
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
        _above: &mut dyn Supply<Infallible>,
    ) {
        if budget == 0 {
            return;
        }
        if let Some(answer) = self.answers.remove(&lane) {
            out.push(answer);
            self.below(Request::Close { conn: lane });
        }
    }
}

/// 下达给 [`Suitor`] 的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proposal {
    /// 以名称 `name` 向位于 `to` 的 [`Pairable`] 提出配对。
    Pair { to: SocketAddr, name: String },
}

/// [`Suitor`] 上报的事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 配对完成。
    Paired,
    /// 未能配对：对方的配对窗口没有开启，或在完成之前关闭。
    Refused,
}

/// 前来配对的设备：按命令连接 [`Pairable`]，交出自身的名称，等待答复。同一时刻只提出一次配对。
#[derive(Default)]
pub struct Suitor {
    outputs: VecDeque<OutputOf<Suitor>>,
    /// 连接建立之后交出的名称。
    name: Option<Bytes>,
    conn: Option<ConnId>,
}

impl Suitor {
    pub fn new() -> Self {
        Suitor::default()
    }

    fn report(&mut self, outcome: Outcome) {
        self.outputs.push_back(Output::Above(outcome));
    }
}

impl Machine for Suitor {
    type Down = Streams;
    type Up = Control<Proposal, Outcome>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Proposal::Pair { to, name }) => {
                let mut wire = name.into_bytes();
                wire.push(END);
                self.name = Some(Bytes::from(wire));
                let request = ConnectRequest(0);
                self.outputs
                    .push_back(Output::Below(Request::Connect { request, to }));
            }
            Input::Below(Notice::Connected { conn, .. }) => self.conn = Some(conn),
            Input::Below(Notice::ConnectFailed { .. }) => {
                self.name = None;
                self.report(Outcome::Refused);
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                if self.conn == Some(conn) && bytes.first() == Some(&DONE) {
                    self.conn = None;
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                    self.report(Outcome::Paired);
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.conn == Some(conn) {
                    self.conn = None;
                    self.name = None;
                    self.report(Outcome::Refused);
                }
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
        let Some(name) = self.name.as_mut().filter(|_| self.conn == Some(lane)) else {
            return;
        };
        out.push(name.split_to(budget.min(name.len())));
    }
}
