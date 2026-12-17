//! 把端点的去留转告给负责邀请对端的状态机。
//!
//! 有的对端须经邀请才会接入。发出邀请的状态机与端点并排，二者互不了解对方：对端已接入时须有人告知邀请的一方
//! 不必再邀请，对端已离开时须有人告知它重新邀请。[`Usher`] 位于二者之上：下方左边是端点的边界，右边是邀请一方的
//! 命令与事件；上方只有端点的边界，要求与报告原样通过。
//!
//! - 构造时给出的各条命令在开始时依次下达给邀请的一方，例如指明邀请哪一个对端。
//! - 端点报告能力，说明对端已接入：向邀请的一方下达「已接入」的命令。对端在场期间能力再次报告时不重复下达。
//! - 端点报告结束，或上层要求端点停止，说明对端已离开或即将离开：对端在场时，向邀请的一方下达「已离开」的命令。
//! - 邀请一方上报的事件不向上传递。

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::marker::PhantomData;

use box_model::endpoint::{
    SinkEnd, SinkNotice, SinkRequest, SourceEnd, SourceNotice, SourceRequest,
};
use box_types::{
    Both, Boundary, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf,
};

/// 端点的边界：内容源的或接收端的。
pub trait Endpoint: Boundary<Lane = Infallible> {
    /// 该项报告是否为能力。
    fn offers(notice: &Self::Notice) -> bool;
    /// 该项报告是否为结束。
    fn ended(notice: &Self::Notice) -> bool;
    /// 该项要求是否为停止。
    fn stops(request: &Self::Request) -> bool;
}

impl Endpoint for SourceEnd {
    fn offers(notice: &SourceNotice) -> bool {
        matches!(notice, SourceNotice::Offer(_))
    }

    fn ended(notice: &SourceNotice) -> bool {
        matches!(notice, SourceNotice::Ended(_))
    }

    fn stops(request: &SourceRequest) -> bool {
        matches!(request, SourceRequest::Stop(_))
    }
}

impl Endpoint for SinkEnd {
    fn offers(notice: &SinkNotice) -> bool {
        matches!(notice, SinkNotice::Offer(_))
    }

    fn ended(notice: &SinkNotice) -> bool {
        matches!(notice, SinkNotice::Ended(_))
    }

    fn stops(request: &SinkRequest) -> bool {
        matches!(request, SinkRequest::Stop(_))
    }
}

/// 下方的边界：左边是端点，右边是邀请一方的命令与事件。
type Below<E, C, V> = Both<E, Control<C, V>>;

/// 把端点 `E` 的去留转告给邀请的一方。`C` 是邀请一方的命令，`V` 是它的事件。
pub struct Usher<E: Endpoint, C, V> {
    outputs: VecDeque<Output<Below<E, C, V>, E, Infallible>>,
    joined: C,
    left: C,
    /// 已告知邀请的一方对端在场。
    present: bool,
    events: PhantomData<fn(V)>,
}

impl<E: Endpoint, C: Clone, V> Usher<E, C, V> {
    /// `opening` 中的各条命令在开始时依次下达给邀请的一方；对端接入时下达 `joined`，离开时下达 `left`。
    pub fn new(opening: Vec<C>, joined: C, left: C) -> Self {
        let opening = opening.into_iter().map(Either::Right).map(Output::Below);
        Usher {
            outputs: opening.collect(),
            joined,
            left,
            present: false,
            events: PhantomData,
        }
    }

    /// 对端的去留有变化时告知邀请的一方。
    fn tell(&mut self, present: bool) {
        if self.present == present {
            return;
        }
        self.present = present;
        let command = if present { &self.joined } else { &self.left };
        self.outputs
            .push_back(Output::Below(Either::Right(command.clone())));
    }
}

