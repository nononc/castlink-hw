//! 无线网络的客户端一侧：加入由对方提供的热点。
//!
//! 加入热点、取得地址由下层完成（操作系统的无线网络服务）；需要网络的状态机经该边界提出要求，得知结果。
//! 同一时刻至多加入一个热点。

use alloc::string::String;
use core::convert::Infallible;
use core::fmt;
use core::net::Ipv4Addr;

use crate::machine::Boundary;

/// 无线网络客户端的边界。没有可拉取的通道。
pub enum Station {}

impl Boundary for Station {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 向提供无线网络的一层提出的要求。
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    /// 加入名为 `ssid` 的热点；开放的热点没有密码。此前加入的或正在加入的热点先行放弃，其结果不再报告。
    /// 结果以 [`Notice::Joined`] 或 [`Notice::Failed`] 报告。
    Join {
        ssid: String,
        password: Option<String>,
    },
    /// 离开已加入的热点，或放弃正在加入的热点。此后不再有它的报告。
    Leave,
}

/// 调试输出中不给出热点的名称与密码，只说明有无密码。
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Request::Join { password, .. } => {
                let secured = if password.is_some() {
                    "secured"
                } else {
                    "open"
                };
                write!(f, "Join({secured})")
            }
            Request::Leave => f.write_str("Leave"),
        }
    }
}

/// 提供无线网络的一层报告的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 已加入热点并取得地址。`gateway` 是该网络的网关，提供热点的设备通常即在该地址上；未能得知时为 `None`。
    Joined { gateway: Option<Ipv4Addr> },
    /// 未能加入：没有该热点，密码不符，或未能取得地址。
    Failed,
    /// 已加入的热点不再可用。
    Lost,
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::ToString;

    use super::*;

    #[test]
    fn neither_the_name_nor_the_password_of_a_hotspot_shows_in_debug_output() {
        let secured = Request::Join {
            ssid: "CarAP-1234".to_string(),
            password: Some("car-secret-1".to_string()),
        };
        let open = Request::Join {
            ssid: "CarAP-1234".to_string(),
            password: None,
        };

        assert_eq!(format!("{secured:?}"), "Join(secured)");
        assert_eq!(format!("{open:?}"), "Join(open)");
        assert_eq!(format!("{:?}", Request::Leave), "Leave");
    }
}
