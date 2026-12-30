//! 亿连接出时朝车机的一侧：转接盒对车机扮演手机。
//!
//! - 经 Wi‑Fi 传输时车机须经邀请才会反向连接（[`invited`]）：亿连扮演手机的状态机与邀请车机的状态机并排，
//!   车机的去留由 `box_supervisor::Usher` 转告给后者。下方自左至右依次是：接收端的字节流、邀请所用的字节流；
//!   上方是接收端的边界。
//! - 车机的地址事先并不知道时（[`negotiated`]），转接盒在所处的网络上查找车机，同时经低功耗蓝牙与车机商定网络，
//!   得知地址之后邀请：亿连扮演手机的状态机之外，并排有向车机请求热点的状态机、无线网络的客户端一侧、
//!   邀请车机的状态机与查找车机的一层，四者之上是向车机靠拢的状态机（`proto_easyconn::approach`），
//!   车机的去留同样由 `Usher` 转告。查找车机的一层由两台状态机并排而成，二者找到的车机合并上报：
//!   一台在多播 DNS 上查找车机公布的服务，另一台在邻居中试探等待邀请的车机（`proto_easyconn::probe`），
//!   车机不公布服务时由后者得知。下方自左至右依次是：接收端的字节流、低功耗蓝牙的中心一侧、
//!   无线网络的客户端一侧、邀请所用的字节流、查找车机所用的数据报、试探邻居所用的字节流、邻居。
//!   设备不具备低功耗蓝牙与无线网络的客户端一侧时（[`sought`]），二者以缺席的一层代替：车机只由查找得知，
//!   例如它自行连接转接盒的热点之后；下方相应的两处没有边界。
//! - 经 USB 线缆传输时（[`wired`]），车机经 USB 上的复用通道连接转接盒上的端口：亿连扮演手机的状态机叠在
//!   线缆上的设备一侧（[`crate::cable`]：复用通道，其上是车机先行核对设备所用的配对服务）之上，
//!   下方是 USB 功能，上方是接收端的边界。
//!
//! 各种传输方式下，亿连扮演手机的状态机及其设定相同。
//!
//! 车机主动要求停止投屏之后（使用者在车机上退出了投屏），[`STAY_AWAY`] 之内不再邀请它：
//! 随即邀请等于把它刚退出的投屏重新拉起。

mod describe;

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_model::endpoint::SinkEnd;
use box_supervisor::Usher;
use box_types::{Beside, Control, Lookup, Machine, Merged, Missing, Passthrough, Stack, Station};
use link_mdns::browser::Browser;
use proto_easyconn::approach::{self, Approach};
use proto_easyconn::ble::message::AccessPoint;
use proto_easyconn::ble::negotiator::{self, Negotiator};
use proto_easyconn::car::{Car, Medium};
use proto_easyconn::invite::{self, Inviter};
use proto_easyconn::probe::Prober;
use proto_easyconn::sink::{self, Sink};

use crate::cable::{self, Tethered};
use crate::facing::{Facing, Telling};

pub use describe::describe;
/// 对车机扮演手机时的设定。
pub use proto_easyconn::sink::Settings;

/// 车机主动要求停止投屏之后，经过该时长才再次邀请它。
pub const STAY_AWAY: Duration = Duration::from_secs(600);

/// 转告车机去留的一层。`opening` 在开始时下达给邀请的一方；车机接入时下达 `joined`，离开时下达 `left`，
/// 它主动要求停止投屏时经过 [`STAY_AWAY`] 才下达 `left`。
fn usher<C: Clone, V>(opening: Vec<C>, joined: C, left: C) -> Usher<SinkEnd, C, V> {
    Usher::new(opening, joined, left).staying_away(STAY_AWAY)
}

/// 亿连扮演手机的状态机与邀请车机的状态机并排，其上是转告车机去留的一层。
pub type Invited = Stack<Beside<Sink, Inviter>, Usher<SinkEnd, invite::Command, invite::Event>>;

/// 组装朝车机的一侧。`car` 是车机的地址，它在惯用的端口上等待邀请；`package` 是邀请中报告的应用包名，
/// `settings` 是对车机扮演手机时的设定。
pub fn invited(car: IpAddr, package: &str, settings: sink::Settings) -> Invited {
    let car = SocketAddr::new(car, invite::PORT);
    let inviter = Inviter::new(invite::Settings {
        package: package.to_string(),
    });
    let usher = usher(
        Vec::from([invite::Command::Invite { car }]),
        invite::Command::Joined,
        invite::Command::Left,
    );
    Stack::new(Beside::new(Sink::new(settings), inviter), usher)
}

/// 查找车机的一层：在多播 DNS 上查找的状态机与在邻居中试探的状态机并排，二者找到的车机合并上报。
type Finder = Stack<Beside<Browser, Prober>, Merged<Lookup>>;

