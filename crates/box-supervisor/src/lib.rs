//! 监督：端点之上的编排。不含任何协议的名字。
//!
//! - [`Usher`]：把端点的去留转告给负责邀请对端的状态机。
//! - [`Together`]：两个接收端同时接收投屏，其中一方决定计划，另一方观看同一路画面。
//! - [`Supervisor`]：位于会话之上，自上电起决定何时投屏，并汇总转接盒此刻的状态。
//! - [`Hush`]：位于监督器之上，按它上报的状态决定共用射频的其他无线电何时安静。

#![no_std]

extern crate alloc;

pub mod hush;
pub mod supervisor;
pub mod together;
pub mod usher;

use box_model::endpoint::{SinkEnd, SourceEnd};
use box_session::Assembled;
use box_types::{Machine, Stack};

pub use hush::Hush;
pub use supervisor::{Policy, Supervisor};
pub use together::Together;
pub use usher::{Endpoint, Usher};

/// 组装在一起的内容源、接收端与会话，其上是监督器。它的下方是两个端点下方边界的合并，
/// 上方是监督器的命令与事件。
pub type Supervised<S, K> = Stack<Assembled<S, K>, Supervisor>;

/// 把监督器叠在组装好的内容源、接收端与会话之上。
pub fn supervise<S, K>(assembled: Assembled<S, K>, policy: Policy) -> Supervised<S, K>
where
    S: Machine<Up = SourceEnd>,
    K: Machine<Up = SinkEnd>,
{
    Stack::new(assembled, Supervisor::new(policy))
}
