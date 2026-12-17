use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, SocketAddr};

use box_types::stream::{ConnId, ConnectRequest};
use box_types::Instant;

use crate::sim::{LinkId, NodeId};

/// 仿真中发生的一件事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Listen {
        port: u16,
    },
    Unlisten {
        port: u16,
    },
    Connect {
        request: ConnectRequest,
        to: SocketAddr,
    },
    Accepted {
        port: u16,
        conn: ConnId,
    },
    Connected {
        request: ConnectRequest,
        conn: ConnId,
    },
    ConnectFailed {
        request: ConnectRequest,
    },
    /// 状态机交出一段待发送的字节。
    Sent {
        conn: ConnId,
        len: u64,
    },
    /// 一段字节送达状态机。`checksum` 是该段字节的 FNV-1a 摘要。
    Received {
        conn: ConnId,
        len: u64,
        checksum: u64,
    },
    /// 测试注入的故障：即将送达的一块数据中，第 `offset` 个字节被改坏。
    Garbled {
        conn: ConnId,
        offset: u64,
    },
    /// 状态机要求关闭连接。
    Close {
        conn: ConnId,
    },
    /// 状态机得知连接已关闭。
    Closed {
        conn: ConnId,
    },
    Tick,
    Command,
    /// 状态机上报的事件，以其 `Debug` 输出记录。
    Event(String),
    /// 测试注入的链路复位。记在连接发起方名下。
    LinkReset {
        link: LinkId,
    },
    /// 状态机开始在端口上收发数据报。
    Bound {
        port: u16,
    },
    Unbound {
        port: u16,
    },
    /// 状态机在端口上加入一个多播组。
    Joined {
        port: u16,
        group: IpAddr,
    },
    /// 状态机发出一个数据报。
    DatagramSent {
        port: u16,
        to: SocketAddr,
        len: u64,
    },
    /// 注入的故障：刚发出的数据报在途中丢失。
    DatagramLost {
        to: SocketAddr,
    },
    /// 注入的故障：刚发出的数据报将送达两份。
    DatagramDuplicated {
        to: SocketAddr,
    },
    /// 注入的故障：刚发出的数据报的一份中，第 `offset` 个字节被改坏。
    DatagramGarbled {
        to: SocketAddr,
        offset: u64,
    },
    /// 一个数据报送达状态机。`checksum` 是载荷的 FNV-1a 摘要。
    DatagramReceived {
        port: u16,
        from: SocketAddr,
        len: u64,
        checksum: u64,
    },
    /// 一个数据报到达时，它的目的端口上没有接收方。
    DatagramUnclaimed {
        port: u16,
    },
    /// 状态机交出一项计算。
    JobStarted {
        ticket: u64,
    },
    /// 计算的结果送回状态机。
    JobDone {
        ticket: u64,
    },
    /// 测试注入的故障：节点断电后重新上电，状态机换为新的一台。
    PowerCycle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub at: Instant,
    pub node: NodeId,
    pub step: Step,
}

/// 不另行设定时，经过至多保留的项数。
pub const DEFAULT_TRACE_LIMIT: usize = 1 << 16;

/// 一次仿真的经过，按发生的先后排列。
///
/// 至多保留最近的若干项，更早的被丢弃并计数；摘要涵盖发生过的每一项，与保留的项数无关。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace {
    entries: VecDeque<Entry>,
    limit: usize,
    dropped: u64,
    digest: Fnv,
}

impl Default for Trace {
    fn default() -> Self {
        Trace {
            entries: VecDeque::new(),
            limit: DEFAULT_TRACE_LIMIT,
            dropped: 0,
            digest: Fnv::new(),
        }
    }
}

