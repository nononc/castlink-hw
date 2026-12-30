//! 虚拟主机：按 usbmuxd 的行为实现的主机一侧，供仿真与用例使用，不用于设备。
//!
//! 下方是一条字节流，代表通向设备的线缆；上方是字节流：上层发起连接时，它经复用通道连接设备上的相应端口，
//! 目的地址中只有端口有意义。它先发送版本包，商定第 2 版之后发送设置包，然后才处理上层的连接。
//! 线缆断开之后，上层再次要求连接时它重新连接线缆。
//!
//! 每个包是一次传输：上一个包全部写入线缆之后才组成下一个包，包的大小与线缆此刻可以写入多少无关。

use alloc::collections::{BTreeMap, VecDeque};
use core::convert::Infallible;
use core::net::SocketAddr;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::packet::{Protocol, Tcp, Version, VersionBody, ACK, RST, SYN};
use crate::wire::{Flow, Framer};

/// 主机向设备报告的接收窗口。
pub const RECEIVE_WINDOW: u32 = 131_072;
/// 主机一个包的总长的上限。
pub const MAX_PACKET: usize = 3 * 16_384;
/// 主机选取的端口的起始值。
const FIRST_PORT: u16 = 1;
/// 该线缆在下方的连接请求编号。
const CABLE: ConnectRequest = ConnectRequest(0);

enum Stage {
    /// 正在向设备发起，上层仍在等待结果。
    Connecting(ConnectRequest),
    Connected,
}

struct Conn {
    /// 主机一侧选取的端口与设备上的端口。
    host: u16,
    device: u16,
    stage: Stage,
    flow: Flow,
}

/// 虚拟主机的状态机。
pub struct Host {
    outputs: VecDeque<OutputOf<Host>>,
    device: SocketAddr,
    /// 正在连接线缆。
    plugging: bool,
    /// 通向设备的线缆。连接建立之后才有。
    cable: Option<ConnId>,
    framer: Framer,
    /// 版本已经商定，可以处理连接。
    ready: bool,
    /// 版本商定之前上层提出的连接。
    waiting: VecDeque<(ConnectRequest, u16)>,
    conns: BTreeMap<ConnId, Conn>,
    control: VecDeque<Bytes>,
    /// 已组成、尚未全部写入线缆的一个包。
    packet: Segments,
    next_conn: u32,
    next_port: u16,
}

impl Host {
    /// `device` 是线缆在仿真中的地址与端口。
    pub fn new(device: SocketAddr) -> Self {
        let mut host = Host {
            outputs: VecDeque::new(),
            device,
            plugging: false,
            cable: None,
            framer: Framer::new(),
            ready: false,
            waiting: VecDeque::new(),
            conns: BTreeMap::new(),
            control: VecDeque::new(),
            packet: Segments::new(),
            next_conn: 0,
            next_port: FIRST_PORT,
        };
        host.plug();
        host
    }

    /// 线缆既未连接、也不在连接过程中时，开始连接。
    fn plug(&mut self) {
        if self.cable.is_none() && !self.plugging {
            self.plugging = true;
            self.outputs.push_back(Output::Below(Request::Connect {
                request: CABLE,
                to: self.device,
            }));
        }
    }

