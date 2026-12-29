//! 会话：把一个内容源与一个接收端经中间模型接起来。
//!
//! 会话不了解任何协议。它等待两侧各自报告能力，确定计划，先要求接收端、再要求内容源按计划开始；
//! 此后把内容交给接收端，把回馈交给内容源；投屏期间任何一侧结束时，另一侧随之停止。
//! 没有投屏时（没有被要求开始，或仍在等待两侧的能力到齐）一侧结束，只清除该侧的能力：没有投屏可以结束，
//! 另一侧不被要求停止——它的对端可能正在握手，或已就绪而在等待，要求停止会使它断开；会话仍在等待时继续等待。
//!
//! 没有投屏时报告的内容与回馈、投屏中不在计划之内的内容与回馈，会话一律丢弃。
//! 端点因此不必自行判断，它收到的内容或回馈总在计划之内。
//!
//! 接收端报告的进展（例如第一帧画面已交给发往车机的通道）在投屏期间向上层转报（[`Event::Progress`]）：
//! 计划下达不说明内容已在送达。
//!
//! 一侧报告能力，说明该侧的对端已经可以投屏；该侧报告结束，或一次投屏结束（两侧的能力随之清除）时，
//! 不再可以。两种变化均向上层报告（[`Event::Ready`]），上层据此得知此刻在等待哪一侧。

#![no_std]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;

use box_model::capability::{negotiate, Plan, SinkOffer, SourceOffer};
use box_model::endpoint::{
    SinkEnd, SinkNotice, SinkRequest, SourceEnd, SourceNotice, SourceRequest,
};
use box_model::status::{EndReason, Liveness, Progress};
use box_types::{
    Beside, Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Stack,
};

/// 对会话下达的命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 开始一次投屏：两侧的能力到齐后即确定计划。
    Start,
    /// 停止本次投屏。
    Stop,
}

/// 会话的两侧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// 内容源，朝手机。
    Source,
    /// 接收端，朝车机。
    Sink,
}

/// 一次投屏由哪一方结束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Side(Side),
    /// 会话自身：收到停止的命令，或两侧无法协商一致。
    Session,
}

/// 会话上报的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 一侧的对端已经可以投屏（报告了能力），或不再可以。
    Ready {
        side: Side,
        ready: bool,
    },
    /// 计划已确定，两侧开始。
    Started(Plan),
    /// 其中一侧的能力发生变化，计划随之改变，两侧按新的计划继续。
    Replanned(Plan),
    Liveness {
        side: Side,
        liveness: Liveness,
    },
    /// 内容送达接收端对端的进展，由接收端报告。
    Progress(Progress),
    /// 本次投屏结束。此后须再次下达 [`Command::Start`]，并等待两侧重新报告能力。
    Ended {
        reason: EndReason,
        origin: Origin,
    },
}

/// 组装在一起的内容源、接收端与会话：两个端点并排，其上是会话。它的下方是两个端点下方边界的合并，
/// 上方是会话的命令与事件。
pub type Assembled<S, K> = Stack<Beside<S, K>, Session>;

/// 按转接盒中的方式把一个内容源、一个接收端与会话组装在一起。
pub fn assemble<S, K>(source: S, sink: K) -> Assembled<S, K>
where
    S: Machine<Up = SourceEnd>,
    K: Machine<Up = SinkEnd>,
{
    Stack::new(Beside::new(source, sink), Session::new())
}

enum State {
    /// 没有投屏，也没有被要求开始。
    Idle,
    /// 已被要求开始，等待两侧的能力到齐。
    Waiting,
    Running(Plan),
}

/// 会话的状态机。下方左边是内容源，右边是接收端。
pub struct Session {
    outputs: VecDeque<OutputOf<Session>>,
    state: State,
    source: Option<SourceOffer>,
    sink: Option<SinkOffer>,
    /// 至今开始过的投屏的次数。
    projections: u32,
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    /// 至今开始过的投屏的次数，溢出时从零重新计起：供运行环境分辨相继的两次投屏，不改变状态。
    pub fn projections(&self) -> u32 {
        self.projections
    }

