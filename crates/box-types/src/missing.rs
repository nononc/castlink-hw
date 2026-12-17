//! 缺席的一层：设备不具备某种硬件时，代替使用该硬件的一层。

use core::convert::Infallible;
use core::marker::PhantomData;

use crate::machine::{Boundary, InputOf, Machine, Nothing, OutputOf};
use crate::time::Instant;

/// 缺席的一层：上方是边界 `B`，下方没有边界。要求一概不执行，也从不报告。
///
/// 设备不具备某种硬件时，以它代替使用该硬件的一层：其上的状态机无需改变，只是该硬件上的事不会发生。
pub struct Missing<B: Boundary>(PhantomData<fn() -> B>);

impl<B: Boundary> Missing<B> {
    pub fn new() -> Self {
        Missing(PhantomData)
    }
}

impl<B: Boundary> Default for Missing<B> {
    fn default() -> Self {
        Missing::new()
    }
}

impl<B: Boundary> Machine for Missing<B> {
    type Down = Nothing;
    type Up = B;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, _input: InputOf<Self>) {}

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        None
    }
}
