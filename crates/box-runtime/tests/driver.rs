//! 驱动：以内存中的端口与一只由用例拨动的时钟代替真实的端口，核对驱动调用状态机的次序、
//! 要求与报告的去向、发送时的拉取、等待与唤醒、计算的执行、状态机内部的条件何时被核对。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::panic::{self, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Wake, Waker};
use std::thread::{self, ThreadId};
use std::time::Duration;

use box_ports::{Absent, Port, Reactor};
use box_runtime::driver::{Driver, MOST_BEFORE_WAKE};
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{
    Beside, Control, Either, Input, InputOf, Instant, Job, Machine, Nothing, Output, OutputOf,
    Segments, Supply,
};
use bytes::{Bytes, BytesMut};

const PORT: u16 = 7000;

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

enum Order {
    /// 上报一个数。
    Say(u32),
    /// 要求在该时刻被唤醒。
    WakeAt(Instant),
    /// 交出一项计算：该数的平方。
    Square(u32),
    /// 交出一项计算：该数的平方，用例放行之后才得出。
    SquareOnceReleased(u32, Receiver<()>),
    /// 交出一项 panic 的计算。
    Fail,
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Said(u32),
    Opened(ConnId),
    Rang(Instant),
    Squared(u32),
}

struct Squaring {
    number: u32,
    /// 用例放行之前计算不结束。
    gate: Option<Receiver<()>>,
    /// 交出该计算的线程。
    issuer: ThreadId,
    fails: bool,
}

impl Squaring {
    fn of(number: u32) -> Self {
        Squaring {
            number,
            gate: None,
            issuer: thread::current().id(),
            fails: false,
        }
    }
}

impl Job for Squaring {
    type Done = u32;

    fn run(self) -> u32 {
        assert!(!self.fails, "该计算无法完成");
        if let Some(gate) = self.gate {
            assert_ne!(
                thread::current().id(),
                self.issuer,
                "计算在调用状态机的线程上执行"
            );
            gate.recv().expect("用例放行计算");
        }
        self.number * self.number
    }
}

/// 监听一个端口，把每条连接上收到的字节原样送回；按命令上报、要求唤醒、交出计算。
struct Echo {
    outputs: VecDeque<OutputOf<Echo>>,
    pending: BTreeMap<ConnId, VecDeque<Bytes>>,
    wake: Option<Instant>,
}

impl Echo {
    fn new() -> Self {
        Echo {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            pending: BTreeMap::new(),
            wake: None,
        }
    }

    fn report(&mut self, seen: Seen) {
        self.outputs.push_back(Output::Above(seen));
    }
}

impl Machine for Echo {
    type Down = Streams;
    type Up = Control<Order, Seen>;
    type Job = Squaring;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.pending.insert(conn, VecDeque::new());
                self.report(Seen::Opened(conn));
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                if let Some(queue) = self.pending.get_mut(&conn) {
                    queue.push_back(bytes.freeze());
                }
            }
            Input::Below(_) => {}
            Input::Above(Order::Say(number)) => self.report(Seen::Said(number)),
            Input::Above(Order::WakeAt(at)) => self.wake = Some(at),
            Input::Above(Order::Square(number)) => {
                self.outputs.push_back(Output::Job(Squaring::of(number)));
            }
            Input::Above(Order::SquareOnceReleased(number, gate)) => {
                let gate = Some(gate);
                let job = Squaring {
                    gate,
                    ..Squaring::of(number)
                };
                self.outputs.push_back(Output::Job(job));
            }
            Input::Above(Order::Fail) => {
                let job = Squaring {
                    fails: true,
                    ..Squaring::of(0)
                };
                self.outputs.push_back(Output::Job(job));
            }
            Input::Done(square) => self.report(Seen::Squared(square)),
            Input::Tick => {
                self.wake = None;
                self.report(Seen::Rang(now));
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Some(queue) = self.pending.get_mut(&conn) else {
            return;
        };
        match queue.front_mut() {
            None => {}
            Some(front) if front.len() > budget => out.push(front.split_to(budget)),
            Some(_) => out.extend(queue.pop_front()),
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.wake
    }
}

