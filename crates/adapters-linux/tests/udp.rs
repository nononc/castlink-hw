//! 以真实的套接字在本机核对数据报端口：收发、包的边界、各端口轮流交付、解除绑定、无法发出时丢弃、多播，
//! 以及几个端口对象绑定同一个本地端口。

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::thread;
use std::time::Duration;

use adapters_linux::{Reactor, Udp};
use box_ports::{Port, Reactor as _};
use box_types::datagram::{Notice, Request, MAX_PAYLOAD};
use box_types::Segments;
use bytes::Bytes;

/// 等待一项结果的最长时间。
const PATIENCE: Duration = Duration::from_secs(30);

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

/// 标准库的一个套接字，绑定在一个此刻空闲的端口上，充当对端。
fn peer() -> (UdpSocket, u16) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("可以设定时限");
    let port = socket.local_addr().expect("有地址").port();
    (socket, port)
}

/// 一个此刻空闲的端口。
fn free_port() -> u16 {
    peer().1
}

fn pattern(len: usize) -> Bytes {
    (0..len).map(|at| (at % 251) as u8).collect()
}

/// 一个数据报端口与它的反应器。
struct Bound {
    reactor: Reactor,
    datagrams: Udp,
}

impl Bound {
    fn new() -> Bound {
        let reactor = Reactor::new().expect("可以创建反应器");
        let datagrams = reactor.datagrams();
        Bound { reactor, datagrams }
    }

    /// 在一个此刻空闲的端口上开始收发，返回该端口。
    fn bind(&mut self) -> u16 {
        let port = free_port();
        self.datagrams.request(Request::Bind { port });
        port
    }

    fn send(&mut self, port: u16, to: u16, payload: Bytes) {
        let to = local(to);
        self.datagrams.request(Request::Send { port, to, payload });
    }

    /// 取出下一个到达的数据报，没有时等待：所在的端口、来源的端口、载荷。
    fn next(&mut self) -> (u16, u16, Vec<u8>) {
        next(&mut self.reactor, &mut self.datagrams)
    }

    /// 一段时间之内没有任何数据报到达。
    fn quiet_for(&mut self, span: Duration) {
        quiet_for(&mut self.reactor, &mut self.datagrams, span);
    }
}

/// 取出 `datagrams` 上下一个到达的数据报，没有时等待：所在的端口、来源的端口、载荷。
fn next(reactor: &mut Reactor, datagrams: &mut Udp) -> (u16, u16, Vec<u8>) {
    let deadline = reactor.now() + PATIENCE;
    while reactor.now() < deadline {
        if let Some(Notice::Received {
            port,
            from,
            payload,
        }) = datagrams.poll()
        {
            assert_eq!(from.ip(), local(0).ip());
            return (port, from.port(), payload.to_vec());
        }
        let soon = reactor.now() + Duration::from_millis(20);
        reactor.wait(Some(soon));
    }
    panic!("等待的数据报在时限内没有到达");
}

/// 一段时间之内 `datagrams` 上没有任何数据报到达。
fn quiet_for(reactor: &mut Reactor, datagrams: &mut Udp, span: Duration) {
    let deadline = reactor.now() + span;
    while reactor.now() < deadline {
        assert!(datagrams.poll().is_none());
        reactor.wait(Some(deadline));
    }
}

/// 同一个反应器的两个端口对象，绑定在同一个本地端口上。
struct Sharing {
    reactor: Reactor,
    one: Udp,
    other: Udp,
    port: u16,
}

impl Sharing {
    fn new() -> Sharing {
        let reactor = Reactor::new().expect("可以创建反应器");
        let (mut one, mut other) = (reactor.datagrams(), reactor.datagrams());
        let port = free_port();
        one.request(Request::Bind { port });
        other.request(Request::Bind { port });
        Sharing {
            reactor,
            one,
            other,
            port,
        }
    }

    /// 该本地端口此刻是否空闲：标准库的套接字可以绑定它。
    fn free(&self) -> bool {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, self.port)).is_ok()
    }
}

