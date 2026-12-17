//! 驱动：把一台状态机接到端口上运行。
//!
//! 驱动按状态机约定的次序调用它（见 `box_types::Machine`）：交付一项输入，取尽动作，向各条可以发出数据的通道
//! 拉取，直到二者均不再有所得，然后才交付下一项输入。状态机提出的要求交给端口执行，上报的事件留待调用方取走，
//! 交出的计算立即执行、结果作为下一项输入送回。输入依次取自：已完成的计算、端口的报告、到期的唤醒。
//!
//! 各方的输入接连不断时，任何一方都不会一直等待：下方由几个端口组成时，各个端口轮流被先询问
//! （`box_ports::Port::poll_turn`）；端口的报告每交付 [`MOST_BEFORE_WAKE`] 项，到期的唤醒即获得一次交付的机会。
//!
//! 驱动自身不等待任何事物：无事可做时调用 [`Reactor::wait`]，等到端口可能有新的动静或状态机要求的唤醒时刻。
//! 整个过程在一个线程内进行。

use std::collections::VecDeque;

use box_ports::{Port, Reactor};
use box_types::{
    Boundary, DoneOf, Input, Instant, Job, LaneOf, Machine, Never, NoticeOf, Output, RequestOf,
    Segments, Strict, Top,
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
    /// 已执行完毕、尚未送回状态机的计算结果。
    finished: VecDeque<DoneOf<M>>,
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
            machine: Strict::new(machine),
            ports,
            reactor,
            turn: 0,
            since_wake: 0,
            events: Vec::new(),
            finished: VecDeque::new(),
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
        if let Some(done) = self.finished.pop_front() {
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
    /// 每一轮拉取之后都再取一次动作：状态机收到下一项输入时，动作总是已经取尽。发出过数据时返回 `true`。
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
                Output::Job(job) => self.finished.push_back(job.run()),
            }
        }
        acted
    }
}
