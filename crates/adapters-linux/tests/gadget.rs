//! 以 FunctionFS 提供的 USB 功能：描述符的内容；主机配置与取消配置时的报告；主机的数据按所属的配置交付；
//! 尚未取走的数据达到上限时不再读取；发往主机的数据逐次传输，各段在一次写入中交出，
//! 长度恰为包长的整数倍时补发空包；控制请求不予支持；
//! 创建时连接总线，被要求时重新连接，不再使用时断开并结束各线程。

use std::fs;
use std::io::{self, IoSlice, Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapters_linux::gadget::{descriptors, strings, Gadget, MOST_HELD};
use adapters_linux::Reactor;
use box_ports::{Port, Reactor as _};
use box_types::usb::{Interface, Notice, Request, ToHost};
use box_types::Segments;
use bytes::{Bytes, BytesMut};

/// 等待不应超过的时长。
const PATIENCE: Duration = Duration::from_secs(5);

fn interface() -> Interface {
    Interface {
        class: 0xff,
        subclass: 0xfe,
        protocol: 2,
        name: "Mux",
    }
}

/// 对一个端点的一次读写。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Io {
    Read(usize),
    Write(Vec<u8>),
}

/// 端点的替身：读取时等待测试给出内容，读写均被记录。
struct Endpoint {
    incoming: Receiver<Vec<u8>>,
    log: Arc<Mutex<Vec<Io>>>,
    /// 每次写入须由测试放行。
    gate: Option<Receiver<()>>,
}

