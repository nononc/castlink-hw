//! 以真实的套接字在本机回环地址上核对字节流端口与反应器：建立连接、双向收发、发送受阻、关闭、连接失败。

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use adapters_linux::{Census, Reactor, Tcp, MOST_LINGERING};
use box_ports::{Port, Reactor as _};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::Segments;
use bytes::Bytes;

/// 对端不读取时，端口至多向状态机索取的字节数：对端的操作系统收下的、本端的操作系统已发出与尚未发出的合计。
/// 尚未发出的字节不设上限时，该数量是它的数倍。
const MOST_TAKEN_UNREAD: usize = 1024 * 1024;

/// 等待一项结果的最长时间。
const PATIENCE: Duration = Duration::from_secs(30);

/// 一个此刻空闲的端口。
fn free_port() -> u16 {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    probe.local_addr().expect("有地址").port()
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

/// 两端各自的一项报告。
#[derive(Debug)]
enum From {
    Server(Notice),
    Client(Notice),
}

/// 同一个反应器上的两个端口：一个监听，一个发起连接。
struct Pair {
    reactor: Reactor,
    server: Tcp,
    client: Tcp,
    port: u16,
    /// 两端各自等待发送的数据。
    to_send: [Vec<(ConnId, Bytes)>; 2],
}

/// 把 `waiting` 中各条连接上等待发送的数据交给端口，每次被索取时交出不超过上限的一段。
fn offer(port: &mut Tcp, waiting: &mut [(ConnId, Bytes)]) {
    let mut supply = |lane: ConnId, budget: usize, out: &mut Segments| {
        for (conn, data) in waiting.iter_mut() {
            if *conn == lane && !data.is_empty() {
                out.push(data.split_to(budget.min(data.len())));
            }
        }
    };
    port.pull(&mut supply);
}

impl Pair {
    fn new() -> Pair {
        let reactor = Reactor::new().expect("可以创建反应器");
        let server = reactor.streams().expect("可以创建端口");
        let client = reactor.streams().expect("可以创建端口");
        Pair {
            reactor,
            server,
            client,
            port: free_port(),
            to_send: [Vec::new(), Vec::new()],
        }
    }

    fn send_from_server(&mut self, conn: ConnId, data: Bytes) {
        self.to_send[0].push((conn, data));
    }

    fn send_from_client(&mut self, conn: ConnId, data: Bytes) {
        self.to_send[1].push((conn, data));
    }

    /// 反复发送等待发送的数据、取出两端的报告，没有报告时等待，直到 `found` 从报告中得到所需的结果。
    fn until<T>(&mut self, mut found: impl FnMut(From) -> Option<T>) -> T {
        let deadline = self.reactor.now() + PATIENCE;
        while self.reactor.now() < deadline {
            offer(&mut self.server, &mut self.to_send[0]);
            offer(&mut self.client, &mut self.to_send[1]);
            let mut seen = Vec::new();
            seen.extend(std::iter::from_fn(|| self.server.poll()).map(From::Server));
            seen.extend(std::iter::from_fn(|| self.client.poll()).map(From::Client));
            let quiet = seen.is_empty();
            for notice in seen {
                if let Some(result) = found(notice) {
                    return result;
                }
            }
            if quiet {
                let soon = self.reactor.now() + Duration::from_millis(20);
                self.reactor.wait(Some(soon));
            }
        }
        panic!("等待的结果在时限内没有出现");
    }

    /// 两端在一段时间内均没有任何报告。
    fn quiet_for(&mut self, span: Duration) {
        let deadline = self.reactor.now() + span;
        while self.reactor.now() < deadline {
            offer(&mut self.server, &mut self.to_send[0]);
            offer(&mut self.client, &mut self.to_send[1]);
            assert!(self.server.poll().is_none() && self.client.poll().is_none());
            self.reactor.wait(Some(deadline));
        }
    }

    /// 监听并建立一条连接，返回它在两端的编号（监听一端、发起一端）。
    fn connected(&mut self) -> (ConnId, ConnId) {
        let port = self.port;
        self.server.request(Request::Listen { port });
        self.client.request(Request::Connect {
            request: ConnectRequest(7),
            to: local(port),
        });
        let (mut accepted, mut joined) = (None, None);
        self.until(|notice| {
            match notice {
                From::Server(Notice::Accepted {
                    port: at,
                    conn,
                    from,
                }) => {
                    assert_eq!((at, from.ip()), (port, local(port).ip()));
                    accepted = Some(conn);
                }
                From::Client(Notice::Connected { request, conn }) => {
                    assert_eq!(request, ConnectRequest(7));
                    joined = Some(conn);
                }
                other => panic!("建立连接期间不应当有其他报告：{other:?}"),
            }
            accepted.zip(joined)
        })
    }

    /// 监听一端在连接 `conn` 上收到的字节，直到满 `len` 字节或该连接被报告关闭。
    fn server_reads(&mut self, conn: ConnId, len: usize) -> (Vec<u8>, bool) {
        let mut received = Vec::new();
        let closed = self.until(|notice| match notice {
            From::Server(Notice::Data { conn: on, bytes }) if on == conn => {
                received.extend(bytes);
                (received.len() >= len).then_some(false)
            }
            From::Server(Notice::Closed { conn: on }) if on == conn => Some(true),
            other => panic!("只应当有该连接上的数据或关闭：{other:?}"),
        });
        (received, closed)
    }
}

fn pattern(len: usize) -> Bytes {
    (0..len).map(|at| (at % 251) as u8).collect()
}

#[test]
fn a_connection_is_made_and_bytes_cross_it_both_ways() {
    let mut pair = Pair::new();
    let (at_server, at_client) = pair.connected();
    pair.send_from_client(at_client, Bytes::from_static(b"to the server"));
    pair.send_from_server(at_server, Bytes::from_static(b"to the client"));

    let (mut up, mut down) = (Vec::new(), Vec::new());
    pair.until(|notice| {
        match notice {
            From::Server(Notice::Data { conn, bytes }) if conn == at_server => up.extend(bytes),
            From::Client(Notice::Data { conn, bytes }) if conn == at_client => down.extend(bytes),
            other => panic!("只应当有数据到达：{other:?}"),
        }
        (up.len() >= 13 && down.len() >= 13).then_some(())
    });

    assert_eq!(up, b"to the server");
    assert_eq!(down, b"to the client");
}

#[test]
fn more_than_the_system_takes_at_once_arrives_whole_and_in_order() {
    let mut pair = Pair::new();
    let (at_server, at_client) = pair.connected();
    let sent = pattern(6 * 1024 * 1024);
    pair.send_from_client(at_client, sent.clone());

    let (received, closed) = pair.server_reads(at_server, sent.len());

    assert!(!closed);
    assert!(received == sent, "收到的数据应当与发出的逐字节相同");
}

#[test]
fn a_connection_closed_after_sending_delivers_everything_first_and_is_then_reported_closed() {
    let mut pair = Pair::new();
    let (at_server, at_client) = pair.connected();
    let sent = pattern(3 * 1024 * 1024);
    // 一次交出全部数据，操作系统只接收其中一部分；随即要求关闭。
    let mut all = sent.clone();
    let mut supply = |_: ConnId, _: usize, out: &mut Segments| out.push(all.split_off(0));
    assert!(pair.client.pull(&mut supply));
    pair.client.request(Request::Close { conn: at_client });
    // 要求关闭之后：该连接上不再索取数据，对端发来的数据也不再报告。
    pair.send_from_client(at_client, Bytes::from_static(b"after the close"));
    pair.send_from_server(at_server, Bytes::from_static(b"not reported"));

    let (mut received, mut closed) = (Vec::new(), false);
    while !closed {
        let (more, ended) = pair.server_reads(at_server, usize::MAX);
        received.extend(more);
        closed = ended;
    }

    assert!(received == sent, "关闭之前取得的数据应当全部送达");
    // 关闭的一端此后没有该连接的任何报告；对端关闭之后，它不再保留该连接。
    pair.quiet_for(Duration::from_millis(100));
    assert_eq!(pair.client.census(), Census::default());
}

/// 一个监听中的端口，以及由标准库的套接字充当的若干个对端。
struct Served {
    reactor: Reactor,
    streams: Tcp,
    port: u16,
    peers: Vec<TcpStream>,
}

impl Served {
    fn new() -> Served {
        let reactor = Reactor::new().expect("可以创建反应器");
        let mut streams = reactor.streams().expect("可以创建端口");
        let port = free_port();
        streams.request(Request::Listen { port });
        Served {
            reactor,
            streams,
            port,
            peers: Vec::new(),
        }
    }

    /// 一个对端接入，返回这条连接的编号。
    fn joined(&mut self) -> ConnId {
        self.peers
            .push(TcpStream::connect(local(self.port)).expect("可以连接"));
        self.next(|notice| match notice {
            Notice::Accepted { conn, .. } => Some(conn),
            other => panic!("只应当报告连接建立：{other:?}"),
        })
    }

    /// 取出报告，没有时等待，直到 `found` 得到所需的结果。
    fn next<T>(&mut self, mut found: impl FnMut(Notice) -> Option<T>) -> T {
        let deadline = self.reactor.now() + PATIENCE;
        while self.reactor.now() < deadline {
            while let Some(notice) = self.streams.poll() {
                if let Some(result) = found(notice) {
                    return result;
                }
            }
            let soon = self.reactor.now() + Duration::from_millis(20);
            self.reactor.wait(Some(soon));
        }
        panic!("等待的结果在时限内没有出现");
    }

    /// 等待，直到套接字的数量如 `expected`；其间不应当有任何报告。
    fn settles_at(&mut self, expected: Census) {
        let deadline = self.reactor.now() + PATIENCE;
        while self.streams.census() != expected {
            assert!(self.reactor.now() < deadline, "{:?}", self.streams.census());
            assert!(self.streams.poll().is_none());
            let soon = self.reactor.now() + Duration::from_millis(20);
            self.reactor.wait(Some(soon));
        }
    }
}

#[test]
fn a_closed_connection_is_kept_until_the_peer_closes_and_what_arrives_meanwhile_is_dropped() {
    let mut served = Served::new();
    let (conn, other) = (served.joined(), served.joined());
    let listening = Census {
        listeners: 1,
        open: 1,
        ..Census::default()
    };

    served.streams.request(Request::Close { conn });
    assert_eq!(
        served.streams.census(),
        Census {
            lingering: 1,
            ..listening
        }
    );
    // 已要求关闭的连接上不再索取数据。
    let mut supply = |lane: ConnId, _: usize, _: &mut Segments| {
        assert_ne!(lane, conn, "不应当向已要求关闭的连接索取数据");
    };
    assert!(!served.streams.pull(&mut supply));
    // 对端此后发来的数据不再报告，也不混入其他连接的数据。
    std::io::Write::write_all(&mut served.peers[0], b"after the close").expect("可以写入");
    let soon = served.reactor.now() + Duration::from_millis(100);
    served.reactor.wait(Some(soon));
    assert!(served.streams.poll().is_none());
    std::io::Write::write_all(&mut served.peers[1], b"kept").expect("可以写入");
    let arrived = served.next(|notice| match notice {
        Notice::Data { conn, bytes } if conn == other => Some(bytes),
        unexpected => panic!("只应当有另一条连接上的数据：{unexpected:?}"),
    });
    assert_eq!(&arrived[..], b"kept");

    served.peers.remove(0);

    served.settles_at(listening);
}

#[test]
fn only_so_many_closed_connections_are_kept_waiting_for_their_peers() {
    let mut served = Served::new();
    let conns: Vec<ConnId> = (0..MOST_LINGERING + 2).map(|_| served.joined()).collect();

    for conn in &conns {
        served.streams.request(Request::Close { conn: *conn });
    }

    let kept = |lingering| Census {
        listeners: 1,
        lingering,
        ..Census::default()
    };
    assert_eq!(served.streams.census(), kept(MOST_LINGERING));
    // 被立即关闭的是最早的两条：它们的对端关闭时，保留的数量不变。
    served.peers.drain(..2);
    let soon = served.reactor.now() + Duration::from_millis(200);
    served.reactor.wait(Some(soon));
    assert!(served.streams.poll().is_none());
    assert_eq!(served.streams.census(), kept(MOST_LINGERING));
    // 其余任何一条的对端关闭时，数量减一。
    served.peers.pop();
    served.settles_at(kept(MOST_LINGERING - 1));
}

#[test]
fn the_peer_closing_is_reported_once_and_the_connection_is_gone() {
    let mut pair = Pair::new();
    let (at_server, at_client) = pair.connected();

    pair.server.request(Request::Close { conn: at_server });
    let closed = pair.until(|notice| match notice {
        From::Client(Notice::Closed { conn }) => Some(conn),
        other => panic!("只应当报告关闭：{other:?}"),
    });

    assert_eq!(closed, at_client);
    // 再向已关闭的连接要求关闭、发送，均不产生任何报告。
    pair.client.request(Request::Close { conn: at_client });
    pair.send_from_client(at_client, Bytes::from_static(b"late"));
    pair.quiet_for(Duration::from_millis(100));
}

#[test]
fn connecting_to_a_port_nobody_listens_on_fails() {
    let mut pair = Pair::new();
    pair.client.request(Request::Connect {
        request: ConnectRequest(3),
        to: local(pair.port),
    });

    let failed = pair.until(|notice| match notice {
        From::Client(Notice::ConnectFailed { request }) => Some(request),
        other => panic!("只应当报告连接失败：{other:?}"),
    });

    assert_eq!(failed, ConnectRequest(3));
}

#[test]
fn a_port_no_longer_listened_on_refuses_connections() {
    let mut pair = Pair::new();
    let _ = pair.connected();
    pair.server.request(Request::Unlisten { port: pair.port });

    pair.client.request(Request::Connect {
        request: ConnectRequest(4),
        to: local(pair.port),
    });
    let failed = pair.until(|notice| match notice {
        From::Client(Notice::ConnectFailed { request }) => Some(request),
        other => panic!("只应当报告连接失败：{other:?}"),
    });

    assert_eq!(failed, ConnectRequest(4));
}

#[test]
fn each_connection_gets_its_own_number_and_its_own_bytes() {
    let mut pair = Pair::new();
    let (first, _) = pair.connected();
    pair.client.request(Request::Connect {
        request: ConnectRequest(8),
        to: local(pair.port),
    });
    let (mut second, mut joined) = (None, None);
    pair.until(|notice| {
        match notice {
            From::Server(Notice::Accepted { conn, .. }) => second = Some(conn),
            From::Client(Notice::Connected { conn, .. }) => joined = Some(conn),
            other => panic!("建立连接期间不应当有其他报告：{other:?}"),
        }
        second.zip(joined)
    });
    let (second, joined) = (second.expect("已接受"), joined.expect("已建立"));
    assert_ne!(first, second);

    pair.send_from_client(joined, Bytes::from_static(b"second"));
    let (received, _) = pair.server_reads(second, 6);

    assert_eq!(received, b"second");
}

#[test]
fn a_port_for_an_optional_service_only_notes_a_port_it_could_not_listen_on() {
    let taken = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
    let port = taken.local_addr().expect("有地址").port();
    let reactor = Reactor::new().expect("可以创建反应器");
    let mut streams = reactor.streams().expect("可以创建端口").optional();
    assert!(streams.refused().is_empty());

    streams.request(Request::Listen { port });

    // 没有 panic：原因记下供查询，该端口上此后没有连接，其余端口正常监听。
    let [(refused, error)] = streams.refused() else {
        panic!("应当记下一个未能监听的端口");
    };
    assert_eq!(*refused, port);
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    assert_eq!(streams.census().listeners, 0);
    assert_eq!(streams.poll(), None);
    let free = free_port();
    streams.request(Request::Listen { port: free });
    assert_eq!(streams.census().listeners, 1);
    assert_eq!(streams.refused().len(), 1);
}

#[test]
#[should_panic(expected = "无法监听端口")]
fn listening_on_a_port_already_taken_is_reported() {
    let taken = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
    let port = taken.local_addr().expect("有地址").port();
    let reactor = Reactor::new().expect("可以创建反应器");
    let mut streams = reactor.streams().expect("可以创建端口");

    streams.request(Request::Listen { port });
}

#[test]
fn the_clock_does_not_go_back_and_a_wait_ends_at_its_deadline() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let before = reactor.now();

    reactor.wait(Some(before + Duration::from_millis(60)));
    let after = reactor.now();

    assert!(
        after >= before + Duration::from_millis(60),
        "等待不早于期限结束"
    );
    assert!(after < before + PATIENCE, "等待到期限即结束");
    // 期限已过时不等待。
    reactor.wait(Some(before));
    assert!(reactor.now() < after + PATIENCE);
}

