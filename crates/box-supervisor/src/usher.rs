//! 把端点的去留转告给负责邀请对端的状态机。
//!
//! 有的对端须经邀请才会接入。发出邀请的状态机与端点并排，二者互不了解对方：对端已接入时须有人告知邀请的一方
//! 不必再邀请，对端已离开时须有人告知它重新邀请。[`Usher`] 位于二者之上：下方左边是端点的边界，右边是邀请一方的
//! 命令与事件；上方只有端点的边界，要求与报告原样通过。
//!
//! - 构造时给出的各条命令在开始时依次下达给邀请的一方，例如指明邀请哪一个对端。
//! - 端点报告能力，说明对端已接入：向邀请的一方下达「已接入」的命令。对端在场期间能力再次报告时不重复下达。
//! - 端点报告结束，或上层要求端点停止，说明对端已离开或即将离开：对端在场时，向邀请的一方下达「已离开」的命令。
//! - 对端主动要求停止时（端点以 [`EndReason::Requested`] 报告结束），经过一段时间才下达「已离开」的命令
//!   （[`Usher::staying_away`]）：随即再次邀请，等于把对端刚退出的投屏重新拉起。其间邀请的一方仍认为
//!   对端在场，不邀请；对端自行返回（端点再次报告能力）时不再下达。没有设定该时长时立即下达。
//! - 邀请一方上报的事件不向上传递。
//! - 有的对端应邀而来时才能可靠地投屏：邀请失效之后它才接入时，投屏可能无法进行，而它不会自行离开；把它的连接关闭，
//!   它立即再来，周而复始。设定只接纳应邀而来的对端之后（[`Usher::admitting_the_invited`]），邀请是否有效由
//!   邀请一方上报的事件得出；邀请无效时接入的对端留在门外：它的能力暂不向上报告，也不告知邀请的一方，
//!   邀请再次有效时才报告。它在门外期间结束、或上层要求端点停止时，不再报告。已在场的对端不受邀请失效的影响。
//!   一次邀请只接纳一个对端：上层已得知的对端结束、或上层要求端点停止之后，它所应的邀请即告用尽，
//!   其后接入的对端同样留在门外，直到邀请再次发出。
//!   邀请须先送达对端：邀请一方报告邀请已送达之后经过设定的时长，对端的能力才向上报告。在此之前接入的对端
//!   留在门外，到该时刻才报告，其间邀请再度失效时继续留在门外；在此之后接入的对端随即报告。
//!   邀请已发出而尚未送达时接入的对端未必是应邀而来：它可能在得知邀请之前自行接入。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::time::Duration;

use box_model::endpoint::{
    SinkEnd, SinkNotice, SinkRequest, SourceEnd, SourceNotice, SourceRequest,
};
use box_model::status::EndReason;
use box_types::{
    Both, Boundary, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf,
};

/// 端点的边界：内容源的或接收端的。
pub trait Endpoint: Boundary<Lane = Infallible> {
    /// 该项报告是否为能力。
    fn offers(notice: &Self::Notice) -> bool;
    /// 该项报告是否为结束。
    fn ended(notice: &Self::Notice) -> bool;
    /// 该项报告是否为对端主动要求停止而结束。
    fn dismissed(notice: &Self::Notice) -> bool;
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

