//! 邻居：与转接盒处于同一网络、近期与它通信过的各台主机。
//!
//! 由下层提供，例如读取操作系统的邻居表。需要逐台试探网络上的主机的状态机经该边界询问此刻有哪些邻居。
//! 列出的只是近期通信过的地址：其中的主机可能已经离开网络，尚未与转接盒通信过的主机不在其中。

use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;

use crate::machine::Boundary;

/// 邻居的边界。没有可拉取的通道。
pub enum Neighbours {}

impl Boundary for Neighbours {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 向提供邻居的一层提出的要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// 列出此刻已知的邻居。结果以 [`Notice::Listed`] 返回。
    List,
}

/// 提供邻居的一层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 此刻已知的各个邻居的地址。个数没有上限，使用者自行取舍。
    Listed(Vec<Ipv4Addr>),
}
