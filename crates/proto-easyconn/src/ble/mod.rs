//! 经低功耗蓝牙向车机协商热点。
//!
//! - [`wire`]：线上的格式：所用的特征、帧、内容的变换、分片与重组。
//! - [`message`]：往来的报文。
//! - [`negotiator`]：向车机请求热点的状态机，由转接盒使用。
//! - [`car`]：虚拟车机，供仿真与用例使用。

pub mod car;
pub mod message;
pub mod negotiator;
pub mod wire;