#[test]
fn a_datagram_sent_from_one_port_arrives_at_another_with_where_it_came_from() {
    let mut bound = Bound::new();
    let (here, there) = (bound.bind(), bound.bind());
    assert_eq!(bound.datagrams.bound(), 2);

    bound.send(here, there, Bytes::from_static(b"over"));
    assert_eq!(bound.next(), (there, here, b"over".to_vec()));
    bound.send(there, here, Bytes::from_static(b"and back"));
    assert_eq!(bound.next(), (here, there, b"and back".to_vec()));

    // 数据报不排队等待发出：没有可拉取的通道。
    let mut unasked = |lane: Infallible, _: usize, _: &mut Segments| match lane {};
    assert!(!bound.datagrams.pull(&mut unasked));
}

#[test]
fn each_datagram_arrives_whole_and_apart_from_the_others() {
    let mut bound = Bound::new();
    let (here, there) = (bound.bind(), bound.bind());
    let sizes = [1, 1_400, 60_000, 0, MAX_PAYLOAD];

    for size in sizes {
        bound.send(here, there, pattern(size));
        let (port, from, payload) = bound.next();
        assert_eq!((port, from), (there, here));
        assert!(payload == pattern(size), "{size} 字节的数据报应当原样到达");
    }
}

#[test]
fn ports_with_datagrams_waiting_are_served_in_turn() {
    let mut bound = Bound::new();
    let (first, second) = (bound.bind(), bound.bind());
    let (lower, higher) = (first.min(second), first.max(second));
    let (sender, from) = peer();
    for round in 0..3u8 {
        sender.send_to(&[round], local(lower)).expect("可以发出");
        sender.send_to(&[round], local(higher)).expect("可以发出");
    }
    // 六个数据报均已到达套接字之后再取。
    thread::sleep(Duration::from_millis(100));

    let order: Vec<(u16, u16, Vec<u8>)> = (0..6).map(|_| bound.next()).collect();

    let expected: Vec<(u16, u16, Vec<u8>)> = (0..3u8)
        .flat_map(|round| [(lower, from, vec![round]), (higher, from, vec![round])])
        .collect();
    assert_eq!(order, expected);
}

#[test]
fn after_unbinding_nothing_arrives_on_the_port_and_nothing_is_sent_from_it() {
    let mut bound = Bound::new();
    let (kept, dropped) = (bound.bind(), bound.bind());
    let (peer, peer_port) = peer();

    bound.datagrams.request(Request::Unbind { port: dropped });
    assert_eq!(bound.datagrams.bound(), 1);

    peer.send_to(b"to nobody", local(dropped))
        .expect("可以发出");
    bound.quiet_for(Duration::from_millis(100));
    bound.send(dropped, peer_port, Bytes::from_static(b"from nobody"));
    let mut buffer = [0u8; 16];
    assert!(
        peer.recv_from(&mut buffer).is_err(),
        "未绑定的端口不应当发出数据报"
    );
    // 仍然绑定的端口不受影响。
    bound.send(kept, peer_port, Bytes::from_static(b"kept"));
    let (len, from) = peer.recv_from(&mut buffer).expect("应当收到");
    assert_eq!((&buffer[..len], from), (&b"kept"[..], local(kept)));
}

#[test]
fn a_datagram_that_cannot_be_sent_is_dropped_and_the_port_goes_on() {
    let mut bound = Bound::new();
    let (here, there) = (bound.bind(), bound.bind());

    // 没有允许广播的套接字无法向广播地址发送。
    let to = SocketAddr::new(Ipv4Addr::BROADCAST.into(), 9);
    let payload = Bytes::from_static(b"lost");
    bound.datagrams.request(Request::Send {
        port: here,
        to,
        payload,
    });
    bound.quiet_for(Duration::from_millis(50));

    bound.send(here, there, Bytes::from_static(b"still working"));
    assert_eq!(bound.next(), (there, here, b"still working".to_vec()));
}

#[test]
#[should_panic(expected = "无法绑定端口")]
fn binding_a_port_already_taken_is_reported() {
    let mut bound = Bound::new();
    let port = bound.bind();

    bound.datagrams.request(Request::Bind { port });
}

#[test]
fn a_wait_without_a_deadline_ends_when_a_datagram_arrives() {
    let mut bound = Bound::new();
    let port = bound.bind();
    let (peer, from) = peer();
    let sending = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        peer.send_to(b"wake", local(port)).expect("可以发出");
    });

    bound.reactor.wait(None);

    assert_eq!(bound.next(), (port, from, b"wake".to_vec()));
    sending.join().expect("发送的线程正常结束");
}

