//! 合并：同一道边界有两个提供者时，把二者合为一个。

use alloc::collections::VecDeque;
use core::convert::Infallible;

use crate::machine::{Both, Boundary, Either, Input, InputOf, Machine, Output, OutputOf};
use crate::time::Instant;

/// 把同一道边界的两个提供者合为一个：下方左右各是一道边界 `B`，上方是一道。
/// 上层的每一项要求同时下达给两侧，先左后右；两侧的报告原样上传。
///
/// 只适用于没有可拉取的通道的边界。例如查找服务的边界：一侧在多播 DNS 上查找，另一侧以其他途径查找，
/// 使用者得知的是二者找到的全部实例。
pub struct Merged<B: Boundary> {
    outputs: VecDeque<Output<Both<B, B>, B, Infallible>>,
}

impl<B: Boundary> Merged<B> {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<B: Boundary> Default for Merged<B> {
    fn default() -> Self {
        Merged {
            outputs: VecDeque::new(),
        }
    }
}

impl<B> Machine for Merged<B>
where
    B: Boundary<Lane = Infallible>,
    B::Request: Clone,
{
    type Down = Both<B, B>;
    type Up = B;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice) | Either::Right(notice)) => {
                self.outputs.push_back(Output::Above(notice));
            }
            Input::Above(request) => {
                let left = Output::Below(Either::Left(request.clone()));
                self.outputs
                    .extend([left, Output::Below(Either::Right(request))]);
            }
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}
