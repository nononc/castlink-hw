//! CarPlay 接入、CarLife 接出：手机以 CarPlay 接入转接盒，转接盒以 CarLife 接入车机。
//!
//! 内容源是 CarPlay 扮演车机的状态机，接收端是 CarLife 扮演手机的状态机，二者经会话接在一起；
//! 会话与中间模型同 CarPlay 接入、亿连接出时所用的是同一份。
//! 下方自左至右依次是：朝手机的字节流、朝手机的数据报、配对记录的存放处、配件身份、朝车机的字节流。
//! 车机经 Wi‑Fi 接入时（[`wireless`]），其后还有寻找车机所用的数据报与邻居。
//!
//! 两侧各自的组装见 [`crate::carplay`] 与 [`crate::carlife`]；朝车机的一侧之外另设浏览器接收端时，
//! 由 [`crate::browser::sharing`] 把两侧组装在一起。

use std::net::IpAddr;

use box_session::{assemble, Assembled};
use proto_carplay::pairing::Phones;
use proto_carplay::receiver::{self, Receiver};

use crate::cable;
use crate::carlife::{self, Sink};

/// CarPlay 接入、CarLife 接出的转接盒。
pub type Converter = Assembled<Receiver, Sink>;

/// 组装一台 CarPlay 接入、CarLife 接出的转接盒。
///
/// `carplay` 是对手机扮演车机时的设定，`phones` 是已配对的手机，`carlife` 是对车机扮演手机时的设定。
pub fn converter(
    carplay: receiver::Settings,
    phones: Phones,
    carlife: carlife::Settings,
) -> Converter {
    assemble(Receiver::new(carplay, phones), Sink::new(carlife))
}

/// CarPlay 接入、CarLife 经 USB 线缆接出的转接盒。
pub type Wired = Assembled<Receiver, carlife::Wired>;

/// 组装一台 CarPlay 接入、CarLife 经 USB 线缆接出的转接盒。`key` 是生成设备的公钥所用的随机字节
/// （见 [`crate::cable::tethered`]），其余各项同 [`converter`]；下方朝车机的一处是 USB 功能。
pub fn wired(
    carplay: receiver::Settings,
    phones: Phones,
    key: [u8; cable::KEY],
    carlife: carlife::Settings,
) -> Wired {
    let source = Receiver::new(carplay, phones);
    assemble(source, carlife::wired(key, carlife))
}

/// CarPlay 接入、CarLife 经 Wi‑Fi 接出的转接盒：车机由转接盒发出的数据报找到转接盒。
pub type Wireless = Assembled<Receiver, carlife::Wireless>;

/// 组装一台 CarPlay 接入、CarLife 经 Wi‑Fi 接出的转接盒。前三项同 [`converter`]；`car` 是车机的地址，
/// 没有给出时在邻居中寻找车机。
pub fn wireless(
    carplay: receiver::Settings,
    phones: Phones,
    carlife: carlife::Settings,
    car: Option<IpAddr>,
) -> Wireless {
    assemble(
        Receiver::new(carplay, phones),
        carlife::wireless(car, carlife),
    )
}
