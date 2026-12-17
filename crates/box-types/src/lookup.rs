//! 按类型查找网络上的服务：使用者给出服务的类型，提供查找的一层报告该类型的各个实例及其变化。
//!
//! 查找由下层完成（例如多播 DNS 上查找的状态机）；需要在网络上找到对端的状态机经该边界提出要求，得知结果。
//! 同一时刻只查找一种类型。

use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;

use crate::machine::Boundary;

/// 查找服务的边界。没有可拉取的通道。
pub enum Lookup {}

impl Boundary for Lookup {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 向提供查找的一层提出的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// 查找该类型的服务的各个实例，类型形如 `_airplay._tcp`。此前查找的类型与此前得知的实例一并作废：
    /// 仍在网络上的实例此后重新报告。
    Seek { kind: String },
}

/// 网络上的一个服务实例。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    /// 实例的名称。
    pub name: String,
    /// 提供该服务的主机的名称。
    pub host: String,
    /// 该主机的地址。
    pub address: Ipv4Addr,
    /// 提供该服务的端口。
    pub port: u16,
    /// 各项附加说明：键与值。没有等号的一项只有键。
    pub txt: Vec<(String, String)>,
}

/// 提供查找的一层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 找到一个实例；已报告的实例的内容有变化时再次报告。
    Found(Instance),
    /// 该名称的实例已被撤回。
    Lost { name: String },
}