#[test]
fn a_wait_without_a_deadline_ends_when_a_socket_has_something() {
    let reactor = Reactor::new().expect("可以创建反应器");
    let mut streams = reactor.streams().expect("可以创建端口");
    let mut reactor = reactor;
    let port = free_port();
    streams.request(Request::Listen { port });
    assert!(streams.poll().is_none());
    let caller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        TcpStream::connect(local(port)).expect("可以连接")
    });

    reactor.wait(None);

    assert!(matches!(streams.poll(), Some(Notice::Accepted { .. })));
    drop(caller.join());
}

/// 对端在尚有未读取的数据时关闭套接字：连接被复位。返回之前先让复位到达本端。
fn reset_by_peer(served: &mut Served, conn: ConnId, unread: usize) {
    let mut data = Some(pattern(unread));
    let mut supply = |lane: ConnId, _: usize, out: &mut Segments| {
        if lane == conn {
            out.extend(data.take());
        }
    };
    assert!(served.streams.pull(&mut supply));
    thread::sleep(Duration::from_millis(100));
    served.peers.remove(0);
    thread::sleep(Duration::from_millis(100));
}

#[test]
fn a_connection_reset_while_sending_takes_no_more_data_and_is_reported_closed() {
    let mut served = Served::new();
    let conn = served.joined();
    reset_by_peer(&mut served, conn, 1024);

    // 复位之后交出的数据无法发送，予以丢弃；该连接留待读取时报告关闭，且只报告一次。
    let mut supply = |_: ConnId, _: usize, out: &mut Segments| {
        out.push(Bytes::from_static(b"into the void"));
    };
    served.streams.pull(&mut supply);

    let closed = served.next(|notice| match notice {
        Notice::Closed { conn } => Some(conn),
        other => panic!("只应当报告关闭：{other:?}"),
    });
    assert_eq!(closed, conn);
    assert_eq!(served.streams.census().open, 0);
    let mut unasked = |lane: ConnId, _: usize, _: &mut Segments| {
        panic!("已报告关闭的连接 {lane:?} 不应当再被索取数据");
    };
    assert!(!served.streams.pull(&mut unasked));
    assert!(served.streams.poll().is_none());
}

