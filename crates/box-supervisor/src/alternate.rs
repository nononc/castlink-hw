//! 两个接收端之中，由先有对端的一方接收投屏。
//!
//! 转接盒可以同时设有两种接收端，例如车机与浏览器。会话只面对一个接收端：[`Alternate`] 位于二者之上，
//! 下方左右各是一个接收端的边界，上方只有一个接收端的边界。
//!
//! - 任何一方报告能力而此刻没有当选的一方时，它当选：它的能力向上报告，此后会话的要求只下达给它，
//!   只有它的报告向上传递。
//! - 另一方在此期间报告的能力予以保留，不向上报告；它报告结束时不再保留。它的其他报告不向上传递。
//! - 当选的一方报告结束时，它不再当选。此时另一方有保留的能力的，随即当选，该能力向上报告。
//! - 会话要求停止时（例如内容源一侧的对端重新接入，投屏重新开始），当选的一方同样不再当选，但在
//!   [`RETURN`] 之内保有优先：它在此期间再次报告能力时重新当选，另一方保留的能力继续保留。
//!   投屏因此不因一次重新开始而由一个接收端换到另一个。期限已过、或它在此期间报告结束时，
//!   另一方保留的能力才向上报告。
//! - 没有当选的一方时，会话的要求无处下达，予以丢弃。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::time::Duration;

