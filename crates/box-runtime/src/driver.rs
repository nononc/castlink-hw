//! 驱动：把一台状态机接到端口上运行。
//!
//! 驱动按状态机约定的次序调用它（见 `box_types::Machine`）：交付一项输入，取尽动作，向各条可以发出数据的通道
//! 拉取，直到二者均不再有所得，然后才交付下一项输入。状态机内部的条件（`box_types::Machine::check`）
//! 在此时核对一次，而不是在每次调用之后：一项输入引出许多次取动作与拉取，条件在它们全部结束时核对。
//! 状态机提出的要求交给端口执行，上报的事件留待调用方取走，
//! 交出的计算在另一个线程上执行，其间状态机正常处理其他输入；结果得出时唤醒等待，并先于端口的报告送回。
//! 输入依次取自：已完成的计算、端口的报告、到期的唤醒。
//!
//! 各方的输入接连不断时，任何一方都不会一直等待：下方由几个端口组成时，各个端口轮流被先询问
//! （`box_ports::Port::poll_turn`）；端口的报告每交付 [`MOST_BEFORE_WAKE`] 项，到期的唤醒即获得一次交付的机会。
//!
//! 驱动自身不等待任何事物：无事可做时调用 [`Reactor::wait`]，等到端口可能有新的动静、计算得出结果
//! 或状态机要求的唤醒时刻。状态机只在调用驱动的线程内被调用。

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::task::Waker;
use std::thread;

use box_ports::{Port, Reactor};
use box_types::{
    Boundary, Input, Instant, Job, LaneOf, Machine, Never, NoticeOf, Output, RequestOf, Segments,
    Strict, Top,
};

/// 端口的报告接连交付至多该项数之后，到期的唤醒先于下一项报告交付。
pub const MOST_BEFORE_WAKE: u32 = 16;

/// 接在端口 `P` 上、由 `R` 给出时刻并等待的状态机 `M`。状态机位于最外层：上方只有命令与事件。
pub struct Driver<M: Machine, P, R> {
    machine: Strict<M>,
    ports: P,
    reactor: R,
    /// 已向端口取过报告的次数：端口据此轮流被先询问。
    turn: u32,
    /// 上一次交付唤醒、或得知没有到期的唤醒之后，接连交付的报告的项数。
    since_wake: u32,
    /// 状态机已上报、调用方尚未取走的事件。
    events: Vec<NoticeOf<M::Up>>,
    /// 执行计算的线程。状态机交出第一项计算时创建。
    workshop: Option<Workshop<M::Job>>,
}

/// 执行计算的线程：各项计算按交出的先后逐项执行，结果按同样的先后返回。
struct Workshop<J: Job> {
    /// 交给线程的计算。驱动不再使用时关闭，线程执行完进行中的一项之后结束。
    jobs: Sender<J>,
    /// 线程得出的结果。
    finished: Receiver<J::Done>,
    /// 已交出而结果尚未取回的计算的项数。
    outstanding: usize,
}

/// 线程结束时唤醒等待：计算 panic 时，驱动由此得知线程已结束。
struct Parting(Waker);

impl Drop for Parting {
    fn drop(&mut self) {
        self.0.wake_by_ref();
    }
}

impl<J: Job> Workshop<J> {
    /// 创建执行计算的线程，每得出一项结果以 `waker` 唤醒等待。
    fn open(waker: Waker) -> Self {
        let (jobs, queued) = mpsc::channel::<J>();
        let (results, finished) = mpsc::channel();
        let run = move || {
            // 结果的发送端先于唤醒关闭：驱动被唤醒时已能得知线程结束。
            let parting = Parting(waker);
            let results = results;
            while let Ok(job) = queued.recv() {
                if results.send(job.run()).is_err() {
                    return;
                }
                parting.0.wake_by_ref();
            }
        };
        let spawned = thread::Builder::new().name("jobs".into()).spawn(run);
        if let Err(error) = spawned {
            panic!("无法创建执行计算的线程：{error}");
        }
        Workshop {
            jobs,
            finished,
            outstanding: 0,
        }
    }

    fn start(&mut self, job: J) {
        self.outstanding += 1;
        if self.jobs.send(job).is_err() {
            panic!("执行计算的线程已结束");
        }
    }

