//! 以真实的套接字在本机回环地址上核对两种端口占用的内存：到达的数据很短、而状态机暂不释放时，
//! 各段数据并不各占一个块；发送不分配内存。

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::Duration;

use adapters_linux::Reactor;
use box_budget::{measure, MeteredAllocator};
use box_ports::{Port, Reactor as _};
use box_types::stream::ConnId;
use box_types::{datagram, stream, Segments};
use bytes::{Bytes, BytesMut};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 等待一项结果的最长时间。
const PATIENCE: Duration = Duration::from_secs(30);
/// 状态机保留的各段数据合计占用的内存的上限：不多于几个块。
const MOST_HELD: usize = 256 * 1024;
/// 连接或数据报的个数。各占一个块时，合计占用的内存是上限的数十倍。
const MANY: usize = 200;

/// 一个此刻空闲的端口。
fn free_port() -> u16 {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    probe.local_addr().expect("有地址").port()
}

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
}

/// 反复询问，没有报告时等待，直到取得 `want` 项。
fn gather<T>(reactor: &mut Reactor, want: usize, mut poll: impl FnMut() -> Option<T>) -> Vec<T> {
    let deadline = reactor.now() + PATIENCE;
    let mut got = Vec::with_capacity(want);
    while got.len() < want {
        assert!(reactor.now() < deadline, "等待的结果在时限内没有出现");
        match poll() {
            Some(one) => got.push(one),
            None => {
                let soon = reactor.now() + Duration::from_millis(20);
                reactor.wait(Some(soon));
            }
        }
    }
    got
}

#[test]
fn a_byte_kept_from_each_of_many_connections_does_not_hold_a_block_apiece() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let mut server = reactor.streams().expect("可以创建端口");
    let port = free_port();
    server.request(stream::Request::Listen { port });
    // 各条连接先建立。
    let mut clients = Vec::new();
    for _ in 0..MANY {
        clients.push(TcpStream::connect(local(port)).expect("可以连接"));
        let accepted = gather(&mut reactor, 1, || server.poll());
        assert!(
            matches!(accepted.as_slice(), [stream::Notice::Accepted { .. }]),
            "{accepted:?}"
        );
    }

    // 每条连接送来一个字节，状态机把它们全部保留。
    let (kept, usage) = measure(|| {
        for client in &mut clients {
            client.write_all(b"a").expect("可以写入");
        }
        gather(&mut reactor, MANY, || match server.poll() {
            Some(stream::Notice::Data { bytes, .. }) => Some(bytes),
            Some(other) => panic!("只应当有数据：{other:?}"),
            None => None,
        })
    });

    assert!(kept.iter().all(|bytes: &BytesMut| &bytes[..] == b"a"));
    assert!(
        usage.retained_bytes.unsigned_abs() < MOST_HELD,
        "保留 {MANY} 个字节占用了 {} 字节",
        usage.retained_bytes
    );
}

#[test]
fn a_byte_kept_from_each_of_many_datagrams_does_not_hold_a_block_apiece() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let mut receiver = reactor.datagrams();
    let port = free_port();
    receiver.request(datagram::Request::Bind { port });
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");

    // 数据报逐个送来，状态机把它们全部保留。
    let (kept, usage) = measure(|| {
        let mut kept: Vec<BytesMut> = Vec::with_capacity(MANY);
        for _ in 0..MANY {
            sender.send_to(b"a", local(port)).expect("可以发送");
            let received = gather(&mut reactor, 1, || receiver.poll());
            for datagram::Notice::Received { payload, .. } in received {
                kept.push(payload);
            }
        }
        kept
    });

    assert_eq!(kept.len(), MANY);
    assert!(kept.iter().all(|payload| &payload[..] == b"a"));
    assert!(
        usage.retained_bytes.unsigned_abs() < MOST_HELD,
        "保留 {MANY} 个数据报占用了 {} 字节",
        usage.retained_bytes
    );
}

#[test]
fn sending_on_a_connection_that_has_sent_before_allocates_nothing() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let mut server = reactor.streams().expect("可以创建端口");
    let port = free_port();
    server.request(stream::Request::Listen { port });
    let _client = TcpStream::connect(local(port)).expect("可以连接");
    let accepted = gather(&mut reactor, 1, || server.poll());
    assert!(
        matches!(accepted.as_slice(), [stream::Notice::Accepted { .. }]),
        "{accepted:?}"
    );
    // 状态机每次交出两段：协议头与载荷。
    let (head, body) = (Bytes::from_static(b"head"), Bytes::from_static(&[7; 1024]));
    let mut supply = |_: ConnId, _: usize, out: &mut Segments| {
        out.push(head.clone());
        out.push(body.clone());
    };
    // 第一次发送时，存放各段的容器取得它的容量。
    assert!(server.pull(&mut supply));

    let (pulled, usage) = measure(|| server.pull(&mut supply));

    assert!(pulled);
    assert_eq!(usage.allocations, 0);
}
