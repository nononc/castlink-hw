//! 配件一侧发送的内容：消息号、建链时自报的参数、识别报文、请求手机发起无线 CarPlay 的报文。

use alloc::format;
use alloc::string::String;
use alloc::vec;
use core::fmt;

use crate::control::{self, Message, Param};

/// 手机请求配件的证书；配件给出证书。
pub const REQUEST_CERTIFICATE: u16 = 0xAA00;
pub const CERTIFICATE: u16 = 0xAA01;
/// 手机给出一段挑战；配件给出签名。
pub const REQUEST_CHALLENGE: u16 = 0xAA02;
pub const CHALLENGE_RESPONSE: u16 = 0xAA03;
pub const AUTHENTICATION_FAILED: u16 = 0xAA04;
pub const AUTHENTICATION_SUCCEEDED: u16 = 0xAA05;

/// 手机要求配件提供识别信息；配件发送识别报文；手机接受或拒绝。
pub const START_IDENTIFICATION: u16 = 0x1D00;
pub const IDENTIFICATION: u16 = 0x1D01;
pub const IDENTIFICATION_ACCEPTED: u16 = 0x1D02;
pub const IDENTIFICATION_REJECTED: u16 = 0x1D03;

/// 手机告知无线 CarPlay 可用；配件请求手机发起。
pub const CARPLAY_AVAILABLE: u16 = 0x4300;
pub const START_CARPLAY_SESSION: u16 = 0x4301;

/// 建链时配件自报的参数：版本 1，窗口 5，最大包长 2048，重传时限 2000 毫秒，累计确认时限 250 毫秒，
/// 重传与累计确认各至多 3 次，一个控制会话（编号 1）。
pub const LINK_PARAMETERS: [u8; 13] = [1, 5, 8, 0, 7, 0xD0, 0, 0xFA, 3, 3, 1, 0, 1];

/// 配件的硬件地址，六个字节。
pub type DeviceId = [u8; 6];

/// 硬件地址的文字形式：大写十六进制，以冒号分隔。
fn written(id: DeviceId) -> String {
    let [a, b, c, d, e, f] = id;
    format!("{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}")
}

/// 识别报文：配件的名称与型号等，以及它具备的三种传输部件（USB 主机、蓝牙、无线 CarPlay）。
pub fn identification(name: &str, id: DeviceId) -> Result<Message, control::Error> {
    let component = |number: u8, label: &str, rest: &[Param]| {
        let mut children = vec![Param::new(0, &[0, number]), Param::text(1, label)];
        children.extend_from_slice(rest);
        children
    };
    let usb = component(
        1,
        "USBHost",
        &[Param::new(2, &[]), Param::new(3, &[1]), Param::new(4, &[])],
    );
    let bluetooth = component(2, "Bluetooth", &[Param::new(2, &[]), Param::new(3, &id)]);
    let wireless = component(3, "WiFiCarPlay", &[Param::new(2, &[]), Param::new(4, &[])]);
    Ok(Message::new(
        IDENTIFICATION,
        vec![
            Param::text(0, name),
            Param::text(1, "CP-Receiver-1"),
            Param::text(2, "OEM"),
            Param::text(3, "SN000001"),
            Param::text(4, "1.0.0"),
            Param::text(5, "1.0.0"),
            Param::new(6, &START_CARPLAY_SESSION.to_be_bytes()),
            Param::new(7, &CARPLAY_AVAILABLE.to_be_bytes()),
            Param::new(8, &[0]),
            Param::new(9, &[0, 0]),
            Param::text(12, "en"),
            Param::text(13, "en"),
            Param::group(16, &usb)?,
            Param::group(17, &bluetooth)?,
            Param::group(24, &wireless)?,
        ],
    ))
}

/// 交给手机的热点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wifi {
    ssid: String,
    password: String,
    channel: u8,
}

/// 热点的名称、密码或信道不符合要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiError {
    /// 名称须为 1 到 32 个字节，不含零。
    Ssid,
    /// 密码须为空，或为 8 到 63 个字节且不含零。
    Password,
    /// 信道不超过 196。
    Channel,
}

impl fmt::Display for WifiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            WifiError::Ssid => "热点的名称须为 1 到 32 个字节且不含零",
            WifiError::Password => "热点的密码须为空，或为 8 到 63 个字节且不含零",
            WifiError::Channel => "热点的信道不超过 196",
        })
    }
}

impl core::error::Error for WifiError {}

impl Wifi {
    pub fn new(ssid: &str, password: &str, channel: u8) -> Result<Self, WifiError> {
        if !(1..=32).contains(&ssid.len()) || ssid.contains('\0') {
            return Err(WifiError::Ssid);
        }
        let open = password.is_empty();
        if !open && (!(8..=63).contains(&password.len()) || password.contains('\0')) {
            return Err(WifiError::Password);
        }
        if channel > 196 {
            return Err(WifiError::Channel);
        }
        Ok(Wifi {
            ssid: String::from(ssid),
            password: String::from(password),
            channel,
        })
    }
}

/// 请求手机发起无线 CarPlay 的报文：配件的地址与端口、硬件地址；`wifi` 是要求手机先连接的热点，手机已在同一网络时为 `None`。
pub fn start_session(
    address: &str,
    port: u16,
    id: DeviceId,
    wifi: Option<&Wifi>,
) -> Result<Message, control::Error> {
    let mut params = vec![Param::group(0, &[Param::text(0, address)])?];
    if let Some(wifi) = wifi {
        let security = if wifi.password.is_empty() { 0 } else { 2 };
        params.push(Param::group(
            1,
            &[
                Param::text(0, &wifi.ssid),
                Param::text(1, &wifi.password),
                Param::new(2, &[wifi.channel]),
                Param::text(3, address),
                Param::new(4, &[security]),
            ],
        )?);
    }
    let [high, low] = port.to_be_bytes();
    params.extend([
        Param::new(2, &[0, 0, high, low]),
        Param::text(3, &written(id)),
        Param::text(4, ""),
        Param::text(5, "509.11"),
    ]);
    Ok(Message::new(START_CARPLAY_SESSION, params))
}