    fn ask_source(&mut self, request: SourceRequest) {
        self.outputs.push_back(Output::Below(Either::Left(request)));
    }

    fn ask_sink(&mut self, request: SinkRequest) {
        self.outputs
            .push_back(Output::Below(Either::Right(request)));
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    fn running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    /// 已被要求开始且两侧的能力到齐时确定计划。接收端先开始：它的要求决定向手机报告的内容。
    ///
    /// 没有被要求开始时不协商：两侧的能力即使没有交集，也只是留待下一次开始时再看。
    fn plan(&mut self) {
        let (Some(source), Some(sink)) = (&self.source, &self.sink) else {
            return;
        };
        let current = match &self.state {
            State::Idle => return,
            State::Waiting => None,
            State::Running(current) => Some(current),
        };
        let plan = match negotiate(sink, source) {
            Ok(plan) => plan,
            Err(_) => return self.end(EndReason::NegotiationFailed, Origin::Session),
        };
        let event = match current {
            Some(current) if *current == plan => return,
            Some(_) => Event::Replanned(plan.clone()),
            None => {
                self.projections = self.projections.wrapping_add(1);
                Event::Started(plan.clone())
            }
        };
        self.ask_sink(SinkRequest::Start(plan.clone()));
        self.ask_source(SourceRequest::Start(plan.clone()));
        self.report(event);
        self.state = State::Running(plan);
    }

    /// 结束本次投屏：要求尚未结束的一侧停止，并清除两侧的能力。
    fn end(&mut self, reason: EndReason, origin: Origin) {
        if origin != Origin::Side(Side::Source) {
            self.ask_source(SourceRequest::Stop(reason));
        }
        if origin != Origin::Side(Side::Sink) {
            self.ask_sink(SinkRequest::Stop(reason));
        }
        self.report(Event::Ended { reason, origin });
        self.state = State::Idle;
        self.lose(Side::Source);
        self.lose(Side::Sink);
    }

    /// 清除一侧的能力。此前有能力时，报告该侧不再可以投屏。
    fn lose(&mut self, side: Side) {
        let had = match side {
            Side::Source => self.source.take().is_some(),
            Side::Sink => self.sink.take().is_some(),
        };
        if had {
            self.report(Event::Ready { side, ready: false });
        }
    }

    /// 一侧此前没有能力时，报告该侧已经可以投屏。
    fn gain(&mut self, side: Side, had: bool) {
        if !had {
            self.report(Event::Ready { side, ready: true });
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Start => {
                if !self.active() {
                    self.state = State::Waiting;
                    self.plan();
                }
            }
            Command::Stop => {
                if self.active() {
                    self.end(EndReason::Requested, Origin::Session);
                }
            }
        }
    }

    fn source_reported(&mut self, notice: SourceNotice) {
        match notice {
            SourceNotice::Offer(offer) => {
                let had = self.source.replace(offer).is_some();
                self.gain(Side::Source, had);
                self.plan();
            }
            SourceNotice::Content(content) => {
                if matches!(&self.state, State::Running(plan) if content.fits(plan)) {
                    self.ask_sink(SinkRequest::Content(content));
                }
            }
            SourceNotice::Liveness(liveness) => self.report(Event::Liveness {
                side: Side::Source,
                liveness,
            }),
            SourceNotice::Ended(reason) => {
                if self.running() {
                    self.end(reason, Origin::Side(Side::Source));
                } else {
                    self.lose(Side::Source);
                }
            }
        }
    }

    fn sink_reported(&mut self, notice: SinkNotice) {
        match notice {
            SinkNotice::Offer(offer) => {
                let had = self.sink.replace(offer).is_some();
                self.gain(Side::Sink, had);
                self.plan();
            }
            SinkNotice::Feedback(feedback) => {
                if matches!(&self.state, State::Running(plan) if feedback.fits(plan)) {
                    self.ask_source(SourceRequest::Feedback(feedback));
                }
            }
            SinkNotice::Liveness(liveness) => self.report(Event::Liveness {
                side: Side::Sink,
                liveness,
            }),
            // 进展属于正在进行的投屏：没有投屏时到达的不予转报。
            SinkNotice::Progress(progress) => {
                if self.running() {
                    self.report(Event::Progress(progress));
                }
            }
            SinkNotice::Ended(reason) => {
                if self.running() {
                    self.end(reason, Origin::Side(Side::Sink));
                } else {
                    self.lose(Side::Sink);
                }
            }
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Session {
            outputs: VecDeque::new(),
            state: State::Idle,
            source: None,
            sink: None,
            projections: 0,
        }
    }
}

impl Machine for Session {
    type Down = Both<SourceEnd, SinkEnd>;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice)) => self.source_reported(notice),
            Input::Below(Either::Right(notice)) => self.sink_reported(notice),
            Input::Above(command) => self.command(command),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    /// 等待时两侧的能力不会均已到齐；投屏时两侧的能力均在，所用的计划正是由它们确定的计划。
    fn check(&self) -> Result<(), String> {
        let broken = match (&self.state, &self.source, &self.sink) {
            (State::Idle, _, _) => return Ok(()),
            (State::Waiting, Some(_), Some(_)) => "两侧的能力均已到齐，却仍在等待",
            (State::Waiting, _, _) => return Ok(()),
            (State::Running(plan), Some(source), Some(sink)) => {
                // 核对时不分配内存：驱动在每次调用之后核对一次。
                if plan.follows(sink, source) {
                    return Ok(());
                }
                "投屏所用的计划不是由两侧现有的能力确定的计划"
            }
            (State::Running(_), _, _) => "投屏正在进行，却缺少一侧的能力",
        };
        Err(String::from(broken))
    }
}

