//! 记录驱动方对最外层状态机的每一次调用，并在另一个状态机上重放。
//!
//! 状态机不做 I/O，也不读时钟：它的行为只取决于构造时的参数与此后收到的调用。把调用连同所得记录下来，
//! 交给一个以同样参数构造的状态机重放，每一步的所得应当相同；不同则说明状态机的行为取决于调用之外的因素。
//!
//! 交给运行环境执行的计算不记录内容：计算及其结果在记录中以同一个编号表示（[`Ticket`]）。计算的结果只取决于
//! 它自身携带的数据：重放时，重放的状态机交出的计算被重新执行一次，记录中在哪一步送回结果，重放时即在该步送回。
//! 计算与结果的类型因此不必可以复制、比较或打印，其中的密钥不进入记录。
//!
//! 记录保存在内存中，输入与动作逐项复制，拉取到的数据复制为一段。它用于测试与开发，不用于转发数据的路径。

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Debug;

use bytes::Bytes;

use crate::machine::{
    Boundary, Input, InputOf, Job, LaneOf, Machine, Never, Output, OutputOf, Supply, Top,
};
use crate::segments::Segments;
use crate::time::Instant;

/// 可以复制、比较、打印的值。
pub trait Value: Clone + PartialEq + Debug {}

impl<T: Clone + PartialEq + Debug> Value for T {}

/// 可以记录的状态机：位于最外层（上方没有可拉取的通道），边界上的词汇都是 [`Value`]。
pub trait Recordable:
    Machine<
    Down: Boundary<Request: Value, Notice: Value, Lane: Value>,
    Up: Boundary<Request: Value, Notice: Value, Lane: Never>,
>
{
}

impl<M> Recordable for M where
    M: Machine<
        Down: Boundary<Request: Value, Notice: Value, Lane: Value>,
        Up: Boundary<Request: Value, Notice: Value, Lane: Never>,
    >
{
}

/// 一项计算在记录中的编号：被记录的状态机交出的第几项计算，从 0 起。该项计算的结果以同一个编号表示。
///
/// 它本身是一项结果即为自身的计算，记录中的输入与动作因此沿用 [`Input`] 与 [`Output`]，
/// 其中计算及其结果的位置上是编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket(pub u64);

impl Job for Ticket {
    type Done = Ticket;

    fn run(self) -> Ticket {
        self
    }
}

/// 带有编号的计算或结果。[`Recorded`] 为被包裹的状态机交出的每一项计算编号，结果以同一个编号送回。
pub struct Numbered<T> {
    ticket: Ticket,
    inner: T,
}

impl<J: Job> Job for Numbered<J> {
    type Done = Numbered<J::Done>;

    fn run(self) -> Numbered<J::Done> {
        Numbered {
            ticket: self.ticket,
            inner: self.inner.run(),
        }
    }
}

/// 驱动方的一次调用及其所得。`I`、`O`、`L` 分别是输入、动作与下方通道编号的类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call<I, O, L> {
    /// 交付了一项输入。
    Handle(I),
    /// 取出动作，以及取到的动作。
    Output(Option<O>),
    /// 在通道 `lane` 上以上限 `budget` 拉取，状态机交出了 `data`。
    Transmit {
        lane: L,
        budget: usize,
        data: Vec<u8>,
    },
}

/// 记录中的一步。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step<I, O, L> {
    /// 调用时给出的时刻。
    pub now: Instant,
    pub call: Call<I, O, L>,
    /// 该次调用之后状态机给出的唤醒时刻。
    pub wake: Option<Instant>,
}

/// 状态机 `M` 的记录中的输入：计算的结果以编号表示。
pub type LoggedInput<M> = Input<<M as Machine>::Down, <M as Machine>::Up, Ticket>;
/// 状态机 `M` 的记录中的动作：计算以编号表示。
pub type LoggedOutput<M> = Output<<M as Machine>::Down, <M as Machine>::Up, Ticket>;
/// 状态机 `M` 的记录中的一步。
pub type StepOf<M> = Step<LoggedInput<M>, LoggedOutput<M>, LaneOf<<M as Machine>::Down>>;

