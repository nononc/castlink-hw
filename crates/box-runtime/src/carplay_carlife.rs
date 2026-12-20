//! CarPlay 接入、CarLife 接出：手机以 CarPlay 接入转接盒，转接盒以 CarLife 接入车机。
//!
//! 内容源是 CarPlay 扮演车机的状态机，接收端是 CarLife 扮演手机的状态机，二者经会话接在一起；
//! 会话与中间模型同 CarPlay 接入、亿连接出时所用的是同一份。
//! 下方自左至右依次是：朝手机的字节流、朝手机的数据报、配对记录的存放处、配件身份、朝车机的字节流。
//! 车机经 Wi‑Fi 接入时（[`wireless`]），其后还有寻找车机所用的数据报与邻居。
//!
//! 两侧各自的组装见 [`crate::carplay`] 与 [`crate::carlife`]。

use std::net::IpAddr;

use box_model::endpoint::SourceEnd;
use box_session::{assemble, Assembled};
use box_types::Machine;
use proto_carplay::pairing::Phones;
use proto_carplay::receiver::{self, Receiver};

use crate::browser::{self, shared, Shared};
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

/// 组装一台 CarPlay 接入、CarLife 经 USB 线缆接出的转接盒。各项同 [`converter`]；
/// 下方朝车机的一处是 USB 功能。
pub fn wired(carplay: receiver::Settings, phones: Phones, carlife: carlife::Settings) -> Wired {
    assemble(Receiver::new(carplay, phones), carlife::wired(carlife))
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

/// 同 [`Wireless`]，朝车机的一侧之外另设浏览器接收端。内容源 `S` 是朝手机的一侧。
pub type WirelessShared<S> = Assembled<S, Shared<carlife::Wireless>>;

/// 同 [`wireless`]，另设浏览器接收端（见 [`crate::browser`]）：投屏按车机的要求进行，浏览器观看同一路画面；
/// 车机不在场时浏览器独自接收。下方在朝车机的各处边界之后多出浏览器接收端的字节流。
///
/// `source` 是朝手机的一侧：手机经网络自行接入时是 [`crate::carplay::direct`] 给出的状态机，
/// 手机须经配件通道邀请时是 [`crate::carplay::invited`] 给出的状态机，下方相应地多出配件通道的各处边界。
pub fn wireless_shared<S>(
    source: S,
    carlife: carlife::Settings,
    car: Option<IpAddr>,
    browser: browser::Settings,
) -> WirelessShared<S>
where
    S: Machine<Up = SourceEnd>,
{
    assemble(source, shared(carlife::wireless(car, carlife), browser))
}