#[cfg(test)]
mod tests {
    use box_model::capability::{Bounds, Sizes, VideoOffered, VideoWanted};
    use box_model::video::{Codec, Size};

    use super::*;

    /// 由一份不要求任何内容的能力确定的计划。
    fn empty_plan() -> Plan {
        negotiate(&SinkOffer::default(), &SourceOffer::default())
            .expect("不要求任何内容时总能协商一致")
    }

    fn session(state: State, source: bool, sink: bool) -> Session {
        Session {
            outputs: VecDeque::new(),
            state,
            source: source.then(SourceOffer::default),
            sink: sink.then(SinkOffer::default),
            projections: 0,
        }
    }

    #[test]
    fn the_states_a_session_can_be_in_pass_the_check() {
        for sound in [
            session(State::Idle, true, true),
            session(State::Idle, false, false),
            session(State::Waiting, true, false),
            session(State::Waiting, false, true),
            session(State::Running(empty_plan()), true, true),
        ] {
            assert_eq!(sound.check(), Ok(()));
        }
    }

    #[test]
    fn waiting_although_both_offers_are_known_does_not_pass() {
        let broken = session(State::Waiting, true, true);

        assert_eq!(
            broken.check(),
            Err(String::from("两侧的能力均已到齐，却仍在等待"))
        );
    }

    #[test]
    fn running_without_one_of_the_offers_does_not_pass() {
        for (source, sink) in [(false, true), (true, false), (false, false)] {
            let broken = session(State::Running(empty_plan()), source, sink);

            assert_eq!(
                broken.check(),
                Err(String::from("投屏正在进行，却缺少一侧的能力"))
            );
        }
    }

    #[test]
    fn running_on_a_plan_the_offers_no_longer_give_does_not_pass() {
        let size = Size {
            width: 800,
            height: 480,
        };
        let mut broken = session(State::Running(empty_plan()), true, true);
        broken.sink = Some(SinkOffer {
            video: Some(VideoWanted {
                codecs: alloc::vec![Codec::H264],
                sizes: alloc::vec![size],
                max_frame_rate: 30,
            }),
            ..SinkOffer::default()
        });
        broken.source = Some(SourceOffer {
            video: Some(VideoOffered {
                codecs: alloc::vec![Codec::H264],
                sizes: Sizes::Within(Bounds::up_to(size)),
                max_frame_rate: 30,
            }),
            ..SourceOffer::default()
        });

        assert_eq!(
            broken.check(),
            Err(String::from("投屏所用的计划不是由两侧现有的能力确定的计划"))
        );
    }
}
