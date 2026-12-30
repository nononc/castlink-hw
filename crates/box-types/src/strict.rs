use alloc::format;
use alloc::string::String;

use crate::machine::{InputOf, LaneOf, Machine, OutputOf, Supply};
use crate::segments::Segments;
use crate::time::Instant;

/// 包在状态机之外，检查驱动它的一方是否遵守 [`Machine`] 约定的次序，违反时 panic。
///
/// 检查的内容：交付输入之前的最后一次调用是返回 `None` 的 `poll_output`；各次调用的时刻单调不减；
/// 一次拉取追加的数据不超过给定的上限，也不减少此前已在 `out` 中的数据；
/// 状态机自身的条件（[`Machine::check`]）仍然成立。
///
/// 状态机自身的条件何时核对，由构造的方式决定：[`Strict::new`] 与 [`Strict::named`] 在每次调用之后核对；
/// [`Strict::per_input`] 在驱动方调用 [`Strict::audit`] 时核对，驱动方须在交付下一项输入之前调用它。
/// 其余各项检查与构造的方式无关。
pub struct Strict<M> {
    machine: M,
    /// panic 信息开头的名称。
    label: String,
    drained: bool,
    latest: Instant,
    pace: Pace,
    /// 上一次核对之后，状态机收到过输入、交出过动作或数据。只在 [`Pace::EveryInput`] 时记录。
    unchecked: bool,
}

/// 状态机自身的条件何时核对。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// 每次调用之后。
    EveryCall,
    /// 驱动方调用 [`Strict::audit`] 时。
    EveryInput,
}

impl<M> Strict<M> {
    /// 每次调用之后核对状态机自身的条件。
    pub fn new(machine: M) -> Self {
        Strict {
            machine,
            label: String::from("状态机"),
            drained: false,
            latest: Instant::ORIGIN,
            pace: Pace::EveryCall,
            unchecked: false,
        }
    }