/// 用例与内存中的端口、时钟共用的状态。
#[derive(Default)]
struct World {
    now: Option<Instant>,
    /// 端口收到的要求。
    asked: Vec<Request>,
    /// 端口将要给出的报告。
    notices: VecDeque<Notice>,
    /// 此刻可以发出数据的连接，及每次至多可发出的字节数。
    writable: Vec<(ConnId, usize)>,
    /// 端口发出的各段数据。
    sent: Vec<(ConnId, Vec<u8>)>,
    /// 驱动每次等待时给出的期限。
    waits: Vec<Option<Instant>>,
    /// 等待期间到达的报告：每次等待取走一组。
    arriving: VecDeque<Vec<Notice>>,
    /// 等待提前返回：时刻不拨到期限。
    early: bool,
    /// 等待由其他线程的唤醒结束：时刻不变。
    roused: bool,
    bell: Arc<Bell>,
}

/// 其他线程对等待的唤醒。
#[derive(Default)]
struct Bell {
    rung: Mutex<bool>,
    ringing: Condvar,
}

impl Bell {
    /// 等到被唤醒过，并清除该次唤醒。迟迟没有唤醒时用例失败。
    fn heard(&self) {
        let rung = self.rung.lock().expect("持有锁期间不 panic");
        let (mut rung, waited) = self
            .ringing
            .wait_timeout_while(rung, Duration::from_secs(30), |rung| !*rung)
            .expect("持有锁期间不 panic");
        assert!(!waited.timed_out(), "等待没有被其他线程唤醒");
        *rung = false;
    }
}

impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        *self.rung.lock().expect("持有锁期间不 panic") = true;
        self.ringing.notify_all();
    }
}

type Shared = Rc<RefCell<World>>;

struct Net(Shared);

impl Port<Streams> for Net {
    fn request(&mut self, request: Request) {
        self.0.borrow_mut().asked.push(request);
    }

    fn poll(&mut self) -> Option<Notice> {
        self.0.borrow_mut().notices.pop_front()
    }

    fn pull(&mut self, supply: &mut dyn Supply<ConnId>) -> bool {
        let writable = self.0.borrow().writable.clone();
        let mut any = false;
        for (conn, budget) in writable {
            let mut out = Segments::new();
            supply.pull(conn, budget, &mut out);
            assert!(out.bytes() <= budget, "状态机交出的数据超出了上限");
            if out.bytes() > 0 {
                any = true;
                let data = out.parts().iter().flat_map(|part| part.to_vec()).collect();
                self.0.borrow_mut().sent.push((conn, data));
            }
        }
        any
    }
}

/// 由用例拨动的时钟：等待时记录期限，把时刻拨到期限（提前返回时除外），并使本次等待期间到达的报告可供端口取出。
struct Clock(Shared);

impl Reactor for Clock {
    fn now(&mut self) -> Instant {
        self.0.borrow().now.unwrap_or(Instant::ORIGIN)
    }

    fn wait(&mut self, deadline: Option<Instant>) {
        let mut world = self.0.borrow_mut();
        world.waits.push(deadline);
        if world.roused {
            world.bell.heard();
            return;
        }
        if let (Some(deadline), false) = (deadline, world.early) {
            world.now = Some(deadline);
        }
        if let Some(arrived) = world.arriving.pop_front() {
            world.notices.extend(arrived);
        }
    }

    fn waker(&self) -> Waker {
        Waker::from(Arc::clone(&self.0.borrow().bell))
    }
}

type Driven = Driver<Echo, Net, Clock>;

fn driven() -> (Driven, Shared) {
    let world = Shared::default();
    let driver = Driver::new(Echo::new(), Net(world.clone()), Clock(world.clone()));
    (driver, world)
}

fn accepted(conn: u32) -> Notice {
    Notice::Accepted {
        port: PORT,
        conn: ConnId(conn),
        from: SocketAddr::new(Ipv4Addr::new(192, 0, 2, 9).into(), 5000),
    }
}

fn data(conn: u32, bytes: &[u8]) -> Notice {
    Notice::Data {
        conn: ConnId(conn),
        bytes: BytesMut::from(bytes),
    }
}