#[test]
fn a_connection_reset_before_it_is_closed_is_not_kept_waiting_for_its_peer() {
    let mut served = Served::new();
    let conn = served.joined();
    reset_by_peer(&mut served, conn, 1024);

    served.streams.request(Request::Close { conn });

    let census = served.streams.census();
    assert_eq!((census.open, census.lingering), (0, 0));
}

#[test]
fn a_closed_connection_still_sending_is_dropped_when_its_peer_resets_it() {
    let mut served = Served::new();
    let conn = served.joined();
    // 对端不读取：数据超出系统肯接收的数量，余下的留在端口内。
    let mut data = Some(pattern(32 * 1024 * 1024));
    let mut supply = |_: ConnId, _: usize, out: &mut Segments| out.extend(data.take());
    assert!(served.streams.pull(&mut supply));
    served.streams.request(Request::Close { conn });
    assert_eq!(served.streams.census().lingering, 1);

    thread::sleep(Duration::from_millis(100));
    served.peers.remove(0);
    thread::sleep(Duration::from_millis(100));
    let mut nothing = |_: ConnId, _: usize, _: &mut Segments| {};
    served.streams.pull(&mut nothing);

    assert_eq!(served.streams.census().lingering, 0);
    assert!(
        served.streams.poll().is_none(),
        "已要求关闭的连接不再有报告"
    );
}

