//! 端口只尝试有动静的套接字：一次唤醒之中对套接字的尝试次数与持有的套接字数量无关；
//! 有动静的套接字在一次唤醒之中被读空，不依赖此后再有动静。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::Duration;

use adapters_linux::{Reactor, Tcp, Udp};
use box_ports::{Port, Reactor as _};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{datagram, Segments};
use bytes::Bytes;

/// 等待一项结果的最长时间。
const PATIENCE: Duration = Duration::from_secs(30);
/// 没有动静的连接的条数。
const IDLE: usize = 20;

/// 一个此刻空闲的端口。
fn free_port() -> u16 {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    probe.local_addr().expect("有地址").port()
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

/// 一个字节流端口与一个数据报端口，按驱动的次序被询问。
struct Rig {
    reactor: Reactor,
    streams: Tcp,
    datagrams: Udp,
    /// 各条连接上等待发送的数据。
    to_send: Vec<(ConnId, Bytes)>,
    /// 端口至此给出的字节流报告。
    seen: Vec<Notice>,
    /// 端口至此给出的数据报的个数。
    datagrams_seen: usize,
}

impl Rig {
    fn new() -> Rig {
        let reactor = Reactor::new().expect("可以创建反应器");
        let streams = reactor.streams().expect("可以创建端口");
        let datagrams = reactor.datagrams();
        Rig {
            reactor,
            streams,
            datagrams,
            to_send: Vec::new(),
            seen: Vec::new(),
            datagrams_seen: 0,
        }
    }

    /// 取尽两个端口此刻的报告，再拉取一次。有过报告或发出过数据时返回 `true`。
    fn work(&mut self) -> bool {
        let mut worked = false;
        loop {
            let stream = self.streams.poll();
            let datagram = self.datagrams.poll();
            if stream.is_none() && datagram.is_none() {
                break;
            }
            worked = true;
            self.seen.extend(stream);
            self.datagrams_seen += usize::from(datagram.is_some());
        }
        let waiting = &mut self.to_send;
        let mut supply = |lane: ConnId, budget: usize, out: &mut Segments| {
            for (conn, data) in waiting.iter_mut() {
                if *conn == lane && !data.is_empty() {
                    out.push(data.split_to(budget.min(data.len())));
                }
            }
        };
        self.streams.pull(&mut supply) || worked
    }

    /// 驱动的一次推进：此刻无事可做时等待，然后处理。
    fn turn(&mut self, limit: Duration) {
        if self.work() {
            return;
        }
        let deadline = self.reactor.now() + limit;
        self.reactor.wait(Some(deadline));
        self.work();
    }

    /// 反复推进，直到 `done` 成立。
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Rig) -> bool) {
        let deadline = self.reactor.now() + PATIENCE;
        while !done(self) {
            assert!(self.reactor.now() < deadline, "{what}在时限内没有出现");
            self.turn(Duration::from_millis(20));
        }
    }

    /// 反复推进，直到一段时间之内不再有任何动静。
    fn settle(&mut self) {
        let mut quiet_since = self.reactor.now();
        while self.reactor.now() < quiet_since + Duration::from_millis(100) {
            let (seen, datagrams) = (self.seen.len(), self.datagrams_seen);
            self.turn(Duration::from_millis(20));
            if (seen, datagrams) != (self.seen.len(), self.datagrams_seen) {
                quiet_since = self.reactor.now();
            }
        }
    }

    /// 监听一个端口并接受 `count` 条连接，返回对端的各个套接字。
    fn accepted(&mut self, count: usize) -> Vec<TcpStream> {
        let port = free_port();
        self.streams.request(Request::Listen { port });
        let peers: Vec<TcpStream> = (0..count)
            .map(|_| TcpStream::connect(local(port)).expect("可以连接"))
            .collect();
        self.until("各条连接", |rig| rig.seen.len() == count);
        self.settle();
        peers
    }

    /// 等待一段时间，使对端此前的连接、数据与关闭均已到达本机并为等待所知；其间不询问端口。
    fn lets_arrive(&mut self) {
        let soon = self.reactor.now() + Duration::from_millis(150);
        while self.reactor.now() < soon {
            self.reactor.wait(Some(soon));
        }
    }

    /// 不再等待，取尽两个端口此刻的报告。
    fn drain(&mut self) {
        while self.work() {}
    }

    /// 第 `index` 项字节流报告所属的连接。
    fn conn_of(&self, index: usize) -> ConnId {
        match self.seen[index] {
            Notice::Accepted { conn, .. } => conn,
            ref other => panic!("应当是接受连接的报告：{other:?}"),
        }
    }
}