#[test]
fn what_the_machine_asks_for_at_the_start_is_carried_out_at_once() {
    let (_driver, world) = driven();

    assert_eq!(world.borrow().asked, [Request::Listen { port: PORT }]);
    assert_eq!(world.borrow().waits, [], "构造时不等待");
}

#[test]
fn a_command_is_carried_out_at_once_and_its_events_are_taken_only_once() {
    let (mut driver, world) = driven();

    driver.command(Order::Say(4));
    driver.command(Order::Say(5));

    assert_eq!(driver.take_events(), [Seen::Said(4), Seen::Said(5)]);
    assert_eq!(driver.take_events(), []);
    assert_eq!(world.borrow().waits, [], "下达命令时不等待");
}

#[test]
fn notices_reach_the_machine_and_what_it_sends_is_pulled_within_the_budget_of_the_lane() {
    let (mut driver, world) = driven();
    world.borrow_mut().writable = vec![(ConnId(1), 2)];
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), data(1, b"hello")]);

    driver.turn();

    assert_eq!(driver.take_events(), [Seen::Opened(ConnId(1))]);
    let sent: Vec<Vec<u8>> = world
        .borrow()
        .sent
        .iter()
        .map(|sent| sent.1.clone())
        .collect();
    assert_eq!(sent, [b"he".to_vec(), b"ll".to_vec(), b"o".to_vec()]);
    assert_eq!(world.borrow().waits, [], "有输入可处理时不等待");
}

#[test]
fn data_waits_in_the_machine_until_its_lane_can_be_written_to() {
    let (mut driver, world) = driven();
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), accepted(2), data(1, b"one"), data(2, b"two")]);
    world.borrow_mut().writable = vec![(ConnId(2), 16)];

    driver.turn();
    assert_eq!(world.borrow().sent, [(ConnId(2), b"two".to_vec())]);

    // 另一条连接此后可以发出数据：没有新的输入，也不必等待。
    world.borrow_mut().writable = vec![(ConnId(1), 16)];
    driver.turn();
    assert_eq!(
        world.borrow().sent.last(),
        Some(&(ConnId(1), b"one".to_vec()))
    );
    assert_eq!(world.borrow().waits, []);
}

#[test]
fn with_nothing_to_do_the_driver_waits_without_a_deadline_and_then_handles_what_arrived() {
    let (mut driver, world) = driven();
    world.borrow_mut().arriving.push_back(vec![accepted(3)]);

    driver.turn();

    assert_eq!(world.borrow().waits, [None]);
    assert_eq!(driver.take_events(), [Seen::Opened(ConnId(3))]);
}

#[test]
fn the_driver_waits_until_the_machine_wants_to_be_woken_and_wakes_it_then() {
    let (mut driver, world) = driven();
    driver.command(Order::WakeAt(at(50)));

    driver.turn();

    assert_eq!(world.borrow().waits, [Some(at(50))]);
    assert_eq!(driver.take_events(), [Seen::Rang(at(50))]);

    // 唤醒时刻已过：不再等待到该时刻。
    driver.turn();
    assert_eq!(world.borrow().waits, [Some(at(50)), None]);
}

#[test]
fn a_limit_ends_the_wait_no_later_than_the_wake_the_machine_wants() {
    // 状态机不要求唤醒：等待到给定的时刻为止。
    let (mut driver, world) = driven();
    driver.turn_until(at(30));
    assert_eq!(world.borrow().waits, [Some(at(30))]);
    assert_eq!(driver.now(), at(30));
    assert_eq!(driver.take_events(), []);

    // 状态机要求的唤醒时刻较早：等待到该时刻。
    driver.command(Order::WakeAt(at(40)));
    driver.turn_until(at(90));
    assert_eq!(world.borrow().waits.last(), Some(&Some(at(40))));
    assert_eq!(driver.take_events(), [Seen::Rang(at(40))]);

    // 给定的时刻较早：等待到给定的时刻，状态机不被唤醒。
    driver.command(Order::WakeAt(at(80)));
    driver.turn_until(at(60));
    assert_eq!(world.borrow().waits.last(), Some(&Some(at(60))));
    assert_eq!(driver.take_events(), []);
}

