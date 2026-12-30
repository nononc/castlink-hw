//! 复用通道的设备一侧：主机经 USB 上的一个功能连接设备上的端口，此处把每条这样的连接交给监听该端口的上层。
//!
//! 下方是一个 USB 功能（[`Function`]），上方是字节流（[`Streams`]）：上层按常规方式监听、收发、关闭，
//! 并不了解连接来自 USB。连接只能由主机发起，上层要求发起连接时一律报告失败。
//!
//! 主机先发送版本包，商定版本之后才有连接。每次被拉取时只交出一个完整的包，一个包因此即为一次传输；
//! 主机一侧正是按传输划分各包。主机发来的字节不符合格式时，现有的连接全部关闭，并要求下层从总线上
//! 断开后重新连接；管道重新可用之前不再处理主机的数据。一个包已开始到达而迟迟未到齐时，同样处理。
//!
//! 版本应答、对连接请求的答复与重置排队等待主机取走，至多 [`MAX_QUEUED`] 个。队列已满时重置不再加入队列，
//! 连接请求不被接受：主机此后发来的包仍会得到重置。队列已满时到达的版本包同样按不符合格式处理。

use alloc::collections::{BTreeSet, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;

use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::usb::{self, Function, Interface, ToHost};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::packet::{Protocol, Tcp, Version, VersionBody, ACK, MAX_PACKET, RST, SYN};
use crate::wire::{Flow, Framer};

/// 主机据以识别复用通道的接口。
pub const INTERFACE: Interface = Interface {
    class: 0xff,
    subclass: 0xfe,
    protocol: 2,
    name: "Apple USB Multiplexor",
};
/// 向主机报告的接收窗口。收到的数据立即交给上层，不在此处积压。
pub const RECEIVE_WINDOW: u32 = 1 << 20;
/// 同时存在的连接数的上限。
pub const MAX_CONNECTIONS: usize = 64;
/// 排队等待主机取走的小包的个数上限。主机只发送而不取走时，队列不再增长。
pub const MAX_QUEUED: usize = 256;
/// 一个包开始到达之后经过该时长仍未到齐时，认定与主机失去同步。主机的一个包是一次传输，应当立即到齐。
pub const STALLED_AFTER: Duration = Duration::from_secs(3);
/// 设备一侧支持的最高版本为第 2 版。
const NEWEST: u32 = 2;

/// 一条连接两端的端口。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ports {
    host: u16,
    device: u16,
}

struct Conn {
    id: ConnId,
    ports: Ports,
    /// 主机已确认连接建立，上层已得知该连接。
    established: bool,
    flow: Flow,
}

/// 与上层有关的部分：不随管道的启用与停用而改变。
#[derive(Default)]
struct Upper {
    outputs: VecDeque<OutputOf<Device>>,
    listeners: BTreeSet<u16>,
    next_conn: u32,
}

impl Upper {
    fn tell(&mut self, notice: Notice) {
        self.outputs.push_back(Output::Above(notice));
    }
}

/// 管道可用期间的状态。
struct Link {
    framer: Framer,
    /// 主机发来的字节不符合格式：不再处理它的数据。
    broken: bool,
    /// 当前未到齐的包开始到达的时刻。
    partial_since: Option<Instant>,
    /// 现有的各条连接。排在最前的一条最先得到发送的机会，发送过的一条移到最后。
    conns: Vec<Conn>,
    /// 排队待发送的小包：版本应答、对连接请求的答复、重置。
    control: VecDeque<Bytes>,
}

impl Link {
    fn new() -> Self {
        Link {
            framer: Framer::new(),
            broken: false,
            partial_since: None,
            conns: Vec::new(),
            control: VecDeque::new(),
        }
    }

    /// 管道不再可用，或主机发来的字节不符合格式：上层的每条连接均关闭。
    fn drop_connections(&mut self, upper: &mut Upper) {
        for state in self.conns.drain(..) {
            if state.established {
                upper.tell(Notice::Closed { conn: state.id });
            }
        }
    }

