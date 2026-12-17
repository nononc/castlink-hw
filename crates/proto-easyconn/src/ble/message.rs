//! 协商热点时往来的报文。帧、分片与重组见 [`super::wire`]。
//!
//! 报文的内容是一个 JSON 对象，或为空。
//!
//! 读取车机的报文时从宽处理：多出的字段忽略，缺失的视为没有；数写成字符串、对象写成字符串均接受；布尔值不视为数。
//! 只有内容不是 JSON 对象时才视为无法解析。读取手机的报文时从严处理：字段不多不少，类型完全相符。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnBluetoothNet.swift` 写成，
//! 见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::net::Ipv4Addr;

use bytes::Bytes;
use serde_json::{Map, Value};

use super::wire::{decoded, Coding, Frame};

/// 手机自报身份；车机以同一个命令号应答它的编号与能力。
pub const CLIENT_INFO: u8 = 0x30;
/// 手机请求车机建网；车机以同一个命令号应答结果。
pub const BUILD_NET: u8 = 0x50;
/// 手机把自身的热点交给车机。
pub const ACCESS_POINT: u8 = 0x52;
/// 车机接入网络之后推送它自身的地址。
pub const CAR_ADDRESSES: u8 = 0x53;
/// 车机对 [`CLIENT_INFO`] 的另一种应答。内容不解析。
pub const ACKNOWLEDGED: u8 = 0x59;

/// 车机在能力位中用该位表示它支持建网。
pub const SUPPORTS_BUILD_NET: i64 = 0x02;

/// 车机对建网请求报告的状态。
pub mod status {
    /// 网络已经连通。
    pub const SUCCEEDED: i64 = 0;
    /// 车机已开启热点，要求手机连接。
    pub const NEEDS_PHONE_TO_JOIN: i64 = 1;
    /// 车机要求连接手机的热点。
    pub const USES_PHONE_ACCESS_POINT: i64 = 2;
    /// 身份的核对尚未完成。
    pub const AUTH_PENDING: i64 = -1;
    /// 身份的核对未通过。
    pub const AUTH_FAILED: i64 = -2;
}

/// 车机的热点是无线直连时 [`CarNetwork::mode`] 的取值。其他取值表示可按常规方式加入的热点。
pub const MODE_DIRECT: i64 = 8;

/// 热点的密码。调试输出中只给出长度。
#[derive(Clone, PartialEq, Eq)]
pub struct Password(pub String);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Password({} bytes)", self.0.len())
    }
}

/// 手机发给车机的报文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromPhone {
    /// 自报身份。
    ClientInfo {
        /// 手机的种类。车机据此决定由哪一方开启热点。
        phone_type: i64,
        phone_id: String,
    },
    /// 请求车机建网。内容为空。
    BuildNet,
    /// 车机要求连接手机的热点时，把热点交给它。
    AccessPoint(AccessPoint),
}

/// 手机的热点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPoint {
    pub ssid: String,
    pub password: Password,
    /// 加密方式，如 `WPA2`。
    pub auth: String,
    pub mac: Option<String>,
    pub ip: Option<String>,
}

/// 车机发给手机的报文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromCar {
    /// [`FromPhone::ClientInfo`] 的应答。
    CarInfo(CarInfo),
    /// [`FromPhone::ClientInfo`] 的另一种应答。
    Acknowledged,
    /// [`FromPhone::BuildNet`] 的应答。
    BuildNet(BuildNet),
    /// 车机接入网络之后它自身的地址。
    Addresses(Vec<CarAddress>),
    /// 其他命令号，或上述某个命令号而内容为空。
    Other { command: u8 },
}

/// 车机的编号与能力。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarInfo {
    pub identifier: Option<String>,
    /// 能力位，见 [`SUPPORTS_BUILD_NET`]。
    pub support_function: Option<i64>,
    pub sdk: Option<i64>,
}

impl CarInfo {
    /// 车机明确声明了它支持建网。没有能力位或无法读出数值时均不视为支持。
    pub fn supports_build_net(&self) -> bool {
        self.support_function.unwrap_or(0) & SUPPORTS_BUILD_NET != 0
    }
}

/// 车机对建网请求的应答。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildNet {
    /// 见 [`status`]。
    pub status: Option<i64>,
    pub phone_ap_frequency: Option<i64>,
    pub network: Option<CarNetwork>,
}

/// 车机的热点。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarNetwork {
    pub ssid: Option<String>,
    pub password: Option<Password>,
    pub auth: Option<String>,
    pub mac: Option<String>,
    pub name: Option<String>,
    /// 见 [`MODE_DIRECT`]。
    pub mode: Option<i64>,
}

/// 车机的一个地址。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarAddress {
    pub name: Option<String>,
    pub ip: Option<String>,
    pub mask: Option<String>,
}

impl CarAddress {
    /// `ip` 是点分十进制的 IPv4 地址时给出它。
    pub fn ipv4(&self) -> Option<Ipv4Addr> {
        self.ip.as_deref()?.parse().ok()
    }
}