    /// 取回下一项已得出的结果。
    fn take(&mut self) -> Option<J::Done> {
        if self.outstanding == 0 {
            return None;
        }
        match self.finished.try_recv() {
            Ok(done) => {
                self.outstanding -= 1;
                Some(done)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => panic!("执行计算的线程已结束"),
        }
    }
}

impl<M, P, R> Driver<M, P, R>
where
    M: Machine<Up: Boundary<Lane: Never>>,
    P: Port<M::Down>,
    R: Reactor,
{
    /// 接上端口，并执行状态机构造时已排定的动作。
    pub fn new(machine: M, ports: P, reactor: R) -> Self {
        let mut driver = Driver {
            machine: Strict::per_input(machine),
            ports,
            reactor,
            turn: 0,
            since_wake: 0,
            events: Vec::new(),
            workshop: None,
        };
        let now = driver.reactor.now();
        driver.settle(now);
        driver
    }

    /// 向状态机下达一条命令。
    pub fn command(&mut self, command: RequestOf<M::Up>) {
        self.feed(Input::Above(command));
    }

    /// 处理此刻已有的全部输入。没有任何输入、也没有可发出的数据时，等待到有动静或状态机要求的唤醒时刻，
    /// 然后处理。
    pub fn turn(&mut self) {
        self.advance(None);
    }

    /// 同 [`turn`](Driver::turn)，但等待不超过时刻 `limit`。
    pub fn turn_until(&mut self, limit: Instant) {
        self.advance(Some(limit));
    }

    /// 此刻的时刻。
    pub fn now(&mut self) -> Instant {
        self.reactor.now()
    }

    fn advance(&mut self, limit: Option<Instant>) {
        if self.work() {
            return;
        }
        let deadline = match (self.machine.next_wake(), limit) {
            (Some(wake), Some(limit)) => Some(wake.min(limit)),
            (wake, limit) => wake.or(limit),
        };
        self.reactor.wait(deadline);
        self.work();
    }

    /// 取走状态机自上次调用以来上报的事件。
    pub fn take_events(&mut self) -> Vec<NoticeOf<M::Up>> {
        std::mem::take(&mut self.events)
    }

    /// 查看状态机。
    pub fn machine(&self) -> &M {
        self.machine.inner()
    }

    /// 查看端口。
    pub fn ports(&self) -> &P {
        &self.ports
    }

    /// 逐项交付此刻已有的输入，并向可以发出数据的通道拉取。交付过输入或发出过数据时返回 `true`。
    fn work(&mut self) -> bool {
        let mut worked = false;
        while let Some(input) = self.next_input() {
            self.feed(input);
            worked = true;
        }
        // 通道此前写满、此刻可以继续发出数据时，没有任何输入也要拉取。
        let now = self.reactor.now();
        self.settle(now) || worked
    }

    /// 下一项输入：已完成的计算先于端口的报告，端口的报告先于到期的唤醒；报告接连交付了
    /// [`MOST_BEFORE_WAKE`] 项时，到期的唤醒先交付一次。
    fn next_input(&mut self) -> Option<Input<M::Down, M::Up, M::Job>> {
        if let Some(done) = self.workshop.as_mut().and_then(Workshop::take) {
            return Some(Input::Done(done));
        }
        if self.since_wake >= MOST_BEFORE_WAKE {
            self.since_wake = 0;
            if self.due() {
                return Some(Input::Tick);
            }
        }
        let turn = self.turn;
        self.turn = self.turn.wrapping_add(1);
        if let Some(notice) = self.ports.poll_turn(turn) {
            self.since_wake += 1;
            return Some(Input::Below(notice));
        }
        self.since_wake = 0;
        self.due().then_some(Input::Tick)
    }

    /// 状态机要求的唤醒时刻已到。
    fn due(&mut self) -> bool {
        let now = self.reactor.now();
        self.machine.next_wake().is_some_and(|at| at <= now)
    }

    fn feed(&mut self, input: Input<M::Down, M::Up, M::Job>) {
        let now = self.reactor.now();
        self.machine.handle(now, input);
        self.settle(now);
    }

    /// 取尽状态机的动作并逐项执行，再向可以发出数据的通道拉取；如此往复，直到二者均不再有所得。
    /// 每一轮拉取之后都再取一次动作：状态机收到下一项输入时，动作总是已经取尽。二者取尽之后核对状态机
    /// 内部的条件，其间没有交付输入、也没有取到动作或数据时不核对。发出过数据时返回 `true`。
    fn settle(&mut self, now: Instant) -> bool {
        let mut sent = false;
        self.act(now);
        loop {
            let machine = &mut self.machine;
            let mut supply = |lane: LaneOf<M::Down>, budget: usize, out: &mut Segments| {
                machine.poll_transmit(now, lane, budget, out, &mut Top);
            };
            let pulled = self.ports.pull(&mut supply);
            let acted = self.act(now);
            sent |= pulled;
            if !pulled && !acted {
                self.machine.audit();
                return sent;
            }
        }
    }

    /// 取尽状态机的动作并逐项执行。取到过动作时返回 `true`。
    fn act(&mut self, now: Instant) -> bool {
        let mut acted = false;
        while let Some(output) = self.machine.poll_output(now) {
            acted = true;
            match output {
                Output::Below(request) => self.ports.request(request),
                Output::Above(event) => self.events.push(event),
                Output::Job(job) => {
                    let reactor = &self.reactor;
                    let workshop = self
                        .workshop
                        .get_or_insert_with(|| Workshop::open(reactor.waker()));
                    workshop.start(job);
                }
            }
        }
        acted
    }
}