impl Trace {
    pub(crate) fn record(&mut self, at: Instant, node: NodeId, step: Step) {
        let elapsed = at.since_origin();
        self.digest.u64(elapsed.as_secs());
        self.digest.u32(elapsed.subsec_nanos());
        self.digest.u32(node.index());
        hash_step(&mut self.digest, &step);
        self.entries.push_back(Entry { at, node, step });
        self.trim();
    }

    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.trim();
    }

    fn trim(&mut self) {
        while self.entries.len() > self.limit {
            self.entries.pop_front();
            self.dropped += 1;
        }
    }

    /// 全部各项，按发生的先后排列。有的项已被丢弃时 panic：依据全部各项得出的结论不能建立在剩余的部分之上。
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        assert!(
            self.dropped == 0,
            "经过中最早的 {} 项已被丢弃。需要读取全部各项时，先增大保留的项数；只读取剩余部分时使用 tail",
            self.dropped
        );
        self.entries.iter()
    }

    /// 全部各项中某个节点名下的，保持原有先后。有的项已被丢弃时 panic。
    pub fn of(&self, node: NodeId) -> impl Iterator<Item = &Entry> {
        self.entries().filter(move |entry| entry.node == node)
    }

    /// 已保留的各项，按发生的先后顺序排列：最早的若干项可能已被丢弃。
    pub fn tail(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter()
    }

    /// 因超出保留的项数而被丢弃的项数。丢弃的总是最早的。
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 整个经过的摘要，包括已被丢弃的各项。相同的种子与相同的操作在任何目标平台上给出相同的摘要。
    pub fn digest(&self) -> u64 {
        self.digest.finish()
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.dropped > 0 {
            writeln!(formatter, "（更早的 {} 项未保留）", self.dropped)?;
        }
        for entry in &self.entries {
            writeln!(
                formatter,
                "{:>12.6}s node{} {:?}",
                entry.at.since_origin().as_secs_f64(),
                entry.node.index(),
                entry.step
            )?;
        }
        Ok(())
    }
}

fn hash_step(hash: &mut Fnv, step: &Step) {
    match step {
        Step::Listen { port } => {
            hash.u8(1);
            hash.u16(*port);
        }
        Step::Unlisten { port } => {
            hash.u8(2);
            hash.u16(*port);
        }
        Step::Connect { request, to } => {
            hash.u8(3);
            hash.u32(request.0);
            hash.address(to);
        }
        Step::Accepted { port, conn } => {
            hash.u8(4);
            hash.u16(*port);
            hash.u32(conn.0);
        }
        Step::Connected { request, conn } => {
            hash.u8(5);
            hash.u32(request.0);
            hash.u32(conn.0);
        }
        Step::ConnectFailed { request } => {
            hash.u8(6);
            hash.u32(request.0);
        }
        Step::Sent { conn, len } => {
            hash.u8(7);
            hash.u32(conn.0);
            hash.u64(*len);
        }
        Step::Received {
            conn,
            len,
            checksum,
        } => {
            hash.u8(8);
            hash.u32(conn.0);
            hash.u64(*len);
            hash.u64(*checksum);
        }
        Step::Close { conn } => {
            hash.u8(9);
            hash.u32(conn.0);
        }
        Step::Closed { conn } => {
            hash.u8(10);
            hash.u32(conn.0);
        }
        Step::Tick => hash.u8(11),
        Step::Command => hash.u8(12),
        Step::Event(text) => {
            hash.u8(13);
            hash.u64(text.len() as u64);
            hash.bytes(text.as_bytes());
        }
        Step::LinkReset { link } => {
            hash.u8(14);
            hash.u32(link.index());
        }
        Step::JobStarted { ticket } => {
            hash.u8(15);
            hash.u64(*ticket);
        }
        Step::JobDone { ticket } => {
            hash.u8(16);
            hash.u64(*ticket);
        }
        Step::Garbled { conn, offset } => {
            hash.u8(17);
            hash.u32(conn.0);
            hash.u64(*offset);
        }
        Step::Bound { port } => {
            hash.u8(18);
            hash.u16(*port);
        }
        Step::Unbound { port } => {
            hash.u8(19);
            hash.u16(*port);
        }
        Step::DatagramSent { port, to, len } => {
            hash.u8(20);
            hash.u16(*port);
            hash.address(to);
            hash.u64(*len);
        }
        Step::DatagramLost { to } => {
            hash.u8(21);
            hash.address(to);
        }
        Step::DatagramDuplicated { to } => {
            hash.u8(22);
            hash.address(to);
        }
        Step::DatagramGarbled { to, offset } => {
            hash.u8(23);
            hash.address(to);
            hash.u64(*offset);
        }
        Step::DatagramReceived {
            port,
            from,
            len,
            checksum,
        } => {
            hash.u8(24);
            hash.u16(*port);
            hash.address(from);
            hash.u64(*len);
            hash.u64(*checksum);
        }
        Step::DatagramUnclaimed { port } => {
            hash.u8(25);
            hash.u16(*port);
        }
        Step::PowerCycle => hash.u8(26),
        Step::Joined { port, group } => {
            hash.u8(27);
            hash.u16(*port);
            hash.address(&SocketAddr::new(*group, 0));
        }
    }
}

