//! 反应器交给外部端口的能力：时钟与反应器一致；登记的套接字有动静时等待结束；
//! 要求的时刻到达时等待结束，该要求只对下一次等待有效。其他线程经反应器给出的句柄结束等待。

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use adapters_linux::Reactor;
use box_ports::Reactor as _;

/// 等待不应超过的时长：超过即说明等待没有被唤醒。
const PATIENCE: Duration = Duration::from_secs(5);

#[test]
fn the_clock_of_the_outlet_is_that_of_the_reactor() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let outlet = reactor.outlet().expect("可以取得");

    let before = reactor.now();
    let between = outlet.now();
    let after = reactor.now();

    assert!(before <= between && between <= after);
}

#[test]
fn a_watched_socket_ends_a_wait_when_it_has_something() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let outlet = reactor.outlet().expect("可以取得");
    let (ours, mut theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    ours.set_nonblocking(true).expect("可以改为不阻塞");
    outlet.watch(ours.as_fd()).expect("可以登记");
    // 刚登记的套接字可写，等待因此结束一次；此后没有动静时等到期限。
    let start = reactor.now();
    reactor.wait(Some(start + PATIENCE));
    assert!(reactor.now() < start + PATIENCE);
    let quiet = reactor.now();
    reactor.wait(Some(quiet + Duration::from_millis(60)));
    assert!(reactor.now() >= quiet + Duration::from_millis(60));

    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        theirs.write_all(b"x").expect("可以写入");
        theirs
    });
    let before = reactor.now();
    reactor.wait(None);

    assert!(reactor.now() < before + PATIENCE, "对端写入时等待结束");
    drop(writer.join());
}

#[test]
fn a_time_asked_for_ends_the_next_wait_and_only_that_one() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let outlet = reactor.outlet().expect("可以取得");
    let before = reactor.now();

    outlet.recall(before + Duration::from_millis(60));
    reactor.wait(Some(before + PATIENCE));

    let after = reactor.now();
    assert!(
        after >= before + Duration::from_millis(60),
        "不早于要求的时刻"
    );
    assert!(after < before + PATIENCE, "到要求的时刻即结束");
    // 该要求只对紧接着的一次等待有效。
    reactor.wait(Some(after + Duration::from_millis(80)));
    assert!(reactor.now() >= after + Duration::from_millis(80));
    // 几个要求之中取最早的一个。
    let now = reactor.now();
    outlet.recall(now + PATIENCE);
    outlet.recall(now + Duration::from_millis(50));
    outlet.recall(now + PATIENCE);
    reactor.wait(None);
    assert!(reactor.now() < now + PATIENCE);
}

#[test]
fn another_thread_ends_a_wait_through_the_waker() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let waker = reactor.waker();
    let (started, waiting) = mpsc::channel();

    let rouser = thread::spawn(move || {
        waiting.recv().expect("等待即将开始");
        waker.wake();
    });
    let before = reactor.now();
    started.send(()).expect("线程正在等待");
    reactor.wait(Some(before + PATIENCE));

    assert!(reactor.now() < before + PATIENCE, "被唤醒时等待结束");
    rouser.join().expect("线程正常结束");
}

#[test]
fn a_wake_before_the_wait_ends_the_next_wait_and_only_that_one() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    reactor.waker().wake();

    let before = reactor.now();
    reactor.wait(Some(before + PATIENCE));
    assert!(
        reactor.now() < before + PATIENCE,
        "此前的唤醒使等待随即结束"
    );

    let quiet = reactor.now();
    reactor.wait(Some(quiet + Duration::from_millis(60)));
    assert!(reactor.now() >= quiet + Duration::from_millis(60));
}