impl Read for Endpoint {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.log
            .lock()
            .expect("未中毒")
            .push(Io::Read(buffer.len()));
        if buffer.is_empty() {
            return Ok(0);
        }
        // 测试不再给出内容时读取出错，如同设备从总线上断开之后。
        let bytes = self.incoming.recv().unwrap_or_default();
        if bytes.is_empty() {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        buffer[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

impl Write for Endpoint {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(gate) = &self.gate {
            let _ = gate.recv();
        }
        self.log
            .lock()
            .expect("未中毒")
            .push(Io::Write(bytes.to_vec()));
        Ok(bytes.len())
    }

    /// 一次写入交出的各段记为一次写入：端点把它们作为一次传输发出。
    fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        let whole: Vec<u8> = parts.iter().flat_map(|part| part.to_vec()).collect();
        self.write(&whole)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 测试一侧持有的一个端点：给出它读到的内容，查看它的读写。
struct Handle {
    feed: Sender<Vec<u8>>,
    log: Arc<Mutex<Vec<Io>>>,
}

impl Handle {
    /// 端点的下一次读取得到 `bytes`。
    fn give(&self, bytes: impl Into<Vec<u8>>) {
        self.feed.send(bytes.into()).expect("线程在运行");
    }

    /// 端点的下一次读取出错。
    fn fail(&self) {
        self.give(Vec::new());
    }

    fn log(&self) -> Vec<Io> {
        self.log.lock().expect("未中毒").clone()
    }

    fn writes(&self) -> Vec<Vec<u8>> {
        let written = |io: Io| match io {
            Io::Write(bytes) => Some(bytes),
            Io::Read(_) => None,
        };
        self.log().into_iter().filter_map(written).collect()
    }
}

fn endpoint(gate: Option<Receiver<()>>) -> (Endpoint, Handle) {
    let (feed, incoming) = mpsc::channel();
    let log = Arc::new(Mutex::new(Vec::new()));
    let endpoint = Endpoint {
        incoming,
        log: Arc::clone(&log),
        gate,
    };
    (endpoint, Handle { feed, log })
}

enum Side {
    Control,
    FromHost,
}

struct Bench {
    reactor: Reactor,
    /// 只在不再使用端口时取走。
    gadget: Option<Gadget>,
    control: Handle,
    to_host: Handle,
    from_host: Handle,
    /// 放行发往主机的一次写入。
    release: SyncSender<()>,
    attachment: PathBuf,
}

fn event(kind: u8, request_type: u8) -> Vec<u8> {
    let mut event = vec![request_type, 0, 0, 0, 0, 0, 0, 0, kind, 0, 0, 0];
    event.truncate(12);
    event
}

const ENABLE: u8 = 2;
const DISABLE: u8 = 3;
const SETUP: u8 = 4;

impl Bench {
    fn new(name: &str) -> Bench {
        let reactor = Reactor::new().expect("可以创建反应器");
        let outlet = reactor.outlet().expect("可以取得");
        let (release, gate) = mpsc::sync_channel(64);
        let (control, control_handle) = endpoint(None);
        let (to_host, to_host_handle) = endpoint(Some(gate));
        let (from_host, from_host_handle) = endpoint(None);
        let attachment = std::env::temp_dir().join(format!("gadget-{name}-{}", std::process::id()));
        let controller = "controller.0".to_string();
        let file = attachment.clone();
        let gadget = Gadget::over(control, to_host, from_host, file, controller, &outlet)
            .expect("可以创建端口");
        Bench {
            reactor,
            gadget: Some(gadget),
            control: control_handle,
            to_host: to_host_handle,
            from_host: from_host_handle,
            release,
            attachment,
        }
    }

    fn gadget(&mut self) -> &mut Gadget {
        self.gadget.as_mut().expect("端口仍在使用")
    }

    /// 不再使用端口：各端点不再给出内容、写入一律放行，如同设备从总线上断开之后；返回时各线程已结束。
    fn close(&mut self) {
        for handle in [&mut self.control, &mut self.from_host] {
            handle.feed = mpsc::channel().0;
        }
        self.release = mpsc::sync_channel(0).0;
        self.gadget = None;
    }

    /// 等到端口给出下一项报告。
    fn next(&mut self) -> Notice {
        let deadline = self.reactor.now() + PATIENCE;
        loop {
            if let Some(notice) = self.gadget().poll() {
                return notice;
            }
            assert!(self.reactor.now() < deadline, "端口在期限之内没有报告");
            self.reactor.wait(Some(deadline));
        }
    }

    /// 端口在一段时间之内没有报告。
    fn quiet(&mut self) {
        let deadline = self.reactor.now() + Duration::from_millis(150);
        while self.reactor.now() < deadline {
            assert_eq!(self.gadget().poll(), None);
            self.reactor.wait(Some(deadline));
        }
    }

    fn enable(&mut self) {
        self.control.give(event(ENABLE, 0));
        assert_eq!(self.next(), Notice::Enabled);
    }

    /// 等到线程对该端点开始第 `count` 次读取：此前读到的内容均已处理。
    fn read_by_thread(&mut self, side: &Side, count: usize) {
        let deadline = self.reactor.now() + PATIENCE;
        let handle = match side {
            Side::Control => &self.control,
            Side::FromHost => &self.from_host,
        };
        while handle
            .log()
            .iter()
            .filter(|io| matches!(io, Io::Read(_)))
            .count()
            < count
        {
            assert!(self.reactor.now() < deadline, "线程在期限之内没有再次读取");
            std::thread::yield_now();
        }
    }

    /// 端口拉取一次，上层依次有 `transfers` 可供发出。返回端口取走的个数。
    fn supply(&mut self, transfers: &[&[u8]]) -> usize {
        let mut left = transfers.iter();
        let mut taken = 0;
        let pulled = self
            .gadget()
            .pull(&mut |_: ToHost, _: usize, out: &mut Segments| {
                if let Some(bytes) = left.next() {
                    out.push(Bytes::copy_from_slice(bytes));
                    taken += 1;
                }
            });
        assert_eq!(pulled, taken > 0);
        taken
    }

    /// 同 [`supply`](Bench::supply)，上层只有一次传输可供发出。返回端口是否取走了它。
    fn offer(&mut self, bytes: &[u8]) -> bool {
        self.supply(&[bytes]) == 1
    }

    /// 等到发往主机的端点上有 `count` 次写入。
    fn written(&mut self, count: usize) -> Vec<Vec<u8>> {
        let deadline = self.reactor.now() + PATIENCE;
        loop {
            let writes = self.to_host.writes();
            if writes.len() >= count {
                return writes;
            }
            assert!(self.reactor.now() < deadline, "期限之内没有写出");
            std::thread::yield_now();
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.close();
        let _ = fs::remove_file(&self.attachment);
    }
}

fn received(bytes: &[u8]) -> Notice {
    Notice::Received(BytesMut::from(bytes))
}

#[test]
fn the_descriptors_give_one_interface_with_a_bulk_pipe_each_way_at_full_and_high_speed() {
    let expected: Vec<u8> = [
        // 格式的标记、总长、所含的速度（全速与高速）、两种速度各三个描述符。
        &[3, 0, 0, 0, 66, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0][..],
        &[9, 4, 0, 0, 2, 0xff, 0xfe, 2, 1],
        &[7, 5, 0x81, 2, 64, 0, 0],
        &[7, 5, 0x02, 2, 64, 0, 0],
        &[9, 4, 0, 0, 2, 0xff, 0xfe, 2, 1],
        &[7, 5, 0x81, 2, 0, 2, 0],
        &[7, 5, 0x02, 2, 0, 2, 0],
    ]
    .concat();

    assert_eq!(descriptors(&interface()), expected);
}

#[test]
fn the_strings_give_the_name_of_the_interface_in_one_language() {
    let expected: Vec<u8> = [
        // 格式的标记、总长、一个字符串、一种语言。
        &[2, 0, 0, 0, 22, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0][..],
        &[0x09, 0x04],
        b"Mux\0",
    ]
    .concat();

    assert_eq!(strings(&interface()), expected);
}

#[test]
fn being_configured_and_unconfigured_by_the_host_is_reported() {
    let mut bench = Bench::new("configured");
    bench.quiet();

    bench.control.give(event(ENABLE, 0));
    assert_eq!(bench.next(), Notice::Enabled);
    bench.control.give(event(DISABLE, 0));
    assert_eq!(bench.next(), Notice::Disabled);
    bench.quiet();
}

#[test]
fn being_unconfigured_and_configured_again_unasked_is_still_reported_as_both() {
    let mut bench = Bench::new("several");
    bench.enable();
    let events = [event(DISABLE, 0), event(ENABLE, 0)].concat();

    bench.control.give(events);
    bench.read_by_thread(&Side::Control, 3);

    assert_eq!(bench.next(), Notice::Disabled);
    assert_eq!(bench.next(), Notice::Enabled);
    bench.quiet();
}

#[test]
fn being_configured_again_without_being_unconfigured_is_reported_as_both() {
    let mut bench = Bench::new("again");
    bench.enable();

    bench.control.give(event(ENABLE, 0));

    assert_eq!(bench.next(), Notice::Disabled);
    assert_eq!(bench.next(), Notice::Enabled);
    bench.quiet();
}

#[test]
fn a_wait_of_the_reactor_ends_when_the_host_configures_the_function_or_sends_something() {
    let mut bench = Bench::new("woken");
    // 登记唤醒用的套接字之后，等待先结束一次。
    bench.quiet();
    let woken = |bench: &mut Bench| {
        let before = bench.reactor.now();
        bench.reactor.wait(Some(before + PATIENCE));
        bench.reactor.now() < before + PATIENCE
    };

    bench.control.give(event(ENABLE, 0));
    assert!(woken(&mut bench), "主机配置功能时等待结束");
    assert_eq!(bench.next(), Notice::Enabled);
    bench.quiet();
    bench.from_host.give(b"data");
    assert!(woken(&mut bench), "主机的数据到达时等待结束");

    assert_eq!(bench.next(), received(b"data"));
}

#[test]
fn what_the_host_sends_is_delivered_in_order_while_configured() {
    let mut bench = Bench::new("delivered");
    bench.enable();

    bench.from_host.give(b"first");
    bench.from_host.give(b"second");

    assert_eq!(bench.next(), received(b"first"));
    assert_eq!(bench.next(), received(b"second"));
    assert_eq!(bench.from_host.log()[0], Io::Read(16384));
}

/// 对来自主机的端点已开始的读取次数。
fn reads(bench: &Bench) -> usize {
    let log = bench.from_host.log();
    log.iter().filter(|io| matches!(io, Io::Read(_))).count()
}

#[test]
fn reading_from_the_host_stops_while_as_many_pieces_as_allowed_wait_to_be_taken() {
    let mut bench = Bench::new("held");
    bench.enable();
    let pieces: Vec<Vec<u8>> = (0..MOST_HELD as u8 + 5)
        .map(|index| vec![index; 3])
        .collect();
    for piece in &pieces {
        bench.from_host.give(piece.clone());
    }

    // 排满之后又读到的一段等待端口取走，此前不再读取。
    bench.read_by_thread(&Side::FromHost, MOST_HELD + 1);
    let soon = bench.reactor.now() + Duration::from_millis(150);
    while bench.reactor.now() < soon {
        bench.reactor.wait(Some(soon));
    }
    assert_eq!(reads(&bench), MOST_HELD + 1);

    for piece in &pieces {
        assert_eq!(bench.next(), received(piece));
    }
    bench.read_by_thread(&Side::FromHost, pieces.len() + 1);
}

#[test]
fn the_threads_end_when_the_port_is_dropped_while_pieces_wait_to_be_taken() {
    let mut bench = Bench::new("held-dropped");
    bench.enable();
    for _ in 0..MOST_HELD + 1 {
        bench.from_host.give(b"kept");
    }
    bench.read_by_thread(&Side::FromHost, MOST_HELD + 1);

    bench.close();

    let ended = reads(&bench);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(reads(&bench), ended, "各线程结束之后不再读取");
}

#[test]
fn what_the_host_sent_before_being_unconfigured_is_not_delivered_afterwards() {
    let mut bench = Bench::new("stale");
    bench.enable();
    bench.from_host.give(b"stale");
    bench.read_by_thread(&Side::FromHost, 2);
    // 数据已由线程读到、尚未被端口取出时，功能被取消配置并再次配置。
    let events = [event(DISABLE, 0), event(ENABLE, 0)].concat();
    bench.control.give(events);
    bench.read_by_thread(&Side::Control, 3);
    // 取消配置的一刻进行中的读取出错。
    bench.from_host.fail();
    bench.from_host.give(b"fresh");

    assert_eq!(bench.next(), Notice::Disabled);
    assert_eq!(bench.next(), Notice::Enabled);
    assert_eq!(bench.next(), received(b"fresh"));
}

#[test]
fn what_the_host_sends_right_after_configuring_is_delivered_after_the_report() {
    let mut bench = Bench::new("prompt");
    bench.control.give(event(ENABLE, 0));
    bench.read_by_thread(&Side::Control, 2);
    bench.from_host.give(b"prompt");
    bench.read_by_thread(&Side::FromHost, 2);

    assert_eq!(bench.next(), Notice::Enabled);
    assert_eq!(bench.next(), received(b"prompt"));
}

#[test]
fn a_configuration_that_came_and_went_unasked_is_not_reported() {
    let mut bench = Bench::new("unasked");
    let events = [event(ENABLE, 0), event(DISABLE, 0)].concat();

    bench.control.give(events);
    bench.read_by_thread(&Side::Control, 2);

    bench.quiet();
}

#[test]
fn the_control_endpoint_closing_is_reported_as_the_function_being_unusable() {
    let mut bench = Bench::new("closing");
    bench.enable();

    bench.control.fail();

    assert_eq!(bench.next(), Notice::Disabled);
}

#[test]
fn a_failed_read_is_followed_by_another_read() {
    let mut bench = Bench::new("failed");
    bench.enable();

    bench.from_host.fail();
    bench.from_host.give(b"after");

    assert_eq!(bench.next(), received(b"after"));
}

#[test]
fn reads_that_keep_failing_end_with_the_function_reported_unusable() {
    let mut bench = Bench::new("failing");
    bench.enable();

    for _ in 0..8 {
        bench.from_host.fail();
    }

    assert_eq!(bench.next(), Notice::Disabled);
}

#[test]
fn nothing_is_pulled_before_the_host_configures_the_function() {
    let mut bench = Bench::new("unconfigured");

    assert!(!bench.offer(b"early"));
    bench.quiet();
    assert_eq!(bench.to_host.writes(), Vec::<Vec<u8>>::new());
}

#[test]
fn transfers_are_written_one_by_one_in_the_order_pulled() {
    let mut bench = Bench::new("transfer");
    bench.enable();

    assert_eq!(bench.supply(&[b"one", b"two"]), 2);
    assert!(bench.offer(b"three"));
    for _ in 0..3 {
        bench.release.send(()).expect("线程在运行");
    }

    let written = [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()];
    assert_eq!(bench.written(3), written);
}

#[test]
fn no_more_is_pulled_while_four_transfers_wait_to_be_written() {
    let mut bench = Bench::new("waiting");
    bench.enable();

    assert_eq!(bench.supply(&[b"1", b"2", b"3", b"4", b"5"]), 4);
    assert!(!bench.offer(b"5"), "已有四次传输尚未写完");
    bench.release.send(()).expect("线程在运行");
    assert_eq!(bench.written(1), [b"1".to_vec()]);
    // 写完一次之后反应器的等待结束，端口可以再拉取一次。
    let before = bench.reactor.now();
    bench.reactor.wait(Some(before + PATIENCE));
    assert!(bench.reactor.now() < before + PATIENCE);
    while !bench.offer(b"5") {
        std::thread::yield_now();
    }

    assert!(!bench.offer(b"6"));
}

#[test]
fn each_time_at_most_one_transfer_is_asked_for_and_its_parts_are_written_together() {
    let mut bench = Bench::new("parts");
    bench.enable();
    let mut asked = Vec::new();

    let pulled = bench
        .gadget()
        .pull(&mut |lane: ToHost, budget: usize, out: &mut Segments| {
            if asked.is_empty() {
                out.push(Bytes::from_static(b"head"));
                out.push(Bytes::from_static(b"body"));
            }
            asked.push((lane, budget));
        });
    bench.release.send(()).expect("线程在运行");

    assert!(pulled);
    // 第二次没有取到数据，此后不再索取。
    assert_eq!(asked, [(ToHost, 16384), (ToHost, 16384)]);
    assert_eq!(bench.written(1), [b"headbody".to_vec()]);
}

#[test]
fn a_transfer_of_very_many_parts_is_still_written_in_one_write() {
    let mut bench = Bench::new("many-parts");
    bench.enable();

    let pulled = bench
        .gadget()
        .pull(&mut |_: ToHost, _: usize, out: &mut Segments| {
            if out.is_empty() {
                for letter in b'a'..=b't' {
                    out.push(Bytes::copy_from_slice(&[letter]));
                }
            }
        });
    bench.release.send(()).expect("线程在运行");

    assert!(pulled);
    assert_eq!(bench.written(1), [b"abcdefghijklmnopqrst".to_vec()]);
}

#[test]
fn a_pull_that_gets_nothing_writes_nothing() {
    let mut bench = Bench::new("nothing");
    bench.enable();

    let pulled = bench
        .gadget()
        .pull(&mut |_: ToHost, _: usize, _: &mut Segments| {});

    assert!(!pulled);
    assert!(bench.offer(b"later"), "没有取到数据时没有传输在等待写出");
}

#[test]
fn a_transfer_that_fills_whole_packets_is_followed_by_an_empty_packet() {
    let mut bench = Bench::new("packets");
    bench.enable();

    assert!(bench.offer(&[7; 1024]));
    bench.release.send(()).expect("线程在运行");
    bench.release.send(()).expect("线程在运行");

    assert_eq!(bench.written(2), [vec![7; 1024], Vec::new()]);
}

#[test]
fn a_transfer_that_ends_in_a_short_packet_is_not_followed_by_an_empty_packet() {
    let mut bench = Bench::new("short");
    bench.enable();

    assert!(bench.offer(&[7; 513]));
    bench.release.send(()).expect("线程在运行");
    while !bench.offer(b"next") {
        std::thread::yield_now();
    }
    bench.release.send(()).expect("线程在运行");

    assert_eq!(bench.written(2), [vec![7; 513], b"next".to_vec()]);
}

#[test]
fn a_control_request_is_refused_by_io_in_the_opposite_direction() {
    let mut bench = Bench::new("control");
    let asking = event(SETUP, 0xc1);
    let giving = event(SETUP, 0x41);

    bench.control.give(asking);
    bench.control.give(giving);
    bench.enable();

    assert_eq!(
        bench.control.log()[..5],
        [
            Io::Read(48),
            // 主机要求数据：以读取表示不支持。
            Io::Read(0),
            Io::Read(48),
            // 主机给出数据：以写入表示不支持。
            Io::Write(Vec::new()),
            Io::Read(48),
        ]
    );
}

#[test]
fn nothing_is_read_from_the_host_before_it_configures_the_function() {
    let mut bench = Bench::new("idle");

    bench.quiet();

    assert_eq!(bench.from_host.log(), []);
}

#[test]
fn reads_that_keep_failing_stop_until_the_host_configures_the_function_again() {
    let mut bench = Bench::new("resumed");
    bench.enable();
    for _ in 0..8 {
        bench.from_host.fail();
    }
    assert_eq!(bench.next(), Notice::Disabled);
    bench.quiet();
    assert_eq!(bench.from_host.log().len(), 8);

    bench.control.give(event(ENABLE, 0));
    bench.from_host.give(b"again");

    assert_eq!(bench.next(), Notice::Enabled);
    assert_eq!(bench.next(), received(b"again"));
}

#[test]
fn the_port_attaches_to_the_controller_when_created_and_detaches_when_dropped() {
    let mut bench = Bench::new("attached");
    let read = |bench: &Bench| fs::read_to_string(&bench.attachment).expect("可以读取");

    assert_eq!(read(&bench), "controller.0");
    bench.close();

    assert_eq!(read(&bench), "\n");
}

#[test]
fn the_threads_have_ended_once_the_port_is_dropped() {
    let mut bench = Bench::new("ended");
    bench.enable();

    bench.close();

    let ended = (bench.control.log().len(), bench.from_host.log().len());
    std::thread::sleep(Duration::from_millis(50));
    let later = (bench.control.log().len(), bench.from_host.log().len());
    assert_eq!(later, ended, "各线程结束之后不再读取");
}

#[test]
fn reconnecting_detaches_from_the_controller_and_attaches_to_it_again() {
    let mut bench = Bench::new("reconnect");
    // 把文件换成管道，由一个线程读出，由此查看先后写入的内容。
    fs::remove_file(&bench.attachment).expect("可以删除");
    let made = Command::new("mkfifo").arg(&bench.attachment).status();
    assert!(made.expect("可以运行").success());
    let written = Arc::new(Mutex::new(String::new()));
    let (path, seen) = (bench.attachment.clone(), Arc::clone(&written));
    // 管道以可读可写的方式打开一次并一直持有：写入的一方每次关闭时，读取的一方不会读到结尾。
    let mut pipe = fs::OpenOptions::new().read(true).write(true).open(&path);
    std::thread::spawn(move || {
        let mut chunk = [0; 64];
        while let Ok(length) = pipe.as_mut().expect("可以打开").read(&mut chunk) {
            let text = String::from_utf8_lossy(&chunk[..length]).into_owned();
            seen.lock().expect("未中毒").push_str(&text);
        }
    });

    bench.gadget().request(Request::Reconnect);

    let deadline = bench.reactor.now() + PATIENCE;
    while *written.lock().expect("未中毒") != "\ncontroller.0" {
        assert!(bench.reactor.now() < deadline, "期限之内没有写入");
        std::thread::yield_now();
    }
}