/// 一段记录：按先后排列的各步，至多保留最近的若干步。
pub struct Log<M: Recordable> {
    steps: VecDeque<StepOf<M>>,
    limit: usize,
    dropped: u64,
}

impl<M: Recordable> Log<M> {
    fn new(limit: usize) -> Self {
        Log {
            steps: VecDeque::new(),
            limit,
            dropped: 0,
        }
    }

    fn push(&mut self, step: StepOf<M>) {
        self.steps.push_back(step);
        if self.steps.len() > self.limit {
            self.steps.pop_front();
            self.dropped += 1;
        }
    }

    /// 已保留的各步，按先后顺序排列。
    pub fn steps(&self) -> impl Iterator<Item = &StepOf<M>> {
        self.steps.iter()
    }

    /// 因超出保留的步数而被丢弃的步数。丢弃的总是最早的。
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// 包在最外层状态机之外，记录驱动方的每一次调用。对驱动方而言，它与被包裹的状态机的区别只在于
/// 计算带有编号（[`Numbered`]）。
pub struct Recorded<M: Recordable> {
    machine: M,
    log: Log<M>,
    /// 已交出的计算的数量，即下一项计算的编号。
    issued: u64,
}

impl<M: Recordable> Recorded<M> {
    /// 记录至多保留最近的 `limit` 步。
    pub fn new(machine: M, limit: usize) -> Self {
        Recorded {
            machine,
            log: Log::new(limit),
            issued: 0,
        }
    }

    pub fn log(&self) -> &Log<M> {
        &self.log
    }
}

impl<M: Recordable> Machine for Recorded<M> {
    type Down = M::Down;
    type Up = M::Up;
    type Job = Numbered<M::Job>;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        let (logged, input) = match input {
            Input::Below(notice) => (Input::Below(notice.clone()), Input::Below(notice)),
            Input::Above(request) => (Input::Above(request.clone()), Input::Above(request)),
            Input::Done(done) => (Input::Done(done.ticket), Input::Done(done.inner)),
            Input::Tick => (Input::Tick, Input::Tick),
        };
        self.machine.handle(now, input);
        self.log.push(Step {
            now,
            call: Call::Handle(logged),
            wake: self.machine.next_wake(),
        });
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        let output: Option<OutputOf<Self>> =
            self.machine.poll_output(now).map(|output| match output {
                Output::Below(request) => Output::Below(request),
                Output::Above(notice) => Output::Above(notice),
                Output::Job(job) => {
                    let ticket = Ticket(self.issued);
                    self.issued += 1;
                    Output::Job(Numbered { ticket, inner: job })
                }
            });
        let logged: Option<LoggedOutput<M>> = output.as_ref().map(|output| match output {
            Output::Below(request) => Output::Below(request.clone()),
            Output::Above(notice) => Output::Above(notice.clone()),
            Output::Job(job) => Output::Job(job.ticket),
        });
        self.log.push(Step {
            now,
            call: Call::Output(logged),
            wake: self.machine.next_wake(),
        });
        output
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: LaneOf<Self::Down>,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<LaneOf<Self::Up>>,
    ) {
        let before = out.count();
        self.machine.poll_transmit(now, lane, budget, out, above);
        let data = joined(out.parts().iter().skip(before));
        self.log.push(Step {
            now,
            call: Call::Transmit { lane, budget, data },
            wake: self.machine.next_wake(),
        });
    }

    fn next_wake(&self) -> Option<Instant> {
        self.machine.next_wake()
    }

    fn check(&self) -> Result<(), String> {
        self.machine.check()
    }
}

fn joined<'a>(parts: impl Iterator<Item = &'a Bytes>) -> Vec<u8> {
    let mut data = Vec::new();
    for part in parts {
        data.extend_from_slice(part);
    }
    data
}

/// 记录无法在给定的状态机上重放出相同的所得。
#[derive(Debug, PartialEq, Eq)]
pub enum Mismatch<S> {
    /// 记录的开头已被丢弃，无从自状态机构造之时重放。
    Truncated { dropped: u64 },
    /// 第 `index` 步（从 0 起）送回了一项计算的结果，而此前各步中没有编号相同、结果尚未送回的计算：
    /// 被记录的状态机收到的结果并非出自它交出的计算，或同一项计算的结果送回了两次。
    Unissued { index: usize },
    /// 第 `index` 步（从 0 起）的所得与记录不同。
    Diverged {
        index: usize,
        recorded: Box<S>,
        replayed: Box<S>,
    },
}