/// 车机对建网请求的应答归结而成的几种结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// 尚无结果，稍后再次询问。
    Pending,
    /// 车机已开启热点，要求手机连接。开放热点的密码为空。
    Join { ssid: String, password: Password },
    /// 车机声明网络已经连通，未给出热点。
    AlreadyUp,
    /// 车机要求连接手机的热点。
    WantsAccessPoint,
    /// 车机提供的是无线直连，不是可按常规方式加入的热点。
    NotJoinable,
    /// 车机未放行。
    Refused,
    /// 车机要求手机连接，却未给出热点的名称。
    Incomplete,
}

impl BuildNet {
    /// 状态是未知的数值或没有状态时，只要给出了热点的名称就按「连接该热点」处理。
    pub fn answer(&self) -> Answer {
        match self.status {
            Some(status::AUTH_PENDING) => return Answer::Pending,
            Some(status::AUTH_FAILED) => return Answer::Refused,
            Some(status::USES_PHONE_ACCESS_POINT) => return Answer::WantsAccessPoint,
            _ => {}
        }
        let network = self.network.as_ref();
        let Some(ssid) = network
            .and_then(|network| network.ssid.as_ref())
            .filter(|ssid| !ssid.is_empty())
        else {
            return if self.status == Some(status::SUCCEEDED) {
                Answer::AlreadyUp
            } else {
                Answer::Incomplete
            };
        };
        if network.and_then(|network| network.mode) == Some(MODE_DIRECT) {
            return Answer::NotJoinable;
        }
        let password = network.and_then(|network| network.password.clone());
        Answer::Join {
            ssid: ssid.clone(),
            password: password.unwrap_or(Password(String::new())),
        }
    }
}

/// 内容不是一个 JSON 对象，或经过变换的内容无法逆变换。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

type Object = Map<String, Value>;

fn frame(command: u8, fields: Object) -> Frame {
    Frame {
        command,
        payload: Bytes::from(Value::Object(fields).to_string()),
    }
}

fn empty(command: u8) -> Frame {
    Frame {
        command,
        payload: Bytes::new(),
    }
}

/// 有值时才写入该项。
fn put(fields: &mut Object, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        fields.insert(key.to_string(), value.into());
    }
}

fn object(payload: &[u8]) -> Option<Object> {
    match serde_json::from_slice(payload) {
        Ok(Value::Object(fields)) => Some(fields),
        _ => None,
    }
}

/// 从宽读取一段文字：字符串原样保留；数按它在 JSON 中的写法保留。
fn text(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// 从宽读取一个整数：数与写成字符串的数均接受；带小数部分的数、超出范围的数与布尔值不接受。
fn integer(value: Option<Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64().or_else(|| whole(number.as_f64()?)),
        Value::String(text) => {
            let text = text.trim();
            text.parse().ok().or_else(|| whole(text.parse().ok()?))
        }
        _ => None,
    }
}

/// 没有小数部分的浮点数写成十进制时不带小数点，因此能读为整数的恰是其中可用 `i64` 表示的数。
fn whole(value: f64) -> Option<i64> {
    format!("{value}").parse().ok()
}

/// 从宽读取一个对象：对象原样保留；内容为一个对象的字符串同样接受。
fn dictionary(value: Option<Value>) -> Option<Object> {
    match value? {
        Value::Object(fields) => Some(fields),
        Value::String(text) => object(text.as_bytes()),
        _ => None,
    }
}

