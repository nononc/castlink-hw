//! CarLife 接出时朝车机的一侧：转接盒对车机扮演手机。
//!
//! - 经 Wi‑Fi 传输时（[`wireless`]），车机不主动连接：它在一个数据报端口上等待，收到数据报之后才连接发出
//!   该数据报的地址上的六个端口。CarLife 扮演手机的状态机与让车机找到转接盒的状态机
//!   （`proto_carlife::beacon`）并排，车机的去留由 `box_supervisor::Usher` 转告给后者：车机不在场期间，
//!   后者向车机的地址发出数据报，地址未知时发往各台邻居。下方自左至右依次是：接收端的字节流、
//!   寻找车机所用的数据报、邻居；上方是接收端的边界。
//!   六个端口先于第一个数据报开始监听：车机收到数据报之后随即连接，其中一条连接无法建立时，
//!   车机报告连接失败，此后须由使用者在车机上重试，它才再次等待数据报。
//! - 经 USB 线缆传输时（[`wired`]），车机经 USB 上的复用通道连接转接盒上的端口：CarLife 扮演手机的状态机
//!   叠在线缆上的设备一侧（[`crate::cable`]：复用通道，其上是车机先行核对设备所用的配对服务）之上，
//!   下方是 USB 功能，上方是接收端的边界。
//!
//! 两种传输方式下车机连接的端口不同，其余各项设定相同。
//!
//! 车机每一次投屏各用一次连接：会话要求停止之后它被告知手机退出并断开，随即再次被找到、重新接入。

mod describe;

use std::convert::Infallible;
use std::net::IpAddr;

use box_model::endpoint::SinkEnd;
use box_supervisor::Usher;
use box_types::{Beside, Stack};
use proto_carlife::beacon::{self, Beacon};
use proto_carlife::car::Car;
use proto_carlife::sink::Medium;

use crate::cable::{self, Tethered};
use crate::facing::{Facing, Telling};

pub use describe::describe;
/// 对车机扮演手机的状态机及其设定。
pub use proto_carlife::sink::{Settings, Sink};

impl Telling for Sink {
    type Known = Car;

    fn known(&self) -> &Car {
        self.car()
    }

    fn told(&self, known: &Car) -> Vec<String> {
        describe(known, self.settings())
    }
}

/// CarLife 扮演手机的状态机与让车机找到转接盒的状态机并排，其上是转告车机去留的一层。
pub type Wireless = Stack<Beside<Sink, Beacon>, Usher<SinkEnd, beacon::Command, Infallible>>;

/// 组装经 Wi‑Fi 传输时朝车机的一侧。`car` 是车机的地址，没有给出时在邻居中寻找车机；
/// `settings` 是对车机扮演手机时的设定，其中连接所经的介质一律按网络对待。
pub fn wireless(car: Option<IpAddr>, settings: Settings) -> Wireless {
    let settings = Settings {
        medium: Medium::Network,
        ..settings
    };
    let usher = Usher::new(
        Vec::from([beacon::Command::Seek { car }]),
        beacon::Command::Joined,
        beacon::Command::Left,
    );
    Stack::new(Beside::new(Sink::new(settings), Beacon::new()), usher)
}

/// CarLife 扮演手机的状态机叠在线缆上的设备一侧之上。
pub type Wired = Stack<Tethered, Sink>;

/// 组装经 USB 线缆传输时朝车机的一侧。`key` 是生成设备的公钥所用的随机字节（见 [`cable::tethered`]）；
/// `settings` 是对车机扮演手机时的设定，其中连接所经的介质一律按复用通道对待：车机连接的端口随介质而定。
pub fn wired(key: [u8; cable::KEY], settings: Settings) -> Wired {
    let settings = Settings {
        medium: Medium::Multiplexed,
        ..settings
    };
    Stack::new(cable::tethered(key), Sink::new(settings))
}

impl Facing for Wireless {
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