#[test]
fn a_wait_that_ends_early_does_not_wake_the_machine() {
    let (mut driver, world) = driven();
    driver.command(Order::WakeAt(at(50)));
    world.borrow_mut().early = true;
    world.borrow_mut().arriving.push_back(vec![accepted(1)]);

    driver.turn();

    assert_eq!(driver.take_events(), [Seen::Opened(ConnId(1))]);
    assert_eq!(world.borrow().waits, [Some(at(50))]);
}

#[test]
fn the_result_of_a_computation_comes_back_before_the_next_notice() {
    let (mut driver, world) = driven();
    let bell = Arc::clone(&world.borrow().bell);

    driver.command(Order::Square(7));
    bell.heard();
    world.borrow_mut().notices.push_back(accepted(1));
    driver.turn();

    assert_eq!(
        driver.take_events(),
        [Seen::Squared(49), Seen::Opened(ConnId(1))]
    );
}

#[test]
fn a_computation_runs_on_another_thread_and_notices_reach_the_machine_meanwhile() {
    let (mut driver, world) = driven();
    let (release, gate) = mpsc::channel();
    world.borrow_mut().notices.push_back(accepted(1));

    driver.command(Order::SquareOnceReleased(7, gate));
    driver.turn();
    assert_eq!(driver.take_events(), [Seen::Opened(ConnId(1))]);

    release.send(()).expect("计算正在等待放行");
    world.borrow_mut().roused = true;
    driver.turn();
    assert_eq!(driver.take_events(), [Seen::Squared(49)]);
}

#[test]
fn computations_are_finished_in_the_order_they_were_issued() {
    let (mut driver, world) = driven();
    let (release, gate) = mpsc::channel();

    driver.command(Order::SquareOnceReleased(2, gate));
    driver.command(Order::Square(3));
    release.send(()).expect("计算正在等待放行");
    world.borrow_mut().roused = true;
    let mut seen = Vec::new();
    while seen.len() < 2 {
        driver.turn();
        seen.extend(driver.take_events());
    }

    assert_eq!(seen, [Seen::Squared(4), Seen::Squared(9)]);
}

#[test]
#[should_panic(expected = "执行计算的线程已结束")]
fn a_computation_that_panics_brings_the_driver_down() {
    let (mut driver, world) = driven();
    let bell = Arc::clone(&world.borrow().bell);

    driver.command(Order::Fail);
    bell.heard();
    driver.turn();
}

#[test]
fn a_wake_that_is_due_comes_after_the_notices_already_there() {
    let (mut driver, world) = driven();
    driver.command(Order::WakeAt(at(20)));
    world.borrow_mut().now = Some(at(30));
    world.borrow_mut().notices.push_back(accepted(1));

    driver.turn();

    assert_eq!(
        driver.take_events(),
        [Seen::Opened(ConnId(1)), Seen::Rang(at(30))]
    );
    assert_eq!(world.borrow().waits, []);
}

/// 不需要下层、不产生任何动作的状态机。
struct Idle;

impl Machine for Idle {
    type Down = Nothing;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, _input: InputOf<Self>) {}

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        None
    }
}

#[test]
fn machines_side_by_side_are_each_served_by_their_own_port() {
    let world = Shared::default();
    let ports = (Net(world.clone()), Absent);
    let mut driver = Driver::new(Beside::new(Echo::new(), Idle), ports, Clock(world.clone()));
    world.borrow_mut().writable = vec![(ConnId(1), 16)];
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), data(1, b"side")]);

    driver.turn();

    assert_eq!(world.borrow().asked, [Request::Listen { port: PORT }]);
    assert_eq!(
        driver.take_events(),
        [Either::Left(Seen::Opened(ConnId(1)))]
    );
    assert_eq!(world.borrow().sent, [(ConnId(1), b"side".to_vec())]);
}

/// 第一次被拉取时不交出数据，只排入一项事件；该事件被取走之后再被拉取，才交出数据。
#[derive(Default)]
struct Hesitant {
    announced: bool,
    taken: bool,
    given: bool,
}

impl Machine for Hesitant {
    type Down = Streams;
    type Up = Control<(), &'static str>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, _input: InputOf<Self>) {}

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        if self.announced && !self.taken {
            self.taken = true;
            return Some(Output::Above("即将发送"));
        }
        None
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _conn: ConnId,
        _budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.taken && !self.given {
            self.given = true;
            out.push(Bytes::from_static(b"late"));
        }
        self.announced = true;
    }
}

