//! 射频何时安静：投屏所用的无线网络与其他无线电共用一颗射频时，画面在送达期间要求其他无线电安静。
//!
//! [`Hush`] 位于监督器之上：下方左边是监督器的命令与事件，右边是射频的边界（`box_types::radio`）；
//! 上方只有监督器的命令与事件，原样通过。何时安静只取决于监督器上报的状态：
//!
//! - 画面开始送达时要求安静。投屏已开始而画面尚未送达时不要求：对端此时可能仍须经其他无线电商定细节。
//! - 离开投屏时要求恢复。等待两侧到齐、暂缓与按要求停止期间不安静：未到的对端可能须经其他无线电邀请，
//!   例如没有接收端时，内容源一侧的对端被反复邀请。
//! - 另一个接收端取代了正在接收的一方而结束时，投屏随即重新开始，两侧的端点在此之前各自重新报告一次
//!   是否可以投屏：其间保持安静，至多 [`Hush::lingering`] 给出的时长；画面在此之内重新送达时不要求恢复，
//!   安静与恢复因此不在每一次更换接收的一方时各发生一次。到该时刻投屏仍未重新开始，或其间转入暂缓、
//!   按要求停止时，要求恢复。
//! - 重新开始的投屏已开始而画面尚未送达期间保持安静，直到它结束。
//!
//! 要求只在安静与否有变化时提出：一次安静恰好对应一次恢复。

use alloc::collections::VecDeque;
use core::convert::Infallible;
use core::time::Duration;

use box_model::status::EndReason;
use box_types::radio::{self, Radio};
use box_types::{Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

use crate::supervisor::{Command, Event, Phase, Status};

/// 接收的一方更换时保持安静的时长上限。
pub const LINGER: Duration = Duration::from_secs(5);

/// 射频安静与否。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Air {
    /// 没有安静。
    Open,
    /// 已要求安静。
    Quiet,
    /// 已要求安静，投屏已结束并即将重新开始：到该时刻投屏仍未重新开始即要求恢复。
    Lingering(Instant),
}

/// 决定射频何时安静的状态机。
pub struct Hush {
    outputs: VecDeque<OutputOf<Hush>>,
    air: Air,
    linger: Duration,
}

impl Default for Hush {
    fn default() -> Self {
        Hush::new()
    }
}

impl Hush {
    pub fn new() -> Self {
        Hush {
            outputs: VecDeque::new(),
            air: Air::Open,
            linger: LINGER,
        }
    }

    /// 接收的一方更换时保持安静至多 `linger`。
    pub fn lingering(mut self, linger: Duration) -> Self {
        self.linger = linger;
        self
    }

    /// 是否已要求安静而尚未要求恢复。
    pub fn quiet(&self) -> bool {
        self.air != Air::Open
    }

    fn ask(&mut self, request: radio::Request) {
        self.outputs
            .push_back(Output::Below(Either::Right(request)));
    }

    fn restore(&mut self) {
        self.air = Air::Open;
        self.ask(radio::Request::Restore);
    }

    /// 监督器上报了新的状态。
    fn observe(&mut self, now: Instant, status: &Status) {
        let projecting = status.phase == Phase::Projecting;
        match self.air {
            Air::Open if projecting && status.flowing => {
                self.air = Air::Quiet;
                self.ask(radio::Request::Quiet);
            }
            Air::Open => {}
            // 重新开始的投屏：画面送达之前保持安静，不再计时。
            Air::Quiet | Air::Lingering(_) if projecting => self.air = Air::Quiet,
            Air::Quiet if replacing(status) => self.air = Air::Lingering(now + self.linger),
            Air::Lingering(_) if replacing(status) => {}
            Air::Quiet | Air::Lingering(_) => self.restore(),
        }
    }
}

/// 该状态是否为：接收的一方被取代而结束，正等待重新开始。
fn replacing(status: &Status) -> bool {
    let superseded = matches!(status.ended, Some((EndReason::Superseded, _)));
    superseded && status.phase == Phase::Waiting
}

impl Machine for Hush {
    type Down = Both<Control<Command, Event>, Radio>;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(event)) => {
                if let Event::Status(status) = &event {
                    self.observe(now, status);
                }
                self.outputs.push_back(Output::Above(event));
            }
            Input::Above(command) => self.outputs.push_back(Output::Below(Either::Left(command))),
            Input::Tick => {
                if matches!(self.air, Air::Lingering(until) if until <= now) {
                    self.restore();
                }
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        match self.air {
            Air::Lingering(until) => Some(until),
            Air::Open | Air::Quiet => None,
        }
    }
}