#[test]
fn a_port_that_joined_a_group_receives_what_is_sent_to_the_group_its_own_datagrams_included() {
    let mut bound = Bound::new();
    let port = bound.bind();
    // 管理范围内的多播地址，不会与链路本地的多播协议相混。
    let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 9));
    let to = SocketAddr::new(group, port);
    let send = |bound: &mut Bound, payload: &'static [u8]| {
        let payload = Bytes::from_static(payload);
        bound.datagrams.request(Request::Send { port, to, payload });
    };

    // 加入之前，发往该组的数据报不在该端口上到达。
    send(&mut bound, b"before");
    bound.quiet_for(Duration::from_millis(200));

    bound.datagrams.request(Request::Join { port, group });
    send(&mut bound, b"after");

    let deadline = bound.reactor.now() + PATIENCE;
    let received = loop {
        assert!(bound.reactor.now() < deadline, "发往多播组的数据报没有到达");
        if let Some(notice) = bound.datagrams.poll() {
            break notice;
        }
        let soon = bound.reactor.now() + Duration::from_millis(20);
        bound.reactor.wait(Some(soon));
    };
    // 来源是本机发出该数据报的接口地址与端口。
    let Notice::Received {
        port: at,
        from,
        payload,
    } = received;
    assert_eq!((at, from.port(), &payload[..]), (port, port, &b"after"[..]));
    assert!(!from.ip().is_multicast() && !from.ip().is_unspecified());
}

#[test]
#[should_panic(expected = "无法在端口")]
fn a_group_that_cannot_be_joined_ends_the_run() {
    let mut bound = Bound::new();
    let port = bound.bind();

    // 不是多播地址：操作系统拒绝加入。
    let group = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    bound.datagrams.request(Request::Join { port, group });
}

#[test]
fn port_objects_bound_to_the_same_local_port_each_get_every_datagram_and_each_may_send() {
    let mut sharing = Sharing::new();
    let port = sharing.port;
    assert_eq!((sharing.one.bound(), sharing.other.bound()), (1, 1));
    let (peer, from) = peer();

    for payload in [&b"first"[..], &b"second"[..]] {
        peer.send_to(payload, local(port)).expect("可以发出");
        let got = (port, from, payload.to_vec());
        assert_eq!(next(&mut sharing.reactor, &mut sharing.one), got);
        assert_eq!(next(&mut sharing.reactor, &mut sharing.other), got);
    }

    // 二者均可从该端口发出。
    let mut buffer = [0u8; 16];
    for (sender, payload) in [(&mut sharing.one, b"one"), (&mut sharing.other, b"two")] {
        let to = local(from);
        let payload = Bytes::from_static(payload);
        sender.request(Request::Send { port, to, payload });
        let (len, source) = peer.recv_from(&mut buffer).expect("应当收到");
        assert_eq!((len, source), (3, local(port)));
    }
}

#[test]
fn the_local_port_is_kept_until_the_last_port_object_unbinds_it() {
    let mut sharing = Sharing::new();
    let port = sharing.port;
    let (peer, from) = peer();

    sharing.one.request(Request::Unbind { port });
    assert_eq!((sharing.one.bound(), sharing.other.bound()), (0, 1));
    assert!(!sharing.free());

    // 解除绑定的一方不再收到，也不再从该端口发出；另一方不受影响。
    peer.send_to(b"still", local(port)).expect("可以发出");
    let got = (port, from, b"still".to_vec());
    assert_eq!(next(&mut sharing.reactor, &mut sharing.other), got);
    quiet_for(
        &mut sharing.reactor,
        &mut sharing.one,
        Duration::from_millis(100),
    );
    let payload = Bytes::from_static(b"from nobody");
    let to = local(from);
    sharing.one.request(Request::Send { port, to, payload });
    let mut buffer = [0u8; 16];
    assert!(peer.recv_from(&mut buffer).is_err());
    // 没有绑定的一方加入多播组、再次解除绑定，均不起作用：发往该组的数据报不在该端口上到达。
    let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 11));
    sharing.one.request(Request::Join { port, group });
    sharing.one.request(Request::Unbind { port });
    assert!(!sharing.free());
    let to = SocketAddr::new(group, port);
    let payload = Bytes::from_static(b"to the group");
    sharing.other.request(Request::Send { port, to, payload });
    quiet_for(
        &mut sharing.reactor,
        &mut sharing.other,
        Duration::from_millis(200),
    );

    sharing.other.request(Request::Unbind { port });
    assert!(sharing.free());
    // 没有任何一方绑定的端口上，解除绑定不起作用。
    sharing.other.request(Request::Unbind { port });
}