#[test]
fn connecting_to_an_address_that_cannot_be_reached_at_all_fails() {
    let mut pair = Pair::new();
    // 广播地址无法建立字节流的连接，系统立即拒绝。
    pair.client.request(Request::Connect {
        request: ConnectRequest(5),
        to: SocketAddr::new(Ipv4Addr::BROADCAST.into(), 9),
    });

    let failed = pair.until(|notice| match notice {
        From::Client(Notice::ConnectFailed { request }) => Some(request),
        other => panic!("只应当报告连接失败：{other:?}"),
    });

    assert_eq!(failed, ConnectRequest(5));
}

#[test]
fn a_peer_that_does_not_read_stops_the_port_asking_for_data_after_a_bounded_amount() {
    let mut served = Served::new();
    let conn = served.joined();
    // 状态机始终有数据可交：每次被索取时交出上限所容许的全部。
    let mut taken = 0;
    let mut supply = |lane: ConnId, budget: usize, out: &mut Segments| {
        assert_eq!(lane, conn);
        taken += budget;
        out.push(pattern(budget));
    };

    // 对端不读取：操作系统不再接收之后，端口不再索取。
    let mut idle_since = served.reactor.now();
    while served.reactor.now() < idle_since + Duration::from_millis(300) {
        if served.streams.pull(&mut supply) {
            idle_since = served.reactor.now();
        } else {
            let soon = served.reactor.now() + Duration::from_millis(20);
            served.reactor.wait(Some(soon));
        }
    }

    assert!(
        taken <= MOST_TAKEN_UNREAD,
        "对端不读取时端口仍索取了 {taken} 字节"
    );
}

