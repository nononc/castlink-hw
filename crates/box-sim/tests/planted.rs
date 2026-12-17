//! 故意带有错误的状态机，每一个对应仿真的一种严苛条件。
//!
//! 每一个都有不严谨与严谨两种写法。不严谨的写法在链路状况固定不变的仿真中可以通过，
//! 换到对应的严苛条件之下即被发现；严谨的写法在同样的严苛条件之下可以通过。

mod support;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, End, LinkProfile, Sim, HARSH_CLOCK_PPM};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Control, Inbox, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
};
use bytes::{BufMut, Bytes, BytesMut};
use support::PORT;

const SEEDS: u64 = 48;

/// 连接 `target`，把交给它的每一段字节发送出去；`redial` 时先关闭现有的连接再重新连接。
struct Wire {
    outputs: VecDeque<OutputOf<Wire>>,
    target: SocketAddr,
    conn: Option<ConnId>,
    queue: VecDeque<Bytes>,
}

enum WireCommand {
    Send(Vec<u8>),
    Redial,
}

impl Wire {
    fn new(target: SocketAddr) -> Self {
        let mut wire = Wire {
            outputs: VecDeque::new(),
            target,
            conn: None,
            queue: VecDeque::new(),
        };
        wire.dial();
        wire
    }

    fn dial(&mut self) {
        self.outputs.push_back(Output::Below(Request::Connect {
            request: ConnectRequest(0),
            to: self.target,
        }));
    }
}

impl Machine for Wire {
    type Down = Streams;
    type Up = Control<WireCommand, ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(WireCommand::Send(bytes)) => self.queue.push_back(Bytes::from(bytes)),
            Input::Above(WireCommand::Redial) => {
                if let Some(conn) = self.conn.take() {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                }
                self.dial();
            }
            Input::Below(Notice::Connected { conn, .. }) => self.conn = Some(conn),
            Input::Below(Notice::Closed { conn }) if self.conn == Some(conn) => self.conn = None,
            Input::Below(_) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.conn != Some(lane) {
            return;
        }
        if let Some(front) = self.queue.front_mut() {
            if front.len() > budget {
                out.push(front.split_to(budget));
            } else {
                out.extend(self.queue.pop_front());
            }
        }
    }
}

/// 一、每条链路的窗口大小不同。
///
/// 发送一段数据。不严谨的写法假定一次拉取总能取走整段，未取走的部分随之丢失。
struct Sender {
    outputs: VecDeque<OutputOf<Sender>>,
    careful: bool,
    conn: Option<ConnId>,
    unsent: Bytes,
}

impl Sender {
    fn new(careful: bool, target: SocketAddr, payload: Vec<u8>) -> Self {
        let connect = Request::Connect {
            request: ConnectRequest(0),
            to: target,
        };
        Sender {
            outputs: VecDeque::from([Output::Below(connect)]),
            careful,
            conn: None,
            unsent: Bytes::from(payload),
        }
    }
}

impl Machine for Sender {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Below(Notice::Connected { conn, .. }) = input {
            self.conn = Some(conn);
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.conn != Some(lane) || self.unsent.is_empty() {
            return;
        }
        let fits = self.unsent.len().min(budget);
        out.push(self.unsent.split_to(fits));
        if !self.careful {
            self.unsent.clear();
        }
    }
}

/// 统计收到的字节数。
struct Counter {
    outputs: VecDeque<OutputOf<Counter>>,
    received: usize,
}

