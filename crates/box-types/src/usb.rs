//! USB 设备一侧看到的一个功能：主机配置它之后，有输入与输出两个管道。

use bytes::BytesMut;

use crate::machine::Boundary;

/// 一个 USB 功能的边界。下层是 USB 设备控制器，上层是在两个管道上收发数据的链路。
///
/// 发往主机的数据由下层拉取（通道为 [`ToHost`]）。每次拉取到的数据作为一次传输发出，传输以短包结束：
/// 长度恰为包长的整数倍时，由下层补发一个空包。
pub enum Function {}

impl Boundary for Function {
    type Request = Request;
    type Notice = Notice;
    type Lane = ToHost;
}

/// 一次传输至多的字节数，也是下层每次读取主机的数据所用的缓冲区的长度。
///
/// 部分设备控制器把较长的读取拆成几段，主机的传输以短包结束在第一段时读取并不完成；
/// 该长度之内的读取在这些控制器上只占一段。
pub const MAX_TRANSFER: usize = 16384;

/// 功能向主机呈现的接口：主机据此识别在两个管道上往来的链路。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    /// 接口的类、子类与协议的编号。
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    /// 接口的名称，不含编码为零的字符。
    pub name: &'static str,
}

/// 上层向下层提出的要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// 从总线上断开后重新连接。主机把设备视为刚接入的设备，此前的往来全部作废；
    /// 下层随后依次报告 [`Notice::Disabled`] 与 [`Notice::Enabled`]。
    Reconnect,
}

/// 发往主机的管道。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToHost;

/// 下层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 主机配置了该功能，两个管道已可使用。
    Enabled,
    /// 管道不可用：主机取消了配置、复位了总线，或线缆被拔出。此前的往来全部作废。
    Disabled,
    /// 主机发来的一段字节，按到达的先后。主机的一次传输可能分成几段交付。
    Received(BytesMut),
}