    fn above(&mut self, notice: Notice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn queue(&mut self, protocol: Protocol, body: &[u8]) {
        if let Ok(packet) = self.framer.packet(protocol, body) {
            self.control.push_back(packet);
        }
    }

    fn reply(&mut self, tcp: &Tcp) {
        if let Ok(packet) = self.framer.segment(tcp, 0) {
            self.control.push_back(packet);
        }
    }

    /// 线缆断开：上层的每条连接均已断开。
    fn unplugged(&mut self) {
        self.cable = None;
        self.plugging = false;
        self.ready = false;
        self.control.clear();
        self.packet.clear();
        let waiting = core::mem::take(&mut self.waiting);
        for (request, _) in waiting {
            self.above(Notice::ConnectFailed { request });
        }
        let conns = core::mem::take(&mut self.conns);
        for (conn, state) in conns {
            self.above(match state.stage {
                Stage::Connecting(request) => Notice::ConnectFailed { request },
                Stage::Connected => Notice::Closed { conn },
            });
        }
    }

    /// 向设备上的端口 `device` 发起一条连接。
    fn dial(&mut self, request: ConnectRequest, device: u16) {
        let conn = ConnId(self.next_conn);
        self.next_conn = self.next_conn.wrapping_add(1);
        let host = self.next_port;
        self.next_port = self.next_port.wrapping_add(1).max(FIRST_PORT);
        let flow = Flow {
            sequence: 0,
            expected: 0,
            acknowledged: 0,
            window: 0,
            owes_ack: false,
        };
        let mut syn = flow.header(host, device, RECEIVE_WINDOW);
        syn.flags = SYN;
        self.conns.insert(
            conn,
            Conn {
                host,
                device,
                stage: Stage::Connecting(request),
                flow,
            },
        );
        self.reply(&syn);
    }

    fn version(&mut self, body: &[u8]) {
        let Ok(theirs) = VersionBody::parse(body) else {
            return;
        };
        if theirs.major >= 2 {
            self.framer.version = Version::Two;
            self.queue(Protocol::Setup, &[0x07]);
        }
        self.ready = true;
        let waiting = core::mem::take(&mut self.waiting);
        for (request, device) in waiting {
            self.dial(request, device);
        }
    }

    fn tcp(&mut self, mut body: BytesMut) {
        let Ok((tcp, payload)) = Tcp::parse(&body) else {
            return;
        };
        let payload = body.split_off(payload);
        let found = self
            .conns
            .iter_mut()
            .find(|(_, state)| state.host == tcp.destination && state.device == tcp.source);
        let Some((&conn, state)) = found else {
            return;
        };
        match state.stage {
            Stage::Connecting(request) if tcp.flags == SYN | ACK => {
                state.flow.sequence = 1;
                state.flow.expected = tcp.sequence.wrapping_add(1);
                state.flow.acknowledged = tcp.acknowledgement;
                state.flow.window = tcp.window;
                state.stage = Stage::Connected;
                let confirm = state.flow.header(state.host, state.device, RECEIVE_WINDOW);
                self.reply(&confirm);
                self.above(Notice::Connected { request, conn });
            }
            Stage::Connecting(request) => {
                self.conns.remove(&conn);
                self.above(Notice::ConnectFailed { request });
            }
            Stage::Connected
                if tcp.flags == ACK
                    && state.flow.heard(&tcp)
                    && state.flow.accept(tcp.sequence, payload.len()) =>
            {
                if !payload.is_empty() {
                    let bytes = payload;
                    self.above(Notice::Data { conn, bytes });
                }
            }
            Stage::Connected => {
                let reset = Tcp {
                    flags: RST,
                    ..state.flow.header(state.host, state.device, 0)
                };
                let told = tcp.flags & RST != 0;
                self.conns.remove(&conn);
                if !told {
                    self.reply(&reset);
                }
                self.above(Notice::Closed { conn });
            }
        }
    }

    fn received(&mut self, bytes: BytesMut) {
        self.framer.push(bytes);
        while let Ok(Some((header, body))) = self.framer.next() {
            match header.protocol {
                Protocol::Version => self.version(&body),
                Protocol::Tcp => self.tcp(body),
                Protocol::Setup | Protocol::Control => {}
            }
        }
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::Connect { request, to } if self.ready => self.dial(request, to.port()),
            Request::Connect { request, to } => {
                self.waiting.push_back((request, to.port()));
                self.plug();
            }
            Request::Close { conn } => {
                if let Some(state) = self.conns.remove(&conn) {
                    let reset = Tcp {
                        flags: RST,
                        ..state.flow.header(state.host, state.device, 0)
                    };
                    self.reply(&reset);
                }
            }
            Request::Listen { .. } | Request::Unlisten { .. } => {}
        }
    }
}

impl Host {
    /// 组成一个完整的包：先是排队的小包，然后是某条连接上的数据或它待发的确认。没有可发送的内容时不组成。
    fn compose(&mut self, above: &mut dyn Supply<ConnId>) {
        if let Some(front) = self.control.pop_front() {
            return self.packet.push(front);
        }
        let space = MAX_PACKET.saturating_sub(self.framer.overhead());
        let out = &mut self.packet;
        for (conn, state) in &mut self.conns {
            if !matches!(state.stage, Stage::Connected) {
                continue;
            }
            let room = space.min(state.flow.sendable());
            if room > 0 {
                above.pull(*conn, room, out);
            }
            let payload = out.bytes();
            if payload == 0 && !state.flow.owes_ack {
                continue;
            }
            let tcp = state.flow.header(state.host, state.device, RECEIVE_WINDOW);
            match self.framer.segment(&tcp, payload) {
                Ok(headers) => {
                    out.insert(0, headers);
                    state.flow.sent(payload);
                }
                Err(_) => out.clear(),
            }
            return;
        }
    }
}

impl Machine for Host {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Connected { conn, .. }) => {
                self.cable = Some(conn);
                self.plugging = false;
                self.framer = Framer::new();
                let mut hello = BytesMut::new();
                VersionBody { major: 2, minor: 0 }.put(&mut hello);
                self.queue(Protocol::Version, &hello);
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.unplugged(),
            Input::Below(Notice::Data { conn, bytes }) if self.cable == Some(conn) => {
                self.received(bytes);
            }
            Input::Below(Notice::Closed { conn }) if self.cable == Some(conn) => self.unplugged(),
            Input::Above(request) => self.request(request),
            Input::Below(_) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    /// 上一个包尚未全部写入线缆时继续写出；否则组成下一个包并开始写出。
    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<ConnId>,
    ) {
        if self.cable != Some(lane) {
            return;
        }
        if self.packet.is_empty() {
            self.compose(above);
        }
        self.packet.transfer(budget, out);
    }
}