/// 从严读取一段文字。
fn string(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// 从严读取一段可选的文字：有该项而不是字符串时，外层的 `Option` 为 `None`。
fn optional(value: Option<Value>) -> Option<Option<String>> {
    match value {
        None => Some(None),
        present => string(present).map(Some),
    }
}

impl FromPhone {
    /// 该报文编成的帧。内容尚未经过 [`Coding`]。
    pub fn frame(&self) -> Frame {
        let mut fields = Object::new();
        let command = match self {
            FromPhone::BuildNet => return empty(BUILD_NET),
            FromPhone::ClientInfo {
                phone_type,
                phone_id,
            } => {
                put(&mut fields, "phoneType", Some(*phone_type));
                put(&mut fields, "phoneID", Some(phone_id.as_str()));
                CLIENT_INFO
            }
            FromPhone::AccessPoint(point) => {
                put(&mut fields, "ssid", Some(point.ssid.as_str()));
                put(&mut fields, "pwd", Some(point.password.0.as_str()));
                put(&mut fields, "auth", Some(point.auth.as_str()));
                put(&mut fields, "mac", point.mac.as_deref());
                put(&mut fields, "ip", point.ip.as_deref());
                ACCESS_POINT
            }
        };
        frame(command, fields)
    }

    /// 读取一帧由线上重组得到的、手机发送的报文。不是手机会发送的形式时返回 `None`。
    pub fn read(frame: Frame, coding: Coding) -> Option<FromPhone> {
        let frame = decoded(frame, coding)?;
        if frame.command == BUILD_NET {
            return frame.payload.is_empty().then_some(FromPhone::BuildNet);
        }
        let mut fields = object(&frame.payload)?;
        let mut take = |key: &str| fields.remove(key);
        let message = match frame.command {
            CLIENT_INFO => FromPhone::ClientInfo {
                phone_type: take("phoneType")?.as_i64()?,
                phone_id: string(take("phoneID"))?,
            },
            ACCESS_POINT => FromPhone::AccessPoint(AccessPoint {
                ssid: string(take("ssid"))?,
                password: Password(string(take("pwd"))?),
                auth: string(take("auth"))?,
                mac: optional(take("mac"))?,
                ip: optional(take("ip"))?,
            }),
            _ => return None,
        };
        fields.is_empty().then_some(message)
    }
}

impl FromCar {
    /// 该报文编成的帧。内容尚未经过 [`Coding`]。
    pub fn frame(&self) -> Frame {
        let mut fields = Object::new();
        let command = match self {
            FromCar::Acknowledged => return empty(ACKNOWLEDGED),
            FromCar::Other { command } => return empty(*command),
            FromCar::CarInfo(info) => {
                put(&mut fields, "uuid", info.identifier.as_deref());
                put(&mut fields, "supportFunction", info.support_function);
                put(&mut fields, "blesdk", info.sdk);
                CLIENT_INFO
            }
            FromCar::BuildNet(reply) => {
                put(&mut fields, "status", reply.status);
                put(&mut fields, "phoneApFrequency", reply.phone_ap_frequency);
                put(
                    &mut fields,
                    "carNetDeviceInfo",
                    reply.network.as_ref().map(|network| {
                        let mut fields = Object::new();
                        put(&mut fields, "ssid", network.ssid.as_deref());
                        let password = network.password.as_ref();
                        put(
                            &mut fields,
                            "pwd",
                            password.map(|password| password.0.as_str()),
                        );
                        put(&mut fields, "auth", network.auth.as_deref());
                        put(&mut fields, "mac", network.mac.as_deref());
                        put(&mut fields, "name", network.name.as_deref());
                        put(&mut fields, "mode", network.mode);
                        fields
                    }),
                );
                BUILD_NET
            }
            FromCar::Addresses(addresses) => {
                let data = addresses.iter().map(|address| {
                    let mut fields = Object::new();
                    put(&mut fields, "name", address.name.as_deref());
                    put(&mut fields, "ip", address.ip.as_deref());
                    put(&mut fields, "mask", address.mask.as_deref());
                    Value::Object(fields)
                });
                put(&mut fields, "data", Some(data.collect::<Vec<_>>()));
                CAR_ADDRESSES
            }
        };
        frame(command, fields)
    }

    /// 读取一帧由线上重组得到的、车机发送的报文。
    pub fn read(frame: Frame, coding: Coding) -> Result<FromCar, Unreadable> {
        if frame.command == ACKNOWLEDGED {
            return Ok(FromCar::Acknowledged);
        }
        let frame = decoded(frame, coding).ok_or(Unreadable)?;
        if frame.payload.is_empty() {
            return Ok(FromCar::Other {
                command: frame.command,
            });
        }
        let mut fields = object(&frame.payload).ok_or(Unreadable)?;
        let mut take = |key: &str| fields.remove(key);
        Ok(match frame.command {
            CLIENT_INFO => FromCar::CarInfo(CarInfo {
                identifier: text(take("uuid")),
                support_function: integer(take("supportFunction")),
                sdk: integer(take("blesdk")),
            }),
            BUILD_NET => FromCar::BuildNet(BuildNet {
                status: integer(take("status")),
                phone_ap_frequency: integer(take("phoneApFrequency")),
                network: dictionary(take("carNetDeviceInfo")).map(network),
            }),
            CAR_ADDRESSES => FromCar::Addresses(addresses(take("data"))),
            command => FromCar::Other { command },
        })
    }
}

fn network(mut fields: Object) -> CarNetwork {
    let mut take = |key: &str| fields.remove(key);
    CarNetwork {
        ssid: text(take("ssid")),
        password: text(take("pwd")).map(Password),
        auth: text(take("auth")),
        mac: text(take("mac")),
        name: text(take("name")),
        mode: integer(take("mode")),
    }
}

/// 地址表是一个数组，或单独的一个地址；其中不是对象的项予以跳过。
fn addresses(data: Option<Value>) -> Vec<CarAddress> {
    let items = match data {
        Some(Value::Array(items)) => items,
        Some(single) => vec![single],
        None => Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| dictionary(Some(item)))
        .map(|mut fields| {
            let mut take = |key: &str| fields.remove(key);
            CarAddress {
                name: text(take("name")),
                ip: text(take("ip")),
                mask: text(take("mask")),
            }
        })
        .collect()
}
