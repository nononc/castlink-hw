//! 数据报：逐包收发。包的边界保持不变，但包可能丢失、重复，到达的先后可能与发出的先后不同。
//!
//! 数据报可以发往多播组：加入了该组的各个端口（[`Request::Join`]）各收到一份，其中包括发出它的端口自身。
//!
//! 同一台设备上并排的几个使用者可以各自绑定同一个本地端口：到达该端口的每一个数据报，它们各得一份；
//! 各自只能从自身绑定的端口发出。多播组按端口加入：其中一个使用者加入之后，绑定该端口的各个使用者均收到
//! 发往该组的数据报。在同一个端口上公布服务与查找服务的两台状态机即是如此。

use core::convert::Infallible;
use core::net::{IpAddr, SocketAddr};

use bytes::{Bytes, BytesMut};

use crate::machine::Boundary;

/// 数据报的边界。下层提供收发，上层使用；没有可拉取的通道：
/// 数据报不排队等待发出，无法发出时丢弃，与途中丢失相同。
pub enum Datagrams {}

impl Boundary for Datagrams {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 一个数据报的载荷的字节数上限。
pub const MAX_PAYLOAD: usize = 65_507;

/// 使用数据报的一层向提供数据报的一层提出的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// 开始在本地端口上收发数据报。同一个使用者不重复绑定同一个端口。
    Bind { port: u16 },
    /// 停止在本地端口上收发：此后到达该端口的数据报不再交给该使用者。
    /// 该端口不再有任何使用者绑定时，它加入的多播组一并退出。
    Unbind { port: u16 },
    /// 在已绑定的本地端口 `port` 上加入多播组 `group`：此后发往该组、该端口的数据报同样在该端口上到达，
    /// 其中包括本端口自身发往该组的数据报。
    Join { port: u16, group: IpAddr },
    /// 从已绑定的本地端口 `port` 向 `to` 发出一个数据报，载荷不超过 [`MAX_PAYLOAD`]。
    Send {
        port: u16,
        to: SocketAddr,
        payload: Bytes,
    },
}

/// 提供数据报的一层向使用数据报的一层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 已绑定的本地端口 `port` 上到达一个来自 `from` 的数据报。缓冲区的所有权移交给上层。
    Received {
        port: u16,
        from: SocketAddr,
        payload: BytesMut,
    },
}
