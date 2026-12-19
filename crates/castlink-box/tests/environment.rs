//! 蓝牙的各个端口所处的环境：与总线的连接、`bluetoothd` 交来的套接字有动静时，反应器的等待随即结束；
//! 交来的套接字不阻塞；时刻取自反应器；端口要求的时刻到达时等待结束。

use std::io::{ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use adapters_linux::Reactor;
use ble_bluez::{bonding, channel};
use box_ports::Reactor as _;
use castlink_box::bluetooth::SystemBus;

/// 没有动静时等待的时长。
const IDLE: Duration = Duration::from_millis(300);
/// 有动静时等待至多持续的时长：远短于给出的时限。
const PROMPT: Duration = Duration::from_secs(2);
/// 等待的时限。
const LIMIT: Duration = Duration::from_secs(6);

/// 等待至多 `limit`，给出实际等待的时长。
fn waited(reactor: &mut Reactor, limit: Duration) -> Duration {
    let (began, deadline) = (Instant::now(), reactor.now() + limit);
    reactor.wait(Some(deadline));
    began.elapsed()
}

/// 取尽此刻已有的动静：套接字登记时即报告一次可写。此后没有动静时，等待持续到时限。
fn settle(reactor: &mut Reactor) {
    waited(reactor, IDLE);
    assert!(waited(reactor, IDLE) >= IDLE - Duration::from_millis(50));
}

#[test]
fn the_wait_ends_when_the_bus_or_a_socket_handed_over_has_something_or_the_time_asked_for_comes() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let socket = scratch.join("environment-bus");
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).expect("可以在该处监听");
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let outlet = || reactor.outlet().expect("可以取得");
    let mut channels = SystemBus::new(outlet(), &socket);
    let mut pairing = SystemBus::new(outlet(), &socket);

    // 两个端口各自与总线建立的连接：总线发来字节时等待随即结束。
    let first = channel::Host::connect(&mut channels).expect("可以连接");
    let (mut to_first, _) = listener.accept().expect("连接已建立");
    let second = bonding::Host::connect(&mut pairing).expect("可以连接");
    let (mut to_second, _) = listener.accept().expect("连接已建立");
    for peer in [&mut to_first, &mut to_second] {
        settle(&mut reactor);
        peer.write_all(b"x").expect("可以写入");
        assert!(waited(&mut reactor, LIMIT) < PROMPT);
    }
    drop((first, second));

    // `bluetoothd` 交来的套接字：不阻塞，对端发来字节时等待随即结束。
    let (ours, mut theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let patience = Some(Duration::from_secs(1));
    ours.set_read_timeout(patience).expect("可以设定");
    let handed = OwnedFd::from(ours);
    let mut adopted = channel::Host::adopt(&mut channels, handed).expect("可以接手");
    let began = Instant::now();
    let nothing = adopted.read(&mut [0; 1]).expect_err("没有字节可读");
    assert_eq!(nothing.kind(), ErrorKind::WouldBlock);
    assert!(began.elapsed() < Duration::from_millis(500), "读取不应等待");
    settle(&mut reactor);
    theirs.write_all(b"y").expect("可以写入");
    assert!(waited(&mut reactor, LIMIT) < PROMPT);
    assert_eq!(adopted.read(&mut [0; 1]).expect("字节已到达"), 1);

    // 时刻与反应器一致；端口要求的时刻到达时等待结束。
    let before = reactor.now();
    let (seen_by_channel, seen_by_pairing) = (
        channel::Host::now(&mut channels),
        bonding::Host::now(&mut pairing),
    );
    let after = reactor.now();
    assert!(before <= seen_by_channel && seen_by_channel <= seen_by_pairing);
    assert!(seen_by_pairing <= after);
    settle(&mut reactor);
    channel::Host::recall(&mut channels, reactor.now() + IDLE);
    let spent = waited(&mut reactor, LIMIT);
    assert!(
        spent >= IDLE - Duration::from_millis(50) && spent < PROMPT,
        "{spent:?}"
    );
    bonding::Host::recall(&mut pairing, reactor.now() + IDLE);
    let spent = waited(&mut reactor, LIMIT);
    assert!(
        spent >= IDLE - Duration::from_millis(50) && spent < PROMPT,
        "{spent:?}"
    );
}
