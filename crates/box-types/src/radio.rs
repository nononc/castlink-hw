//! 射频：投屏所用的无线网络与其他无线电共用一颗射频时，其他无线电可以在一段时间内少占用它。
//!
//! 管理其他无线电的一层在下，决定何时安静的一层在上。上层只表达进入安静与恢复，
//! 不得知下层是哪一种无线电，也不得知安静具体由哪些动作构成：由下层按它所管理的无线电决定。
//!
//! 两项要求各自可以重复提出：已经安静时再次要求安静、没有安静时要求恢复，下层均不作处理。
//! 下层没有报告。它无法执行时（例如设备不具备相应的硬件，或没有所需的权限）不作处理，
//! 上层的行为不因此改变。

use core::convert::Infallible;

use crate::machine::Boundary;

/// 射频的边界。没有报告，没有可拉取的通道。
pub enum Radio {}

impl Boundary for Radio {
    type Request = Request;
    type Notice = Infallible;
    type Lane = Infallible;
}

/// 向管理其他无线电的一层提出的要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// 进入安静：此后其他无线电尽量少占用射频，直到要求恢复。
    Quiet,
    /// 恢复：其他无线电回到进入安静之前的状态。
    Restore,
}
