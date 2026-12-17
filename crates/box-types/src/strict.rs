use alloc::format;
use alloc::string::String;

use crate::machine::{InputOf, LaneOf, Machine, OutputOf, Supply};
use crate::segments::Segments;
use crate::time::Instant;

/// 包在状态机之外，检查驱动它的一方是否遵守 [`Machine`] 约定的次序，违反时 panic。
///
/// 检查的内容：交付输入之前的最后一次调用是返回 `None` 的 `poll_output`；各次调用的时刻单调不减；
/// 一次拉取追加的数据不超过给定的上限，也不减少此前已在 `out` 中的数据；
/// 每次调用之后状态机自身的条件（[`Machine::check`]）仍然成立。
pub struct Strict<M> {
    machine: M,
    /// panic 信息开头的名称。
    label: String,
    drained: bool,
    latest: Instant,
}

impl<M> Strict<M> {
    pub fn new(machine: M) -> Self {
        Strict {
            machine,
            label: String::from("状态机"),
            drained: false,
            latest: Instant::ORIGIN,
        }
    }

    /// 同 [`Strict::new`]，panic 信息中包含 `name`。
    pub fn named(name: &str, machine: M) -> Self {
        Strict {
            label: format!("状态机「{name}」"),
            ..Strict::new(machine)
        }
    }

    pub fn inner(&self) -> &M {
        &self.machine
    }

    fn observe(&mut self, now: Instant) {
        assert!(now >= self.latest, "{}收到的时刻早于上一次调用", self.label);
        self.latest = now;
    }
}

impl<M: Machine> Strict<M> {
    fn verify(&self) {
        if let Err(broken) = self.machine.check() {
            panic!("{}内部的条件不再成立：{broken}", self.label);
        }
    }
}