#[test]
fn pulling_goes_on_as_long_as_either_the_pull_or_the_actions_after_it_yield_something() {
    let world = Shared::default();
    world.borrow_mut().writable = vec![(ConnId(1), 16)];

    let mut driver = Driver::new(
        Hesitant::default(),
        Net(world.clone()),
        Clock(world.clone()),
    );

    assert_eq!(driver.take_events(), ["即将发送"]);
    assert_eq!(world.borrow().sent, [(ConnId(1), b"late".to_vec())]);
}

#[test]
fn two_ports_that_both_have_notices_are_served_in_turn() {
    let (left, right) = (Shared::default(), Shared::default());
    let ports = (Net(left.clone()), Net(right.clone()));
    let machine = Beside::new(Echo::new(), Echo::new());
    let mut driver = Driver::new(machine, ports, Clock(left.clone()));
    // 两侧各有三条连接建立；左侧的先到。
    left.borrow_mut().notices.extend([1, 2, 3].map(accepted));
    right.borrow_mut().notices.extend([7, 8, 9].map(accepted));

    driver.turn();

    // 一侧的报告接连不断时，另一侧不会等到它取尽：两侧交替交付。
    let opened = |side: fn(Seen) -> Either<Seen, Seen>, conn| side(Seen::Opened(ConnId(conn)));
    assert_eq!(
        driver.take_events(),
        [
            opened(Either::Left, 1),
            opened(Either::Right, 7),
            opened(Either::Left, 2),
            opened(Either::Right, 8),
            opened(Either::Left, 3),
            opened(Either::Right, 9),
        ]
    );
}

#[test]
fn a_wake_that_is_due_is_not_kept_waiting_by_notices_that_keep_coming() {
    let (mut driver, world) = driven();
    let most = MOST_BEFORE_WAKE as usize;
    // 唤醒的时刻已到，而端口上有接连不断的报告。
    driver.command(Order::WakeAt(at(0)));
    let conns = 1..=2 * most as u32 + 5;
    world.borrow_mut().notices.extend(conns.map(accepted));

    driver.turn();

    // 报告交付了限定的项数之后，唤醒即获得交付的机会，其余的报告随后交付。
    let events = driver.take_events();
    let rang = events.iter().position(|seen| *seen == Seen::Rang(at(0)));
    assert_eq!(rang, Some(most));
    assert_eq!(events.len(), 2 * most + 5 + 1);
    // 没有到期的唤醒时，报告不受打断，全部交付。
    let conns = 100..100 + 3 * most as u32;
    world.borrow_mut().notices.extend(conns.map(accepted));
    driver.turn();
    assert_eq!(driver.take_events().len(), 3 * most);
}

/// 行为同 [`Echo`]；内部的条件在 `breaks` 所指的调用中被破坏，被核对的次数记入 `checks`。
struct Watched {
    echo: Echo,
    breaks: Option<Call>,
    intact: bool,
    checks: Rc<Cell<u32>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Call {
    /// 交付一项输入。
    Handle,
    /// 取出一项动作。
    Output,
    /// 拉取到数据。
    Transmit,
}

impl Watched {
    fn touch(&mut self, call: Call) {
        self.intact &= self.breaks != Some(call);
    }
}

impl Machine for Watched {
    type Down = Streams;
    type Up = Control<Order, Seen>;
    type Job = Squaring;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        self.touch(Call::Handle);
        self.echo.handle(now, input);
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        let output = self.echo.poll_output(now)?;
        self.touch(Call::Output);
        Some(output)
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<Infallible>,
    ) {
        let before = out.bytes();
        self.echo.poll_transmit(now, conn, budget, out, above);
        if out.bytes() > before {
            self.touch(Call::Transmit);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.echo.next_wake()
    }

    fn check(&self) -> Result<(), String> {
        self.checks.set(self.checks.get() + 1);
        if self.intact {
            Ok(())
        } else {
            Err(String::from("记录不一致"))
        }
    }
}

fn watched(breaks: Option<Call>) -> (Watched, Rc<Cell<u32>>) {
    let checks = Rc::new(Cell::new(0));
    let machine = Watched {
        echo: Echo::new(),
        breaks,
        intact: true,
        checks: Rc::clone(&checks),
    };
    (machine, checks)
}

/// `run` 引出的 panic 的说明；没有 panic 时为 `None`。
fn panic_of(run: impl FnOnce()) -> Option<String> {
    let payload: Box<dyn Any + Send> = panic::catch_unwind(AssertUnwindSafe(run)).err()?;
    let said = payload.downcast::<String>().expect("说明是一段文字");
    Some(*said)
}

const BROKEN: &str = "状态机内部的条件不再成立：记录不一致";

#[test]
fn a_condition_broken_by_an_input_is_reported_before_the_next_input_is_delivered() {
    let world = Shared::default();
    let (machine, _checks) = watched(Some(Call::Handle));
    let mut driver = Driver::new(machine, Net(world.clone()), Clock(world.clone()));
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), accepted(2)]);

    let said = panic_of(|| driver.turn());

    assert_eq!(said.as_deref(), Some(BROKEN));
    assert_eq!(world.borrow().notices.len(), 1, "第二项报告尚未取出");
}

