//! 把两个状态机叠成一个：下层向上提供的边界，正是上层在下方使用的边界。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;

use crate::machine::{
    Boundary, Either, Input, InputOf, LaneOf, Machine, NoticeOf, Output, OutputOf, Supply,
};
use crate::segments::Segments;
use crate::time::Instant;

/// 叠在一起的两个状态机。对外，下方是下层的下方边界，上方是上层的上方边界。
///
/// - 下层向上报告的事交给上层，上层向下提出的要求交给下层，两层各自遵守 [`Machine`] 约定的次序。
/// - 唤醒时刻取两层中较早的一个；时刻到达时，只唤醒自身时刻已到的一层。
/// - 下方的通道被拉取时由下层作答，下层经 `above` 向上层拉取。
/// - 两层交出的计算分别以 [`Either::Left`]（下层）与 [`Either::Right`]（上层）标记，结果按标记送回。
pub struct Stack<L, U>
where
    L: Machine,
    U: Machine<Down = L::Up>,
{
    lower: L,
    upper: U,
    /// 下层已经报告、尚未交给上层的事。上层的动作取尽之后才交付下一项。
    rising: VecDeque<NoticeOf<L::Up>>,
}

impl<L, U> Stack<L, U>
where
    L: Machine,
    U: Machine<Down = L::Up>,
{
    pub fn new(lower: L, upper: U) -> Self {
        Stack {
            lower,
            upper,
            rising: VecDeque::new(),
        }
    }

    pub fn lower(&self) -> &L {
        &self.lower
    }

    pub fn upper(&self) -> &U {
        &self.upper
    }
}

fn due(wake: Option<Instant>, now: Instant) -> bool {
    wake.is_some_and(|at| at <= now)
}

impl<L, U> Machine for Stack<L, U>
where
    L: Machine,
    U: Machine<Down = L::Up>,
{
    type Down = L::Down;
    type Up = U::Up;
    type Job = Either<L::Job, U::Job>;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.lower.handle(now, Input::Below(notice)),
            Input::Above(request) => self.upper.handle(now, Input::Above(request)),
            Input::Done(Either::Left(done)) => self.lower.handle(now, Input::Done(done)),
            Input::Done(Either::Right(done)) => self.upper.handle(now, Input::Done(done)),
            Input::Tick => {
                if due(self.lower.next_wake(), now) {
                    self.lower.handle(now, Input::Tick);
                }
                if due(self.upper.next_wake(), now) {
                    self.upper.handle(now, Input::Tick);
                }
            }
        }
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        loop {
            if let Some(output) = self.lower.poll_output(now) {
                match output {
                    Output::Below(request) => return Some(Output::Below(request)),
                    Output::Job(job) => return Some(Output::Job(Either::Left(job))),
                    Output::Above(notice) => self.rising.push_back(notice),
                }
                continue;
            }
            if let Some(output) = self.upper.poll_output(now) {
                match output {
                    Output::Above(notice) => return Some(Output::Above(notice)),
                    Output::Job(job) => return Some(Output::Job(Either::Right(job))),
                    Output::Below(request) => self.lower.handle(now, Input::Above(request)),
                }
                continue;
            }
            let notice = self.rising.pop_front()?;
            self.upper.handle(now, Input::Below(notice));
        }
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: LaneOf<Self::Down>,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<LaneOf<Self::Up>>,
    ) {
        let upper = &mut self.upper;
        let mut from_upper = |lane: LaneOf<L::Up>, budget: usize, out: &mut Segments| {
            upper.poll_transmit(now, lane, budget, out, &mut *above);
        };
        self.lower
            .poll_transmit(now, lane, budget, out, &mut from_upper);
    }

    fn next_wake(&self) -> Option<Instant> {
        match (self.lower.next_wake(), self.upper.next_wake()) {
            (Some(lower), Some(upper)) => Some(lower.min(upper)),
            (lower, upper) => lower.or(upper),
        }
    }

    fn check(&self) -> Result<(), String> {
        self.lower.check()?;
        self.upper.check()
    }
}

/// 不做任何处理的一层：上下两道边界相同，要求原样下传，报告原样上传，被拉取时原样向上层拉取。
///
/// 任何状态机叠在其上时，对外的行为与不叠时相同。
pub struct Passthrough<B: Boundary> {
    outputs: VecDeque<Output<B, B, Infallible>>,
}