    /// 主机发来的字节不符合格式：无法继续解析，只能从总线上断开后重新连接，一切重新开始。
    fn broke(&mut self, upper: &mut Upper) {
        self.drop_connections(upper);
        self.broken = true;
        self.control.clear();
        self.framer.discard();
        upper
            .outputs
            .push_back(Output::Below(usb::Request::Reconnect));
    }

    /// 一个包已开始到达而尚未到齐时，认定与主机失去同步的时刻。
    fn due(&self) -> Option<Instant> {
        if self.broken {
            return None;
        }
        Some(self.partial_since? + STALLED_AFTER)
    }

    fn received(&mut self, upper: &mut Upper, now: Instant, bytes: BytesMut) {
        if self.broken {
            return;
        }
        self.framer.push(bytes);
        while !self.broken {
            match self.framer.next() {
                Ok(None) => break,
                Ok(Some((header, body))) => {
                    self.partial_since = None;
                    match header.protocol {
                        Protocol::Version => self.version(upper, &body),
                        Protocol::Tcp => self.tcp(upper, body),
                        Protocol::Setup | Protocol::Control => {}
                    }
                }
                Err(_) => self.broke(upper),
            }
        }
        if self.framer.pending() == 0 {
            self.partial_since = None;
        } else {
            self.partial_since.get_or_insert(now);
        }
    }

    /// 主机报告它的版本：应答双方均支持的最高版本，此后按该版本收发。
    fn version(&mut self, upper: &mut Upper, body: &[u8]) {
        let agreed = match VersionBody::parse(body) {
            Ok(theirs) if theirs.major >= 1 => theirs.major.min(NEWEST),
            _ => return self.broke(upper),
        };
        if self.control.len() >= MAX_QUEUED {
            return self.broke(upper);
        }
        let mut reply = BytesMut::new();
        VersionBody {
            major: agreed,
            minor: 0,
        }
        .put(&mut reply);
        match self.framer.packet(Protocol::Version, &reply) {
            Ok(packet) => self.control.push_back(packet),
            Err(_) => return self.broke(upper),
        }
        if agreed >= NEWEST {
            self.framer.version = Version::Two;
        }
    }

    /// 把一个只有头部的 TCP 包加入队列。队列已满时不加入。
    fn reply(&mut self, upper: &mut Upper, tcp: &Tcp) {
        if self.control.len() >= MAX_QUEUED {
            return;
        }
        match self.framer.segment(tcp, 0) {
            Ok(packet) => self.control.push_back(packet),
            Err(_) => self.broke(upper),
        }
    }

    fn reset(&mut self, upper: &mut Upper, ports: Ports, sequence: u32, acknowledgement: u32) {
        self.reply(
            upper,
            &Tcp {
                source: ports.device,
                destination: ports.host,
                sequence,
                acknowledgement,
                flags: RST,
                window: 0,
            },
        );
    }

    /// 已从 `conns` 中取出的一条连接到此结束：上层已得知该连接时告知其关闭。`tell_host` 为真时向主机发送重置。
    fn ended(&mut self, upper: &mut Upper, state: Conn, tell_host: bool) {
        if tell_host {
            self.reset(upper, state.ports, state.flow.sequence, state.flow.expected);
        }
        if state.established {
            upper.tell(Notice::Closed { conn: state.id });
        }
    }