/// 向车机靠拢所需的各台状态机：向车机请求热点的一层 `N`、无线网络的客户端一侧 `S`、邀请车机的、查找车机的，
/// 四者之上是向车机靠拢的状态机。
type Approaching<N, S> = Stack<Beside<N, Beside<S, Beside<Inviter, Finder>>>, Approach>;

/// 亿连扮演手机的状态机与向车机靠拢的各台状态机并排，其上是转告车机去留的一层。
/// `N` 是向车机请求热点的一层，`S` 是无线网络的客户端一侧。
pub type Reaching<N, S> =
    Stack<Beside<Sink, Approaching<N, S>>, Usher<SinkEnd, approach::Command, approach::Event>>;

/// 车机在所处的网络上查找，转接盒与车机的网络经低功耗蓝牙商定。
pub type Negotiated = Reaching<Negotiator, Passthrough<Station>>;

/// 向车机请求热点的状态机上方的边界。
type Negotiating = Control<negotiator::Command, negotiator::Event>;

/// 车机只在所处的网络上查找：设备不具备低功耗蓝牙与无线网络的客户端一侧。
pub type Sought = Reaching<Missing<Negotiating>, Missing<Station>>;

/// 经低功耗蓝牙与车机商定网络所需的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Negotiation {
    /// 报告给车机的身份。
    pub identity: negotiator::Settings,
    /// 邀请中报告的应用包名。
    pub package: String,
    /// 转接盒自身的热点：车机要连接手机的热点时交给它。没有时为 `None`。
    pub hotspot: Option<AccessPoint>,
}

/// 组装朝车机的一侧：`negotiator` 是向车机请求热点的一层，`station` 是无线网络的客户端一侧。
fn reaching<N, S>(
    (negotiator, station): (N, S),
    package: String,
    hotspot: Option<AccessPoint>,
    settings: sink::Settings,
) -> Reaching<N, S>
where
    N: Machine<Up = Negotiating>,
    S: Machine<Up = Station>,
{
    let inviter = Inviter::new(invite::Settings { package });
    let approach = Approach::new(approach::Settings { hotspot });
    let finder = Stack::new(Beside::new(Browser::new(), Prober::new()), Merged::new());
    let found = Beside::new(inviter, finder);
    let parts = Beside::new(negotiator, Beside::new(station, found));
    let usher = usher(
        Vec::new(),
        approach::Command::Joined,
        approach::Command::Left,
    );
    Stack::new(
        Beside::new(Sink::new(settings), Stack::new(parts, approach)),
        usher,
    )
}

/// 组装朝车机的一侧：车机在所处的网络上查找，转接盒与车机的网络经低功耗蓝牙商定。
/// `settings` 是对车机扮演手机时的设定。
pub fn negotiated(negotiation: Negotiation, settings: sink::Settings) -> Negotiated {
    let radios = (Negotiator::new(negotiation.identity), Passthrough::new());
    reaching(radios, negotiation.package, negotiation.hotspot, settings)
}

/// 组装朝车机的一侧：车机只在所处的网络上查找，例如它自行连接转接盒的热点之后。
/// `package` 是邀请中报告的应用包名，`settings` 是对车机扮演手机时的设定。
pub fn sought(package: &str, settings: sink::Settings) -> Sought {
    let radios = (Missing::new(), Missing::new());
    reaching(radios, package.to_string(), None, settings)
}

/// 经 USB 线缆传输时，USB 功能向车机呈现的接口。
pub const CABLE: box_types::usb::Interface = cable::INTERFACE;

/// 亿连扮演手机的状态机叠在线缆上的设备一侧之上。
pub type Wired = Stack<Tethered, Sink>;

/// 组装经 USB 线缆传输时朝车机的一侧。`key` 是生成设备的公钥所用的随机字节（见 [`cable::tethered`]）；
/// `settings` 是对车机扮演手机时的设定，其中连接所经的介质一律按有线对待：判定车机掉线的时限等随介质而定。
pub fn wired(key: [u8; cable::KEY], settings: sink::Settings) -> Wired {
    let settings = sink::Settings {
        medium: Medium::Wired,
        ..settings
    };
    Stack::new(cable::tethered(key), Sink::new(settings))
}

impl Telling for Sink {
    type Known = Car;

    fn known(&self) -> &Car {
        self.car()
    }

    fn told(&self, known: &Car) -> Vec<String> {
        describe(self.reported(), known, self.settings())
    }
}

impl Facing for Invited {
    type Sink = Sink;

    fn sink(&self) -> &Sink {
        self.lower().left()
    }
}

impl Facing for Wired {
    type Sink = Sink;

    fn sink(&self) -> &Sink {
        self.upper()
    }

    fn cable(&self) -> Option<&Tethered> {
        Some(self.lower())
    }
}

impl<N, S> Facing for Reaching<N, S>
where
    N: Machine<Up = Negotiating>,
    S: Machine<Up = Station>,
    Reaching<N, S>: Machine<Up = SinkEnd>,
{
    type Sink = Sink;

    fn sink(&self) -> &Sink {
        self.lower().left()
    }
}