impl<B: Boundary> Passthrough<B> {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<B: Boundary> Default for Passthrough<B> {
    fn default() -> Self {
        Passthrough {
            outputs: VecDeque::new(),
        }
    }
}

impl<B: Boundary> Machine for Passthrough<B> {
    type Down = B;
    type Up = B;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.outputs.push_back(Output::Above(notice)),
            Input::Above(request) => self.outputs.push_back(Output::Below(request)),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: B::Lane,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<B::Lane>,
    ) {
        above.pull(lane, budget, out);
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::VecDeque;
    use alloc::format;
    use alloc::vec::Vec;
    use core::convert::Infallible;

    use super::*;
    use crate::machine::{Control, Job};
    use crate::testing::{at, drain, pull, strict, App, AppCommand, AppEvent, Relay, Square, Wire};

    #[test]
    fn requests_go_down_through_the_lower_layer_and_notices_come_up() {
        let mut stack = Stack::new(strict(Relay::new(100, b'L')), strict(App::default()));
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(1), Input::Above(AppCommand::Ask(5)));
        assert_eq!(drain(&mut stack, at(1)), ["Below(105)"]);

        stack.handle(at(2), Input::Below(9));
        assert_eq!(drain(&mut stack, at(2)), ["Above(Heard(9))"]);
    }

    #[test]
    fn the_order_of_one_layer_s_outputs_is_kept() {
        let mut stack = Stack::new(strict(Relay::new(100, b'L')), strict(App::default()));
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(1), Input::Above(AppCommand::AskBetweenEvents(5)));

