//! CarLife 接入、亿连接出：手机以 CarLife 接入转接盒，转接盒以亿连接入车机。
//!
//! 内容源是 CarLife 扮演车机的状态机，接收端是亿连扮演手机的状态机，二者经会话接在一起；
//! 会话与中间模型同其他组合所用的是同一份。下方自左至右依次是：朝手机的字节流、朝手机的数据报、
//! 朝车机的字节流。车机须经邀请才会接入时（[`inviting`]），其后还有邀请所用的字节流。
//!
//! 亿连的车机只接收它要求的码流尺寸：该尺寸作为显示区域的大小报告给手机，手机据此输出画面。
//!
//! 两侧各自的组装见 [`crate::carlife_host`] 与 [`crate::easyconn`]；朝车机的一侧之外另设浏览器接收端时，
//! 由 [`crate::browser::sharing`] 把两侧组装在一起。

use std::net::IpAddr;

use box_session::{assemble, Assembled};
use proto_easyconn::sink::{self, Sink};

use crate::carlife_host::{self, Private, Source};
use crate::easyconn::{invited, Invited};

/// CarLife 接入、亿连接出的转接盒。
pub type Converter = Assembled<Source, Sink>;

/// 组装一台 CarLife 接入、亿连接出的转接盒。
///
/// `carlife` 是对手机扮演车机时的设定，`private` 是内容加密所用的私钥（该设定要求内容加密时须给出），
/// `easyconn` 是对车机扮演手机时的设定。
pub fn converter(
    carlife: carlife_host::Settings,
    private: Option<Private>,
    easyconn: sink::Settings,
) -> Converter {
    assemble(Source::new(carlife, private), Sink::new(easyconn))
}

/// CarLife 接入、亿连接出，且车机须经邀请才会接入的转接盒。
pub type Inviting = Assembled<Source, Invited>;

/// 组装一台 CarLife 接入、亿连接出的转接盒，并邀请车机反向连接。
///
/// 前三项同 [`converter`]；`car` 是车机的地址，`package` 是邀请中报告的应用包名。
pub fn inviting(
    carlife: carlife_host::Settings,
    private: Option<Private>,
    easyconn: sink::Settings,
    car: IpAddr,
    package: &str,
) -> Inviting {
    assemble(
        Source::new(carlife, private),
        invited(car, package, easyconn),
    )
}