#[test]
fn bytes_arriving_on_one_connection_cost_two_attempts_whatever_the_number_of_idle_sockets() {
    let mut rig = Rig::new();
    let mut peers = rig.accepted(IDLE);
    let bound = free_port();
    rig.datagrams
        .request(datagram::Request::Bind { port: bound });
    rig.settle();
    let (before, reports) = (rig.reactor.attempts(), rig.seen.len());

    peers[7].write_all(b"ping").expect("可以写入");
    rig.until("到达的字节", |rig| rig.seen.len() > reports);
    // 下一次推进在等待之前再询问一次。
    rig.work();

    assert!(matches!(&rig.seen[reports..], [Notice::Data { bytes, .. }] if bytes[..] == *b"ping"));
    // 读出到达的字节，再读取一次得知已无可读。
    assert_eq!(rig.reactor.attempts() - before, 2);
}

#[test]
fn a_datagram_arriving_costs_two_attempts() {
    let mut rig = Rig::new();
    let _peers = rig.accepted(IDLE);
    let ports = [free_port(), free_port(), free_port()];
    for port in ports {
        rig.datagrams.request(datagram::Request::Bind { port });
    }
    rig.settle();
    let before = rig.reactor.attempts();

    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    sender.send_to(b"hello", local(ports[1])).expect("可以发出");
    rig.until("数据报", |rig| rig.datagrams_seen == 1);
    rig.work();

    assert_eq!(rig.reactor.attempts() - before, 2);
}

#[test]
fn waits_that_end_with_nothing_on_the_sockets_cost_no_attempts() {
    let mut rig = Rig::new();
    let _peers = rig.accepted(IDLE);
    let before = rig.reactor.attempts();

    for _ in 0..10 {
        rig.turn(Duration::from_millis(1));
    }

    assert_eq!(rig.reactor.attempts() - before, 0);
}

#[test]
fn a_connection_whose_peer_does_not_read_is_not_tried_again_until_it_can_be_written_to() {
    let mut rig = Rig::new();
    let mut peers = rig.accepted(1);
    let conn = rig.conn_of(0);
    // 对端不读取：操作系统不再接收之后，其余的数据留在端口内。
    let whole = 8 * 1024 * 1024;
    rig.to_send.push((conn, Bytes::from(vec![0x33; whole])));
    rig.settle();
    let before = rig.reactor.attempts();
    for _ in 0..10 {
        rig.turn(Duration::from_millis(1));
    }
    assert_eq!(rig.reactor.attempts() - before, 0);

    // 对端读取之后发送继续，直到全部送达。
    let peer = &mut peers[0];
    peer.set_nonblocking(true).expect("可以改为不阻塞");
    let mut arrived = 0;
    let mut buffer = vec![0; 256 * 1024];
    let deadline = rig.reactor.now() + PATIENCE;
    while arrived < whole {
        assert!(rig.reactor.now() < deadline, "数据在时限内没有全部送达");
        match peer.read(&mut buffer) {
            Ok(len) => arrived += len,
            Err(_) => rig.turn(Duration::from_millis(5)),
        }
    }
}

#[test]
fn everything_that_arrived_before_one_wake_is_reported_before_the_port_has_nothing() {
    let mut rig = Rig::new();
    let mut peers = rig.accepted(2);
    let port = free_port();
    rig.datagrams.request(datagram::Request::Bind { port });
    rig.settle();
    let reports = rig.seen.len();

    // 多于一次读取的字节、几个数据报、几条新的连接，全部到达之后端口才被询问。
    let whole = 300 * 1024;
    peers[1].write_all(&vec![0x44; whole]).expect("可以写入");
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    for _ in 0..5 {
        sender.send_to(b"hello", local(port)).expect("可以发出");
    }
    let listening = match rig.seen[0] {
        Notice::Accepted { port, .. } => port,
        ref other => panic!("应当是接受连接的报告：{other:?}"),
    };
    let _late: Vec<TcpStream> = (0..3)
        .map(|_| TcpStream::connect(local(listening)).expect("可以连接"))
        .collect();
    rig.lets_arrive();
    rig.drain();

    let (mut bytes, mut accepted) = (0, 0);
    for notice in &rig.seen[reports..] {
        match notice {
            Notice::Data { bytes: data, .. } => bytes += data.len(),
            Notice::Accepted { .. } => accepted += 1,
            other => panic!("只应当有数据与新的连接：{other:?}"),
        }
    }
    assert_eq!((bytes, rig.datagrams_seen, accepted), (whole, 5, 3));
}

#[test]
fn a_closed_connection_is_read_to_its_end_within_one_wake() {
    let mut rig = Rig::new();
    let mut peers = rig.accepted(1);
    let conn = rig.conn_of(0);
    rig.streams.request(Request::Close { conn });
    assert_eq!(rig.streams.census().lingering, 1);

    // 对端发来多于一次读取的字节之后关闭：端口丢弃这些字节，读到对端的关闭为止。
    let mut peer = peers.remove(0);
    peer.write_all(&vec![0x55; 300 * 1024]).expect("可以写入");
    drop(peer);
    rig.lets_arrive();
    rig.drain();

    assert_eq!(rig.streams.census().lingering, 0);
    assert_eq!(rig.seen.len(), 1, "已要求关闭的连接不再有报告");
}