impl Machine for Counter {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Below(Notice::Data { bytes, .. }) = input {
            self.received += bytes.len();
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 比不另行设定时的窗口（64 KiB）小，比抽取的窗口的下限（2 KiB）大得多。
const PAYLOAD: usize = 60_000;

fn everything_sent_arrives(mut sim: Sim, careful: bool) {
    let counter = sim.add_node(
        "counter",
        Counter {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            received: 0,
        },
    );
    let target = SocketAddr::new(sim.address(counter.id()), PORT);
    sim.add_node("sender", Sender::new(careful, target, vec![7; PAYLOAD]));

    sim.run_for(Duration::from_secs(30));

    assert_eq!(sim.machine(counter).received, PAYLOAD, "收到的比发出的少");
}

#[test]
fn dropping_what_one_pull_cannot_take_goes_unnoticed_while_the_window_is_wide() {
    everything_sent_arrives(Sim::new(1), false);
}

#[test]
#[should_panic(expected = "下失败：assertion `left == right` failed: 收到的比发出的少")]
fn dropping_what_one_pull_cannot_take_is_found_once_windows_differ_from_link_to_link() {
    sweep(0..SEEDS, |seed| {
        let mut sim = Sim::new(seed);
        sim.sample_profiles();
        everything_sent_arrives(sim, false);
    });
}

#[test]
fn keeping_what_one_pull_cannot_take_survives_any_window() {
    sweep(0..SEEDS, |seed| {
        everything_sent_arrives(Sim::harsh(seed), true)
    });
}

/// 二、各节点的时钟快慢不一。
///
/// 对端每隔 [`BEAT`] 发送一个字节；超过 `BEAT + margin` 未收到时认定对端已不存在。
/// 不严谨的写法留出的余量小于两个时钟之间的偏差。
struct Watchdog {
    outputs: VecDeque<OutputOf<Watchdog>>,
    margin: Duration,
    heard: Option<Instant>,
}

const BEAT: Duration = Duration::from_millis(100);
/// 小于时钟的偏差在一个间隔内积累的量（50 微秒）。
const THIN: Duration = Duration::from_micros(20);
const AMPLE: Duration = Duration::from_millis(300);

#[derive(Debug, PartialEq, Eq)]
struct Lost;

impl Watchdog {
    fn new(margin: Duration) -> Self {
        Watchdog {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            margin,
            heard: None,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        Some(self.heard? + BEAT + self.margin)
    }
}

impl Machine for Watchdog {
    type Down = Streams;
    type Up = Control<(), Lost>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Data { .. }) => self.heard = Some(now),
            Input::Tick if self.deadline().is_some_and(|deadline| now >= deadline) => {
                self.heard = None;
                self.outputs.push_back(Output::Above(Lost));
            }
            _ => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.deadline()
    }
}

/// 连接建立之后每隔 [`BEAT`] 发送一个字节。
struct Beacon {
    wire: Wire,
    next: Option<Instant>,
}

impl Machine for Beacon {
    type Down = Streams;
    type Up = Control<WireCommand, ()>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Tick => {
                self.wire.queue.push_back(Bytes::from_static(b"."));
                self.next = Some(now + BEAT);
            }
            Input::Below(Notice::Connected { .. }) => {
                self.next = Some(now);
                self.wire.handle(now, input);
            }
            other => self.wire.handle(now, other),
        }
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        self.wire.poll_output(now)
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<Infallible>,
    ) {
        self.wire.poll_transmit(now, lane, budget, out, above);
    }

    fn next_wake(&self) -> Option<Instant> {
        self.next
    }
}

/// 让心跳运行十秒。`drift` 是监视一方时钟的快慢。
fn the_peer_is_never_given_up_on(mut sim: Sim, margin: Duration, drift: Option<i32>) {
    let watchdog = sim.add_node("watchdog", Watchdog::new(margin));
    let target = SocketAddr::new(sim.address(watchdog.id()), PORT);
    sim.add_node(
        "beacon",
        Beacon {
            wire: Wire::new(target),
            next: None,
        },
    );
    if let Some(ppm) = drift {
        sim.set_clock_rate(watchdog.id(), ppm);
    }

    sim.run_for(Duration::from_secs(10));

    assert_eq!(
        sim.take_events(watchdog),
        [],
        "对端始终存在，却被认定已不存在"
    );
}

#[test]
fn a_margin_thinner_than_the_drift_goes_unnoticed_while_both_clocks_agree() {
    the_peer_is_never_given_up_on(Sim::new(1), THIN, None);
}

#[test]
#[should_panic(expected = "对端始终存在，却被认定已不存在")]
fn a_margin_thinner_than_the_drift_is_found_once_one_clock_runs_fast() {
    the_peer_is_never_given_up_on(Sim::new(1), THIN, Some(HARSH_CLOCK_PPM as i32));
}

#[test]
fn an_ample_margin_survives_drifting_clocks_and_uneven_links() {
    for ppm in [-(HARSH_CLOCK_PPM as i32), HARSH_CLOCK_PPM as i32] {
        the_peer_is_never_given_up_on(Sim::new(1), AMPLE, Some(ppm));
    }
    sweep(0..SEEDS, |seed| {
        the_peer_is_never_given_up_on(Sim::harsh(seed), AMPLE, None);
    });
}

/// 三、数据报会丢失、重复、被改坏。
///
/// 一方每收到一条命令就让另一方记录一次。不严谨的写法发送一次即视为完成，收到即记录；
/// 严谨的写法为每一次编号、附带校验、没有回执时重发，记录的一方按编号去重。
const TELLER: u16 = 5000;
const LEDGER: u16 = 6000;
const RESEND: Duration = Duration::from_millis(200);

fn entry(sequence: u32) -> Bytes {
    let mut entry = BytesMut::with_capacity(5);
    entry.put_u32(sequence);
    entry.put_u8(
        sequence
            .to_be_bytes()
            .iter()
            .fold(0x5A, |sum, byte| sum ^ byte),
    );
    entry.freeze()
}