/// 把 `log` 中的调用依次交给 `fresh`，逐步比较所得与唤醒时刻。`fresh` 交出的计算，在记录中送回其结果的一步
/// 执行并送回。
///
/// `fresh` 须是刚构造、尚未被调用过的状态机，构造时的参数与被记录的状态机相同。
pub fn replay<M: Recordable>(log: &Log<M>, fresh: M) -> Result<(), Mismatch<StepOf<M>>> {
    if log.dropped() > 0 {
        return Err(Mismatch::Truncated {
            dropped: log.dropped(),
        });
    }
    let mut machine = fresh;
    // 重放的状态机已交出、结果尚未送回的计算。
    let mut pending: BTreeMap<Ticket, M::Job> = BTreeMap::new();
    let mut issued = 0;
    for (index, recorded) in log.steps().enumerate() {
        let now = recorded.now;
        let call = match &recorded.call {
            Call::Handle(input) => {
                let replayed = match input.clone() {
                    Input::Below(notice) => Input::Below(notice),
                    Input::Above(request) => Input::Above(request),
                    Input::Done(ticket) => {
                        let Some(job) = pending.remove(&ticket) else {
                            return Err(Mismatch::Unissued { index });
                        };
                        Input::Done(job.run())
                    }
                    Input::Tick => Input::Tick,
                };
                machine.handle(now, replayed);
                Call::Handle(input.clone())
            }
            Call::Output(_) => Call::Output(machine.poll_output(now).map(|output| match output {
                Output::Below(request) => Output::Below(request),
                Output::Above(notice) => Output::Above(notice),
                Output::Job(job) => {
                    let ticket = Ticket(issued);
                    issued += 1;
                    pending.insert(ticket, job);
                    Output::Job(ticket)
                }
            })),
            Call::Transmit { lane, budget, .. } => {
                let mut out = Segments::new();
                machine.poll_transmit(now, *lane, *budget, &mut out, &mut Top);
                Call::Transmit {
                    lane: *lane,
                    budget: *budget,
                    data: joined(out.parts().iter()),
                }
            }
        };
        let replayed = Step {
            now,
            call,
            wake: machine.next_wake(),
        };
        if replayed != *recorded {
            return Err(Mismatch::Diverged {
                index,
                recorded: Box::new(recorded.clone()),
                replayed: Box::new(replayed),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use core::convert::Infallible;
    use core::sync::atomic::{AtomicU32, Ordering};
    use core::time::Duration;

    use super::*;
    use crate::machine::Control;
    use crate::testing::{at, pull, App, AppCommand, AppEvent, Wire};

    const ROOMY: usize = 64;

    /// 驱动方依次得到的内容。交出的计算只记其出现，不记内容。
    #[derive(Debug, PartialEq)]
    enum Seen {
        Asked(u32),
        Event(AppEvent),
        Job,
        Pulled(Vec<u8>),
    }

    /// 取尽 `machine` 的动作，其中的计算存入 `jobs`。
    fn drain<M>(machine: &mut M, millis: u64, seen: &mut Vec<Seen>, jobs: &mut VecDeque<M::Job>)
    where
        M: Machine<Down = Wire, Up = Control<AppCommand, AppEvent>>,
    {
        while let Some(output) = machine.poll_output(at(millis)) {
            seen.push(match output {
                Output::Below(request) => Seen::Asked(request),
                Output::Above(event) => Seen::Event(event),
                Output::Job(job) => {
                    jobs.push_back(job);
                    Seen::Job
                }
            });
        }
    }

    /// 驱动 `machine` 执行一次：下达要求、取尽动作、执行它交出的计算并送回结果、拉取、按时刻唤醒。
    /// 返回驱动方依次得到的内容。
    fn exercise<M>(machine: &mut M) -> Vec<Seen>
    where
        M: Machine<Down = Wire, Up = Control<AppCommand, AppEvent>>,
    {
        let (mut seen, mut jobs) = (Vec::new(), VecDeque::new());
        drain(machine, 0, &mut seen, &mut jobs);
        machine.handle(at(1), Input::Above(AppCommand::AskBetweenEvents(7)));
        drain(machine, 1, &mut seen, &mut jobs);
        machine.handle(at(2), Input::Above(AppCommand::Compute(3)));
        drain(machine, 2, &mut seen, &mut jobs);
        let job = jobs.pop_front().expect("已要求计算");
        machine.handle(at(3), Input::Done(job.run()));
        drain(machine, 3, &mut seen, &mut jobs);
        machine.handle(at(4), Input::Above(AppCommand::Queue(b"hello")));
        drain(machine, 4, &mut seen, &mut jobs);
        seen.push(Seen::Pulled(pull(machine, at(4), 2, 3)));
        drain(machine, 4, &mut seen, &mut jobs);
        machine.handle(at(5), Input::Below(11));
        drain(machine, 5, &mut seen, &mut jobs);
        machine.handle(at(9), Input::Tick);
        drain(machine, 9, &mut seen, &mut jobs);
        assert!(jobs.is_empty());
        seen
    }

    fn recorded(app: App) -> Recorded<App> {
        let mut machine = Recorded::new(app, ROOMY);
        exercise(&mut machine);
        machine
    }

    fn step(millis: u64, call: Call<LoggedInput<App>, LoggedOutput<App>, u8>) -> StepOf<App> {
        Step {
            now: at(millis),
            call,
            wake: None,
        }
    }

    #[test]
    fn every_call_is_recorded_in_order_with_what_it_yielded() {
        let machine = recorded(App::default());

        let expected = vec![
            step(0, Call::Output(None)),
            step(
                1,
                Call::Handle(Input::Above(AppCommand::AskBetweenEvents(7))),
            ),
            step(1, Call::Output(Some(Output::Above(AppEvent::Before)))),
            step(1, Call::Output(Some(Output::Below(7)))),
            step(1, Call::Output(Some(Output::Above(AppEvent::After)))),
            step(1, Call::Output(None)),
            step(2, Call::Handle(Input::Above(AppCommand::Compute(3)))),
            step(2, Call::Output(Some(Output::Job(Ticket(0))))),
            step(2, Call::Output(None)),
            step(3, Call::Handle(Input::Done(Ticket(0)))),
            step(3, Call::Output(Some(Output::Above(AppEvent::Computed(9))))),
            step(3, Call::Output(None)),
            step(4, Call::Handle(Input::Above(AppCommand::Queue(b"hello")))),
            step(4, Call::Output(None)),
            step(
                4,
                Call::Transmit {
                    lane: 2,
                    budget: 3,
                    data: b"hel".to_vec(),
                },
            ),
            step(4, Call::Output(None)),
            step(5, Call::Handle(Input::Below(11))),
            step(5, Call::Output(Some(Output::Above(AppEvent::Heard(11))))),
            step(5, Call::Output(None)),
            step(9, Call::Handle(Input::Tick)),
            step(9, Call::Output(Some(Output::Above(AppEvent::Woken)))),
            step(9, Call::Output(None)),
        ];
        let steps: Vec<_> = machine.log().steps().cloned().collect();
        assert_eq!(steps, expected);
        assert_eq!(machine.log().dropped(), 0);
    }

    #[test]
    fn the_driver_gets_exactly_what_the_machine_gives() {
        let bare = exercise(&mut App::default());
        let wrapped = exercise(&mut Recorded::new(App::default(), ROOMY));

        assert_eq!(wrapped, bare);
        assert_eq!(
            bare,
            [
                Seen::Event(AppEvent::Before),
                Seen::Asked(7),
                Seen::Event(AppEvent::After),
                Seen::Job,
                Seen::Event(AppEvent::Computed(9)),
                Seen::Pulled(b"hel".to_vec()),
                Seen::Event(AppEvent::Heard(11)),
                Seen::Event(AppEvent::Woken),
            ]
        );
    }

    #[test]
    fn the_wake_time_after_each_call_is_recorded() {
        let machine = recorded(App::default().waking_at(at(9)));

        let wakes: Vec<_> = machine.log().steps().map(|step| step.wake).collect();
        let (armed, cleared) = wakes.split_at(wakes.len() - 3);
        assert!(armed.iter().all(|wake| *wake == Some(at(9))));
        assert_eq!(cleared, [None, None, None]);
        assert_eq!(machine.next_wake(), None);
    }

    #[test]
    fn data_already_in_the_container_is_not_recorded_as_handed_out() {
        let mut machine = Recorded::new(App::default(), ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Above(AppCommand::Queue(b"new")));
        assert!(machine.poll_output(at(1)).is_none());

        let mut out = Segments::new();
        out.push(Bytes::from_static(b"earlier"));
        machine.poll_transmit(at(1), 0, 8, &mut out, &mut Top);

        assert_eq!(out.bytes(), 10);
        let last = machine.log().steps().last().map(|step| step.call.clone());
        assert_eq!(
            last,
            Some(Call::Transmit {
                lane: 0,
                budget: 8,
                data: b"new".to_vec(),
            })
        );
    }

    #[test]
    fn a_machine_built_the_same_way_replays_a_recording_step_for_step() {
        let machine = recorded(App::default().waking_at(at(9)));

        assert_eq!(
            replay(machine.log(), App::default().waking_at(at(9))),
            Ok(())
        );
    }

    /// 行为由三个参数决定：`bias` 加在上报的数上，`stamp` 是被拉取时交出的字节，`alarm` 是要求的唤醒时刻。
    #[derive(Clone)]
    struct Shaped {
        bias: u32,
        stamp: u8,
        alarm: u64,
        outputs: VecDeque<Output<Wire, Control<u32, u32>, Infallible>>,
    }

    impl Shaped {
        fn new(bias: u32, stamp: u8, alarm: u64) -> Self {
            Shaped {
                bias,
                stamp,
                alarm,
                outputs: VecDeque::new(),
            }
        }
    }

    impl Machine for Shaped {
        type Down = Wire;
        type Up = Control<u32, u32>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            if let Input::Above(value) = input {
                self.outputs.push_back(Output::Above(value + self.bias));
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.outputs.pop_front()
        }

        fn poll_transmit(
            &mut self,
            _now: Instant,
            _lane: u8,
            _budget: usize,
            out: &mut Segments,
            _above: &mut dyn Supply<Infallible>,
        ) {
            out.push(Bytes::copy_from_slice(&[self.stamp]));
        }

        fn next_wake(&self) -> Option<Instant> {
            Some(Instant::from_origin(Duration::from_millis(self.alarm)))
        }
    }

    fn shaped_log(machine: Shaped) -> Recorded<Shaped> {
        let mut machine = Recorded::new(machine, ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Above(40));
        while machine.poll_output(at(1)).is_some() {}
        assert_eq!(pull(&mut machine, at(1), 0, 4).len(), 1);
        assert!(machine.poll_output(at(1)).is_none());
        machine
    }

    fn divergence(replayed_on: Shaped) -> (usize, StepOf<Shaped>, StepOf<Shaped>) {
        let original = shaped_log(Shaped::new(2, b'a', 50));
        match replay(original.log(), replayed_on) {
            Err(Mismatch::Diverged {
                index,
                recorded,
                replayed,
            }) => (index, *recorded, *replayed),
            other => panic!("重放本应在某一步不同，实际是 {other:?}"),
        }
    }

    #[test]
    fn an_output_that_differs_is_reported_with_the_step_where_it_happened() {
        let (index, recorded, replayed) = divergence(Shaped::new(3, b'a', 50));

        assert_eq!(index, 2);
        assert_eq!(recorded.call, Call::Output(Some(Output::Above(42))));
        assert_eq!(replayed.call, Call::Output(Some(Output::Above(43))));
    }

    #[test]
    fn transmitted_bytes_that_differ_are_reported() {
        let (index, recorded, replayed) = divergence(Shaped::new(2, b'b', 50));

        assert_eq!(index, 4);
        assert_eq!(
            (recorded.call, replayed.call),
            (
                Call::Transmit {
                    lane: 0,
                    budget: 4,
                    data: b"a".to_vec(),
                },
                Call::Transmit {
                    lane: 0,
                    budget: 4,
                    data: b"b".to_vec(),
                },
            )
        );
    }

    #[test]
    fn a_wake_time_that_differs_is_reported_even_when_everything_else_agrees() {
        let (index, recorded, replayed) = divergence(Shaped::new(2, b'a', 51));

        assert_eq!(index, 0);
        assert_eq!(recorded.call, replayed.call);
        assert_eq!((recorded.wake, replayed.wake), (Some(at(50)), Some(at(51))));
    }

    /// 两数之积。它与它的结果均不能复制、比较或打印。
    struct Product(u32, u32);

    struct Multiplied(u32);

    impl Job for Product {
        type Done = Multiplied;

        fn run(self) -> Multiplied {
            Multiplied(self.0 * self.1)
        }
    }

    /// 每收到一个数即交出一项计算：该数与 `factor` 之积。结果送回之后上报。
    struct Multiplier {
        factor: u32,
        outputs: VecDeque<Output<Wire, Control<u32, u32>, Product>>,
    }

    impl Multiplier {
        fn new(factor: u32) -> Self {
            Multiplier {
                factor,
                outputs: VecDeque::new(),
            }
        }
    }

    impl Machine for Multiplier {
        type Down = Wire;
        type Up = Control<u32, u32>;
        type Job = Product;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            match input {
                Input::Above(value) => {
                    self.outputs
                        .push_back(Output::Job(Product(value, self.factor)));
                }
                Input::Done(Multiplied(product)) => self.outputs.push_back(Output::Above(product)),
                Input::Below(_) | Input::Tick => {}
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.outputs.pop_front()
        }
    }

    type Computing = Recorded<Multiplier>;

    /// 向 `machine` 下达一个数，返回它交出的计算。
    fn asked(machine: &mut Computing, millis: u64, value: u32) -> Numbered<Product> {
        machine.handle(at(millis), Input::Above(value));
        let Some(Output::Job(job)) = machine.poll_output(at(millis)) else {
            panic!("每个数对应一项计算");
        };
        assert!(machine.poll_output(at(millis)).is_none());
        job
    }

    /// 把一项结果送回 `machine`，返回它随后上报的各个数。
    fn returned(machine: &mut Computing, millis: u64, done: Numbered<Multiplied>) -> Vec<u32> {
        machine.handle(at(millis), Input::Done(done));
        let mut reported = Vec::new();
        while let Some(output) = machine.poll_output(at(millis)) {
            match output {
                Output::Above(product) => reported.push(product),
                Output::Below(_) | Output::Job(_) => panic!("结果送回之后只上报"),
            }
        }
        reported
    }

    /// 下达 5 与 7 两个数，后一项计算的结果先送回。
    fn computing(factor: u32) -> Computing {
        let mut machine = Recorded::new(Multiplier::new(factor), ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        let first = asked(&mut machine, 1, 5);
        let second = asked(&mut machine, 2, 7);
        assert_eq!(returned(&mut machine, 3, second.run()), [7 * factor]);
        assert_eq!(returned(&mut machine, 4, first.run()), [5 * factor]);
        machine
    }

    #[test]
    fn a_computation_and_its_result_are_recorded_by_the_same_number() {
        let machine = computing(3);

        let numbers: Vec<String> = machine
            .log()
            .steps()
            .filter_map(|step| match &step.call {
                Call::Output(Some(Output::Job(Ticket(number)))) => {
                    Some(alloc::format!("交出 {number}"))
                }
                Call::Handle(Input::Done(Ticket(number))) => Some(alloc::format!("送回 {number}")),
                _ => None,
            })
            .collect();
        assert_eq!(numbers, ["交出 0", "交出 1", "送回 1", "送回 0"]);
    }

    #[test]
    fn computations_are_run_again_and_returned_in_the_recorded_order() {
        let machine = computing(3);

        assert_eq!(replay(machine.log(), Multiplier::new(3)), Ok(()));
    }

    #[test]
    fn a_computation_that_differs_shows_where_its_result_is_used() {
        let machine = computing(3);

        let outcome = replay(machine.log(), Multiplier::new(4));

        let Err(Mismatch::Diverged {
            index,
            recorded,
            replayed,
        }) = outcome
        else {
            panic!("重放本应在某一步不同，实际是 {outcome:?}");
        };
        assert_eq!(index, 8);
        assert_eq!(recorded.call, Call::Output(Some(Output::Above(21))));
        assert_eq!(replayed.call, Call::Output(Some(Output::Above(28))));
    }

    #[test]
    fn a_result_returned_twice_is_reported() {
        let mut machine = Recorded::new(Multiplier::new(3), ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        let job = asked(&mut machine, 1, 5);
        let again = Numbered {
            ticket: job.ticket,
            inner: Multiplied(15),
        };
        assert_eq!(returned(&mut machine, 2, job.run()), [15]);
        assert_eq!(returned(&mut machine, 3, again), [15]);

        assert_eq!(
            replay(machine.log(), Multiplier::new(3)),
            Err(Mismatch::Unissued { index: 7 })
        );
    }

    #[test]
    fn a_result_of_a_computation_never_handed_out_is_reported() {
        let mut machine = Recorded::new(Multiplier::new(3), ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        let stray = Numbered {
            ticket: Ticket(0),
            inner: Multiplied(1),
        };
        assert_eq!(returned(&mut machine, 1, stray), [1]);

        assert_eq!(
            replay(machine.log(), Multiplier::new(3)),
            Err(Mismatch::Unissued { index: 1 })
        );
    }

    static ISSUED: AtomicU32 = AtomicU32::new(0);

    /// 上报的编号取自进程内共用的计数器，而不是来自输入。
    struct Numbering {
        outputs: VecDeque<Output<Wire, Control<(), u32>, Infallible>>,
    }

    impl Machine for Numbering {
        type Down = Wire;
        type Up = Control<(), u32>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            if let Input::Above(()) = input {
                let number = ISSUED.fetch_add(1, Ordering::Relaxed);
                self.outputs.push_back(Output::Above(number));
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.outputs.pop_front()
        }
    }

    #[test]
    fn behaviour_that_depends_on_something_other_than_the_calls_is_caught() {
        let fresh = || Numbering {
            outputs: VecDeque::new(),
        };
        let mut machine = Recorded::new(fresh(), ROOMY);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Above(()));
        while machine.poll_output(at(1)).is_some() {}

        let outcome = replay(machine.log(), fresh());

        assert!(matches!(outcome, Err(Mismatch::Diverged { index: 2, .. })));
    }

    #[test]
    fn only_the_latest_steps_are_kept_and_the_rest_are_counted() {
        let mut machine = Recorded::new(Shaped::new(0, b'a', 50), 2);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Above(1));
        while machine.poll_output(at(1)).is_some() {}

        let kept: Vec<_> = machine
            .log()
            .steps()
            .map(|step| step.call.clone())
            .collect();
        assert_eq!(
            kept,
            [Call::Output(Some(Output::Above(1))), Call::Output(None)]
        );
        assert_eq!(machine.log().dropped(), 2);
    }

    #[test]
    fn a_recording_that_lost_its_beginning_is_not_replayed() {
        let mut machine = Recorded::new(Shaped::new(0, b'a', 50), 1);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Tick);
        assert!(machine.poll_output(at(1)).is_none());

        assert_eq!(
            replay(machine.log(), Shaped::new(0, b'a', 50)),
            Err(Mismatch::Truncated { dropped: 2 })
        );
    }

    #[test]
    fn a_limit_of_zero_keeps_nothing() {
        let mut machine = Recorded::new(Shaped::new(0, b'a', 50), 0);
        assert!(machine.poll_output(at(0)).is_none());

        assert_eq!(machine.log().steps().count(), 0);
        assert_eq!(machine.log().dropped(), 1);
    }

    #[test]
    fn the_conditions_of_the_recorded_machine_are_still_checked() {
        let sound = Recorded::new(App::default(), ROOMY);
        let broken = Recorded::new(App::default().broken("内层"), ROOMY);

        assert_eq!(sound.check(), Ok(()));
        assert_eq!(broken.check(), Err(String::from("内层")));
    }
}
