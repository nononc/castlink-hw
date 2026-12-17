//! 在网络上找到车机：车机的无线服务就绪之后，在所处的网络上公布一项服务，其中给出它等待邀请的端口。
//!
//! 查找由查找服务的边界（`box_types::lookup`）提供；此处只说明查找的类型，以及如何由找到的实例得出
//! 邀请车机时连接的地址与端口。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnDiscovery.swift` 写成，
//! 见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use core::net::{IpAddr, SocketAddr};

use box_types::lookup::Instance;

use crate::invite;

/// 车机公布的服务的类型。
pub const SERVICE: &str = "_EasyConn._tcp";
/// 附加说明中给出邀请端口的一项。
pub const PORT_NOTE: &str = "port";

/// 由车机公布的服务实例得出邀请它时连接的地址与端口。
///
/// 端口取附加说明中的 [`PORT_NOTE`]；没有该项、或该项不是 1 到 65535 的十进制数时取服务的端口；
/// 服务的端口为零时取 [`invite::PORT`]。
pub fn invited_at(instance: &Instance) -> SocketAddr {
    let noted = |(key, _): &&(String, String)| key.eq_ignore_ascii_case(PORT_NOTE);
    let noted = instance.txt.iter().find(noted);
    let noted = noted.and_then(|(_, value)| value.parse::<u16>().ok());
    let ports = [noted.unwrap_or(0), instance.port, invite::PORT];
    let port = ports.into_iter().find(|port| *port != 0);
    SocketAddr::new(IpAddr::V4(instance.address), port.unwrap_or(invite::PORT))
}