/// 一笔记录的编号。校验不符时为 `None`。
fn sequence_of(payload: &[u8]) -> Option<u32> {
    let sequence = u32::from_be_bytes(payload.get(..4)?.try_into().ok()?);
    (entry(sequence) == payload).then_some(sequence)
}

struct Teller {
    outputs: VecDeque<OutputOf<Teller>>,
    careful: bool,
    ledger: SocketAddr,
    issued: u32,
    unconfirmed: BTreeSet<u32>,
    resend: Option<Instant>,
}

impl Teller {
    fn new(careful: bool, ledger: SocketAddr) -> Self {
        Teller {
            outputs: VecDeque::from([Output::Below(datagram::Request::Bind { port: TELLER })]),
            careful,
            ledger,
            issued: 0,
            unconfirmed: BTreeSet::new(),
            resend: None,
        }
    }

    fn send(&mut self, sequence: u32) {
        self.outputs
            .push_back(Output::Below(datagram::Request::Send {
                port: TELLER,
                to: self.ledger,
                payload: entry(sequence),
            }));
    }
}

impl Machine for Teller {
    type Down = Datagrams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(()) => {
                let sequence = self.issued;
                self.issued += 1;
                self.send(sequence);
                if self.careful {
                    self.unconfirmed.insert(sequence);
                    self.resend.get_or_insert(now + RESEND);
                }
            }
            Input::Below(datagram::Notice::Received { payload, .. }) => {
                if let Some(sequence) = sequence_of(&payload) {
                    self.unconfirmed.remove(&sequence);
                }
                if self.unconfirmed.is_empty() {
                    self.resend = None;
                }
            }
            Input::Tick => {
                let pending: Vec<u32> = self.unconfirmed.iter().copied().collect();
                for sequence in pending {
                    self.send(sequence);
                }
                self.resend = (!self.unconfirmed.is_empty()).then_some(now + RESEND);
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.resend
    }
}

struct Ledger {
    outputs: VecDeque<OutputOf<Ledger>>,
    careful: bool,
    seen: BTreeSet<u32>,
    total: u32,
}

impl Ledger {
    fn new(careful: bool) -> Self {
        Ledger {
            outputs: VecDeque::from([Output::Below(datagram::Request::Bind { port: LEDGER })]),
            careful,
            seen: BTreeSet::new(),
            total: 0,
        }
    }
}

impl Machine for Ledger {
    type Down = Datagrams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let Input::Below(datagram::Notice::Received { from, payload, .. }) = input else {
            return;
        };
        if !self.careful {
            self.total += 1;
            return;
        }
        let Some(sequence) = sequence_of(&payload) else {
            return;
        };
        if self.seen.insert(sequence) {
            self.total += 1;
        }
        self.outputs
            .push_back(Output::Below(datagram::Request::Send {
                port: LEDGER,
                to: from,
                payload: entry(sequence),
            }));
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

fn every_entry_is_counted_once(mut sim: Sim, careful: bool) {
    let ledger = sim.add_node("ledger", Ledger::new(careful));
    let to = SocketAddr::new(sim.address(ledger.id()), LEDGER);
    let teller = sim.add_node("teller", Teller::new(careful, to));

    for _ in 0..50 {
        sim.command(teller, ());
        sim.run_for(Duration::from_millis(10));
    }
    sim.run_for(Duration::from_secs(60));

    assert_eq!(sim.machine(ledger).total, 50, "记录的笔数与发出的不同");
}

#[test]
fn counting_whatever_arrives_goes_unnoticed_while_no_datagram_is_lost_or_repeated() {
    every_entry_is_counted_once(Sim::new(1), false);
}

#[test]
#[should_panic(expected = "下失败：assertion `left == right` failed: 记录的笔数与发出的不同")]
fn counting_whatever_arrives_is_found_once_datagrams_are_lost_or_repeated() {
    sweep(0..SEEDS, |seed| {
        let mut sim = Sim::new(seed);
        sim.sample_datagram_profile();
        every_entry_is_counted_once(sim, false);
    });
}

#[test]
fn numbering_checking_and_resending_survives_lost_repeated_and_damaged_datagrams() {
    sweep(0..SEEDS, |seed| {
        every_entry_is_counted_once(Sim::harsh(seed), true)
    });
}

/// 四、两条链路快慢不同，事件到达的先后随之改变；状态机自身的条件在每一步都被检查。
///
/// 记录当前的连接。对端重连时，新连接可能先于旧连接的关闭到达；
/// 不严谨的写法不区分被关闭的是哪一条连接，一律清除所记录的连接。
struct Registry {
    outputs: VecDeque<OutputOf<Registry>>,
    careful: bool,
    current: Option<ConnId>,
    open: BTreeMap<ConnId, ()>,
}

impl Registry {
    fn new(careful: bool) -> Self {
        Registry {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            careful,
            current: None,
            open: BTreeMap::new(),
        }
    }
}

impl Machine for Registry {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.open.insert(conn, ());
                self.current = Some(conn);
            }
            Input::Below(Notice::Closed { conn }) => {
                self.open.remove(&conn);
                if !self.careful || self.current == Some(conn) {
                    self.current = None;
                }
            }
            _ => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn check(&self) -> Result<(), String> {
        match self.current {
            None if !self.open.is_empty() => {
                Err(String::from("有连接处于打开状态，却没有记录任何一条"))
            }
            Some(conn) if !self.open.contains_key(&conn) => Err(String::from("记录的连接已不存在")),
            _ => Ok(()),
        }
    }
}

