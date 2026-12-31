//! 配对：转接盒在一段时间内可以被附近的设备发现，并与之配对。
//!
//! 提供配对的一层（例如蓝牙）在下，使用它的一层在上。配对窗口由上层开启与关闭，何时关闭由上层决定；
//! 窗口关闭期间，下层不被发现，也不接受新的配对。此前配对过的设备不受窗口影响。
//!
//! 下层报告自身是否可用（[`Notice::Usable`]）。设备不具备相应的硬件时没有任何报告：
//! 上层在得知可用之前按不可用处理。
//!
//! 下层得知有多少台设备与本机保持配对时，在报告可用之前报告该台数（[`Notice::Bonds`]）：
//! 上层可以据此决定是否自行开启配对窗口。无从得知的下层不报告。

use alloc::string::String;
use core::convert::Infallible;

use crate::machine::Boundary;

/// 配对的边界。没有可拉取的通道。
pub enum Bonding {}

impl Boundary for Bonding {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 向提供配对的一层提出的要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// 开启配对窗口：此后可以被附近的设备发现，并接受它们提出的配对。
    Open,
    /// 关闭配对窗口。
    Close,
}

/// 提供配对的一层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 配对所用的硬件是否可用。变为不可用时，配对窗口随之关闭。
    Usable(bool),
    /// 此刻与本机保持配对的设备的台数。先于随后的 [`Notice::Usable`]`(true)` 报告。
    Bonds(usize),
    /// 与一台设备完成了配对，`name` 是它报告的名称。
    Bonded { name: String },
}