impl<M: Machine> Machine for Strict<M> {
    type Down = M::Down;
    type Up = M::Up;
    type Job = M::Job;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        self.observe(now);
        assert!(
            self.drained,
            "{}的动作尚未取尽，就收到了下一项输入",
            self.label
        );
        self.drained = false;
        self.machine.handle(now, input);
        self.verify();
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        self.observe(now);
        let output = self.machine.poll_output(now);
        self.drained = output.is_none();
        self.verify();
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
        self.observe(now);
        let before = out.bytes();
        self.machine.poll_transmit(now, lane, budget, out, above);
        assert!(
            out.bytes() >= before,
            "{}被拉取时减少了此前已交出的数据",
            self.label
        );
        let added = out.bytes() - before;
        assert!(
            added <= budget,
            "{}一次交出 {added} 字节，超出允许的 {budget} 字节",
            self.label
        );
        self.drained = false;
        self.verify();
    }

    fn next_wake(&self) -> Option<Instant> {
        self.machine.next_wake()
    }

    fn check(&self) -> Result<(), String> {
        self.machine.check()
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::VecDeque;
    use core::convert::Infallible;
    use core::time::Duration;

    use bytes::Bytes;

    use super::*;
    use crate::machine::{Boundary, Control, Input, Output, Top};

    enum Wire {}

    impl Boundary for Wire {
        type Request = ();
        type Notice = ();
        type Lane = ();
    }

    /// 每收到一条命令上报一个事件；被拉取时按 `greed` 决定交出的字节数。
    #[derive(Default)]
    struct Chatty {
        outputs: VecDeque<Output<Wire, Control<(), ()>, Infallible>>,
        greed: Greed,
    }

    #[derive(Default)]
    enum Greed {
        #[default]
        WithinBudget,
        OverBudget,
        Shrinking,
    }

    impl Machine for Chatty {
        type Down = Wire;
        type Up = Control<(), ()>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            if let Input::Above(()) = input {
                self.outputs.push_back(Output::Above(()));
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.outputs.pop_front()
        }

        fn poll_transmit(
            &mut self,
            _now: Instant,
            _lane: (),
            budget: usize,
            out: &mut Segments,
            _above: &mut dyn Supply<Infallible>,
        ) {
            match self.greed {
                Greed::WithinBudget if budget == 0 => {}
                Greed::WithinBudget => out.push(Bytes::from_static(b"x")),
                Greed::OverBudget => out.push(Bytes::from(alloc::vec![0; budget + 1])),
                Greed::Shrinking => out.clear(),
            }
        }
    }

    fn at(millis: u64) -> Instant {
        Instant::from_origin(Duration::from_millis(millis))
    }

    fn drained(greed: Greed) -> Strict<Chatty> {
        let mut machine = Strict::named(
            "被测",
            Chatty {
                greed,
                ..Chatty::default()
            },
        );
        assert!(machine.poll_output(at(0)).is_none());
        machine
    }

    #[test]
    fn a_driver_that_follows_the_order_passes() {
        let mut machine = drained(Greed::WithinBudget);
        let mut out = Segments::new();

        machine.handle(at(1), Input::Above(()));
        assert!(machine.poll_output(at(1)).is_some());
        assert!(machine.poll_output(at(1)).is_none());
        machine.poll_transmit(at(1), (), 8, &mut out, &mut Top);
        assert!(machine.poll_output(at(2)).is_none());
        machine.handle(at(2), Input::Tick);

        assert_eq!(out.bytes(), 1);
        assert!(machine.inner().outputs.is_empty());
    }

    #[test]
    #[should_panic(expected = "状态机「被测」的动作尚未取尽")]
    fn an_input_before_the_first_poll_is_reported() {
        let mut machine = Strict::named("被测", Chatty::default());
        machine.handle(at(0), Input::Tick);
    }

    #[test]
    #[should_panic(expected = "的动作尚未取尽")]
    fn an_input_while_outputs_are_pending_is_reported() {
        let mut machine = drained(Greed::WithinBudget);
        machine.handle(at(1), Input::Above(()));
        machine.handle(at(1), Input::Above(()));
    }

    #[test]
    #[should_panic(expected = "的动作尚未取尽")]
    fn an_input_right_after_a_pull_is_reported() {
        let mut machine = drained(Greed::WithinBudget);
        machine.poll_transmit(at(1), (), 0, &mut Segments::new(), &mut Top);
        machine.handle(at(1), Input::Tick);
    }

    #[test]
    #[should_panic(expected = "收到的时刻早于上一次调用")]
    fn time_running_backwards_is_reported() {
        let mut machine = drained(Greed::WithinBudget);
        machine.handle(at(5), Input::Tick);
        machine.poll_output(at(4));
    }

    #[test]
    #[should_panic(expected = "一次交出 9 字节，超出允许的 8 字节")]
    fn handing_out_more_than_the_budget_is_reported() {
        let mut machine = drained(Greed::OverBudget);
        machine.poll_transmit(at(1), (), 8, &mut Segments::new(), &mut Top);
    }

    #[test]
    #[should_panic(expected = "减少了此前已交出的数据")]
    fn removing_data_already_handed_out_is_reported() {
        let mut machine = drained(Greed::Shrinking);
        let mut out = Segments::new();
        out.push(Bytes::from_static(b"earlier"));
        machine.poll_transmit(at(1), (), 8, &mut out, &mut Top);
    }

    /// 内部的条件在首次发生 `breaks_in` 所指的一种调用时被破坏。
    struct Fragile {
        breaks_in: Call,
        intact: bool,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Call {
        Handle,
        Output,
        Transmit,
    }

    impl Fragile {
        fn touch(&mut self, call: Call) {
            self.intact &= call != self.breaks_in;
        }
    }

    impl Machine for Fragile {
        type Down = Wire;
        type Up = Control<(), ()>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, _input: InputOf<Self>) {
            self.touch(Call::Handle);
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.touch(Call::Output);
            None
        }

        fn poll_transmit(
            &mut self,
            _now: Instant,
            _lane: (),
            _budget: usize,
            _out: &mut Segments,
            _above: &mut dyn Supply<Infallible>,
        ) {
            self.touch(Call::Transmit);
        }

        fn check(&self) -> Result<(), String> {
            if self.intact {
                Ok(())
            } else {
                Err(String::from("计数不一致"))
            }
        }
    }

    fn fragile(breaks_in: Call) -> Strict<Fragile> {
        Strict::named(
            "被测",
            Fragile {
                breaks_in,
                intact: true,
            },
        )
    }

    #[test]
    fn a_machine_whose_conditions_hold_is_left_alone() {
        let mut machine = fragile(Call::Transmit);

        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Tick);

        assert_eq!(machine.check(), Ok(()));
    }

    #[test]
    fn the_conditions_of_the_wrapped_machine_can_be_checked_from_outside() {
        let machine = Strict::new(Fragile {
            breaks_in: Call::Handle,
            intact: false,
        });

        assert_eq!(machine.check(), Err(String::from("计数不一致")));
    }

    #[test]
    #[should_panic(expected = "状态机「被测」内部的条件不再成立：计数不一致")]
    fn a_condition_broken_by_an_input_is_reported_at_once() {
        let mut machine = fragile(Call::Handle);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Tick);
    }

    #[test]
    #[should_panic(expected = "内部的条件不再成立")]
    fn a_condition_broken_while_handing_out_an_action_is_reported_at_once() {
        fragile(Call::Output).poll_output(at(0));
    }

    #[test]
    #[should_panic(expected = "内部的条件不再成立")]
    fn a_condition_broken_by_a_pull_is_reported_at_once() {
        fragile(Call::Transmit).poll_transmit(at(0), (), 8, &mut Segments::new(), &mut Top);
    }
}