impl<E: Endpoint, C: Clone, V> Machine for Usher<E, C, V> {
    type Down = Below<E, C, V>;
    type Up = E;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice)) => {
                let (offers, ended) = (E::offers(&notice), E::ended(&notice));
                self.outputs.push_back(Output::Above(notice));
                if offers {
                    self.tell(true);
                } else if ended {
                    self.tell(false);
                }
            }
            Input::Below(Either::Right(_)) | Input::Tick => {}
            Input::Above(request) => {
                let stops = E::stops(&request);
                self.outputs.push_back(Output::Below(Either::Left(request)));
                if stops {
                    self.tell(false);
                }
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;

    use box_model::capability::{SinkOffer, SourceOffer};
    use box_model::endpoint::Feedback;
    use box_model::status::EndReason;
    use box_types::Strict;

    use super::*;

    /// 邀请一方的命令。
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Ask {
        Invite(u8),
        Joined,
        Left,
    }

    type Sinking = Strict<Usher<SinkEnd, Ask, &'static str>>;

    fn usher() -> Sinking {
        Strict::new(Usher::new(vec![Ask::Invite(9)], Ask::Joined, Ask::Left))
    }

    /// 取尽动作，以 `Debug` 输出记录。
    fn drain<M>(machine: &mut M) -> Vec<String>
    where
        M: Machine,
        OutputOf<M>: core::fmt::Debug,
    {
        let mut seen = Vec::new();
        while let Some(output) = machine.poll_output(Instant::ORIGIN) {
            seen.push(format!("{output:?}"));
        }
        seen
    }

    /// 交付一项输入，返回由此产生的动作。
    fn feed(machine: &mut Sinking, input: InputOf<Sinking>) -> Vec<String> {
        machine.handle(Instant::ORIGIN, input);
        drain(machine)
    }

    fn offer() -> InputOf<Sinking> {
        Input::Below(Either::Left(SinkNotice::Offer(SinkOffer::default())))
    }

    fn ended() -> InputOf<Sinking> {
        Input::Below(Either::Left(SinkNotice::Ended(EndReason::PeerClosed)))
    }

    fn stop() -> InputOf<Sinking> {
        Input::Above(SinkRequest::Stop(EndReason::Requested))
    }

    /// 已开始、对端已接入。
    fn with_the_peer_in() -> Sinking {
        let mut usher = usher();
        drain(&mut usher);
        feed(&mut usher, offer());
        usher
    }

    #[test]
    fn the_opening_commands_go_to_the_inviting_side_at_the_start() {
        let mut usher = usher();

        assert_eq!(drain(&mut usher), ["Below(Right(Invite(9)))"]);
    }

    #[test]
    fn an_offer_is_passed_up_and_the_inviting_side_is_told_the_peer_is_in_once() {
        let mut usher = usher();
        drain(&mut usher);
        let passed = format!(
            "{:?}",
            Output::<SinkEnd, SinkEnd, Infallible>::Above(SinkNotice::Offer(SinkOffer::default()))
        );

        assert_eq!(
            feed(&mut usher, offer()),
            [passed.clone(), String::from("Below(Right(Joined))")]
        );
        assert_eq!(
            feed(&mut usher, offer()),
            [passed],
            "对端仍在场：不重复告知"
        );
    }

    #[test]
    fn the_end_of_the_endpoint_is_passed_up_and_the_inviting_side_is_told_the_peer_left() {
        let mut usher = with_the_peer_in();

        assert_eq!(
            feed(&mut usher, ended()),
            ["Above(Ended(PeerClosed))", "Below(Right(Left))"]
        );
        assert_eq!(
            feed(&mut usher, ended()),
            ["Above(Ended(PeerClosed))"],
            "对端已不在场：不重复告知"
        );
        assert_eq!(feed(&mut usher, offer()).len(), 2, "再次接入时再次告知");
    }

    #[test]
    fn a_stop_is_passed_down_and_the_inviting_side_is_told_the_peer_left() {
        let mut usher = with_the_peer_in();

        assert_eq!(
            feed(&mut usher, stop()),
            ["Below(Left(Stop(Requested)))", "Below(Right(Left))"]
        );
    }

    #[test]
    fn a_peer_that_was_never_in_is_not_said_to_have_left() {
        let mut usher = usher();
        drain(&mut usher);

        assert_eq!(feed(&mut usher, stop()), ["Below(Left(Stop(Requested)))"]);
        assert_eq!(feed(&mut usher, ended()), ["Above(Ended(PeerClosed))"]);
    }

    #[test]
    fn everything_else_passes_through_and_the_events_of_the_inviting_side_stop_here() {
        let mut usher = with_the_peer_in();
        let feedback = SinkNotice::Feedback(Feedback::KeyframeNeeded);

        assert_eq!(
            feed(&mut usher, Input::Below(Either::Left(feedback))),
            ["Above(Feedback(KeyframeNeeded))"]
        );
        assert_eq!(
            feed(&mut usher, Input::Below(Either::Right("invited"))),
            [] as [&str; 0]
        );
        assert_eq!(feed(&mut usher, Input::Tick), [] as [&str; 0]);
    }

    #[test]
    fn it_serves_a_source_the_same_way() {
        let mut usher: Strict<Usher<SourceEnd, Ask, ()>> =
            Strict::new(Usher::new(Vec::new(), Ask::Joined, Ask::Left));
        assert!(drain(&mut usher).is_empty());

        usher.handle(
            Instant::ORIGIN,
            Input::Below(Either::Left(SourceNotice::Offer(SourceOffer::default()))),
        );
        assert_eq!(
            drain(&mut usher).last().map(String::as_str),
            Some("Below(Right(Joined))")
        );

        usher.handle(
            Instant::ORIGIN,
            Input::Above(SourceRequest::Stop(EndReason::Requested)),
        );
        assert_eq!(
            drain(&mut usher),
            ["Below(Left(Stop(Requested)))", "Below(Right(Left))"]
        );

        usher.handle(
            Instant::ORIGIN,
            Input::Below(Either::Left(SourceNotice::Offer(SourceOffer::default()))),
        );
        drain(&mut usher);
        usher.handle(
            Instant::ORIGIN,
            Input::Below(Either::Left(SourceNotice::Ended(EndReason::Timeout))),
        );
        assert_eq!(
            drain(&mut usher),
            ["Above(Ended(Timeout))", "Below(Right(Left))"]
        );
    }
}