#[test]
fn a_port_object_that_is_dropped_gives_up_what_it_bound() {
    let mut sharing = Sharing::new();
    let port = sharing.port;
    let (peer, from) = peer();

    drop(sharing.one);
    assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_err());
    peer.send_to(b"still", local(port)).expect("可以发出");
    let got = (port, from, b"still".to_vec());
    assert_eq!(next(&mut sharing.reactor, &mut sharing.other), got);

    drop(sharing.other);
    assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
}

#[test]
fn a_group_is_joined_once_for_the_local_port_and_reaches_every_port_object_bound_to_it() {
    let mut sharing = Sharing::new();
    let port = sharing.port;
    let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 10));

    // 二者先后加入同一个多播组：该端口只加入一次。
    sharing.one.request(Request::Join { port, group });
    sharing.other.request(Request::Join { port, group });
    let to = SocketAddr::new(group, port);
    let payload = Bytes::from_static(b"to all");
    sharing.one.request(Request::Send { port, to, payload });

    for datagrams in [&mut sharing.one, &mut sharing.other] {
        let deadline = sharing.reactor.now() + PATIENCE;
        let received = loop {
            assert!(
                sharing.reactor.now() < deadline,
                "发往多播组的数据报没有到达"
            );
            if let Some(Notice::Received { payload, .. }) = datagrams.poll() {
                break payload;
            }
            let soon = sharing.reactor.now() + Duration::from_millis(20);
            sharing.reactor.wait(Some(soon));
        };
        assert_eq!(&received[..], b"to all");
    }
}

#[test]
#[should_panic(expected = "无法绑定端口")]
fn binding_a_port_taken_by_another_program_is_reported() {
    let mut bound = Bound::new();
    let (_taken, port) = peer();

    bound.datagrams.request(Request::Bind { port });
}

/// 本机通往其他主机时所用的地址。
#[cfg(native)]
fn local_address() -> Ipv4Addr {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
    // 只为得知所用的本机地址：不发出任何数据报。
    probe
        .connect((Ipv4Addr::new(192, 0, 2, 1), 9))
        .expect("有路由");
    match probe.local_addr().expect("有地址").ip() {
        IpAddr::V4(address) => address,
        IpAddr::V6(address) => panic!("应当是 IPv4 地址：{address}"),
    }
}

/// 指定多播所经的接口须设定套接字的一项选项，模拟的目标平台不提供该选项：该用例只在本机运行。
#[cfg(native)]
#[test]
fn with_an_interface_named_groups_are_joined_and_reached_through_it() {
    // 通往其他主机的接口，以及回环接口：后者不是操作系统按路由选取的接口，
    // 多播组须经它加入，发往该组的数据报才会回到本端口。
    for (nth, interface) in [local_address(), Ipv4Addr::LOCALHOST]
        .into_iter()
        .enumerate()
    {
        let mut bound = Bound::new();
        bound.reactor.multicast_via(interface);
        let port = bound.bind();
        let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 20 + nth as u8));
        bound.datagrams.request(Request::Join { port, group });

        let to = SocketAddr::new(group, port);
        let payload = Bytes::from_static(b"via the named one");
        bound.datagrams.request(Request::Send { port, to, payload });

        let deadline = bound.reactor.now() + PATIENCE;
        let received = loop {
            assert!(
                bound.reactor.now() < deadline,
                "经 {interface} 发往多播组的数据报没有到达"
            );
            if let Some(notice) = bound.datagrams.poll() {
                break notice;
            }
            let soon = bound.reactor.now() + Duration::from_millis(20);
            bound.reactor.wait(Some(soon));
        };
        // 来源是指定的本机地址。
        let Notice::Received { from, payload, .. } = received;
        assert_eq!(
            (from.ip(), &payload[..]),
            (IpAddr::V4(interface), &b"via the named one"[..])
        );
    }
}

#[test]
#[should_panic(expected = "无法在端口")]
fn an_address_that_is_not_one_of_this_machine_cannot_carry_multicast() {
    let mut bound = Bound::new();
    // 文档用途的地址：不属于本机的任何接口。
    bound.reactor.multicast_via(Ipv4Addr::new(192, 0, 2, 77));
    let port = bound.bind();

    let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 14));
    bound.datagrams.request(Request::Join { port, group });
}