        assert_eq!(
            drain(&mut stack, at(1)),
            ["Above(Before)", "Below(105)", "Above(After)"]
        );
    }

    #[test]
    fn several_notices_from_below_are_delivered_one_at_a_time() {
        /// 收到一项要求后连续上报三件事。
        #[derive(Default)]
        struct Burst(VecDeque<Output<Wire, Wire, Infallible>>);

        impl Machine for Burst {
            type Down = Wire;
            type Up = Wire;
            type Job = Infallible;

            fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
                if let Input::Above(first) = input {
                    for notice in first..first + 3 {
                        self.0.push_back(Output::Above(notice));
                    }
                }
            }

            fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
                self.0.pop_front()
            }
        }

        let mut stack = Stack::new(strict(Burst::default()), strict(App::default()));
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(1), Input::Above(AppCommand::Ask(7)));

        assert_eq!(
            drain(&mut stack, at(1)),
            ["Above(Heard(7))", "Above(Heard(8))", "Above(Heard(9))"]
        );
    }

    #[test]
    fn the_wake_is_the_earlier_of_the_two_and_only_the_due_layer_is_woken() {
        let lower = Relay::new(0, b'L').waking_at(at(30));
        let upper = App::default().waking_at(at(20));
        let mut stack = Stack::new(strict(lower), strict(upper));
        assert!(drain(&mut stack, at(0)).is_empty());
        assert_eq!(stack.next_wake(), Some(at(20)));

        stack.handle(at(20), Input::Tick);
        assert_eq!(drain(&mut stack, at(20)), ["Above(Woken)"]);
        assert!(stack.lower().inner().ticks.is_empty());
        assert_eq!(stack.next_wake(), Some(at(30)));

        stack.handle(at(31), Input::Tick);
        assert!(drain(&mut stack, at(31)).is_empty());
        assert_eq!(stack.lower().inner().ticks, [at(31)]);
        assert_eq!(stack.next_wake(), None);
    }

    #[test]
    fn both_layers_are_woken_when_both_are_due() {
        let lower = Relay::new(0, b'L').waking_at(at(10));
        let upper = App::default().waking_at(at(10));
        let mut stack = Stack::new(strict(lower), strict(upper));
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(10), Input::Tick);

        assert_eq!(drain(&mut stack, at(10)), ["Above(Woken)"]);
        assert_eq!(stack.lower().inner().ticks, [at(10)]);
    }

    #[test]
    fn a_finished_job_returns_to_the_layer_that_issued_it() {
        let mut stack = Stack::new(strict(Relay::new(7, b'L')), strict(App::default()));
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(1), Input::Above(AppCommand::Compute(3)));
        let Some(Output::Job(from_upper)) = stack.poll_output(at(1)) else {
            panic!("上层应当交出一项计算");
        };
        assert_eq!(from_upper, Either::Right(Square(3)));
        assert!(drain(&mut stack, at(1)).is_empty());

        stack.handle(at(2), Input::Above(AppCommand::Ask(0)));
        let Some(Output::Job(from_lower)) = stack.poll_output(at(2)) else {
            panic!("下层应当交出一项计算");
        };
        assert_eq!(from_lower, Either::Left(Square(7)));
        assert!(drain(&mut stack, at(2)).is_empty());

        stack.handle(at(3), Input::Done(from_lower.run()));
        assert_eq!(drain(&mut stack, at(3)), ["Above(Heard(49))"]);

        stack.handle(at(4), Input::Done(from_upper.run()));
        assert_eq!(drain(&mut stack, at(4)), ["Above(Computed(9))"]);
    }

    #[test]
    fn transmit_is_pulled_through_each_layer_within_the_budget() {
        let inner = Stack::new(strict(Relay::new(0, b'B')), strict(App::default()));
        let mut stack = Stack::new(strict(Relay::new(0, b'A')), strict(inner));
        assert!(drain(&mut stack, at(0)).is_empty());
        assert!(pull(&mut stack, at(0), 1, 64).is_empty());
        assert!(drain(&mut stack, at(0)).is_empty());

        stack.handle(at(1), Input::Above(AppCommand::Queue(b"hello world")));
        assert!(drain(&mut stack, at(1)).is_empty());

        assert_eq!(pull(&mut stack, at(1), 1, 7), b"ABhello");
        assert!(drain(&mut stack, at(1)).is_empty());
        assert_eq!(pull(&mut stack, at(1), 1, 64), b"AB world");
        assert!(drain(&mut stack, at(1)).is_empty());
        assert!(pull(&mut stack, at(1), 1, 64).is_empty());
        assert!(pull(&mut stack, at(1), 1, 2).is_empty());
    }

    /// 一段固定的经过：命令、下方的报告、计算的结果、唤醒与拉取穿插进行。
    fn script<M>(machine: &mut M) -> Vec<String>
    where
        M: Machine<Down = Wire, Up = Control<AppCommand, AppEvent>>,
        OutputOf<M>: core::fmt::Debug,
    {
        let mut log = drain(machine, at(0));
        machine.handle(at(1), Input::Above(AppCommand::AskBetweenEvents(4)));
        log.extend(drain(machine, at(1)));
        machine.handle(at(2), Input::Below(11));
        log.extend(drain(machine, at(2)));
        machine.handle(at(3), Input::Above(AppCommand::Queue(b"abcdefgh")));
        log.extend(drain(machine, at(3)));
        log.push(format!("{:?}", pull(machine, at(3), 2, 5)));
        log.extend(drain(machine, at(3)));
        log.push(format!("{:?}", pull(machine, at(3), 2, 5)));
        log.extend(drain(machine, at(3)));
        log.push(format!("{:?}", machine.next_wake()));
        machine.handle(at(50), Input::Tick);
        log.extend(drain(machine, at(50)));
        log.push(format!("{:?}", machine.next_wake()));
        log
    }

    #[test]
    fn a_passthrough_underneath_changes_nothing() {
        let mut alone = strict(App::default().waking_at(at(50)));
        let mut padded = strict(Stack::new(
            strict(Passthrough::<Wire>::new()),
            strict(App::default().waking_at(at(50))),
        ));
        let mut twice = strict(Stack::new(
            strict(Passthrough::<Wire>::new()),
            strict(Stack::new(
                strict(Passthrough::<Wire>::new()),
                strict(App::default().waking_at(at(50))),
            )),
        ));

        let expected = script(&mut alone);

        assert_eq!(expected.len(), 9);
        assert_eq!(script(&mut padded), expected);
        assert_eq!(script(&mut twice), expected);
    }

    #[test]
    fn a_stack_checks_the_conditions_of_both_layers() {
        let sound = Stack::new(Relay::new(1, b'h'), App::default());
        let lower = Stack::new(Relay::new(1, b'h').broken("下层"), App::default());
        let upper = Stack::new(Relay::new(1, b'h'), App::default().broken("上层"));

        assert_eq!(sound.check(), Ok(()));
        assert_eq!(lower.check(), Err(String::from("下层")));
        assert_eq!(upper.check(), Err(String::from("上层")));
    }
}
