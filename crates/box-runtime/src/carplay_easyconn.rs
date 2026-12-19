//! CarPlay 接入、亿连接出：手机以 CarPlay 接入转接盒，转接盒以亿连接入车机。
//!
//! 内容源是 CarPlay 扮演车机的状态机，接收端是亿连扮演手机的状态机，二者经会话接在一起。
//! 下方自左至右依次是：朝手机的字节流、朝手机的数据报、配对记录的存放处、配件身份、朝车机的字节流。
//! 车机须经邀请才会接入时（[`inviting`]），其后还有邀请所用的字节流。
//!
//! 两侧各自的组装见 [`crate::carplay`] 与 [`crate::easyconn`]。两侧均经转接盒自身的热点接入时（[`hosting`]），
//! 手机经配件通道邀请，车机的网络经低功耗蓝牙商定；下方自左至右依次是：朝手机的字节流、朝手机的数据报、
//! 配对记录的存放处、配件身份、配件通道的字节流、配件通道所用的配件身份、朝车机的字节流、低功耗蓝牙的中心一侧、
//! 无线网络的客户端一侧、邀请所用的字节流、查找车机所用的数据报、试探邻居所用的字节流、邻居。

use std::net::IpAddr;

use box_model::endpoint::SourceEnd;
use box_session::{assemble, Assembled};
use box_types::Machine;
use proto_carplay::pairing::Phones;
use proto_carplay::receiver::{self, Receiver};
use proto_easyconn::sink::{self, Sink};

use crate::browser::{self, shared, Shared};
use crate::carplay;
use crate::easyconn::{invited, negotiated, sought, Invited, Negotiated, Negotiation, Sought};
use crate::hotspot::Hotspot;

/// CarPlay 接入、亿连接出的转接盒。
pub type Converter = Assembled<Receiver, Sink>;

/// 组装一台 CarPlay 接入、亿连接出的转接盒。
///
/// `carplay` 是对手机扮演车机时的设定，`phones` 是已配对的手机，`easyconn` 是对车机扮演手机时的设定。
pub fn converter(
    carplay: receiver::Settings,
    phones: Phones,
    easyconn: sink::Settings,
) -> Converter {
    assemble(Receiver::new(carplay, phones), Sink::new(easyconn))
}

/// CarPlay 接入、亿连接出，且车机须经邀请才会接入的转接盒。
pub type Inviting = Assembled<Receiver, Invited>;

/// 组装一台 CarPlay 接入、亿连接出的转接盒，并邀请车机反向连接。
///
/// 前三项同 [`converter`]；`car` 是车机的地址，`package` 是邀请中报告的应用包名。
pub fn inviting(
    carplay: receiver::Settings,
    phones: Phones,
    easyconn: sink::Settings,
    car: IpAddr,
    package: &str,
) -> Inviting {
    assemble(
        Receiver::new(carplay, phones),
        invited(car, package, easyconn),
    )
}

/// CarPlay 接入、亿连接出，车机由转接盒在所处的网络上查找的转接盒。
pub type Seeking = Assembled<Receiver, Sought>;

/// 组装一台 CarPlay 接入、亿连接出的转接盒，车机由它在所处的网络上查找，查找到即邀请。
///
/// 前三项同 [`converter`]；`package` 是邀请中报告的应用包名。下方自左至右依次是：朝手机的字节流、
/// 朝手机的数据报、配对记录的存放处、配件身份、朝车机的字节流、两处没有边界（设备不具备的低功耗蓝牙与无线网络的客户端一侧）、
/// 邀请所用的字节流、查找车机所用的数据报、试探邻居所用的字节流、邻居。
pub fn seeking(
    carplay: receiver::Settings,
    phones: Phones,
    easyconn: sink::Settings,
    package: &str,
) -> Seeking {
    assemble(Receiver::new(carplay, phones), sought(package, easyconn))
}

/// 同 [`Inviting`]，朝车机的一侧之外另设浏览器接收端。内容源 `S` 是朝手机的一侧。
pub type InvitingShared<S> = Assembled<S, Shared<Invited>>;

/// 同 [`inviting`]，另设浏览器接收端（见 [`crate::browser`]）：投屏按车机的要求进行，浏览器观看同一路画面；
/// 车机不在场时浏览器独自接收。
/// 下方在朝车机的各处边界之后多出浏览器接收端的字节流。
///
/// `source` 是朝手机的一侧：手机经网络自行接入时是 [`carplay::direct`] 给出的状态机，
/// 手机须经配件通道邀请时是 [`carplay::invited`] 给出的状态机，下方相应地多出配件通道的各处边界。
pub fn inviting_shared<S>(
    source: S,
    easyconn: sink::Settings,
    car: IpAddr,
    package: &str,
    browser: browser::Settings,
) -> InvitingShared<S>
where
    S: Machine<Up = SourceEnd>,
{
    let car = invited(car, package, easyconn);
    assemble(source, shared(car, browser))
}

/// 同 [`Seeking`]，朝车机的一侧之外另设浏览器接收端。内容源 `S` 是朝手机的一侧。
pub type SeekingShared<S> = Assembled<S, Shared<Sought>>;

/// 同 [`seeking`]，另设浏览器接收端（见 [`crate::browser`]）：投屏按车机的要求进行，浏览器观看同一路画面；
/// 车机不在场时浏览器独自接收。
/// 下方在朝车机的各处边界之后多出浏览器接收端的字节流。`source` 同 [`inviting_shared`]。
pub fn seeking_shared<S>(
    source: S,
    easyconn: sink::Settings,
    package: &str,
    browser: browser::Settings,
) -> SeekingShared<S>
where
    S: Machine<Up = SourceEnd>,
{
    let car = sought(package, easyconn);
    assemble(source, shared(car, browser))
}

/// 两侧均经转接盒自身的热点接入的转接盒。
pub type Hosting = Assembled<carplay::Invited, Negotiated>;

/// 朝向两侧的无线连接所需的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Radios {
    /// 转接盒自身提供的热点：经配件通道交给手机，车机要连接手机的热点时经低功耗蓝牙交给车机。
    pub hotspot: Hotspot,
    /// 在该端口上等待手机经配件通道接入。
    pub channel: u16,
    /// 经低功耗蓝牙报告给车机的身份。
    pub identity: proto_easyconn::ble::negotiator::Settings,
    /// 邀请车机时报告的应用包名。
    pub package: String,
}

/// 组装一台两侧均经转接盒自身的热点接入的转接盒：手机经配件通道被邀请，连接该热点之后接入；
/// 车机经低功耗蓝牙得到同一个热点，连接之后推送它的地址或公布它的服务，随即被邀请；此前连接过该热点的
/// 车机自行连接，由它公布的服务得知。车机自行给出热点时，转接盒加入车机的热点。
///
/// 前三项同 [`converter`]。设备标识不是硬件地址的形式时没有（见 [`carplay::invited`]）。
pub fn hosting(
    carplay: receiver::Settings,
    phones: Phones,
    easyconn: sink::Settings,
    radios: Radios,
) -> Option<Hosting> {
    let source = carplay::invited(carplay, phones, radios.hotspot.for_phone(radios.channel))?;
    let negotiation = Negotiation {
        identity: radios.identity,
        package: radios.package,
        hotspot: Some(radios.hotspot.for_car()),
    };
    Some(assemble(source, negotiated(negotiation, easyconn)))
}
