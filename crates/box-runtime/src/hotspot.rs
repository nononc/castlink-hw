//! 转接盒自身提供的热点：手机与车机加入同一个热点时，一路无线网络即可同时朝向两侧。
//!
//! 热点由操作系统提供；此处只是它的名称、密码、信道与转接盒在其上的地址。同一份内容经配件通道交给手机
//! （见 [`crate::carplay::invited`]），经低功耗蓝牙交给车机（见 [`crate::easyconn::negotiated`]），
//! 两侧得到的因此总是同一个热点。

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

use link_iap2::accessory::{Wifi, WifiError};
use proto_easyconn::ble::message::{AccessPoint, Password};

use crate::carplay::Wireless;

/// 交给车机的加密方式。热点须设有密码，加密方式因此是固定的。
const AUTH: &str = "WPA2";

/// 热点无法使用的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// 名称、密码或信道不符合要求。
    Malformed(WifiError),
    /// 没有密码。转接盒在该热点上等待手机与车机接入，热点须设有密码。
    Open,
}

impl fmt::Display for Unusable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unusable::Malformed(error) => error.fmt(formatter),
            Unusable::Open => formatter.write_str("热点须设有密码"),
        }
    }
}

/// 转接盒自身提供的热点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotspot {
    wifi: Wifi,
    ssid: String,
    password: String,
    address: Ipv4Addr,
}

impl Hotspot {
    /// `address` 是转接盒在该热点上的地址。名称、密码或信道不符合要求，或没有密码时返回原因。
    pub fn new(
        ssid: &str,
        password: &str,
        channel: u8,
        address: Ipv4Addr,
    ) -> Result<Hotspot, Unusable> {
        let wifi = Wifi::new(ssid, password, channel).map_err(Unusable::Malformed)?;
        if password.is_empty() {
            return Err(Unusable::Open);
        }
        Ok(Hotspot {
            wifi,
            ssid: ssid.to_string(),
            password: password.to_string(),
            address,
        })
    }

    /// 热点的名称。
    pub fn name(&self) -> &str {
        &self.ssid
    }

    /// 转接盒在该热点上的地址。
    pub fn address(&self) -> Ipv4Addr {
        self.address
    }

    /// 请求手机发起无线 CarPlay 时交给它的内容：先连接该热点，再连接转接盒在其上的地址。
    /// `channel` 是等待手机经配件通道接入的端口。
    pub fn for_phone(&self, channel: u16) -> Wireless {
        Wireless {
            channel,
            address: IpAddr::V4(self.address),
            hotspot: Some(self.wifi.clone()),
        }
    }

    /// 车机要连接手机的热点时交给它的内容。
    pub fn for_car(&self) -> AccessPoint {
        AccessPoint {
            ssid: self.ssid.clone(),
            password: Password(self.password.clone()),
            auth: AUTH.to_string(),
            mac: None,
            ip: Some(self.address.to_string()),
        }
    }
}
