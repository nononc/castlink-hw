//! Android Auto 接入、亿连接出：手机以 Android Auto 接入转接盒，转接盒以亿连接入车机。
//!
//! 内容源是 Android Auto 扮演车机的状态机，接收端是亿连扮演手机的状态机，二者经会话接在一起。
//! 下方自左至右依次是：朝手机的字节流、朝车机的字节流。车机须经邀请才会接入时（[`inviting`]），
//! 其后还有邀请所用的字节流。
//!
//! 亿连的车机只接收它要求的码流尺寸，Android Auto 的画面只有协议规定的几种大小：
//! 车机要求的尺寸不在其列时，两侧就画面无法达成一致，投屏无法开始。
//!
//! 两侧各自的组装见 [`crate::androidauto`] 与 [`crate::easyconn`]；朝车机的一侧之外另设浏览器接收端时，
//! 由 [`crate::browser::sharing`] 把两侧组装在一起。

use std::net::IpAddr;

use box_session::{assemble, Assembled};
use proto_easyconn::sink::{self, Sink};

use crate::androidauto::{self, Source};
use crate::easyconn::{invited, Invited};

/// Android Auto 接入、亿连接出的转接盒。
pub type Converter = Assembled<Source, Sink>;

/// 组装一台 Android Auto 接入、亿连接出的转接盒。
///
/// `androidauto` 是对手机扮演车机时的设定，`easyconn` 是对车机扮演手机时的设定。
pub fn converter(androidauto: androidauto::Settings, easyconn: sink::Settings) -> Converter {
    assemble(Source::new(androidauto), Sink::new(easyconn))
}

/// Android Auto 接入、亿连接出，且车机须经邀请才会接入的转接盒。
pub type Inviting = Assembled<Source, Invited>;

/// 组装一台 Android Auto 接入、亿连接出的转接盒，并邀请车机反向连接。
///
/// 前两项同 [`converter`]；`car` 是车机的地址，`package` 是邀请中报告的应用包名。
pub fn inviting(
    androidauto: androidauto::Settings,
    easyconn: sink::Settings,
    car: IpAddr,
    package: &str,
) -> Inviting {
    assemble(Source::new(androidauto), invited(car, package, easyconn))
}
