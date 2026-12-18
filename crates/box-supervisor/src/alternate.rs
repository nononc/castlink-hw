//! 两个接收端之中，由先有对端的一方接收投屏。
//!
//! 转接盒可以同时设有两种接收端，例如车机与浏览器。会话只面对一个接收端：[`Alternate`] 位于二者之上，
//! 下方左右各是一个接收端的边界，上方只有一个接收端的边界。
//!
//! - 任何一方报告能力而此刻没有当选的一方时，它当选：它的能力向上报告，此后会话的要求只下达给它，
//!   只有它的报告向上传递。
//! - 另一方在此期间报告的能力予以保留，不向上报告；它报告结束时不再保留。它的其他报告不向上传递。
//! - 当选的一方报告结束，或会话要求停止时，它不再当选。此时另一方有保留的能力的，随即当选，
//!   该能力向上报告；被要求停止的一方的对端仍在时，它此后再次报告的能力予以保留。
//! - 没有当选的一方时，会话的要求无处下达，予以丢弃。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;

use box_model::capability::SinkOffer;
use box_model::endpoint::{SinkEnd, SinkNotice, SinkRequest};
use box_types::{Both, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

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

    /// 下方的一方报告了一件事。
    fn reported(&mut self, side: Side, notice: SinkNotice) {
        if self.chosen.is_none() && matches!(notice, SinkNotice::Offer(_)) {
            self.chosen = Some(side);
        }
        let chosen = self.chosen == Some(side);
        match notice {
            SinkNotice::Offer(offer) if !chosen => self.held = Some((side, offer)),
            SinkNotice::Ended(_) if !chosen => self.held = None,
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

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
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
                    self.promote();
                }
            }
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    /// 保留的能力不属于当选的一方。
    fn check(&self) -> Result<(), String> {
        let held = self.held.as_ref().map(|(side, _)| *side);
        if held.is_some() && held.map(Side::other) != self.chosen {
            return Err(String::from("保留的能力属于当选的一方，或没有当选的一方"));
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

    #[test]
    fn a_stop_is_passed_to_the_chosen_side_and_lets_the_waiting_side_take_over() {
        let mut machine = alternate();
        feed(&mut machine, left(SinkNotice::Offer(offer(1))));
        feed(&mut machine, right(SinkNotice::Offer(offer(2))));

        assert_eq!(
            feed(&mut machine, stop()),
            [String::from("Below(Left(Stop(Requested)))"), offered(2)]
        );
        assert_eq!(machine.inner().chosen(), Some(Side::Right));

        // 被要求停止的一方的对端仍在：它再次报告的能力予以保留。
        assert_eq!(
            feed(&mut machine, left(SinkNotice::Offer(offer(3)))),
            NOTHING
        );
        assert_eq!(
            feed(&mut machine, stop()),
            [String::from("Below(Right(Stop(Requested)))"), offered(3)]
        );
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
    fn an_offer_held_for_the_chosen_side_or_for_nobody_does_not_pass() {
        let broken = Err(String::from("保留的能力属于当选的一方，或没有当选的一方"));
        let mut machine = Alternate::new();
        assert_eq!(machine.check(), Ok(()));

        machine.held = Some((Side::Left, offer(1)));
        assert_eq!(machine.check(), broken);
        machine.chosen = Some(Side::Left);
        assert_eq!(machine.check(), broken);
        machine.chosen = Some(Side::Right);
        assert_eq!(machine.check(), Ok(()));
    }
}
