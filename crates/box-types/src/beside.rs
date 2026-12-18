//! 把两个状态机并排放在一起：各自的下方边界合并为一道，各自的上方边界合并为一道。

use alloc::string::String;

use crate::machine::{Both, Either, Input, InputOf, LaneOf, Machine, Output, OutputOf, Supply};
use crate::segments::Segments;
use crate::time::Instant;

/// 并排的两个状态机，互不影响。左边的边界与计算以 [`Either::Left`] 标记，右边的以 [`Either::Right`] 标记。
///
/// 唤醒时刻取两者中较早的一个；时刻到达时，只唤醒自身时刻已到的一个。
pub struct Beside<A, B> {
    left: A,
    right: B,
}

impl<A, B> Beside<A, B> {
    pub fn new(left: A, right: B) -> Self {
        Beside { left, right }
    }

    pub fn left(&self) -> &A {
        &self.left
    }

    pub fn right(&self) -> &B {
        &self.right
    }
}

/// 两个状态机各取默认的构造。
impl<A: Default, B: Default> Default for Beside<A, B> {
    fn default() -> Self {
        Beside::new(A::default(), B::default())
    }
}

fn due(wake: Option<Instant>, now: Instant) -> bool {
    wake.is_some_and(|at| at <= now)
}

impl<A: Machine, B: Machine> Machine for Beside<A, B> {
    type Down = Both<A::Down, B::Down>;
    type Up = Both<A::Up, B::Up>;
    type Job = Either<A::Job, B::Job>;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice)) => self.left.handle(now, Input::Below(notice)),
            Input::Below(Either::Right(notice)) => self.right.handle(now, Input::Below(notice)),
            Input::Above(Either::Left(request)) => self.left.handle(now, Input::Above(request)),
            Input::Above(Either::Right(request)) => self.right.handle(now, Input::Above(request)),
            Input::Done(Either::Left(done)) => self.left.handle(now, Input::Done(done)),
            Input::Done(Either::Right(done)) => self.right.handle(now, Input::Done(done)),
            Input::Tick => {
                if due(self.left.next_wake(), now) {
                    self.left.handle(now, Input::Tick);
                }
                if due(self.right.next_wake(), now) {
                    self.right.handle(now, Input::Tick);
                }
            }
        }
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        if let Some(output) = self.left.poll_output(now) {
            return Some(match output {
                Output::Below(request) => Output::Below(Either::Left(request)),
                Output::Above(notice) => Output::Above(Either::Left(notice)),
                Output::Job(job) => Output::Job(Either::Left(job)),
            });
        }
        Some(match self.right.poll_output(now)? {
            Output::Below(request) => Output::Below(Either::Right(request)),
            Output::Above(notice) => Output::Above(Either::Right(notice)),
            Output::Job(job) => Output::Job(Either::Right(job)),
        })
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: LaneOf<Self::Down>,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<LaneOf<Self::Up>>,
    ) {
        match lane {
            Either::Left(lane) => {
                let mut from_above = |lane: LaneOf<A::Up>, budget: usize, out: &mut Segments| {
                    above.pull(Either::Left(lane), budget, out);
                };
                self.left
                    .poll_transmit(now, lane, budget, out, &mut from_above);
            }
            Either::Right(lane) => {
                let mut from_above = |lane: LaneOf<B::Up>, budget: usize, out: &mut Segments| {
                    above.pull(Either::Right(lane), budget, out);
                };
                self.right
                    .poll_transmit(now, lane, budget, out, &mut from_above);
            }
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        match (self.left.next_wake(), self.right.next_wake()) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (left, right) => left.or(right),
        }
    }

    fn check(&self) -> Result<(), String> {
        self.left.check()?;
        self.right.check()
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::vec::Vec;

    use super::*;
    use crate::machine::Job;
    use crate::testing::{at, drain, strict, App, AppCommand, Relay, Square};

    #[test]
    fn each_side_receives_only_what_is_addressed_to_it_and_its_outputs_carry_its_mark() {
        let mut pair = strict(Beside::new(strict(App::default()), strict(App::default())));
        assert!(drain(&mut pair, at(0)).is_empty());

        pair.handle(at(1), Input::Above(Either::Left(AppCommand::Ask(5))));
        assert_eq!(drain(&mut pair, at(1)), ["Below(Left(5))"]);

        pair.handle(at(2), Input::Above(Either::Right(AppCommand::Ask(6))));
        assert_eq!(drain(&mut pair, at(2)), ["Below(Right(6))"]);

        pair.handle(at(3), Input::Below(Either::Right(9)));
        assert_eq!(drain(&mut pair, at(3)), ["Above(Right(Heard(9)))"]);

        pair.handle(at(4), Input::Below(Either::Left(8)));
        assert_eq!(drain(&mut pair, at(4)), ["Above(Left(Heard(8)))"]);
    }

    #[test]
    fn the_wake_is_the_earlier_of_the_two_and_only_the_due_side_is_woken() {
        let left = App::default().waking_at(at(30));
        let right = App::default().waking_at(at(20));
        let mut pair = strict(Beside::new(strict(left), strict(right)));
        assert!(drain(&mut pair, at(0)).is_empty());
        assert_eq!(pair.next_wake(), Some(at(20)));

        pair.handle(at(20), Input::Tick);
        assert_eq!(drain(&mut pair, at(20)), ["Above(Right(Woken))"]);
        assert_eq!(pair.next_wake(), Some(at(30)));

        pair.handle(at(30), Input::Tick);
        assert_eq!(drain(&mut pair, at(30)), ["Above(Left(Woken))"]);
        assert_eq!(pair.next_wake(), None);
    }

    #[test]
    fn a_finished_job_returns_to_the_side_that_issued_it() {
        let mut pair = strict(Beside::new(strict(App::default()), strict(App::default())));
        assert!(drain(&mut pair, at(0)).is_empty());

        pair.handle(at(1), Input::Above(Either::Right(AppCommand::Compute(4))));
        let Some(Output::Job(job)) = pair.poll_output(at(1)) else {
            panic!("右边应当交出一项计算");
        };
        assert_eq!(job, Either::Right(Square(4)));
        assert!(drain(&mut pair, at(1)).is_empty());

        pair.handle(at(2), Input::Done(job.run()));
        assert_eq!(drain(&mut pair, at(2)), ["Above(Right(Computed(16)))"]);
    }

    #[test]
    fn a_pull_goes_to_the_side_the_lane_belongs_to_and_reaches_above_with_its_mark() {
        let mut pair = strict(Beside::new(
            strict(Relay::new(0, b'L')),
            strict(Relay::new(0, b'R')),
        ));
        assert!(drain(&mut pair, at(0)).is_empty());
        let mut asked = Vec::new();
        let mut above = |lane: Either<u8, u8>, budget: usize, out: &mut Segments| {
            asked.push(format!("{lane:?} {budget}"));
            out.push(bytes::Bytes::from_static(b"data"));
        };
        let mut out = Segments::new();

        pair.poll_transmit(at(1), Either::Right(7), 10, &mut out, &mut above);
        pair.poll_transmit(at(1), Either::Left(3), 20, &mut out, &mut above);

        assert_eq!(asked, ["Right(7) 9", "Left(3) 19"]);
        let sent: Vec<u8> = out.parts().iter().flat_map(|part| part.to_vec()).collect();
        assert_eq!(sent, b"RdataLdata");
    }

    #[test]
    fn two_machines_side_by_side_both_have_their_conditions_checked() {
        let sound = Beside::new(App::default(), App::default());
        let left = Beside::new(App::default().broken("左边"), App::default());
        let right = Beside::new(App::default(), App::default().broken("右边"));

        assert_eq!(sound.check(), Ok(()));
        assert_eq!(left.check(), Err(String::from("左边")));
        assert_eq!(right.check(), Err(String::from("右边")));
    }
}