    /// 状态机自身的条件不在每次调用之后核对：驱动方在一项输入引出的动作与数据均已取尽时调用
    /// [`Strict::audit`]，条件在该处核对。上一项输入之后没有调用 [`Strict::audit`] 即交付下一项输入时 panic。
    ///
    /// 条件被破坏的时刻与报告它的时刻之间，可以有同一项输入引出的其余各次调用。
    pub fn per_input(machine: M) -> Self {
        Strict {
            pace: Pace::EveryInput,
            ..Strict::new(machine)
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
    /// 核对状态机自身的条件，不成立时 panic。上一次核对之后状态机没有收到输入、也没有交出动作或数据时不核对。
    ///
    /// 以 [`Strict::new`] 构造时每次调用之后均已核对，此处不再核对。
    pub fn audit(&mut self) {
        if self.unchecked {
            self.unchecked = false;
            self.verify();
        }
    }

    fn verify(&self) {
        if let Err(broken) = self.machine.check() {
            panic!("{}内部的条件不再成立：{broken}", self.label);
        }
    }

    /// 一次调用结束：`changed` 指该次调用交付了输入、取出了动作或数据。
    fn called(&mut self, changed: bool) {
        match self.pace {
            Pace::EveryCall => self.verify(),
            Pace::EveryInput => self.unchecked |= changed,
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
        assert!(
            !self.unchecked,
            "{}内部的条件尚未核对，就收到了下一项输入",
            self.label
        );
        self.drained = false;
        self.machine.handle(now, input);
        self.called(true);
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        self.observe(now);
        let output = self.machine.poll_output(now);
        self.drained = output.is_none();
        self.called(output.is_some());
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
        self.called(added > 0);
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
    use core::cell::Cell;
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

    /// 内部的条件在首次发生 `breaks_in` 所指的一种调用时被破坏，没有指明时始终成立。输入是命令时排入一项事件，
    /// 被拉取时在上限之内交出一个字节。条件被核对的次数记入 `checks`。
    struct Fragile {
        breaks_in: Option<Call>,
        intact: bool,
        outputs: VecDeque<Output<Wire, Control<(), ()>, Infallible>>,
        checks: Cell<u32>,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Call {
        Handle,
        Output,
        Transmit,
    }

    impl Fragile {
        fn touch(&mut self, call: Call) {
            self.intact &= Some(call) != self.breaks_in;
        }
    }

    impl Machine for Fragile {
        type Down = Wire;
        type Up = Control<(), ()>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            self.touch(Call::Handle);
            if let Input::Above(()) = input {
                self.outputs.push_back(Output::Above(()));
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.touch(Call::Output);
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
            self.touch(Call::Transmit);
            if budget > 0 {
                out.push(Bytes::from_static(b"x"));
            }
        }

        fn check(&self) -> Result<(), String> {
            self.checks.set(self.checks.get() + 1);
            if self.intact {
                Ok(())
            } else {
                Err(String::from("计数不一致"))
            }
        }
    }

    fn sound() -> Fragile {
        Fragile {
            breaks_in: None,
            intact: true,
            outputs: VecDeque::new(),
            checks: Cell::new(0),
        }
    }

    fn breaking_in(breaks_in: Call) -> Fragile {
        Fragile {
            breaks_in: Some(breaks_in),
            ..sound()
        }
    }

    fn fragile(breaks_in: Call) -> Strict<Fragile> {
        Strict::named("被测", breaking_in(breaks_in))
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
            intact: false,
            ..breaking_in(Call::Handle)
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

    /// 驱动方在每项输入引出的动作与数据取尽时才核对的包装，已取尽构造时的动作。
    fn audited(fragile: Fragile) -> Strict<Fragile> {
        let mut machine = Strict::per_input(fragile);
        assert!(machine.poll_output(at(0)).is_none());
        machine.audit();
        machine
    }

    #[test]
    fn a_driver_that_audits_after_each_input_passes_and_each_audit_checks_once() {
        let mut machine = audited(sound());
        let mut out = Segments::new();
        assert_eq!(machine.inner().checks.get(), 0, "没有动作时不核对");

        machine.handle(at(1), Input::Above(()));
        assert!(machine.poll_output(at(1)).is_some());
        assert!(machine.poll_output(at(1)).is_none());
        machine.poll_transmit(at(1), (), 0, &mut out, &mut Top);
        assert!(machine.poll_output(at(1)).is_none());
        assert_eq!(machine.inner().checks.get(), 0);
        machine.audit();
        assert_eq!(machine.inner().checks.get(), 1);

        machine.handle(at(2), Input::Tick);
        assert!(machine.poll_output(at(2)).is_none());
        machine.audit();
        assert_eq!(machine.inner().checks.get(), 2);
    }

    #[test]
    fn an_audit_with_nothing_handled_or_handed_out_since_the_last_one_does_not_check() {
        let mut machine = audited(sound());

        machine.audit();
        assert!(machine.poll_output(at(1)).is_none());
        machine.poll_transmit(at(1), (), 0, &mut Segments::new(), &mut Top);
        machine.audit();

        assert_eq!(machine.inner().checks.get(), 0);
    }

    #[test]
    fn a_pull_that_hands_out_data_without_any_input_is_checked_by_the_next_audit() {
        let mut machine = audited(sound());
        let mut out = Segments::new();

        machine.poll_transmit(at(1), (), 8, &mut out, &mut Top);
        machine.audit();

        assert_eq!(out.bytes(), 1);
        assert_eq!(machine.inner().checks.get(), 1);
    }

    #[test]
    #[should_panic(expected = "状态机内部的条件不再成立：计数不一致")]
    fn a_condition_broken_by_an_input_is_reported_by_the_audit_that_follows() {
        let mut machine = audited(breaking_in(Call::Handle));
        machine.handle(at(1), Input::Tick);
        assert!(machine.poll_output(at(1)).is_none());
        assert_eq!(machine.inner().checks.get(), 0, "核对之前不报告");
        machine.audit();
    }

    #[test]
    #[should_panic(expected = "内部的条件不再成立")]
    fn a_condition_broken_while_handing_out_an_action_is_reported_by_the_audit_that_follows() {
        let mut machine = Strict::per_input(Fragile {
            outputs: VecDeque::from([Output::Above(())]),
            ..breaking_in(Call::Output)
        });
        assert!(machine.poll_output(at(0)).is_some());
        assert!(machine.poll_output(at(0)).is_none());
        machine.audit();
    }

    #[test]
    #[should_panic(expected = "内部的条件不再成立")]
    fn a_condition_broken_by_a_pull_is_reported_by_the_audit_that_follows() {
        let mut machine = audited(breaking_in(Call::Transmit));
        machine.handle(at(1), Input::Tick);
        assert!(machine.poll_output(at(1)).is_none());
        machine.poll_transmit(at(1), (), 8, &mut Segments::new(), &mut Top);
        assert!(machine.poll_output(at(1)).is_none());
        machine.audit();
    }

    #[test]
    #[should_panic(expected = "状态机内部的条件尚未核对，就收到了下一项输入")]
    fn an_input_delivered_before_the_audit_of_the_one_before_is_reported() {
        let mut machine = audited(sound());
        machine.handle(at(1), Input::Tick);
        assert!(machine.poll_output(at(1)).is_none());
        machine.handle(at(2), Input::Tick);
    }

    #[test]
    #[should_panic(expected = "内部的条件尚未核对，就收到了下一项输入")]
    fn an_input_delivered_after_an_unaudited_pull_that_handed_out_data_is_reported() {
        let mut machine = audited(sound());
        machine.poll_transmit(at(1), (), 8, &mut Segments::new(), &mut Top);
        assert!(machine.poll_output(at(1)).is_none());
        machine.handle(at(1), Input::Tick);
    }

    #[test]
    #[should_panic(expected = "的动作尚未取尽")]
    fn an_input_while_outputs_are_pending_is_reported_when_auditing_per_input() {
        let mut machine = audited(sound());
        machine.handle(at(1), Input::Above(()));
        machine.audit();
        machine.handle(at(1), Input::Above(()));
    }

    #[test]
    #[should_panic(expected = "收到的时刻早于上一次调用")]
    fn time_running_backwards_is_reported_when_auditing_per_input() {
        let mut machine = audited(sound());
        machine.handle(at(5), Input::Tick);
        machine.poll_output(at(4));
    }

    #[test]
    #[should_panic(expected = "一次交出 9 字节，超出允许的 8 字节")]
    fn handing_out_more_than_the_budget_is_reported_when_auditing_per_input() {
        let mut machine = Strict::per_input(Chatty {
            greed: Greed::OverBudget,
            ..Chatty::default()
        });
        machine.poll_transmit(at(1), (), 8, &mut Segments::new(), &mut Top);
    }

    #[test]
    fn auditing_a_wrapper_that_checks_after_every_call_checks_nothing_more() {
        let mut machine = fragile(Call::Transmit);
        assert!(machine.poll_output(at(0)).is_none());
        machine.handle(at(1), Input::Tick);
        let checked = machine.inner().checks.get();

        machine.audit();

        assert_eq!(checked, 2);
        assert_eq!(machine.inner().checks.get(), checked);
    }
}