#[test]
fn a_condition_broken_while_data_is_pulled_is_reported_within_the_same_input() {
    let world = Shared::default();
    let (machine, _checks) = watched(Some(Call::Transmit));
    let mut driver = Driver::new(machine, Net(world.clone()), Clock(world.clone()));
    world.borrow_mut().writable = vec![(ConnId(1), 16)];
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), data(1, b"hello"), accepted(2)]);

    let said = panic_of(|| driver.turn());

    assert_eq!(said.as_deref(), Some(BROKEN));
    assert_eq!(world.borrow().sent, [(ConnId(1), b"hello".to_vec())]);
    assert_eq!(world.borrow().notices.len(), 1, "其后的报告尚未取出");
}

#[test]
fn a_condition_broken_by_a_pull_that_no_input_led_to_is_reported_in_that_turn() {
    let world = Shared::default();
    let (machine, _checks) = watched(Some(Call::Transmit));
    let mut driver = Driver::new(machine, Net(world.clone()), Clock(world.clone()));
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), data(1, b"held")]);
    driver.turn();
    assert_eq!(world.borrow().sent, []);

    // 连接此后可以发出数据：没有新的输入。
    world.borrow_mut().writable = vec![(ConnId(1), 16)];
    let said = panic_of(|| driver.turn());

    assert_eq!(said.as_deref(), Some(BROKEN));
    assert_eq!(world.borrow().waits, []);
}

#[test]
fn a_condition_broken_by_the_actions_arranged_at_construction_is_reported_at_once() {
    let world = Shared::default();
    let (machine, _checks) = watched(Some(Call::Output));

    let said = panic_of(|| {
        Driver::new(machine, Net(world.clone()), Clock(world.clone()));
    });

    assert_eq!(said.as_deref(), Some(BROKEN));
}

#[test]
fn the_conditions_are_checked_once_for_each_input_however_many_calls_it_leads_to() {
    let world = Shared::default();
    let (machine, checks) = watched(None);
    let mut driver = Driver::new(machine, Net(world.clone()), Clock(world.clone()));
    assert_eq!(checks.get(), 1, "构造时已排定的动作执行之后核对一次");

    // 两项报告，后一项引出三轮拉取；两条命令各引出一项事件。
    world.borrow_mut().writable = vec![(ConnId(1), 2)];
    world
        .borrow_mut()
        .notices
        .extend([accepted(1), data(1, b"hello")]);
    driver.turn();
    driver.command(Order::Say(4));
    driver.command(Order::Say(5));
    assert_eq!(world.borrow().sent.len(), 3);
    assert_eq!(checks.get(), 1 + 4);

    // 到期的唤醒同样是一项输入。
    driver.command(Order::WakeAt(at(50)));
    driver.turn();
    assert_eq!(driver.take_events().last(), Some(&Seen::Rang(at(50))));
    assert_eq!(checks.get(), 1 + 4 + 2);

    // 没有输入、也没有数据发出时不核对。
    driver.turn_until(at(90));
    driver.turn_until(at(120));
    assert_eq!(checks.get(), 1 + 4 + 2);
}
