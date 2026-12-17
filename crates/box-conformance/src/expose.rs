use std::collections::VecDeque;
use std::convert::Infallible;
use std::marker::PhantomData;

use box_types::{
    Boundary, Control, Input, InputOf, Instant, Machine, NoticeOf, Output, OutputOf, RequestOf,
};

/// 把下方边界 `B` 的要求作为命令、报告作为事件，置于上方。
///
/// 把它叠在一个端点之上并加入仿真，用例即可用仿真的命令向端点下达要求，从仿真的事件中读取它的报告。
pub struct Expose<B: Boundary> {
    outputs: VecDeque<OutputOf<Expose<B>>>,
    boundary: PhantomData<fn(B)>,
}

impl<B: Boundary> Expose<B> {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<B: Boundary> Default for Expose<B> {
    fn default() -> Self {
        Expose {
            outputs: VecDeque::new(),
            boundary: PhantomData,
        }
    }
}

impl<B: Boundary> Machine for Expose<B> {
    type Down = B;
    type Up = Control<RequestOf<B>, NoticeOf<B>>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.outputs.push_back(Output::Above(notice)),
            Input::Above(request) => self.outputs.push_back(Output::Below(request)),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}