impl Served {
    /// 等待一段时间，使对端此前的连接、数据与关闭均已到达本机；其间不询问端口。
    fn lets_arrive(&mut self) {
        let soon = self.reactor.now() + Duration::from_millis(100);
        while self.reactor.now() < soon {
            self.reactor.wait(Some(soon));
        }
    }

    /// 端口在一段时间之内没有任何报告。
    fn reports_nothing(&mut self) {
        let until = self.reactor.now() + Duration::from_millis(100);
        while self.reactor.now() < until {
            assert_eq!(self.streams.poll(), None);
            self.reactor.wait(Some(until));
        }
    }
}

#[test]
fn reports_already_gathered_for_a_connection_are_dropped_when_it_is_closed() {
    // 连接建立的报告交付时，该连接上已到达的数据、对端的关闭已在端口内等待交付。
    for leaves in [false, true] {
        let mut served = Served::new();
        let mut peer = TcpStream::connect(local(served.port)).expect("可以连接");
        std::io::Write::write_all(&mut peer, b"too early").expect("可以写入");
        let other = TcpStream::connect(local(served.port)).expect("可以连接");
        if leaves {
            drop(other);
        }
        served.lets_arrive();
        let mut accepted = Vec::new();
        for _ in 0..2 {
            match served.streams.poll() {
                Some(Notice::Accepted { conn, .. }) => accepted.push(conn),
                other => panic!("两条连接的建立应当先报告：{other:?}"),
            }
        }

        for conn in accepted {
            served.streams.request(Request::Close { conn });
        }

        served.reports_nothing();
        drop(peer);
    }
}