/// FNV-1a，64 位。多字节整数一律按小端字节序送入，摘要因此与目标平台无关。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) fn new() -> Self {
        Fnv(0xCBF2_9CE4_8422_2325)
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }

    fn u8(&mut self, value: u8) {
        self.bytes(&[value]);
    }

    fn u16(&mut self, value: u16) {
        self.bytes(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    fn address(&mut self, address: &SocketAddr) {
        match address.ip() {
            IpAddr::V4(ip) => self.bytes(&ip.octets()),
            IpAddr::V6(ip) => self.bytes(&ip.octets()),
        }
        self.u16(address.port());
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = Fnv::new();
    hash.bytes(bytes);
    hash.finish()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn display_lists_one_step_per_line_with_its_time_and_node() {
        let mut trace = Trace::default();
        let node = NodeId::from_index(1);
        trace.record(
            Instant::from_origin(Duration::from_millis(5)),
            node,
            Step::Tick,
        );
        trace.record(
            Instant::from_origin(Duration::from_millis(1_250)),
            node,
            Step::Listen { port: 7000 },
        );

        assert_eq!(
            trace.to_string(),
            "    0.005000s node1 Tick\n    1.250000s node1 Listen { port: 7000 }\n"
        );
        assert_eq!(trace.of(NodeId::from_index(0)).count(), 0);
        assert_eq!(trace.of(node).count(), 2);
    }

    fn ticks(limit: usize, count: u64) -> Trace {
        let mut trace = Trace::default();
        trace.set_limit(limit);
        for millis in 0..count {
            trace.record(
                Instant::from_origin(Duration::from_millis(millis)),
                NodeId::from_index(0),
                Step::Tick,
            );
        }
        trace
    }

    fn times(trace: &Trace) -> Vec<Duration> {
        trace.tail().map(|entry| entry.at.since_origin()).collect()
    }

    #[test]
    fn only_the_latest_entries_are_kept_and_the_rest_are_counted() {
        let trace = ticks(2, 5);

        assert_eq!(
            times(&trace),
            [Duration::from_millis(3), Duration::from_millis(4)]
        );
        assert_eq!(trace.dropped(), 3);
    }

    #[test]
    fn the_digest_covers_entries_that_are_no_longer_kept() {
        let whole = ticks(DEFAULT_TRACE_LIMIT, 5);

        assert_eq!(whole.dropped(), 0);
        assert_eq!(ticks(2, 5).digest(), whole.digest());
        assert_eq!(ticks(0, 5).digest(), whole.digest());
        assert_ne!(ticks(2, 4).digest(), whole.digest());
    }

    #[test]
    fn lowering_the_limit_drops_the_oldest_entries_at_once() {
        let mut trace = ticks(8, 5);

        trace.set_limit(1);

        assert_eq!(times(&trace), [Duration::from_millis(4)]);
        assert_eq!(trace.dropped(), 4);
    }

    #[test]
    #[should_panic(expected = "经过中最早的 3 项已被丢弃")]
    fn reading_all_entries_of_a_trace_that_lost_some_is_refused() {
        let trace = ticks(2, 5);
        let _ = trace.entries();
    }

    #[test]
    #[should_panic(expected = "经过中最早的 3 项已被丢弃")]
    fn reading_one_nodes_entries_of_a_trace_that_lost_some_is_refused() {
        let trace = ticks(2, 5);
        let _ = trace.of(NodeId::from_index(0));
    }

    #[test]
    fn display_says_how_many_earlier_entries_were_not_kept() {
        assert_eq!(
            ticks(1, 3).to_string(),
            "（更早的 2 项未保留）\n    0.002000s node0 Tick\n"
        );
    }

    /// 每一种事件各举一例，再使它的每一项内容各变化一次。
    fn steps() -> Vec<Step> {
        let one = SocketAddr::from(([192, 0, 2, 1], 7000));
        let other_host = SocketAddr::from(([192, 0, 2, 2], 7000));
        let other_port = SocketAddr::from(([192, 0, 2, 1], 7001));
        let (conn, request, link) = (ConnId(1), ConnectRequest(1), LinkId::from_index(1));
        let mut steps = vec![
            Step::Tick,
            Step::Command,
            Step::PowerCycle,
            Step::Listen { port: 1 },
            Step::Listen { port: 2 },
            Step::Unlisten { port: 1 },
            Step::Unlisten { port: 2 },
            Step::Accepted { port: 1, conn },
            Step::Accepted { port: 2, conn },
            Step::Accepted {
                port: 1,
                conn: ConnId(2),
            },
            Step::Connected { request, conn },
            Step::Connected {
                request: ConnectRequest(2),
                conn,
            },
            Step::Connected {
                request,
                conn: ConnId(2),
            },
            Step::ConnectFailed { request },
            Step::ConnectFailed {
                request: ConnectRequest(2),
            },
            Step::Sent { conn, len: 1 },
            Step::Sent { conn, len: 2 },
            Step::Sent {
                conn: ConnId(2),
                len: 1,
            },
            Step::Received {
                conn,
                len: 1,
                checksum: 1,
            },
            Step::Received {
                conn,
                len: 2,
                checksum: 1,
            },
            Step::Received {
                conn,
                len: 1,
                checksum: 2,
            },
            Step::Received {
                conn: ConnId(2),
                len: 1,
                checksum: 1,
            },
            Step::Garbled { conn, offset: 1 },
            Step::Garbled { conn, offset: 2 },
            Step::Garbled {
                conn: ConnId(2),
                offset: 1,
            },
            Step::Close { conn },
            Step::Close { conn: ConnId(2) },
            Step::Closed { conn },
            Step::Closed { conn: ConnId(2) },
            Step::Event(String::from("a")),
            Step::Event(String::from("b")),
            Step::LinkReset { link },
            Step::LinkReset {
                link: LinkId::from_index(2),
            },
            Step::JobStarted { ticket: 1 },
            Step::JobStarted { ticket: 2 },
            Step::JobDone { ticket: 1 },
            Step::JobDone { ticket: 2 },
            Step::Bound { port: 1 },
            Step::Bound { port: 2 },
            Step::Unbound { port: 1 },
            Step::Unbound { port: 2 },
            Step::DatagramUnclaimed { port: 1 },
            Step::DatagramUnclaimed { port: 2 },
            Step::Joined {
                port: 1,
                group: one.ip(),
            },
            Step::Joined {
                port: 2,
                group: one.ip(),
            },
            Step::Joined {
                port: 1,
                group: other_host.ip(),
            },
        ];
        for to in [one, other_host, other_port] {
            steps.extend([
                Step::Connect { request, to },
                Step::DatagramSent {
                    port: 1,
                    to,
                    len: 1,
                },
                Step::DatagramLost { to },
                Step::DatagramDuplicated { to },
                Step::DatagramGarbled { to, offset: 1 },
                Step::DatagramReceived {
                    port: 1,
                    from: to,
                    len: 1,
                    checksum: 1,
                },
            ]);
        }
        steps.extend([
            Step::Connect {
                request: ConnectRequest(2),
                to: one,
            },
            Step::DatagramSent {
                port: 2,
                to: one,
                len: 1,
            },
            Step::DatagramSent {
                port: 1,
                to: one,
                len: 2,
            },
            Step::DatagramGarbled { to: one, offset: 2 },
            Step::DatagramReceived {
                port: 2,
                from: one,
                len: 1,
                checksum: 1,
            },
            Step::DatagramReceived {
                port: 1,
                from: one,
                len: 2,
                checksum: 1,
            },
            Step::DatagramReceived {
                port: 1,
                from: one,
                len: 1,
                checksum: 2,
            },
        ]);
        steps
    }

    #[test]
    fn every_kind_of_step_and_every_part_of_it_goes_into_the_digest() {
        let digests: std::collections::BTreeSet<u64> = steps()
            .into_iter()
            .map(|step| {
                let mut trace = Trace::default();
                trace.record(Instant::ORIGIN, NodeId::from_index(0), step);
                trace.digest()
            })
            .collect();

        assert_eq!(digests.len(), steps().len());
    }

    #[test]
    fn checksum_matches_the_published_fnv1a_values() {
        assert_eq!(checksum(b""), 0xCBF2_9CE4_8422_2325);
        assert_eq!(checksum(b"a"), 0xAF63_DC4C_8601_EC8C);
        assert_eq!(checksum(b"foobar"), 0x8594_4171_F739_67E8);
    }
}