    fn tcp(&mut self, upper: &mut Upper, mut body: BytesMut) {
        let Ok((tcp, payload)) = Tcp::parse(&body) else {
            return self.broke(upper);
        };
        let payload = body.split_off(payload);
        let ports = Ports {
            host: tcp.source,
            device: tcp.destination,
        };
        let known = self
            .conns
            .iter_mut()
            .enumerate()
            .find(|(_, state)| state.ports == ports);
        let Some((index, state)) = known else {
            return self.stranger(upper, ports, &tcp);
        };
        if tcp.flags & RST != 0 {
            let state = self.conns.remove(index);
            return self.ended(upper, state, false);
        }
        let in_order = tcp.flags == ACK
            && state.flow.heard(&tcp)
            && state.flow.accept(tcp.sequence, payload.len());
        if !in_order {
            let state = self.conns.remove(index);
            return self.ended(upper, state, true);
        }
        let conn = state.id;
        if !state.established {
            state.established = true;
            let port = ports.device;
            let from = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), ports.host);
            upper.tell(Notice::Accepted { port, conn, from });
        }
        if !payload.is_empty() {
            let bytes = payload;
            upper.tell(Notice::Data { conn, bytes });
        }
    }

    /// 一个不属于任何现有连接的包：是连接请求且该端口有上层监听时接受，否则重置。
    fn stranger(&mut self, upper: &mut Upper, ports: Ports, tcp: &Tcp) {
        if tcp.flags & RST != 0 {
            return;
        }
        let expected = tcp.sequence.wrapping_add(1);
        let welcome = tcp.flags == SYN
            && upper.listeners.contains(&ports.device)
            && self.conns.len() < MAX_CONNECTIONS
            && self.control.len() < MAX_QUEUED;
        if !welcome {
            return self.reset(upper, ports, 0, expected);
        }
        let id = ConnId(upper.next_conn);
        upper.next_conn = upper.next_conn.wrapping_add(1);
        let flow = Flow {
            sequence: 0,
            expected,
            acknowledged: 0,
            window: tcp.window,
            owes_ack: false,
        };
        let mut accept = flow.header(ports.device, ports.host, RECEIVE_WINDOW);
        accept.flags = SYN | ACK;
        self.conns.push(Conn {
            id,
            ports,
            established: false,
            // 接受连接的一步占用一个序号。
            flow: Flow {
                sequence: 1,
                ..flow
            },
        });
        self.reply(upper, &accept);
    }

    /// 上层要求关闭一条连接：向主机发送重置。由上层自行关闭的连接，不再向上层报告关闭。
    fn close(&mut self, upper: &mut Upper, conn: ConnId) {
        if let Some(index) = self.conns.iter().position(|state| state.id == conn) {
            let mut state = self.conns.remove(index);
            state.established = false;
            self.ended(upper, state, true);
        }
    }

    /// 交出一个完整的包：先是排队的小包，然后各条连接轮流，有数据的发送数据，有待发确认的发送确认。
    fn transmit(&mut self, budget: usize, out: &mut Segments, above: &mut dyn Supply<ConnId>) {
        if let Some(front) = self.control.front() {
            if front.len() <= budget {
                out.extend(self.control.pop_front());
            }
            return;
        }
        let overhead = self.framer.overhead();
        let Some(space) = budget.min(MAX_PACKET).checked_sub(overhead) else {
            return;
        };
        let framer = &mut self.framer;
        let served = self.conns.iter_mut().position(|state| {
            if !state.established {
                return false;
            }
            let (mark, before) = (out.count(), out.bytes());
            let room = space.min(state.flow.sendable());
            if room > 0 {
                above.pull(state.id, room, out);
            }
            let payload = out.bytes() - before;
            if payload == 0 && !state.flow.owes_ack {
                return false;
            }
            let tcp = state
                .flow
                .header(state.ports.device, state.ports.host, RECEIVE_WINDOW);
            // 载荷不超过 `space`，整个包因此不超过长度上限。
            let Ok(headers) = framer.segment(&tcp, payload) else {
                out.truncate(mark);
                return false;
            };
            out.insert(mark, headers);
            state.flow.sent(payload);
            true
        });
        if let Some(index) = served {
            self.conns.rotate_left(index + 1);
        }
    }
}

/// 复用通道设备一侧的状态机。
#[derive(Default)]
pub struct Device {
    upper: Upper,
    link: Option<Link>,
    attachments: u32,
}

impl Device {
    pub fn new() -> Self {
        Self::default()
    }

    /// 管道至今成为可用的次数：主机每接入一次加一。
    pub fn attachments(&self) -> u32 {
        self.attachments
    }

    /// 管道不再可用：上层的每条连接均关闭。
    fn unplug(&mut self) {
        if let Some(mut link) = self.link.take() {
            link.drop_connections(&mut self.upper);
        }
    }
}

