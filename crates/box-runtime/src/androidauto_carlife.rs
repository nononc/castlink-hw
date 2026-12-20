//! Android Auto 接入、CarLife 接出：手机以 Android Auto 接入转接盒，转接盒以 CarLife 接入车机。
//!
//! 内容源是 Android Auto 扮演车机的状态机，接收端是 CarLife 扮演手机的状态机，二者经会话接在一起；
//! 会话与中间模型同其他组合所用的是同一份。下方自左至右依次是：朝手机的字节流、朝车机的字节流。
//! 车机经 Wi‑Fi 接入时（[`wireless`]），其后还有寻找车机所用的数据报与邻居。
//!
//! 两侧各自的组装见 [`crate::androidauto`] 与 [`crate::carlife`]；朝车机的一侧之外另设浏览器接收端时，
//! 由 [`crate::browser::sharing`] 把两侧组装在一起。

use std::net::IpAddr;

use box_session::{assemble, Assembled};

use crate::androidauto::{self, Source};
use crate::carlife::{self, Sink};

/// Android Auto 接入、CarLife 接出的转接盒。
pub type Converter = Assembled<Source, Sink>;

/// 组装一台 Android Auto 接入、CarLife 接出的转接盒。
///
/// `androidauto` 是对手机扮演车机时的设定，`carlife` 是对车机扮演手机时的设定。
pub fn converter(androidauto: androidauto::Settings, carlife: carlife::Settings) -> Converter {
    assemble(Source::new(androidauto), Sink::new(carlife))
}

/// Android Auto 接入、CarLife 经 Wi‑Fi 接出的转接盒：车机由转接盒发出的数据报找到转接盒。
pub type Wireless = Assembled<Source, carlife::Wireless>;

/// 组装一台 Android Auto 接入、CarLife 经 Wi‑Fi 接出的转接盒。前两项同 [`converter`]；`car` 是车机的地址，
/// 没有给出时在邻居中寻找车机。
pub fn wireless(
    androidauto: androidauto::Settings,
    carlife: carlife::Settings,
    car: Option<IpAddr>,
) -> Wireless {
    assemble(Source::new(androidauto), carlife::wireless(car, carlife))
}
