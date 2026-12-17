//! 用例所用的复用链路：在一条字节流上复用出多条字节流。
//!
//! 它是一个下方与上方都是字节流的状态机，叠在使用字节流的状态机之下。线上的每一帧是
//! 一个 5 字节的头（种类 1 字节、通道号 2 字节、载荷长度 2 字节，大端）加载荷。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Bound;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Inbox, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{BufMut, Bytes, BytesMut};

const HEADER: usize = 5;

/// 请求在对端的某个端口上打开通道。载荷是 2 字节的端口号。
const OPEN: u8 = 1;
const ACCEPT: u8 = 2;
const REFUSE: u8 = 3;
const DATA: u8 = 4;
const CLOSE: u8 = 5;

enum Carrier {
    Connecting,
    Up(ConnId),
    Down,
}

enum Channel {
    /// 已发出 [`OPEN`]，等待对端答复。
    Opening {
        request: ConnectRequest,
    },
    Open {
        conn: ConnId,
    },
}

pub struct Mux {
    outputs: VecDeque<OutputOf<Mux>>,
    carrier: Carrier,
    /// 已收到、尚不足完整一帧的字节。
    inbox: Inbox,
    /// 待发送的控制帧，先于数据发出。
    control: VecDeque<Bytes>,
    channels: BTreeMap<u16, Channel>,
    by_conn: BTreeMap<ConnId, u16>,
    listening: BTreeSet<u16>,
    next_conn: u32,
    /// 本端打开的通道使用的下一个通道号。两端分别使用奇数与偶数，互不冲突。
    next_channel: u16,
    /// 上一次取到数据的通道，下一次从它之后开始轮转。
    served: u16,
}

impl Mux {
    /// 主动连接到对端的复用链路。
    pub fn dial(peer: SocketAddr) -> Self {
        let mut mux = Mux::new(1);
        mux.outputs.push_back(Output::Below(Request::Connect {
            request: ConnectRequest(0),
            to: peer,
        }));
        mux
    }

    /// 在 `port` 上等待对端的复用链路接入。
    pub fn answer(port: u16) -> Self {
        let mut mux = Mux::new(2);
        mux.outputs
            .push_back(Output::Below(Request::Listen { port }));
        mux
    }

    fn new(first_channel: u16) -> Self {
        Mux {
            outputs: VecDeque::new(),
            carrier: Carrier::Connecting,
            inbox: Inbox::new(),
            control: VecDeque::new(),
            channels: BTreeMap::new(),
            by_conn: BTreeMap::new(),
            listening: BTreeSet::new(),
            next_conn: 0,
            next_channel: first_channel,
            served: 0,
        }
    }

    pub fn open_channels(&self) -> usize {
        self.by_conn.len()
    }

    fn frame(kind: u8, channel: u16, payload: &[u8]) -> Bytes {
        let mut frame = BytesMut::with_capacity(HEADER + payload.len());
        frame.put_slice(&Mux::header(kind, channel, payload.len()));
        frame.put_slice(payload);
        frame.freeze()
    }

    fn header(kind: u8, channel: u16, len: usize) -> [u8; HEADER] {
        let channel = channel.to_be_bytes();
        let len = (len as u16).to_be_bytes();
        [kind, channel[0], channel[1], len[0], len[1]]
    }

    fn above(&mut self, notice: Notice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn open_upward(&mut self, channel: u16) -> ConnId {
        let conn = ConnId(self.next_conn);
        self.next_conn += 1;
        self.channels.insert(channel, Channel::Open { conn });
        self.by_conn.insert(conn, channel);
        conn
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::Listen { port } => {
                self.listening.insert(port);
            }
            Request::Unlisten { port } => {
                self.listening.remove(&port);
            }
            Request::Connect { request, to } => {
                if let Carrier::Down = self.carrier {
                    self.above(Notice::ConnectFailed { request });
                    return;
                }
                let channel = self.next_channel;
                self.next_channel += 2;
                self.channels.insert(channel, Channel::Opening { request });
                self.control
                    .push_back(Mux::frame(OPEN, channel, &to.port().to_be_bytes()));
            }
            Request::Close { conn } => {
                if let Some(channel) = self.by_conn.remove(&conn) {
                    self.channels.remove(&channel);
                    self.control.push_back(Mux::frame(CLOSE, channel, &[]));
                }
            }
        }
    }