fn the_peer_can_redial_any_number_of_times(mut sim: Sim, careful: bool) {
    let registry = sim.add_node("registry", Registry::new(careful));
    let target = SocketAddr::new(sim.address(registry.id()), PORT);
    let dialler = sim.add_node("dialler", Wire::new(target));

    for _ in 0..20 {
        sim.run_for(Duration::from_millis(300));
        sim.command(dialler, WireCommand::Redial);
    }
    sim.run_for(Duration::from_millis(300));

    assert!(sim.machine(registry).current.is_some());
}

#[test]
fn forgetting_the_connection_on_any_close_goes_unnoticed_while_closes_arrive_first() {
    the_peer_can_redial_any_number_of_times(Sim::new(1), false);
}

#[test]
#[should_panic(
    expected = "状态机「registry」内部的条件不再成立：有连接处于打开状态，却没有记录任何一条"
)]
fn forgetting_the_connection_on_any_close_is_found_once_a_new_connection_overtakes_the_close() {
    sweep(0..SEEDS, |seed| {
        let mut sim = Sim::new(seed);
        sim.sample_profiles();
        the_peer_can_redial_any_number_of_times(sim, false);
    });
}

#[test]
fn forgetting_only_the_connection_that_closed_survives_any_order_of_arrival() {
    sweep(0..SEEDS, |seed| {
        the_peer_can_redial_any_number_of_times(Sim::harsh(seed), true);
    });
}

/// 五、对端发来的字节可以是任意内容。
///
/// 接收一串消息，每条是 1 字节的总长（至少为 2）、1 字节的种类，然后是正文。
/// 不严谨的写法不检查总长是否足够即取正文。
struct Parser {
    outputs: VecDeque<OutputOf<Parser>>,
    careful: bool,
    inbox: Inbox,
    parsed: u32,
}

impl Parser {
    fn new(careful: bool) -> Self {
        Parser {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            careful,
            inbox: Inbox::new(),
            parsed: 0,
        }
    }
}

impl Machine for Parser {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let Input::Below(Notice::Data { conn, bytes }) = input else {
            return;
        };
        self.inbox.push(bytes);
        while let Some([total]) = self.inbox.peek() {
            if self.careful && total < 2 {
                self.inbox.clear();
                self.outputs
                    .push_back(Output::Below(Request::Close { conn }));
                return;
            }
            let Some(message) = self.inbox.take(usize::from(total)) else {
                break;
            };
            let body = &message[2..];
            self.parsed += u32::from(body.len() <= 253);
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 发送两千条三个字节的消息。`garbled` 为真时，送达的每一块都被改坏一个字节。
fn a_stream_of_messages_is_taken_in(mut sim: Sim, careful: bool, garbled: bool) {
    sim.set_default_profile(LinkProfile {
        max_chunk: 4,
        ..LinkProfile::default()
    });
    let parser = sim.add_node("parser", Parser::new(careful));
    let target = SocketAddr::new(sim.address(parser.id()), PORT);
    let writer = sim.add_node("writer", Wire::new(target));
    sim.run_for(Duration::from_millis(10));
    if garbled {
        sim.garble(sim.links()[0].id, End::Acceptor, 1000);
    }

    sim.command(writer, WireCommand::Send([3, 7, 9].repeat(2_000)));
    sim.run_for(Duration::from_secs(5));

    assert!(garbled || sim.machine(parser).parsed == 2_000);
}

#[test]
fn slicing_without_checking_the_length_goes_unnoticed_while_the_peer_behaves() {
    a_stream_of_messages_is_taken_in(Sim::new(1), false, false);
}

#[test]
#[should_panic(expected = "下失败：range start index 2 out of range for slice of length")]
fn slicing_without_checking_the_length_is_found_once_bytes_are_garbled() {
    sweep(0..SEEDS, |seed| {
        a_stream_of_messages_is_taken_in(Sim::new(seed), false, true);
    });
}

#[test]
fn checking_the_length_first_survives_garbled_bytes() {
    sweep(0..SEEDS, |seed| {
        a_stream_of_messages_is_taken_in(Sim::new(seed), true, true);
    });
}