impl Machine for Device {
    type Down = Function;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        let (upper, link) = (&mut self.upper, &mut self.link);
        match (input, link) {
            (Input::Below(usb::Notice::Enabled), _) => {
                self.unplug();
                self.link = Some(Link::new());
                self.attachments = self.attachments.wrapping_add(1);
            }
            (Input::Below(usb::Notice::Disabled), _) => self.unplug(),
            (Input::Above(Request::Listen { port }), _) => {
                upper.listeners.insert(port);
            }
            (Input::Above(Request::Unlisten { port }), _) => {
                upper.listeners.remove(&port);
            }
            (Input::Above(Request::Connect { request, .. }), _) => {
                upper.tell(Notice::ConnectFailed { request });
            }
            (Input::Below(usb::Notice::Received(bytes)), Some(link)) => {
                link.received(upper, now, bytes);
            }
            (Input::Above(Request::Close { conn }), Some(link)) => link.close(upper, conn),
            (Input::Tick, Some(link)) => {
                if link.due().is_some_and(|due| now >= due) {
                    link.broke(upper);
                }
            }
            // 管道不可用时没有连接：主机的数据、关闭连接的要求与定时唤醒均无事可做。
            (Input::Below(usb::Notice::Received(_)), None)
            | (Input::Above(Request::Close { .. }), None)
            | (Input::Tick, None) => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.upper.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _lane: ToHost,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<ConnId>,
    ) {
        if let Some(link) = &mut self.link {
            link.transmit(budget, out, above);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.link.as_ref()?.due()
    }

    /// 各条连接各占用一对端口；不再处理主机的数据之后不缓存它的字节；排队的小包不超过上限。
    fn check(&self) -> Result<(), String> {
        let Some(link) = &self.link else {
            return Ok(());
        };
        if link.control.len() > MAX_QUEUED {
            return Err(String::from("排队等待主机取走的小包超出上限"));
        }
        if link.broken && link.framer.pending() > 0 {
            return Err(String::from("已不再处理主机的数据，却仍缓存有它发来的字节"));
        }
        let shared = link.conns.iter().enumerate().any(|(index, state)| {
            link.conns
                .iter()
                .skip(index + 1)
                .any(|other| other.ports == state.ports)
        });
        if shared {
            return Err(String::from("两条连接占用同一对端口"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> Device {
        let mut device = Device::new();
        device.handle(Instant::ORIGIN, Input::Below(usb::Notice::Enabled));
        device
    }

    fn conn(id: u32, host: u16) -> Conn {
        Conn {
            id: ConnId(id),
            ports: Ports { host, device: 80 },
            established: true,
            flow: Flow {
                sequence: 1,
                expected: 1,
                acknowledged: 1,
                window: 0,
                owes_ack: false,
            },
        }
    }

    #[test]
    fn connections_on_ports_of_their_own_pass_the_check() {
        let mut device = enabled();
        let link = device.link.as_mut().expect("管道可用");
        link.conns.extend([conn(3, 1), conn(4, 2), conn(5, 3)]);

        assert_eq!(device.check(), Ok(()));
        assert_eq!(Device::new().check(), Ok(()));
    }

    #[test]
    fn two_connections_on_the_same_ports_do_not_pass_the_check() {
        let mut device = enabled();
        let link = device.link.as_mut().expect("管道可用");
        link.conns.extend([conn(3, 1), conn(4, 2), conn(5, 1)]);

        assert_eq!(device.check(), Err(String::from("两条连接占用同一对端口")));
    }

    #[test]
    fn more_queued_packets_than_the_limit_do_not_pass_the_check() {
        let mut device = enabled();
        let link = device.link.as_mut().expect("管道可用");
        let packet = Bytes::from_static(b"packet");
        link.control
            .extend(core::iter::repeat_n(packet, MAX_QUEUED + 1));

        assert_eq!(
            device.check(),
            Err(String::from("排队等待主机取走的小包超出上限"))
        );
    }

    #[test]
    fn bytes_kept_after_giving_up_on_the_host_do_not_pass_the_check() {
        let mut device = enabled();
        let link = device.link.as_mut().expect("管道可用");
        link.broken = true;
        link.framer.push(BytesMut::from(&b"left over"[..]));

        assert_eq!(
            device.check(),
            Err(String::from("已不再处理主机的数据，却仍缓存有它发来的字节"))
        );
    }
}