    fn dismissed(notice: &SourceNotice) -> bool {
        matches!(notice, SourceNotice::Ended(EndReason::Requested))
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

    fn dismissed(notice: &SinkNotice) -> bool {
        matches!(notice, SinkNotice::Ended(EndReason::Requested))
    }

    fn stops(request: &SinkRequest) -> bool {
        matches!(request, SinkRequest::Stop(_))
    }
}

/// 下方的边界：左边是端点，右边是邀请一方的命令与事件。
type Below<E, C, V> = Both<E, Control<C, V>>;

/// 只接纳应邀而来的对端时所需的内容。
struct Door<E: Endpoint, V> {
    /// 由邀请一方上报的事件得出邀请此刻是否有效；该事件与此无关时为 `None`。
    standing: fn(&V) -> Option<bool>,
    /// 邀请一方上报的事件是否说明已发出的邀请送达了对端。
    reached: fn(&V) -> bool,
    /// 有效的邀请送达之后经过该时长，对端的能力才向上报告。
    settle: Duration,
    /// 邀请此刻有效：已发出、发出它的一方没有报告它失效，且尚未有对端应它而来又离开。
    invited: bool,
    /// 此刻有效的邀请最早送达对端的时刻。邀请无效或尚未送达时没有。
    reached_at: Option<Instant>,
    /// 未受邀而来、留在门外的对端最近一次报告的能力。
    waiting: Option<E::Notice>,
    /// 到该时刻把门外的对端的能力交给上层。
    admit_at: Option<Instant>,
}

/// 把端点 `E` 的去留转告给邀请的一方。`C` 是邀请一方的命令，`V` 是它的事件。
pub struct Usher<E: Endpoint, C, V> {
    outputs: VecDeque<Output<Below<E, C, V>, E, Infallible>>,
    joined: C,
    left: C,
    /// 已告知邀请的一方对端在场。
    present: bool,
    /// 上层已得知对端的能力，此后既没有得知它结束，也没有要求它停止。
    admitted: bool,
    /// 对端主动要求停止之后，经过该时长才告知邀请的一方它已离开。
    away: Duration,
    /// 对端主动要求停止：到该时刻告知邀请的一方它已离开。
    leaving_at: Option<Instant>,
    /// 设定之后只接纳应邀而来的对端。
    door: Option<Door<E, V>>,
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
            admitted: false,
            away: Duration::ZERO,
            leaving_at: None,
            door: None,
        }
    }

    /// 对端主动要求停止之后，经过 `away` 才告知邀请的一方它已离开：其间不再邀请它。
    pub fn staying_away(mut self, away: Duration) -> Self {
        self.away = away;
        self
    }

    /// 只接纳应邀而来的对端。`standing` 由邀请一方上报的事件得出邀请此刻是否有效，该事件与此无关时给出
    /// `None`；开始时邀请无效。`reached` 指出邀请一方上报的事件是否说明已发出的邀请送达了对端；
    /// 邀请的一方无从得知时，可以把发出邀请的事件同时视为送达。
    ///
    /// 有效的邀请送达之后经过 `settle`，对端的能力才向上报告：对端须先得知邀请，其后才得到应答。
    /// 在此之前接入的对端留在门外，到该时刻才报告；在此之后接入的对端随即报告。一次邀请只接纳一个对端：
    /// 它结束或被要求停止之后，邀请须再次发出才重新有效。
    pub fn admitting_the_invited(
        mut self,
        standing: fn(&V) -> Option<bool>,
        reached: fn(&V) -> bool,
        settle: Duration,
    ) -> Self {
        self.door = Some(Door {
            standing,
            reached,
            settle,
            invited: false,
            reached_at: None,
            waiting: None,
            admit_at: None,
        });
        self
    }

    /// 端点的该项报告交给上层时返回它；出自门外的对端时没有。
    ///
    /// 端点报告能力时，上层尚未得知该对端、而有效的邀请送达尚不足设定的时长的，留在门外。
    /// 此后直到端点报告它结束，端点的报告都出自它。
    fn admit(&mut self, now: Instant, notice: E::Notice) -> Option<E::Notice> {
        let admitted = self.admitted;
        let Some(door) = self.door.as_mut() else {
            return Some(notice);
        };
        if E::offers(&notice) {
            // 门外已有对端时，再次报告的能力出自它：仍待约定的时刻。
            let open_at = door.reached_at.map(|at| at + door.settle);
            let open = open_at.is_some_and(|at| at <= now);
            if admitted || (open && door.waiting.is_none()) {
                return Some(notice);
            }
            door.waiting = Some(notice);
            // 邀请已送达而时长未满：到时报告。
            if let Some(at) = open_at {
                door.admit_at.get_or_insert(at);
            }
            return None;
        }
        if door.waiting.is_none() {
            return Some(notice);
        }
        if E::ended(&notice) {
            door.waiting = None;
            door.admit_at = None;
        }
        None
    }

    /// 邀请一方上报了一件事：有效的邀请由此送达时，约定把门外的对端的能力交给上层的时刻；
    /// 邀请由此失效时取消约定。
    fn heard(&mut self, now: Instant, event: &V) {
        let Some(door) = self.door.as_mut() else {
            return;
        };
        door.invited = (door.standing)(event).unwrap_or(door.invited);
        if !door.invited {
            door.admit_at = None;
            door.reached_at = None;
        } else if (door.reached)(event) {
            let reached = *door.reached_at.get_or_insert(now);
            if door.waiting.is_some() {
                door.admit_at.get_or_insert(reached + door.settle);
            }
        }
    }

    /// 约定的时刻已到：把门外的对端的能力交给上层。
    fn open(&mut self, now: Instant) {
        let door = self.door.as_mut();
        let due = door.filter(|door| door.admit_at.is_some_and(|at| at <= now));
        let waiting = due.and_then(|door| {
            door.admit_at = None;
            door.waiting.take()
        });
        if let Some(offer) = waiting {
            self.pass(now, offer);
        }
    }

    /// 把端点的一项报告交给上层，对端的去留有变化时告知邀请的一方。
    fn pass(&mut self, now: Instant, notice: E::Notice) {
        let (offers, ended) = (E::offers(&notice), E::ended(&notice));
        let dismissed = E::dismissed(&notice);
        if ended {
            self.spend();
        }
        self.admitted = (self.admitted || offers) && !ended;
        self.outputs.push_back(Output::Above(notice));
        if offers {
            // 对端自行返回：不再有待告知的离开。
            self.leaving_at = None;
            self.tell(true);
        } else if dismissed && self.present {
            self.leaving_at.get_or_insert(now + self.away);
        } else if ended {
            self.depart();
        }
    }

    /// 上层已得知的对端结束或被要求停止：它所应的邀请到此用尽，此后接入的对端须待下一次邀请。
    fn spend(&mut self) {
        if let Some(door) = self.door.as_mut().filter(|_| self.admitted) {
            door.invited = false;
            door.reached_at = None;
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

    /// 对端已离开或即将离开。它主动要求停止之后的那段时间之内不告知：到时再告知。
    fn depart(&mut self) {
        if self.leaving_at.is_none() {
            self.tell(false);
        }
    }
}

impl<E: Endpoint, C: Clone, V> Machine for Usher<E, C, V> {
    type Down = Below<E, C, V>;
    type Up = E;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice)) => {
                if let Some(notice) = self.admit(now, notice) {
                    self.pass(now, notice);
                }
            }
            Input::Below(Either::Right(event)) => self.heard(now, &event),
            Input::Tick => {}
            Input::Above(request) => {
                let stops = E::stops(&request);
                if stops {
                    self.spend();
                }
                self.admitted &= !stops;
                if let Some(door) = self.door.as_mut().filter(|_| stops) {
                    door.waiting = None;
                    door.admit_at = None;
                }
                self.outputs.push_back(Output::Below(Either::Left(request)));
                if stops {
                    self.depart();
                }
            }
        }
        self.open(now);
        if self.leaving_at.is_some_and(|at| at <= now) {
            self.leaving_at = None;
            self.tell(false);
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        let admit_at = self.door.as_ref().and_then(|door| door.admit_at);
        [self.leaving_at, admit_at].into_iter().flatten().min()
    }

    /// 有待告知的离开时，邀请的一方仍认为对端在场。
    fn check(&self) -> Result<(), String> {
        if self.leaving_at.is_some() && !self.present {
            return Err(String::from(
                "邀请的一方已得知对端离开，却仍记有待告知的离开",
            ));
        }
        let waiting = self
            .door
            .as_ref()
            .is_some_and(|door| door.waiting.is_some());
        if waiting && self.admitted {
            return Err(String::from("上层已得知的对端仍被留在门外"));
        }
        let invited = self.door.as_ref().is_some_and(|door| door.invited);
        let appointed = self
            .door
            .as_ref()
            .is_some_and(|door| door.admit_at.is_some());
        if appointed && !(waiting && invited) {
            return Err(String::from("约定了接纳的时刻，门外却没有对端，或邀请无效"));
        }
        let reached = self
            .door
            .as_ref()
            .is_some_and(|door| door.reached_at.is_some());
        if reached && !invited {
            return Err(String::from("邀请无效，却记录了它送达的时刻"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;

    use box_model::audio::{Format, PerLane};
    use box_model::capability::{Plan, SinkOffer, SourceOffer};
    use box_model::endpoint::Feedback;
    use box_model::input::InputKinds;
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
        drain_at(machine, Instant::ORIGIN)
    }

    /// 在时刻 `now` 取尽动作，以 `Debug` 输出记录。
    fn drain_at<M>(machine: &mut M, now: Instant) -> Vec<String>
    where
        M: Machine,
        OutputOf<M>: core::fmt::Debug,
    {
        let mut seen = Vec::new();
        while let Some(output) = machine.poll_output(now) {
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

    /// 对端主动要求停止而结束。
    fn dismissed() -> InputOf<Sinking> {
        Input::Below(Either::Left(SinkNotice::Ended(EndReason::Requested)))
    }

    const AWAY: Duration = Duration::from_secs(600);

    fn at(seconds: u64) -> Instant {
        Instant::from_origin(Duration::from_secs(seconds))
    }

    /// 在时刻 `now` 交付一项输入，返回由此产生的动作。
    fn feed_at(machine: &mut Sinking, now: Instant, input: InputOf<Sinking>) -> Vec<String> {
        machine.handle(now, input);
        drain_at(machine, now)
    }

    /// 对端已接入；它主动要求停止之后须经过 [`AWAY`] 才告知邀请的一方。
    fn patient() -> Sinking {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left).staying_away(AWAY);
        let mut usher = Strict::new(usher);
        drain(&mut usher);
        feed(&mut usher, offer());
        usher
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
    fn a_peer_that_asked_to_stop_is_said_to_have_left_only_after_the_time_to_stay_away() {
        let mut usher = patient();

        // 结束如实向上报告，邀请的一方此时不被告知：它仍认为对端在场，不邀请。
        assert_eq!(
            feed_at(&mut usher, at(10), dismissed()),
            ["Above(Ended(Requested))"]
        );
        assert_eq!(usher.next_wake(), Some(at(10) + AWAY));
        let before = at(10) + (AWAY - Duration::from_millis(1));
        assert_eq!(feed_at(&mut usher, before, Input::Tick), [] as [&str; 0]);

        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY, Input::Tick),
            ["Below(Right(Left))"]
        );
        assert_eq!(usher.next_wake(), None);
        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY * 2, Input::Tick),
            [] as [&str; 0]
        );
    }

    #[test]
    fn while_staying_away_a_stop_or_another_end_does_not_bring_the_invitation_forward() {
        let mut usher = patient();
        feed_at(&mut usher, at(10), dismissed());

        // 会话随后要求停止，或端点再次报告结束：仍到原定的时刻才告知。
        assert_eq!(
            feed_at(&mut usher, at(11), stop()),
            ["Below(Left(Stop(Requested)))"]
        );
        assert_eq!(
            feed_at(&mut usher, at(12), ended()),
            ["Above(Ended(PeerClosed))"]
        );
        assert_eq!(
            feed_at(&mut usher, at(13), dismissed()),
            ["Above(Ended(Requested))"]
        );
        assert_eq!(usher.next_wake(), Some(at(10) + AWAY));
        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY, Input::Tick),
            ["Below(Right(Left))"]
        );
    }

    #[test]
    fn a_peer_that_comes_back_by_itself_while_the_usher_stays_away_was_never_said_to_have_left() {
        let mut usher = patient();
        feed_at(&mut usher, at(10), dismissed());

        // 邀请的一方一直认为对端在场：不重复告知已接入，此后也不再告知离开。
        assert_eq!(feed_at(&mut usher, at(20), offer()).len(), 1);
        assert_eq!(usher.next_wake(), None);
        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY, Input::Tick),
            [] as [&str; 0]
        );
        // 此后的离开仍立即告知。
        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY, ended()),
            ["Above(Ended(PeerClosed))", "Below(Right(Left))"]
        );
    }

    #[test]
    fn the_time_to_stay_away_is_due_whatever_input_arrives_then() {
        let mut usher = patient();
        feed_at(&mut usher, at(10), dismissed());

        let feedback = SinkNotice::Feedback(Feedback::KeyframeNeeded);
        assert_eq!(
            feed_at(
                &mut usher,
                at(10) + AWAY,
                Input::Below(Either::Left(feedback))
            ),
            ["Above(Feedback(KeyframeNeeded))", "Below(Right(Left))"]
        );
    }

    #[test]
    fn with_no_time_to_stay_away_a_peer_that_asked_to_stop_is_said_to_have_left_at_once() {
        let mut usher = with_the_peer_in();

        assert_eq!(
            feed(&mut usher, dismissed()),
            ["Above(Ended(Requested))", "Below(Right(Left))"]
        );
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn a_peer_that_was_never_in_and_asks_to_stop_starts_no_wait() {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left).staying_away(AWAY);
        let mut usher: Sinking = Strict::new(usher);
        drain(&mut usher);

        assert_eq!(feed(&mut usher, dismissed()), ["Above(Ended(Requested))"]);
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn a_departure_still_to_be_told_about_a_peer_already_said_to_have_left_does_not_pass() {
        let mut usher = Usher::<SinkEnd, Ask, ()>::new(Vec::new(), Ask::Joined, Ask::Left);
        assert_eq!(usher.check(), Ok(()));
        usher.leaving_at = Some(at(1));

        assert_eq!(
            usher.check(),
            Err(String::from(
                "邀请的一方已得知对端离开，却仍记有待告知的离开"
            ))
        );
        usher.present = true;
        assert_eq!(usher.check(), Ok(()));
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

        // 手机主动要求停止而结束时同样暂不告知。
        let mut usher: Strict<Usher<SourceEnd, Ask, ()>> =
            Strict::new(Usher::new(Vec::new(), Ask::Joined, Ask::Left).staying_away(AWAY));
        drain(&mut usher);
        usher.handle(
            at(1),
            Input::Below(Either::Left(SourceNotice::Offer(SourceOffer::default()))),
        );
        drain_at(&mut usher, at(1));
        usher.handle(
            at(2),
            Input::Below(Either::Left(SourceNotice::Ended(EndReason::Requested))),
        );
        assert_eq!(drain_at(&mut usher, at(2)), ["Above(Ended(Requested))"]);
        assert_eq!(usher.next_wake(), Some(at(2) + AWAY));
    }

    /// 邀请一方上报的事件说明的邀请是否有效。
    /// 邀请的发出有两种事件：`invited` 同时说明邀请已送达，`sent` 之后另有 `delivered`。
    fn standing(event: &&'static str) -> Option<bool> {
        match *event {
            "invited" | "sent" => Some(true),
            "link ended" => Some(false),
            _ => None,
        }
    }

    fn reached(event: &&'static str) -> bool {
        matches!(*event, "invited" | "delivered")
    }

    /// 只接纳应邀而来的对端。
    fn guarded() -> Sinking {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = Strict::new(usher.admitting_the_invited(standing, reached, Duration::ZERO));
        drain(&mut usher);
        usher
    }

    /// 邀请一方上报一件事。
    fn said(event: &'static str) -> InputOf<Sinking> {
        Input::Below(Either::Right(event))
    }

    /// 邀请有效时对端接入，随后邀请失效。
    fn admitted_then_uninvited() -> Sinking {
        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, offer());
        feed(&mut usher, said("link ended"));
        usher
    }

    /// 能力交给上层时的动作。
    fn passed(offer: SinkOffer) -> String {
        let passed = Output::<SinkEnd, SinkEnd, Infallible>::Above(SinkNotice::Offer(offer));
        format!("{passed:?}")
    }

    /// 对端被接纳时的动作：能力交给上层，并告知邀请的一方它已接入。
    fn admitted() -> [String; 2] {
        let told = String::from("Below(Right(Joined))");
        [passed(SinkOffer::default()), told]
    }

    fn feedback() -> InputOf<Sinking> {
        Input::Below(Either::Left(SinkNotice::Feedback(Feedback::KeyframeNeeded)))
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn a_peer_that_comes_before_any_invitation_waits_outside_and_nobody_hears_of_it() {
        let mut usher = guarded();

        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn a_peer_that_comes_while_the_invitation_stands_is_admitted() {
        let mut usher = guarded();
        assert_eq!(feed(&mut usher, said("invited")), NOTHING);

        assert_eq!(feed(&mut usher, offer()), admitted());
    }

    #[test]
    fn a_peer_that_comes_after_the_invitation_lapsed_waits_outside() {
        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, said("link ended"));

        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn an_event_that_says_nothing_about_the_invitation_leaves_it_as_it_was() {
        let mut usher = guarded();
        feed(&mut usher, said("linked"));
        assert_eq!(feed(&mut usher, offer()), NOTHING, "尚未邀请");

        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, said("linked"));
        assert_eq!(feed(&mut usher, offer()), admitted(), "邀请仍然有效");
    }

    #[test]
    fn a_report_that_is_not_an_offer_admits_nobody() {
        let mut usher = guarded();
        assert_eq!(
            feed(&mut usher, feedback()),
            ["Above(Feedback(KeyframeNeeded))"]
        );

        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn a_peer_waiting_outside_is_admitted_once_the_invitation_stands() {
        let mut usher = guarded();
        feed(&mut usher, offer());
        assert_eq!(feed(&mut usher, said("linked")), NOTHING, "邀请尚未发出");

        assert_eq!(feed(&mut usher, said("invited")), admitted());
        assert_eq!(feed(&mut usher, said("invited")), NOTHING, "只接纳一次");
        assert_eq!(
            feed(&mut usher, ended()),
            ["Above(Ended(PeerClosed))", "Below(Right(Left))"],
            "此后的报告出自已接纳的对端"
        );
    }

    #[test]
    fn a_peer_waiting_outside_is_admitted_with_what_it_offered_last() {
        let later = SinkOffer {
            microphone: vec![Format {
                sample_rate: 16_000,
                channels: 1,
            }],
            ..SinkOffer::default()
        };
        let mut usher = guarded();
        feed(&mut usher, offer());
        let again = Input::Below(Either::Left(SinkNotice::Offer(later.clone())));
        assert_eq!(feed(&mut usher, again), NOTHING);

        assert_eq!(feed(&mut usher, said("invited"))[0], passed(later));
    }

    #[test]
    fn a_peer_already_admitted_stays_when_the_invitation_lapses() {
        let mut usher = admitted_then_uninvited();

        assert_eq!(feed(&mut usher, offer()), admitted()[..1], "能力再次报告");
        assert_eq!(
            feed(&mut usher, feedback()),
            ["Above(Feedback(KeyframeNeeded))"]
        );
    }

    #[test]
    fn once_an_admitted_peer_ended_the_next_one_needs_an_invitation_again() {
        let mut usher = admitted_then_uninvited();
        assert_eq!(
            feed(&mut usher, ended()),
            ["Above(Ended(PeerClosed))", "Below(Right(Left))"]
        );

        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn once_an_admitted_peer_was_stopped_the_next_one_needs_an_invitation_again() {
        let mut usher = admitted_then_uninvited();
        assert_eq!(
            feed(&mut usher, stop()),
            ["Below(Left(Stop(Requested)))", "Below(Right(Left))"]
        );

        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn an_invitation_admits_one_peer_and_the_next_one_waits_for_another() {
        // 邀请仍然有效时应邀而来的对端结束：该邀请到此用尽。
        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, offer());
        assert_eq!(
            feed(&mut usher, ended()),
            ["Above(Ended(PeerClosed))", "Below(Right(Left))"]
        );
        assert_eq!(feed(&mut usher, offer()), NOTHING, "它不是应邀而来");
        assert_eq!(feed(&mut usher, said("invited")), admitted());

        // 被上层要求停止的同样如此。
        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, offer());
        feed(&mut usher, stop());
        assert_eq!(feed(&mut usher, offer()), NOTHING);
        assert_eq!(feed(&mut usher, said("invited")), admitted());

        // 对端在场期间重复发出的邀请同样随它的离开而用尽。
        let mut usher = guarded();
        feed(&mut usher, said("invited"));
        feed(&mut usher, offer());
        assert_eq!(feed(&mut usher, said("invited")), NOTHING);
        feed(&mut usher, ended());
        assert_eq!(feed(&mut usher, offer()), NOTHING);
    }

    #[test]
    fn an_invitation_nobody_came_on_is_not_used_up_by_a_stop_or_an_end() {
        let mut usher = guarded();
        feed(&mut usher, said("invited"));

        // 上层要求停止、端点报告结束时并没有应邀而来的对端。
        assert_eq!(feed(&mut usher, stop()), ["Below(Left(Stop(Requested)))"]);
        assert_eq!(feed(&mut usher, ended()), ["Above(Ended(PeerClosed))"]);

        assert_eq!(feed(&mut usher, offer()), admitted());
    }

    /// 不要求停止的一项要求。
    fn start() -> InputOf<Sinking> {
        Input::Above(SinkRequest::Start(Plan {
            video: None,
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds::default(),
        }))
    }

    #[test]
    fn a_request_that_stops_nothing_leaves_an_admitted_peer_admitted() {
        let mut usher = admitted_then_uninvited();
        assert_eq!(feed(&mut usher, start()).len(), 1, "原样下达");

        assert_eq!(feed(&mut usher, offer()), admitted()[..1]);
    }

    #[test]
    fn what_a_waiting_peer_reports_is_not_passed_up_and_once_it_ended_it_is_not_admitted() {
        let mut usher = guarded();
        feed(&mut usher, offer());

        assert_eq!(feed(&mut usher, feedback()), NOTHING);
        assert_eq!(feed(&mut usher, ended()), NOTHING);
        assert_eq!(
            feed(&mut usher, said("invited")),
            NOTHING,
            "门外已经没有对端"
        );
        assert_eq!(
            feed(&mut usher, feedback()),
            ["Above(Feedback(KeyframeNeeded))"],
            "它已结束：此后的报告不再出自它"
        );
        assert_eq!(feed(&mut usher, ended()), ["Above(Ended(PeerClosed))"]);
    }

    #[test]
    fn a_stop_from_above_sends_a_waiting_peer_away_but_another_request_does_not() {
        let mut usher = guarded();
        feed(&mut usher, offer());
        assert_eq!(feed(&mut usher, stop()), ["Below(Left(Stop(Requested)))"]);
        assert_eq!(feed(&mut usher, said("invited")), NOTHING, "端点已请它离开");

        let mut usher = guarded();
        feed(&mut usher, offer());
        assert_eq!(feed(&mut usher, start()).len(), 1, "原样下达");
        assert_eq!(feed(&mut usher, said("invited")), admitted());
    }

    #[test]
    fn a_peer_that_returns_uninvited_while_the_usher_stays_away_waits_outside() {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left).staying_away(AWAY);
        let mut usher: Sinking =
            Strict::new(usher.admitting_the_invited(standing, reached, Duration::ZERO));
        drain(&mut usher);
        feed(&mut usher, said("invited"));
        feed(&mut usher, offer());
        feed(&mut usher, said("link ended"));
        assert_eq!(
            feed_at(&mut usher, at(10), dismissed()),
            ["Above(Ended(Requested))"]
        );

        assert_eq!(feed_at(&mut usher, at(11), offer()), NOTHING);
        assert_eq!(
            feed_at(&mut usher, at(10) + AWAY, Input::Tick),
            ["Below(Right(Left))"],
            "它没有被接纳：到时仍告知邀请的一方它已离开"
        );
        assert_eq!(
            feed_at(&mut usher, at(11) + AWAY, said("invited")),
            admitted()
        );
    }

    /// 邀请有效之后，已在门外的对端经过该时长才被接纳。
    const SETTLE: Duration = Duration::from_secs(3);

    /// 只接纳应邀而来的对端，已在门外的对端在邀请有效之后经过 [`SETTLE`] 才被接纳；对端此刻在门外。
    fn waiting_outside() -> Sinking {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = Strict::new(usher.admitting_the_invited(standing, reached, SETTLE));
        drain(&mut usher);
        assert_eq!(feed_at(&mut usher, at(5), offer()), NOTHING);
        usher
    }

    #[test]
    fn a_peer_waiting_outside_is_admitted_only_after_the_invitation_has_settled() {
        let mut usher = waiting_outside();
        assert_eq!(feed_at(&mut usher, at(10), said("invited")), NOTHING);
        assert_eq!(usher.next_wake(), Some(at(10) + SETTLE));

        let before = at(10) + (SETTLE - Duration::from_millis(1));
        assert_eq!(feed_at(&mut usher, before, Input::Tick), NOTHING);
        assert_eq!(
            feed_at(&mut usher, at(10) + SETTLE, Input::Tick),
            admitted()
        );
        assert_eq!(usher.next_wake(), None);
        assert_eq!(
            feed_at(&mut usher, at(10) + SETTLE * 2, Input::Tick),
            NOTHING,
            "只接纳一次"
        );
    }

    #[test]
    fn a_peer_waiting_outside_is_admitted_only_once_the_invitation_has_reached_it() {
        let mut usher = waiting_outside();

        // 邀请已发出而尚未送达：不约定时刻。
        assert_eq!(feed_at(&mut usher, at(10), said("sent")), NOTHING);
        assert_eq!(usher.next_wake(), None);
        assert_eq!(feed_at(&mut usher, at(10) + SETTLE, Input::Tick), NOTHING);

        // 自送达起计时。
        assert_eq!(feed_at(&mut usher, at(20), said("delivered")), NOTHING);
        assert_eq!(usher.next_wake(), Some(at(20) + SETTLE));
        assert_eq!(
            feed_at(&mut usher, at(20) + SETTLE, Input::Tick),
            admitted()
        );
    }

    #[test]
    fn word_that_an_invitation_arrived_admits_nobody_once_that_invitation_no_longer_stands() {
        // 邀请已失效：迟到的送达不约定时刻。
        let mut usher = waiting_outside();
        feed_at(&mut usher, at(10), said("sent"));
        feed_at(&mut usher, at(11), said("link ended"));
        assert_eq!(feed_at(&mut usher, at(12), said("delivered")), NOTHING);
        assert_eq!(usher.next_wake(), None);

        // 邀请已被先来的对端用尽：它的送达再次上报时，其后来的对端仍留在门外。
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher: Sinking =
            Strict::new(usher.admitting_the_invited(standing, reached, SETTLE));
        drain(&mut usher);
        feed_at(&mut usher, at(10), said("sent"));
        feed_at(&mut usher, at(10), said("delivered"));
        assert_eq!(feed_at(&mut usher, at(10) + SETTLE, offer()), admitted());
        feed_at(&mut usher, at(14), ended());
        assert_eq!(feed_at(&mut usher, at(15), offer()), NOTHING);
        assert_eq!(feed_at(&mut usher, at(16), said("delivered")), NOTHING);
        assert_eq!(usher.next_wake(), None);
    }

    /// 只接纳应邀而来的对端，邀请送达之后经过 [`SETTLE`] 才接纳；门外没有对端。
    fn settling() -> Sinking {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = Strict::new(usher.admitting_the_invited(standing, reached, SETTLE));
        drain(&mut usher);
        usher
    }

    #[test]
    fn a_peer_that_comes_once_the_invitation_has_settled_is_admitted_at_once() {
        let mut usher = settling();
        feed_at(&mut usher, at(10), said("invited"));
        assert_eq!(usher.next_wake(), None, "门外没有对端");

        assert_eq!(feed_at(&mut usher, at(10) + SETTLE, offer()), admitted());
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn a_peer_that_comes_before_the_invitation_has_settled_waits_for_that_moment() {
        let mut usher = settling();
        feed_at(&mut usher, at(10), said("invited"));
        let early = at(10) + (SETTLE - Duration::from_millis(1));

        // 邀请已送达而时长未满：它可能在得知邀请之前自行接入。
        assert_eq!(feed_at(&mut usher, early, offer()), NOTHING);
        assert_eq!(usher.next_wake(), Some(at(10) + SETTLE));
        assert_eq!(
            feed_at(&mut usher, at(10) + SETTLE, Input::Tick),
            admitted()
        );
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn a_peer_that_comes_before_word_that_the_invitation_arrived_waits_outside() {
        let mut usher = settling();
        feed_at(&mut usher, at(10), said("sent"));

        // 邀请已发出而尚未送达：没有约定时刻。
        assert_eq!(feed_at(&mut usher, at(11), offer()), NOTHING);
        assert_eq!(usher.next_wake(), None);

        assert_eq!(feed_at(&mut usher, at(12), said("delivered")), NOTHING);
        assert_eq!(usher.next_wake(), Some(at(12) + SETTLE));
        assert_eq!(
            feed_at(&mut usher, at(12) + SETTLE, Input::Tick),
            admitted()
        );
    }

    #[test]
    fn sending_the_invitation_again_does_not_start_the_wait_over() {
        let mut usher = settling();
        feed_at(&mut usher, at(10), said("invited"));

        // 邀请再次发出、再次送达：对端早已得知邀请。
        feed_at(&mut usher, at(12), said("sent"));
        feed_at(&mut usher, at(13), said("delivered"));
        assert_eq!(feed_at(&mut usher, at(10) + SETTLE, offer()), admitted());
    }

    #[test]
    fn word_that_an_invitation_arrived_is_forgotten_once_the_invitation_lapses() {
        let mut usher = settling();
        feed_at(&mut usher, at(10), said("invited"));
        feed_at(&mut usher, at(11), said("link ended"));

        // 新的邀请尚未送达：此前的送达不计入其中。
        feed_at(&mut usher, at(20), said("sent"));
        assert_eq!(feed_at(&mut usher, at(21), offer()), NOTHING);
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn an_invitation_that_lapses_before_it_has_settled_admits_nobody() {
        let mut usher = waiting_outside();
        feed_at(&mut usher, at(10), said("invited"));
        assert_eq!(feed_at(&mut usher, at(11), said("link ended")), NOTHING);
        assert_eq!(usher.next_wake(), None);
        assert_eq!(feed_at(&mut usher, at(10) + SETTLE, Input::Tick), NOTHING);

        // 再次邀请：自新的邀请起重新计时。
        feed_at(&mut usher, at(20), said("invited"));
        assert_eq!(usher.next_wake(), Some(at(20) + SETTLE));
        assert_eq!(
            feed_at(&mut usher, at(20) + SETTLE, Input::Tick),
            admitted()
        );
    }

    #[test]
    fn a_waiting_peer_that_ends_or_is_stopped_before_the_invitation_has_settled_is_not_admitted() {
        for (leaving, passed_down) in [(ended(), 0), (stop(), 1)] {
            let mut usher = waiting_outside();
            feed_at(&mut usher, at(10), said("invited"));

            assert_eq!(feed_at(&mut usher, at(11), leaving).len(), passed_down);
            assert_eq!(usher.next_wake(), None);
            assert_eq!(feed_at(&mut usher, at(10) + SETTLE, Input::Tick), NOTHING);
        }
    }

    #[test]
    fn neither_a_second_invitation_nor_another_offer_nor_an_unrelated_event_moves_the_admission() {
        let later = SinkOffer {
            microphone: vec![Format {
                sample_rate: 16_000,
                channels: 1,
            }],
            ..SinkOffer::default()
        };
        let mut usher = waiting_outside();
        feed_at(&mut usher, at(10), said("invited"));

        assert_eq!(feed_at(&mut usher, at(11), said("invited")), NOTHING);
        assert_eq!(feed_at(&mut usher, at(11), said("linked")), NOTHING);
        let again = Input::Below(Either::Left(SinkNotice::Offer(later.clone())));
        assert_eq!(feed_at(&mut usher, at(12), again), NOTHING);
        assert_eq!(usher.next_wake(), Some(at(10) + SETTLE));

        assert_eq!(
            feed_at(&mut usher, at(10) + SETTLE, Input::Tick)[0],
            passed(later),
            "接纳时报告的是它最近一次报告的能力"
        );
    }

    /// 邀请有效时对端接入，随后邀请失效；它在时刻 10 主动要求停止，随即自行返回而留在门外，邀请随即再次发出。
    /// 对端主动要求停止之后经过 `away` 才告知邀请的一方。
    fn back_outside_while_staying_away(away: Duration) -> Sinking {
        let usher = Usher::new(Vec::new(), Ask::Joined, Ask::Left).staying_away(away);
        let mut usher: Sinking =
            Strict::new(usher.admitting_the_invited(standing, reached, SETTLE));
        drain(&mut usher);
        feed(&mut usher, said("invited"));
        feed_at(&mut usher, Instant::ORIGIN + SETTLE, offer());
        feed_at(&mut usher, Instant::ORIGIN + SETTLE, said("link ended"));
        feed_at(&mut usher, at(10), dismissed());
        assert_eq!(feed_at(&mut usher, at(10), offer()), NOTHING);
        assert_eq!(feed_at(&mut usher, at(10), said("invited")), NOTHING);
        usher
    }

    #[test]
    fn the_machine_asks_to_be_woken_for_the_earlier_of_a_departure_and_an_admission() {
        let sooner = SETTLE - Duration::from_secs(1);
        let usher = back_outside_while_staying_away(sooner);
        assert_eq!(usher.next_wake(), Some(at(10) + sooner));

        let later = SETTLE + Duration::from_secs(1);
        let usher = back_outside_while_staying_away(later);
        assert_eq!(usher.next_wake(), Some(at(10) + SETTLE));
    }

    #[test]
    fn a_peer_admitted_at_the_moment_its_departure_was_due_was_never_said_to_have_left() {
        let mut usher = back_outside_while_staying_away(SETTLE);

        assert_eq!(
            feed_at(&mut usher, at(10) + SETTLE, Input::Tick),
            admitted()[..1],
            "邀请的一方仍认为它在场：既不告知离开，也不重复告知接入"
        );
        assert_eq!(usher.next_wake(), None);
    }

    #[test]
    fn word_of_arrival_kept_for_an_invitation_that_does_not_stand_does_not_pass() {
        let usher = Usher::<SinkEnd, Ask, &'static str>::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = usher.admitting_the_invited(standing, reached, SETTLE);
        assert_eq!(usher.check(), Ok(()));

        usher.door.as_mut().expect("设定了门").reached_at = Some(at(1));
        assert_eq!(
            usher.check(),
            Err(String::from("邀请无效，却记录了它送达的时刻"))
        );
    }

    #[test]
    fn a_time_to_admit_that_nothing_accounts_for_does_not_pass() {
        let mismatch = Err(String::from("约定了接纳的时刻，门外却没有对端，或邀请无效"));
        let guarded = || {
            let usher =
                Usher::<SinkEnd, Ask, &'static str>::new(Vec::new(), Ask::Joined, Ask::Left);
            usher.admitting_the_invited(standing, reached, SETTLE)
        };
        let door = |usher: &mut Usher<SinkEnd, Ask, &'static str>, admit_at| {
            usher.door.as_mut().expect("设定了门").admit_at = admit_at;
        };

        // 门外没有对端，却约定了时刻。
        let mut usher = guarded();
        assert_eq!(usher.check(), Ok(()));
        door(&mut usher, Some(at(1)));
        assert_eq!(usher.check(), mismatch);

        // 邀请有效而门外没有对端，却约定了时刻。
        let mut usher = guarded();
        usher.handle(Instant::ORIGIN, said("invited"));
        assert_eq!(usher.check(), Ok(()));
        door(&mut usher, Some(at(1)));
        assert_eq!(usher.check(), mismatch);

        // 门外有对端而邀请无效，却约定了时刻。
        let mut usher = guarded();
        usher.handle(Instant::ORIGIN, offer());
        assert_eq!(usher.check(), Ok(()));
        door(&mut usher, Some(at(1)));
        assert_eq!(usher.check(), mismatch);

        // 门外有对端且邀请有效：约定了时刻与否均可，邀请可能尚未送达。
        usher.handle(Instant::ORIGIN, said("invited"));
        assert_eq!(usher.check(), Ok(()));
        door(&mut usher, None);
        assert_eq!(usher.check(), Ok(()));
    }

    #[test]
    fn without_the_setting_a_peer_is_admitted_whatever_the_inviting_side_says() {
        let mut usher = usher();
        drain(&mut usher);
        feed(&mut usher, said("link ended"));

        assert_eq!(feed(&mut usher, offer()), admitted());
        assert_eq!(feed(&mut usher, said("invited")), NOTHING);
    }

    #[test]
    fn a_peer_the_upper_layer_knows_still_waiting_outside_does_not_pass() {
        let usher = Usher::<SinkEnd, Ask, &'static str>::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = usher.admitting_the_invited(standing, reached, Duration::ZERO);
        usher.handle(Instant::ORIGIN, offer());
        assert_eq!(usher.check(), Ok(()));

        usher.admitted = true;
        assert_eq!(
            usher.check(),
            Err(String::from("上层已得知的对端仍被留在门外"))
        );
        usher.handle(Instant::ORIGIN, ended());
        assert_eq!(usher.check(), Ok(()), "门外已经没有对端");
    }

    #[test]
    fn it_guards_a_source_the_same_way() {
        let usher = Usher::<SourceEnd, Ask, &'static str>::new(Vec::new(), Ask::Joined, Ask::Left);
        let mut usher = Strict::new(usher.admitting_the_invited(standing, reached, Duration::ZERO));
        drain(&mut usher);

        usher.handle(
            Instant::ORIGIN,
            Input::Below(Either::Left(SourceNotice::Offer(SourceOffer::default()))),
        );
        assert_eq!(drain(&mut usher), NOTHING);

        usher.handle(Instant::ORIGIN, Input::Below(Either::Right("invited")));
        assert_eq!(
            drain(&mut usher).last().map(String::as_str),
            Some("Below(Right(Joined))")
        );
    }
}
