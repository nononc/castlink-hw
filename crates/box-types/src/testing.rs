//! 本 crate 的用例共用的状态机与工具。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::time::Duration;

use bytes::Bytes;

use crate::machine::{
    Boundary, Control, Input, InputOf, Job, LaneOf, Machine, Never, Output, OutputOf, Supply, Top,
};
use crate::segments::Segments;
use crate::strict::Strict;
use crate::time::Instant;

/// 用例自定的一道边界，与字节流无关：要求与报告都是一个数，通道以一个字节编号。
pub(crate) enum Wire {}

impl Boundary for Wire {
    type Request = u32;
    type Notice = u32;
    type Lane = u8;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Square(pub(crate) u32);

impl Job for Square {
    type Done = u32;

    fn run(self) -> u32 {
        self.0 * self.0
    }
}

pub(crate) fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 位于中间的一层。要求下传时加上 `offset`，报告原样上传；发送时在上层的数据之前加一个字节的头。
/// 收到要求 `0` 时交出一项计算，结果作为报告上传。
pub(crate) struct Relay {
    offset: u32,
    header: u8,
    outputs: VecDeque<Output<Wire, Wire, Square>>,
    wake: Option<Instant>,
    pub(crate) ticks: Vec<Instant>,
    broken: Option<&'static str>,
}

impl Relay {
    pub(crate) fn new(offset: u32, header: u8) -> Self {
        Relay {
            offset,
            header,
            outputs: VecDeque::new(),
            wake: None,
            ticks: Vec::new(),
            broken: None,
        }
    }

    pub(crate) fn waking_at(mut self, at: Instant) -> Self {
        self.wake = Some(at);
        self
    }

    /// 让内部的条件从一开始就不成立，`check` 返回 `reason`。
    pub(crate) fn broken(mut self, reason: &'static str) -> Self {
        self.broken = Some(reason);
        self
    }
}

impl Machine for Relay {
    type Down = Wire;
    type Up = Wire;
    type Job = Square;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.outputs.push_back(Output::Above(notice)),
            Input::Above(0) => self.outputs.push_back(Output::Job(Square(self.offset))),
            Input::Above(request) => self.outputs.push_back(Output::Below(request + self.offset)),
            Input::Done(square) => self.outputs.push_back(Output::Above(square)),
            Input::Tick => {
                self.wake = None;
                self.ticks.push(now);
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: u8,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<u8>,
    ) {
        if budget < 2 {
            return;
        }
        let mark = out.count();
        let before = out.bytes();
        above.pull(lane, budget - 1, out);
        if out.bytes() > before {
            out.insert(mark, Bytes::copy_from_slice(&[self.header]));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.wake
    }

    fn check(&self) -> Result<(), String> {
        self.broken
            .map_or(Ok(()), |reason| Err(String::from(reason)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AppCommand {
    /// 向下提出一项要求。
    Ask(u32),
    /// 先上报一个事件，再向下提出要求，再上报一个事件。
    AskBetweenEvents(u32),
    /// 交出一项计算。
    Compute(u32),
    /// 把一段待发送的数据加入队列。
    Queue(&'static [u8]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AppEvent {
    Heard(u32),
    Computed(u32),
    Before,
    After,
    Woken,
}

/// 最上方的一层。
#[derive(Default)]
pub(crate) struct App {
    outputs: VecDeque<Output<Wire, Control<AppCommand, AppEvent>, Square>>,
    pending: VecDeque<Bytes>,
    wake: Option<Instant>,
    broken: Option<&'static str>,
}

impl App {
    pub(crate) fn waking_at(mut self, at: Instant) -> Self {
        self.wake = Some(at);
        self
    }

    /// 让内部的条件从一开始就不成立，`check` 返回 `reason`。
    pub(crate) fn broken(mut self, reason: &'static str) -> Self {
        self.broken = Some(reason);
        self
    }
}

impl Machine for App {
    type Down = Wire;
    type Up = Control<AppCommand, AppEvent>;
    type Job = Square;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self
                .outputs
                .push_back(Output::Above(AppEvent::Heard(notice))),
            Input::Above(AppCommand::Ask(request)) => {
                self.outputs.push_back(Output::Below(request));
            }
            Input::Above(AppCommand::AskBetweenEvents(request)) => {
                self.outputs.push_back(Output::Above(AppEvent::Before));
                self.outputs.push_back(Output::Below(request));
                self.outputs.push_back(Output::Above(AppEvent::After));
            }
            Input::Above(AppCommand::Compute(value)) => {
                self.outputs.push_back(Output::Job(Square(value)));
            }
            Input::Above(AppCommand::Queue(bytes)) => {
                self.pending.push_back(Bytes::from_static(bytes));
            }
            Input::Done(square) => self
                .outputs
                .push_back(Output::Above(AppEvent::Computed(square))),
            Input::Tick => {
                self.wake = None;
                self.outputs.push_back(Output::Above(AppEvent::Woken));
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _lane: u8,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        match self.pending.front_mut() {
            None => {}
            Some(front) if front.len() > budget => out.push(front.split_to(budget)),
            Some(_) => {
                if let Some(whole) = self.pending.pop_front() {
                    out.push(whole);
                }
            }
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.wake
    }

    fn check(&self) -> Result<(), String> {
        self.broken
            .map_or(Ok(()), |reason| Err(String::from(reason)))
    }
}

/// 取尽动作，以 `Debug` 输出记录。
pub(crate) fn drain<M>(machine: &mut M, now: Instant) -> Vec<String>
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

pub(crate) fn pull<M>(
    machine: &mut M,
    now: Instant,
    lane: LaneOf<M::Down>,
    budget: usize,
) -> Vec<u8>
where
    M: Machine,
    LaneOf<M::Up>: Never,
{
    let mut out = Segments::new();
    machine.poll_transmit(now, lane, budget, &mut out, &mut Top);
    assert!(out.bytes() <= budget);
    out.parts()
        .iter()
        .flat_map(|part| part.iter().copied())
        .collect()
}

pub(crate) fn strict<M: Machine>(machine: M) -> Strict<M> {
    Strict::new(machine)
}