use box_model::capability::SinkOffer;
use box_model::endpoint::{SinkEnd, SinkNotice, SinkRequest};
use box_types::{Both, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

/// 会话要求当选的一方停止之后，它在这段时间之内再次报告能力时重新当选。
pub const RETURN: Duration = Duration::from_secs(10);

/// 下方的两个接收端之一。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// 在两个接收端之中择一的一层。
#[derive(Default)]
pub struct Alternate {
    outputs: VecDeque<OutputOf<Alternate>>,
    /// 当选的一方。
    chosen: Option<Side>,
    /// 没有当选的一方已报告而尚未向上报告的能力。至多一方有。
    held: Option<(Side, SinkOffer)>,
    /// 被会话要求停止的一方，以及它保有优先的期限。
    stopped: Option<(Side, Instant)>,
}

impl Alternate {
    pub fn new() -> Self {
        Alternate::default()
    }

    /// 当选的一方。
    pub fn chosen(&self) -> Option<Side> {
        self.chosen
    }

    fn ask(&mut self, side: Side, request: SinkRequest) {
        let request = match side {
            Side::Left => Either::Left(request),
            Side::Right => Either::Right(request),
        };
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    /// 有保留的能力的一方当选。调用时没有当选的一方。
    fn promote(&mut self) {
        if let Some((side, offer)) = self.held.take() {
            self.chosen = Some(side);
            self.report(SinkNotice::Offer(offer));
        }
    }

    /// 保有优先的期限已过：另一方保留的能力向上报告。
    fn expire(&mut self, now: Instant) {
        if self.stopped.is_some_and(|(_, until)| until <= now) {
            self.stopped = None;
            self.promote();
        }
    }

    /// 下方的一方报告了一件事。
    fn reported(&mut self, side: Side, notice: SinkNotice) {
        // 另一方保有优先期间，该方不当选。
        let yields = self.stopped.is_some_and(|(stopped, _)| stopped != side);
        if self.chosen.is_none() && !yields && matches!(notice, SinkNotice::Offer(_)) {
            self.chosen = Some(side);
            self.stopped = None;
        }
        let chosen = self.chosen == Some(side);
        match notice {
            SinkNotice::Offer(offer) if !chosen => self.held = Some((side, offer)),
            SinkNotice::Ended(_) if !chosen => {
                if self.held.as_ref().is_some_and(|(held, _)| *held == side) {
                    self.held = None;
                }
                // 保有优先的一方的对端已离开：不再等待它。
                if self.stopped.is_some_and(|(stopped, _)| stopped == side) {
                    self.stopped = None;
                    self.promote();
                }
            }
            SinkNotice::Ended(reason) => {
                self.chosen = None;
                self.report(SinkNotice::Ended(reason));
                self.promote();
            }
            notice if chosen => self.report(notice),
            _ => {}
        }
    }
}

impl Machine for Alternate {
    type Down = Both<SinkEnd, SinkEnd>;
    type Up = SinkEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        self.expire(now);
        match input {
            Input::Below(Either::Left(notice)) => self.reported(Side::Left, notice),
            Input::Below(Either::Right(notice)) => self.reported(Side::Right, notice),
            Input::Above(request) => {
                let Some(side) = self.chosen else {
                    return;
                };
                let stops = matches!(request, SinkRequest::Stop(_));
                self.ask(side, request);
                if stops {
                    self.chosen = None;
                    self.stopped = Some((side, now + RETURN));
                }
            }
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    /// 有保留的能力而另一方保有优先时，期限到达时须把该能力向上报告。
    fn next_wake(&self) -> Option<Instant> {
        let waiting = self.held.is_some();
        self.stopped.filter(|_| waiting).map(|(_, until)| until)
    }

    /// 保留的能力不属于当选的一方；有当选的一方时没有保有优先的一方；
    /// 没有当选的一方而有保留的能力时，另一方保有优先。
    fn check(&self) -> Result<(), String> {
        let held = self.held.as_ref().map(|(side, _)| *side);
        let stopped = self.stopped.map(|(side, _)| side);
        if held.is_some() && held == self.chosen {
            return Err(String::from("保留的能力属于当选的一方"));
        }
        if self.chosen.is_some() && stopped.is_some() {
            return Err(String::from("已有当选的一方，却仍有保有优先的一方"));
        }
        if self.chosen.is_none() && held.is_some() && held.map(Side::other) != stopped {
            return Err(String::from(
                "没有当选的一方，另一方也不保有优先，却有保留的能力",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use box_model::audio::{Format, PerLane};
    use box_model::capability::Plan;
    use box_model::endpoint::Feedback;
    use box_model::input::InputKinds;
    use box_model::status::{EndReason, Progress};
    use box_types::Strict;

    use super::*;

    fn alternate() -> Strict<Alternate> {
        let mut machine = Strict::new(Alternate::new());
        assert!(machine.poll_output(Instant::ORIGIN).is_none());
        machine
    }

    /// 交付一项输入，返回由此产生的动作。
    fn feed(machine: &mut Strict<Alternate>, input: InputOf<Alternate>) -> Vec<String> {
        machine.handle(Instant::ORIGIN, input);
        let mut seen = Vec::new();
        while let Some(output) = machine.poll_output(Instant::ORIGIN) {
            seen.push(format!("{output:?}"));
        }
        seen
    }

    /// 一份能力：以麦克风的采样率区分彼此。
    fn offer(mark: u32) -> SinkOffer {
        SinkOffer {
            microphone: vec![Format {
                sample_rate: mark,
                channels: 1,
            }],
            ..SinkOffer::default()
        }
    }

    fn left(notice: SinkNotice) -> InputOf<Alternate> {
        Input::Below(Either::Left(notice))
    }

    fn right(notice: SinkNotice) -> InputOf<Alternate> {
        Input::Below(Either::Right(notice))
    }

    /// 能力向上报告时的动作。
    fn offered(mark: u32) -> String {
        let passed: OutputOf<Alternate> = Output::Above(SinkNotice::Offer(offer(mark)));
        format!("{passed:?}")
    }

    fn ended() -> SinkNotice {
        SinkNotice::Ended(EndReason::PeerClosed)
    }

    fn stop() -> InputOf<Alternate> {
        Input::Above(SinkRequest::Stop(EndReason::Requested))
    }

    fn start() -> InputOf<Alternate> {
        Input::Above(SinkRequest::Start(Plan {
            video: None,
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds::default(),
        }))
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn the_side_that_offers_first_is_chosen_and_the_other_is_kept_waiting() {
        let mut machine = alternate();
        assert_eq!(machine.inner().chosen(), None);

        assert_eq!(
            feed(&mut machine, right(SinkNotice::Offer(offer(1)))),
            [offered(1)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
        assert_eq!(
            feed(&mut machine, left(SinkNotice::Offer(offer(2)))),
            NOTHING
        );

        // 当选的一方再次报告能力：同样向上报告。
        assert_eq!(
            feed(&mut machine, right(SinkNotice::Offer(offer(3)))),
            [offered(3)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
    }

    #[test]
    fn requests_go_to_the_chosen_side_only() {
        let mut machine = alternate();
        // 没有当选的一方：无处下达。
        assert_eq!(feed(&mut machine, start()), NOTHING);

        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        let sent = feed(&mut machine, start());
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("Below(Left(Start("), "{sent:?}");

        let mut machine = alternate();
        feed(&mut machine, right(SinkNotice::Offer(offer(1))));
        let sent = feed(&mut machine, start());
        assert!(sent[0].starts_with("Below(Right(Start("), "{sent:?}");

        // 停止之外的要求不改变当选的一方：等待的一方继续等待，其后的要求仍下达给同一方。
        feed(&mut machine, left(SinkNotice::Offer(offer(2))));
        let sent = feed(&mut machine, start());
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("Below(Right(Start("), "{sent:?}");
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
    }

    #[test]
    fn only_the_reports_of_the_chosen_side_are_passed_up() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        let feedback = || SinkNotice::Feedback(Feedback::KeyframeNeeded);
        let progress = || SinkNotice::Progress(Progress::FirstPicture);

        assert_eq!(
            feed(&mut machine, left(feedback())),
            ["Above(Feedback(KeyframeNeeded))"]
        );
        assert_eq!(
            feed(&mut machine, left(progress())),
            ["Above(Progress(FirstPicture))"]
        );
        assert_eq!(feed(&mut machine, right(feedback())), NOTHING);
        assert_eq!(feed(&mut machine, right(progress())), NOTHING);
        assert_eq!(feed(&mut machine, Input::Tick), NOTHING);
    }

    #[test]
    fn when_the_chosen_side_ends_the_waiting_side_takes_over() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        feed(&mut machine, right(SinkNotice::Offer(offer(2))));
        // 等待期间再次报告的能力取代先前的。
        feed(&mut machine, right(SinkNotice::Offer(offer(3))));

        assert_eq!(
            feed(&mut machine, left(ended())),
            [String::from("Above(Ended(PeerClosed))"), offered(3)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));

        // 此后先前的一方再次报告能力时，由它等待。
        assert_eq!(
            feed(&mut machine, left(SinkNotice::Offer(offer(4)))),
            NOTHING
        );
        assert_eq!(
            feed(&mut machine, right(ended())),
            [String::from("Above(Ended(PeerClosed))"), offered(4)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Left));
    }

    #[test]
    fn when_the_chosen_side_ends_and_nobody_waits_the_next_offer_is_chosen() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));

        assert_eq!(
            feed(&mut machine, left(ended())),
            ["Above(Ended(PeerClosed))"]
        );
        assert_eq!(machine.inner().chosen(), None);
        assert_eq!(feed(&mut machine, start()), NOTHING);

        assert_eq!(
            feed(&mut machine, right(SinkNotice::Offer(offer(2)))),
            [offered(2)]
        );
    }

    #[test]
    fn a_waiting_side_that_ends_no_longer_waits() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        feed(&mut machine, right(SinkNotice::Offer(offer(2))));

        // 等待的一方的结束不向上报告。
        assert_eq!(feed(&mut machine, right(ended())), NOTHING);

        assert_eq!(
            feed(&mut machine, left(ended())),
            ["Above(Ended(PeerClosed))"]
        );
        assert_eq!(machine.inner().chosen(), None);
    }

    /// 在给定的时刻交付一项输入，返回由此产生的动作。
    fn feed_at(
        machine: &mut Strict<Alternate>,
        at: Duration,
        input: InputOf<Alternate>,
    ) -> Vec<String> {
        let now = Instant::from_origin(at);
        machine.handle(now, input);
        let mut seen = Vec::new();
        while let Some(output) = machine.poll_output(now) {
            seen.push(format!("{output:?}"));
        }
        seen
    }

    /// 左边当选，右边的能力予以保留；会话在时刻零要求停止。
    fn stopped_with_the_other_waiting() -> Strict<Alternate> {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        feed(&mut machine, right(SinkNotice::Offer(offer(2))));
        assert_eq!(feed(&mut machine, stop()), ["Below(Left(Stop(Requested)))"]);
        assert_eq!(machine.inner().chosen(), None);
        machine
    }

    #[test]
    fn a_side_that_was_stopped_and_offers_again_in_time_is_chosen_again() {
        let mut machine = stopped_with_the_other_waiting();
        let wake = Instant::from_origin(RETURN);
        assert_eq!(machine.next_wake(), Some(wake));

        // 被要求停止的一方在期限之内再次报告能力：重新当选，另一方继续等待。
        let again = RETURN - Duration::from_millis(1);
        assert_eq!(
            feed_at(&mut machine, again, left(SinkNotice::Offer(offer(3)))),
            [offered(3)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Left));
        assert_eq!(machine.next_wake(), None);
        assert_eq!(feed_at(&mut machine, RETURN * 2, Input::Tick), NOTHING);

        // 它结束时另一方才接替。
        assert_eq!(
            feed_at(&mut machine, RETURN * 2, left(ended())),
            [String::from("Above(Ended(PeerClosed))"), offered(2)]
        );
        assert_eq!(RETURN, Duration::from_secs(10));
    }

    #[test]
    fn a_side_that_was_stopped_and_does_not_return_in_time_yields_to_the_waiting_side() {
        let mut machine = stopped_with_the_other_waiting();

        // 期限之内另一方再次报告的能力取代先前保留的，仍不向上报告。
        let before = RETURN - Duration::from_millis(1);
        assert_eq!(
            feed_at(&mut machine, before, right(SinkNotice::Offer(offer(4)))),
            NOTHING
        );
        assert_eq!(feed_at(&mut machine, before, Input::Tick), NOTHING);

        assert_eq!(feed_at(&mut machine, RETURN, Input::Tick), [offered(4)]);
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
        assert_eq!(machine.next_wake(), None);

        // 先前的一方此后才再次报告能力：由它等待。
        assert_eq!(
            feed_at(&mut machine, RETURN, left(SinkNotice::Offer(offer(5)))),
            NOTHING
        );
    }

    #[test]
    fn a_side_that_was_stopped_and_then_ends_yields_at_once() {
        let mut machine = stopped_with_the_other_waiting();

        // 它的对端已离开：它的结束不向上报告（会话已要求它停止），另一方随即接替。
        assert_eq!(feed(&mut machine, left(ended())), [offered(2)]);
        assert_eq!(machine.inner().chosen(), Some(Side::Right));

        // 等待的一方在期限之内结束时不再等待；期限到达时没有可接替的。
        let mut machine = stopped_with_the_other_waiting();
        assert_eq!(feed(&mut machine, right(ended())), NOTHING);
        assert_eq!(machine.next_wake(), None, "没有保留的能力时不必唤醒");
        // 被要求停止的一方仍保有优先：等待的一方再来时继续等待，到期限才接替。
        let later = Duration::from_secs(1);
        assert_eq!(
            feed_at(&mut machine, later, right(SinkNotice::Offer(offer(6)))),
            NOTHING
        );
        assert_eq!(machine.inner().chosen(), None);
        assert_eq!(feed_at(&mut machine, RETURN, Input::Tick), [offered(6)]);
    }

    #[test]
    fn once_the_time_is_over_whichever_side_offers_first_is_chosen() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        feed(&mut machine, stop());
        assert_eq!(machine.next_wake(), None, "没有等待的一方");

        // 期限之内另一方报告能力：予以保留，到期限时向上报告。
        let mut waiting = alternate();
        feed(&mut waiting, left(SinkNotice::Offer(offer(1))));
        feed(&mut waiting, stop());
        assert_eq!(
            feed_at(
                &mut waiting,
                Duration::from_secs(1),
                right(SinkNotice::Offer(offer(2)))
            ),
            NOTHING
        );
        assert_eq!(feed_at(&mut waiting, RETURN, Input::Tick), [offered(2)]);

        // 期限已过之后另一方才报告能力：随即当选。
        assert_eq!(
            feed_at(&mut machine, RETURN, right(SinkNotice::Offer(offer(3)))),
            [offered(3)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
    }

    #[test]
    fn a_stop_with_nobody_waiting_leaves_nobody_chosen() {
        let mut machine = alternate();
        feed(&mut machine, right(SinkNotice::Offer(offer(1))));

        assert_eq!(
            feed(&mut machine, stop()),
            ["Below(Right(Stop(Requested)))"]
        );
        assert_eq!(machine.inner().chosen(), None);
        assert_eq!(feed(&mut machine, stop()), NOTHING);

        // 它的对端仍在：再次报告能力时重新当选。
        assert_eq!(
            feed(&mut machine, right(SinkNotice::Offer(offer(2)))),
            [offered(2)]
        );
    }

    #[test]
    fn a_report_that_is_no_offer_chooses_nobody() {
        let mut machine = alternate();
        let feedback = SinkNotice::Feedback(Feedback::KeyframeNeeded);

        // 没有当选的一方时到来的其他报告：既不向上报告，也不使该方当选。
        assert_eq!(feed(&mut machine, left(feedback)), NOTHING);
        assert_eq!(feed(&mut machine, left(ended())), NOTHING);
        assert_eq!(machine.inner().chosen(), None);

        assert_eq!(
            feed(&mut machine, right(SinkNotice::Offer(offer(1)))),
            [offered(1)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));
    }

    #[test]
    fn an_offer_held_or_a_priority_kept_that_nothing_accounts_for_does_not_pass() {
        let broken = |text: &str| Err(String::from(text));
        let until = Instant::from_origin(RETURN);
        let mut machine = Alternate::new();
        assert_eq!(machine.check(), Ok(()));

        // 没有当选的一方，也没有保有优先的一方，却有保留的能力。
        machine.held = Some((Side::Left, offer(1)));
        let unaccounted = "没有当选的一方，另一方也不保有优先，却有保留的能力";
        assert_eq!(machine.check(), broken(unaccounted));
        // 保有优先的正是有保留的能力的一方。
        machine.stopped = Some((Side::Left, until));
        assert_eq!(machine.check(), broken(unaccounted));
        machine.stopped = Some((Side::Right, until));
        assert_eq!(machine.check(), Ok(()));

        // 已有当选的一方，却仍有保有优先的一方。
        machine.chosen = Some(Side::Right);
        assert_eq!(
            machine.check(),
            broken("已有当选的一方，却仍有保有优先的一方")
        );
        machine.stopped = None;
        assert_eq!(machine.check(), Ok(()));

        // 保留的能力属于当选的一方。
        machine.chosen = Some(Side::Left);
        assert_eq!(machine.check(), broken("保留的能力属于当选的一方"));
    }
}