    fn notice(&mut self, notice: Notice) {
        match notice {
            Notice::Accepted { conn, .. } => match self.carrier {
                Carrier::Connecting => self.carrier = Carrier::Up(conn),
                // 只承载一条连接，多余的连接不接受。
                _ => self
                    .outputs
                    .push_back(Output::Below(Request::Close { conn })),
            },
            Notice::Connected { conn, .. } => self.carrier = Carrier::Up(conn),
            Notice::ConnectFailed { .. } => self.carrier_lost(),
            Notice::Closed { conn } => {
                if matches!(self.carrier, Carrier::Up(up) if up == conn) {
                    self.carrier_lost();
                }
            }
            Notice::Data { conn, bytes } => {
                if matches!(self.carrier, Carrier::Up(up) if up == conn) {
                    self.inbox.push(bytes);
                    self.parse();
                }
            }
        }
    }

    /// 承载的连接已断开：每条通道随之结束。
    fn carrier_lost(&mut self) {
        self.carrier = Carrier::Down;
        self.control.clear();
        self.inbox.clear();
        self.by_conn.clear();
        for channel in std::mem::take(&mut self.channels).into_values() {
            match channel {
                Channel::Opening { request } => self.above(Notice::ConnectFailed { request }),
                Channel::Open { conn } => self.above(Notice::Closed { conn }),
            }
        }
    }

    fn parse(&mut self) {
        while let Some([kind, channel_high, channel_low, len_high, len_low]) = self.inbox.peek() {
            let channel = u16::from_be_bytes([channel_high, channel_low]);
            let len = usize::from(u16::from_be_bytes([len_high, len_low]));
            let Some(mut frame) = self.inbox.take(HEADER + len) else {
                break;
            };
            let payload = frame.split_off(HEADER);
            self.frame_arrived(kind, channel, payload);
        }
    }

    fn frame_arrived(&mut self, kind: u8, channel: u16, payload: BytesMut) {
        match kind {
            OPEN if payload.len() == 2 => {
                let port = u16::from_be_bytes([payload[0], payload[1]]);
                if self.listening.contains(&port) {
                    let conn = self.open_upward(channel);
                    self.control.push_back(Mux::frame(ACCEPT, channel, &[]));
                    // 复用的通道上没有地址。
                    let from = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0);
                    self.above(Notice::Accepted { port, conn, from });
                } else {
                    self.control.push_back(Mux::frame(REFUSE, channel, &[]));
                }
            }
            ACCEPT => {
                if let Some(Channel::Opening { request }) = self.channels.get(&channel) {
                    let request = *request;
                    let conn = self.open_upward(channel);
                    self.above(Notice::Connected { request, conn });
                }
            }
            REFUSE => {
                if let Some(Channel::Opening { request }) = self.channels.remove(&channel) {
                    self.above(Notice::ConnectFailed { request });
                }
            }
            DATA => {
                if let Some(Channel::Open { conn }) = self.channels.get(&channel) {
                    let conn = *conn;
                    self.above(Notice::Data {
                        conn,
                        bytes: payload,
                    });
                }
            }
            CLOSE => {
                if let Some(Channel::Open { conn }) = self.channels.remove(&channel) {
                    self.by_conn.remove(&conn);
                    self.above(Notice::Closed { conn });
                }
            }
            _ => {
                // 无法识别的帧：对端不遵守约定，放弃承载的连接。
                if let Carrier::Up(conn) = self.carrier {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                }
                self.carrier_lost();
            }
        }
    }
}

impl Machine for Mux {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.notice(notice),
            Input::Above(request) => self.request(request),
            Input::Tick => {}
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
        if !matches!(self.carrier, Carrier::Up(up) if up == lane) {
            return;
        }
        let mut room = budget;
        while let Some(front) = self.control.front_mut() {
            if room == 0 {
                return;
            }
            if front.len() > room {
                out.push(front.split_to(room));
                return;
            }
            room -= front.len();
            out.extend(self.control.pop_front());
        }

        let after = (Bound::Excluded(self.served), Bound::Unbounded);
        let upto = ..=self.served;
        let turn = self.channels.range(after).chain(self.channels.range(upto));
        let mut served = self.served;
        for (&channel, state) in turn {
            if room <= HEADER {
                break;
            }
            let Channel::Open { conn } = state else {
                continue;
            };
            let mark = out.count();
            let before = out.bytes();
            let limit = (room - HEADER).min(usize::from(u16::MAX));
            above.pull(*conn, limit, out);
            let len = out.bytes() - before;
            if len > 0 {
                let header = Mux::header(DATA, channel, len);
                out.insert(mark, Bytes::copy_from_slice(&header));
                room -= HEADER + len;
                served = channel;
            }
        }
        self.served = served;
    }
}
