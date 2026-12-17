//! 回放接入、亿连接出：以一段事先编码的码流为内容，邀请车机反向连接并投屏。用于不需要手机的联调。
//!
//! 内容源是回放内容源，接收端是经邀请接入的亿连车机（见 [`crate::easyconn`]）。下方自左至右依次是：
//! 不存在的边界（回放内容源不需要下层）、接收端的字节流、邀请所用的字节流。

use std::net::IpAddr;

use box_session::{assemble, Assembled};
use proto_easyconn::sink;

use crate::easyconn::{invited, Invited};
use crate::replay::{Clip, Replay};

/// 回放接入、亿连接出的转接盒。
pub type Player = Assembled<Replay, Invited>;

/// 组装一台回放接入、亿连接出的转接盒。
///
/// `clip` 是回放的码流，`car` 是车机的地址，`package` 是邀请中报告的应用包名。对车机扮演手机时采用默认的设定。
pub fn player(clip: Clip, car: IpAddr, package: &str) -> Player {
    let facing = invited(car, package, sink::Settings::default());
    assemble(Replay::new(clip), facing)
}