#[test]
fn connections_accepted_but_not_yet_reported_are_dropped_when_their_port_is_no_longer_listened_on()
{
    let mut served = Served::new();
    let _first = TcpStream::connect(local(served.port)).expect("可以连接");
    let mut second = TcpStream::connect(local(served.port)).expect("可以连接");
    std::io::Write::write_all(&mut second, b"never reported").expect("可以写入");
    served.lets_arrive();
    let Some(Notice::Accepted { conn, .. }) = served.streams.poll() else {
        panic!("第一条连接的建立应当先报告");
    };

    served
        .streams
        .request(Request::Unlisten { port: served.port });

    // 已报告的连接不受影响；尚未报告的一条不再报告，端口也不保留它，对端得知连接已结束。
    served.reports_nothing();
    assert_eq!(
        served.streams.census(),
        Census {
            open: 1,
            ..Census::default()
        }
    );
    second
        .set_read_timeout(Some(PATIENCE))
        .expect("可以设定时限");
    let mut rest = Vec::new();
    let ended = std::io::Read::read_to_end(&mut second, &mut rest);
    assert!(matches!(ended, Ok(0) | Err(_)), "{ended:?}");
    served.streams.request(Request::Close { conn });
}

#[test]
fn many_small_segments_handed_over_at_once_arrive_whole_and_in_order() {
    let mut pair = Pair::new();
    let (at_server, at_client) = pair.connected();
    // 一次交出的段数多于一次交给操作系统的段数。
    let sent = pattern(100 * 7);
    let mut parts = Some(sent.clone());
    let mut supply = |lane: ConnId, _: usize, out: &mut Segments| {
        assert_eq!(lane, at_client);
        let mut rest = parts.take().unwrap_or_default();
        while !rest.is_empty() {
            out.push(rest.split_to(7));
        }
    };
    assert!(pair.client.pull(&mut supply));

    let (received, closed) = pair.server_reads(at_server, sent.len());

    assert!(!closed);
    assert_eq!(received, sent);
}
