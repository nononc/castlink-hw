//! 监督器：转接盒无人操作，由它自上电起决定何时投屏，并汇总转接盒此刻的状态。
//!
//! 下方是会话的命令与事件；上方是给使用者（配置页、命令行、指示灯）的命令与事件。
//!
//! 何时投屏：
//!
//! - 构造之后即要求会话开始，会话随后等待两侧到齐。
//! - 一次投屏结束之后再次要求会话开始。结束被计为失败时，先暂缓一段时间。
//! - 使用者要求停止（[`Command::Hold`]）时要求会话停止，此后不再自动开始，直到使用者撤回
//!   （[`Command::Release`]）。
//!
//! 计划下达不说明画面已在送达：内容源可能迟迟不给出画面。投屏开始之后，接收端报告第一帧画面已交给
//! 发往车机的通道时，才视为画面在送达（[`Status::flowing`]）；计划中没有画面时自开始起即如此。
//!
//! 失败与暂缓（[`Policy`]）：画面开始送达之后不足 `settled` 即结束，投屏已开始而画面始终没有送达即结束，
//! 或尚未开始即因两侧无法协商一致而结束，计为一次失败。失败之后暂缓的时长自 `rest` 起，连续失败时逐次加倍，
//! 至多 `most_rest`。画面送达满 `settled` 之后结束时，连续失败的次数清零。两侧尚未到齐时其中一侧离开，
//! 没有开始过投屏：既不计为失败，也不清零。对端主动要求停止（[`EndReason::Requested`]）、或另一个接收端
//! 取代了正在接收的一方（[`EndReason::Superseded`]）而结束时不计为失败，画面送达未满 `settled` 时也不清零。
//!
//! 状态（[`Status`]）：所处的阶段，画面是否在送达，两侧的对端各自是否已经可以投屏，最近一次结束的原因与来源，
//! 连续失败的次数。
//! 构造之后报告一次，此后每当有变化时报告一次（[`Event::Status`]）。会话上报的事件原样转报
//! （[`Event::Session`]），先于它引起的状态变化。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::time::Duration;

use box_model::status::{EndReason, Progress};
use box_session::{Origin, Side};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};

/// 何时把一次结束计为失败，以及失败之后暂缓的时长。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// 画面开始送达之后不足该时长即结束，计为失败。
    pub settled: Duration,
    /// 第一次失败之后暂缓的时长；连续失败时逐次加倍。
    pub rest: Duration,
    /// 暂缓时长的上限。
    pub most_rest: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            settled: Duration::from_secs(10),
            rest: Duration::from_secs(1),
            most_rest: Duration::from_secs(30),
        }
    }
}

/// 使用者下达的命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 停止投屏，此后不自动开始。
    Hold,
    /// 撤回停止的要求：重新等待两侧到齐并投屏。
    Release,
}

/// 监督器所处的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// 已要求会话开始，等待两侧到齐。
    Waiting,
    /// 正在投屏：计划已下达。画面是否在送达见 [`Status::flowing`]。
    Projecting,
    /// 失败之后暂缓，到该时刻再要求会话开始。
    Resting(Instant),
    /// 使用者要求停止。
    Held,
}

/// 转接盒此刻的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub phase: Phase,
    /// 正在投屏，且画面在送达：第一帧画面已交给发往车机的通道，或计划中没有画面。
    pub flowing: bool,
    /// 内容源一侧（朝手机）的对端是否已经可以投屏。
    pub source: bool,
    /// 接收端一侧（朝车机）的对端是否已经可以投屏。
    pub sink: bool,
    /// 最近一次结束的原因与来源；尚未结束过时没有。
    pub ended: Option<(EndReason, Origin)>,
    /// 连续失败的次数。
    pub failures: u32,
}

/// 监督器上报的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 会话上报的一项事件。
    Session(box_session::Event),
    /// 状态有变化：新的状态。
    Status(Status),
}

/// 监督器的状态机。
pub struct Supervisor {
    policy: Policy,
    outputs: VecDeque<OutputOf<Supervisor>>,
    status: Status,
    /// 最近一次上报的状态。
    reported: Option<Status>,
    /// 本次投屏的画面开始送达的时刻；没有投屏、或画面尚未送达时没有。
    since: Option<Instant>,
}

impl Supervisor {
    pub fn new(policy: Policy) -> Self {
        let mut supervisor = Supervisor {
            policy,
            outputs: VecDeque::new(),
            status: Status {
                phase: Phase::Waiting,
                flowing: false,
                source: false,
                sink: false,
                ended: None,
                failures: 0,
            },
            reported: None,
            since: None,
        };
        supervisor.ask(box_session::Command::Start);
        supervisor.report();
        supervisor
    }

