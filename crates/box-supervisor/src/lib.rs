//! 监督：端点之上的编排。不含任何协议的名字。
//!
//! - [`Usher`]：把端点的去留转告给负责邀请对端的状态机。
//! - [`Alternate`]：两个接收端之中，由先有对端的一方接收投屏。
//! - [`Supervisor`]：位于会话之上，自上电起决定何时投屏，并汇总转接盒此刻的状态。

#![no_std]

extern crate alloc;

pub mod alternate;
pub mod supervisor;
pub mod usher;

use box_model::endpoint::{SinkEnd, SourceEnd};
use box_session::Assembled;
use box_types::{Machine, Stack};

pub use alternate::Alternate;
pub use supervisor::{Policy, Supervisor};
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