    fn ask(&mut self, command: box_session::Command) {
        self.outputs.push_back(Output::Below(command));
    }

    /// 状态与最近一次上报的不同时上报。
    fn report(&mut self) {
        if self.reported != Some(self.status) {
            self.reported = Some(self.status);
            self.outputs
                .push_back(Output::Above(Event::Status(self.status)));
        }
    }

    /// 要求会话开始，并等待两侧到齐。
    fn start(&mut self) {
        self.ask(box_session::Command::Start);
        self.status.phase = Phase::Waiting;
    }

    /// 连续失败至此的次数对应的暂缓时长。
    fn rest(&self) -> Duration {
        let doublings = self.status.failures.saturating_sub(1).min(31);
        let rest = self.policy.rest.saturating_mul(1 << doublings);
        rest.min(self.policy.most_rest)
    }

    /// 画面自 `now` 起在送达。
    fn flow(&mut self, now: Instant) {
        self.status.flowing = true;
        self.since = Some(now);
    }

    /// 会话报告一次投屏结束。
    fn ended(&mut self, now: Instant, reason: EndReason, origin: Origin) {
        self.status.ended = Some((reason, origin));
        self.status.flowing = false;
        let flowed = self.since.take();
        if self.status.phase == Phase::Held {
            return;
        }
        // 画面送达过时，送达是否已满 `settled`。
        let settled =
            flowed.map(|since| now.saturating_duration_since(since) >= self.policy.settled);
        let failed = match settled {
            // 对端主动要求停止、接收的一方更换均不是失败。
            _ if matches!(reason, EndReason::Requested | EndReason::Superseded) => false,
            Some(settled) => !settled,
            // 已开始而画面始终没有送达，或尚未开始即无法协商一致。
            None => {
                self.status.phase == Phase::Projecting || reason == EndReason::NegotiationFailed
            }
        };
        if failed {
            self.status.failures += 1;
            self.status.phase = Phase::Resting(now + self.rest());
        } else {
            if settled == Some(true) {
                self.status.failures = 0;
            }
            self.start();
        }
    }

    fn observe(&mut self, now: Instant, event: &box_session::Event) {
        match *event {
            box_session::Event::Ready { side, ready } => match side {
                Side::Source => self.status.source = ready,
                Side::Sink => self.status.sink = ready,
            },
            box_session::Event::Started(ref plan) => {
                self.status.phase = Phase::Projecting;
                if plan.video.is_none() {
                    self.flow(now);
                }
            }
            box_session::Event::Progress(Progress::FirstPicture) => {
                if self.status.phase == Phase::Projecting && !self.status.flowing {
                    self.flow(now);
                }
            }
            box_session::Event::Ended { reason, origin } => self.ended(now, reason, origin),
            box_session::Event::Replanned(_) | box_session::Event::Liveness { .. } => {}
        }
    }

    fn command(&mut self, command: Command) {
        let held = self.status.phase == Phase::Held;
        match command {
            Command::Hold if !held => {
                if matches!(self.status.phase, Phase::Waiting | Phase::Projecting) {
                    self.ask(box_session::Command::Stop);
                }
                self.since = None;
                self.status.flowing = false;
                self.status.phase = Phase::Held;
            }
            Command::Release if held => self.start(),
            // 已停止时再次要求停止，或未停止时撤回：不处理。
            Command::Hold | Command::Release => {}
        }
    }
}

impl Machine for Supervisor {
    type Down = Control<box_session::Command, box_session::Event>;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(event) => {
                self.observe(now, &event);
                self.outputs.push_back(Output::Above(Event::Session(event)));
            }
            Input::Above(command) => self.command(command),
            Input::Tick => {
                if matches!(self.status.phase, Phase::Resting(until) if until <= now) {
                    self.start();
                }
            }
        }
        self.report();
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        match self.status.phase {
            Phase::Resting(until) => Some(until),
            _ => None,
        }
    }

    /// 画面只在投屏期间送达；记有画面开始送达的时刻，当且仅当画面在送达；
    /// 投屏期间两侧的对端均已可以投屏。
    fn check(&self) -> Result<(), String> {
        let projecting = self.status.phase == Phase::Projecting;
        if self.status.flowing && !projecting {
            return Err(String::from("没有在投屏，画面却在送达"));
        }
        if self.status.flowing != self.since.is_some() {
            return Err(String::from(
                "是否记有画面开始送达的时刻与画面是否在送达不符",
            ));
        }
        if projecting && !(self.status.source && self.status.sink) {
            return Err(String::from("正在投屏，却有一侧的对端尚不可以投屏"));
        }
        Ok(())
    }
}
