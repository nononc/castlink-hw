//! 配置：转接盒运行所需的各项设定，由一份文本文件给出。
//!
//! 文件每行一项，形如 `名称 = 取值`；名称与取值两端的空白不计，空行与以 `#` 开头的行不计。各项如下：
//!
//! | 名称 | 含义 | 未给出时 |
//! | --- | --- | --- |
//! | `name` | 在手机上显示的名称，至多 63 字节，不含控制字符；使用者在配置页上更改之后以更改的为准 | 必须给出 |
//! | `phone-protocol` | 手机一侧的协议：`carplay`、`androidauto` 或 `carlife` | `carplay` |
//! | `device-id` | 设备标识：六个字节的十六进制，以冒号分隔 | CarPlay：必须给出 |
//! | `pin` | 配对口令，4 至 8 位数字；使用者在配置页上更改之后以更改的为准 | CarPlay：必须给出 |
//! | `data` | 保存配件的身份、已配对的手机与使用者更改过的设定的目录，须已存在 | 必须给出 |
//! | `androidauto-identity` | Android Auto 握手时出示的证书与私钥所在的目录，其中是证书 `certificate.pem` 与私钥 `key.pem` | Android Auto：必须给出 |
//! | `androidauto-phone` | 手机的地址与端口，形如 `192.0.2.7:5277`：给出时由转接盒主动连接手机，用于调试 | 在端口 5288 上等待手机连接 |
//! | `androidauto-parked` | 是否向手机报告车辆停驻、没有任何限制：`yes` 或 `no`。转接盒无从得知车辆是否在行驶 | `no`：报告行驶期间的各项限制 |
//! | `carlife-encryption` | 手机以 CarLife 接入时是否要求它加密内容：`yes` 或 `no` | `yes` |
//! | `car-protocol` | 车机一侧的协议：`easyconn` 或 `carlife` | `easyconn` |
//! | `car` | 车机的地址 | 亿连：在所处的网络上查找车机；CarLife：在邻居中寻找车机 |
//! | `neighbours` | 邻居表所在的文件，格式同 Linux 的 `/proc/net/arp`。亿连：查找车机时另行试探其中各台主机的邀请端口；CarLife：没有给出 `car` 时向其中各台主机发出数据报，车机由此找到转接盒 | 亿连：不试探；CarLife：须给出 `car` |
//! | `car-usb` | 车机经 USB 线缆接入时，FunctionFS 挂载的目录：转接盒在其中提供复用通道的接口，车机经它连接转接盒上的端口 | 车机经网络接入 |
//! | `car-usb-attachment` | USB 设备的配置中记录控制器名称的文件：向它写入控制器的名称即连接总线，写入空行即断开 | `car-usb` 给出时必须给出 |
//! | `car-usb-controller` | USB 设备控制器的名称 | `car-usb` 给出时必须给出 |
//! | `package` | 亿连邀请车机时报告的应用包名 | [`PACKAGE`] |
//! | `screen-width-mm` | 屏幕的物理宽度，单位为毫米：手机据以决定界面上各项的大小 | 按默认的宽度报告 |
//! | `right-hand-drive` | 方向盘是否位于右侧：`yes` 或 `no` | `no` |
//! | `host` | 转接盒在网络上的主机名 | [`HOST`] |
//! | `announce` | 转接盒在手机所处网络上的地址；给出时在该网络上公布服务。设备具备蓝牙时，邀请中告知手机的即该地址 | 不公布 |
//! | `multicast` | 公布服务与查找车机所用的多播经该本机地址所在的接口收发 | 给出了 `announce` 时与它相同；否则由操作系统按路由选取接口 |
//! | `page` | 配置页监听的端口；给出时可以用浏览器打开转接盒的地址，查看它的状态并更改设定 | 不提供配置页 |
//! | `browser` | 浏览器接收端监听的端口；给出时可以用浏览器打开转接盒的地址加该端口，观看投屏并以触摸或鼠标操作 | 不提供浏览器接收端 |
//! | `identity` | 配件身份所在的目录，其中是证书链 `certificate.p7b` 与私钥 `private.x963` | 没有配件身份：手机要求配件认证时答复无法认证 |
//! | `bluetooth` | 设备是否具备蓝牙：`yes` 或 `no`。具备时配置页上可以开启配对窗口，投屏期间蓝牙按 `bluetooth-while-casting` 行事；同时给出了 `identity` 时，手机经蓝牙上的配件通道被邀请，此时须给出 `announce` 与热点的三项。没有 `identity` 时手机不被邀请，经网络自行接入 | `no` |
//! | `bus` | 系统总线的套接字：蓝牙经系统的 `bluetoothd` 使用，与它的往来经该总线进行 | [`BUS`] |
//! | `hotspot-name` | 转接盒自设的热点的名称：经配件通道告知手机。热点由操作系统提供 | `bluetooth` 为 `yes` 且给出了 `identity` 时必须给出 |
//! | `hotspot-password` | 该热点的密码 | 同 `hotspot-name` |
//! | `hotspot-channel` | 该热点所在的信道 | 同 `hotspot-name` |
//! | `bluetooth-while-casting` | 投屏期间蓝牙的策略：`quiet` 或 `keep`。`quiet`：画面在送达期间停止进行中的查找，放慢寻呼扫描，使各条经典蓝牙连接处于 sniff，并要求低功耗连接的间隔不小于 100 毫秒，投屏结束时恢复；`keep`：不改变蓝牙 | `quiet` |
//! | `bluetooth-sniff-interval` | sniff 的间隔，单位为毫秒，100 至 1280 的整数 | 500 |
//! | `pairing-window` | 配对窗口开启的时长，单位为秒，60 至 180 的整数：窗口开启之后经过该时长即关闭 | 180 |
//! | `pairing-button` | 面板上按键所在的输入设备，例如 `/dev/input/event1`：按一次即开启配对窗口，窗口已开启时重新计时 | 没有按键 |
//! | `pairing-button-key` | 该按键的键码，1 至 767 的整数 | [`BUTTON_KEY`] |
//! | `pairing-light` | 面板上指示灯的目录，例如 `/sys/class/leds/` 之下的一个：配对窗口开启期间闪烁，完成配对之后常亮片刻，其余时间熄灭 | 没有指示灯 |
//!
//! `pairing-button-key` 只与 `pairing-button` 一并给出。
//! `bus`、热点的三项、以 `pairing-` 开头的各项与 `bluetooth-while-casting` 只在 `bluetooth` 为 `yes` 时使用，否则不得给出；
//! 没有 `identity` 而给出了热点三项之一时，三项与 `announce` 须一并给出。
//! `bluetooth-sniff-interval` 只在 `bluetooth-while-casting` 为 `quiet` 时使用。`package` 只在车机一侧的协议是亿连时使用，
//! 否则不得给出；协议是 CarLife 时须给出 `car` 与 `neighbours` 之一。`car-usb` 只在车机一侧的协议是亿连时使用，
//! 给出时不得给出 `car` 与 `neighbours`；`car-usb-attachment` 与 `car-usb-controller` 只与 `car-usb` 一并给出。
//!
//! `name` 与 `pin` 的规则与配置页上更改它们时的相同。`host` 与 `package` 给出时不能为空，`host` 至多 63 字节。
//!
//! `device-id`、`pin`、`announce`、`identity` 与 `bluetooth` 只在手机一侧的协议是 CarPlay 时使用，
//! 以 `androidauto-` 开头的三项只在协议是 Android Auto 时使用，`carlife-encryption` 只在协议是 CarLife 时使用，
//! 否则均不得给出。手机一侧的协议是 CarLife 时，`screen-width-mm` 与 `right-hand-drive` 没有作用：
//! 该协议不向手机报告这两项。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use ble_bluez::radio::Interval;
use box_runtime::carplay::{hardware, Preferences};
use box_runtime::console::{name, pin, MOST_NAME_BYTES, PIN_DIGITS, SHORTEST_WINDOW, WINDOW};
use box_runtime::hotspot::Hotspot;

/// 未给出时邀请车机所报告的应用包名。
pub const PACKAGE: &str = "org.castlink.box";
/// 未给出时转接盒在网络上的主机名。
pub const HOST: &str = "castlink";
/// 未给出时面板上按键的键码：内核输入子系统的 `KEY_RESTART`。
pub const BUTTON_KEY: u16 = 408;
/// 键码的上限：内核输入子系统的 `KEY_MAX`。
pub const MOST_KEY: u16 = 767;
/// 未给出时系统总线的套接字。
pub const BUS: &str = "/run/dbus/system_bus_socket";

/// 投屏期间蓝牙的策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Casting {
    /// 不改变蓝牙。
    Keep,
    /// 画面在送达期间停止进行中的查找、放慢寻呼扫描，使各条经典连接处于 sniff，
    /// 并要求低功耗连接采用较长的间隔：其中是 sniff 的间隔。
    Quiet(Interval),
}

/// 面板上的按键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    /// 按键所在的输入设备。
    pub device: PathBuf,
    /// 按键的键码。
    pub key: u16,
}

/// 面板：使用者据以开启配对窗口的按键，以及显示配对窗口的指示灯。二者各自可以没有。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Panel {
    /// 按键。
    pub button: Option<Button>,
    /// 指示灯的目录。
    pub light: Option<PathBuf>,
}

/// 设备具备蓝牙时的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bluetooth {
    /// 系统总线的套接字。
    pub bus: PathBuf,
    /// 转接盒自设的热点，其中的地址即 `announce`：经配件通道告知手机。给出了配件身份时必有；
    /// 没有配件身份时手机不被邀请，热点可以没有。
    pub hotspot: Option<Hotspot>,
    /// 投屏期间蓝牙的策略。
    pub casting: Casting,
    /// 配对窗口开启的时长。
    pub window: Duration,
    /// 面板。
    pub panel: Panel,
}

/// 手机一侧的协议，连同只为该协议所用的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phone {
    CarPlay(Box<CarPlay>),
    AndroidAuto(AndroidAuto),
    CarLife(CarLife),
}

/// 手机一侧的协议是 CarPlay 时的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarPlay {
    /// 设备标识，格式同以冒号分隔的 MAC 地址。
    pub device_id: String,
    /// 配对口令。
    pub pin: String,
    /// 给出时，在网络上公布服务；取值是转接盒在手机所处网络上的地址。
    pub announce: Option<Ipv4Addr>,
    /// 配件身份所在的目录。没有给出时没有配件身份。
    pub identity: Option<PathBuf>,
    /// 设备具备蓝牙时的各项设定。没有给出时手机经网络自行接入，配置页上无法配对。
    /// 给出而没有配件身份时，附近的设备可以配对，手机不被邀请，仍经网络自行接入。
    pub bluetooth: Option<Bluetooth>,
}

/// 手机一侧的协议是 Android Auto 时的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidAuto {
    /// 握手时出示的证书与私钥所在的目录。
    pub identity: PathBuf,
    /// 手机的地址与端口：给出时由转接盒主动连接手机；没有给出时等待手机连接。
    pub phone: Option<SocketAddr>,
    /// 向手机报告车辆停驻、没有任何限制。
    pub parked: bool,
}

/// 手机一侧的协议是 CarLife 时的各项设定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CarLife {
    /// 要求手机加密内容。
    pub encrypts: bool,
}

/// 车机一侧的协议。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CarProtocol {
    /// 亿连。
    #[default]
    EasyConn,
    CarLife,
}

/// 转接盒运行所需的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// 手机一侧的协议，连同只为该协议所用的各项设定。
    pub phone: Phone,
    /// 与手机一侧的协议无关的各项设定。
    pub common: Common,
}

/// 车机经 USB 线缆接入时所用的各项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usb {
    /// FunctionFS 挂载的目录。
    pub functions: PathBuf,
    /// USB 设备的配置中记录控制器名称的文件。
    pub attachment: PathBuf,
    /// USB 设备控制器的名称。
    pub controller: String,
}

/// 与手机一侧的协议无关的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Common {
    /// 在手机上显示的名称。
    pub name: String,
    /// 保存配件的身份、已配对的手机与使用者更改过的设定的目录，须已存在。
    pub data: PathBuf,
    /// 车机一侧的协议。
    pub car_protocol: CarProtocol,
    /// 车机的地址。没有给出时，亿连在所处的网络上查找车机，CarLife 在邻居中寻找车机。
    pub car: Option<IpAddr>,
    /// 邻居表所在的文件。亿连：给出时，查找车机期间另行试探其中各台主机的邀请端口；
    /// CarLife：没有给出车机的地址时向其中各台主机发出数据报。
    pub neighbours: Option<PathBuf>,
    /// 车机经 USB 线缆接入时所用的各项。没有给出时车机经网络接入。
    pub usb: Option<Usb>,
    /// 亿连邀请车机时报告的应用包名。
    pub package: String,
    /// 屏幕的物理宽度，单位为毫米；为零时按默认的宽度报告。手机据以决定界面上各项的大小。
    pub width_mm: u16,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
    /// 转接盒在网络上的主机名。
    pub host: String,
    /// 给出时，公布服务与查找车机所用的多播经该本机地址所在的接口收发；没有给出时由操作系统按路由选取接口。
    /// 配置文件没有给出该项而给出了公布服务的地址时，取该地址。
    pub multicast: Option<Ipv4Addr>,
    /// 给出时，在该端口上提供配置页。
    pub page: Option<u16>,
    /// 给出时，在该端口上提供浏览器接收端。
    pub browser: Option<u16>,
}

impl Common {
    /// 使用者在配置页上更改过的名称优先于配置给出的取值。
    pub fn chosen(&self, preferences: &Preferences) -> Common {
        let name = preferences.name.clone();
        Common {
            name: name.unwrap_or_else(|| self.name.clone()),
            ..self.clone()
        }
    }
}

impl CarPlay {
    /// 使用者在配置页上更改过的配对口令优先于配置给出的取值。
    pub fn chosen(&self, preferences: &Preferences) -> CarPlay {
        let pin = preferences.pin.clone();
        CarPlay {
            pin: pin.unwrap_or_else(|| self.pin.clone()),
            ..self.clone()
        }
    }
}

/// 各项的名称，按说明中的次序。
const NAMES: [&str; 35] = [
    "name",
    "phone-protocol",
    "device-id",
    "pin",
    "data",
    "androidauto-identity",
    "androidauto-phone",
    "androidauto-parked",
    "carlife-encryption",
    "car-protocol",
    "car",
    "neighbours",
    "car-usb",
    "car-usb-attachment",
    "car-usb-controller",
    "package",
    "screen-width-mm",
    "right-hand-drive",
    "host",
    "announce",
    "multicast",
    "page",
    "browser",
    "identity",
    "bluetooth",
    "bus",
    "hotspot-name",
    "hotspot-password",
    "hotspot-channel",
    "bluetooth-while-casting",
    "bluetooth-sniff-interval",
    "pairing-window",
    "pairing-button",
    "pairing-button-key",
    "pairing-light",
];

/// 只在设备具备蓝牙时使用的各项。
const WITH_BLUETOOTH: [&str; 10] = [
    "bus",
    "hotspot-name",
    "hotspot-password",
    "hotspot-channel",
    "bluetooth-while-casting",
    "bluetooth-sniff-interval",
    "pairing-window",
    "pairing-button",
    "pairing-button-key",
    "pairing-light",
];
/// 只在手机一侧的协议是 CarPlay 时使用的各项。
const WITH_CARPLAY: [&str; 5] = ["device-id", "pin", "announce", "identity", "bluetooth"];
/// 只在手机一侧的协议是 Android Auto 时使用的各项。
const WITH_ANDROID_AUTO: [&str; 3] = [
    "androidauto-identity",
    "androidauto-phone",
    "androidauto-parked",
];

/// 只在手机一侧的协议是 CarLife 时使用的各项。
const WITH_CARLIFE: [&str; 1] = ["carlife-encryption"];

/// 文件中给出的各项取值，次序同 [`NAMES`]。
struct Given([Option<String>; NAMES.len()]);

impl Given {
    /// 逐行读取。无法读取时返回原因，其中指明行号。
    fn read(text: &str) -> Result<Given, String> {
        let mut given = Given([const { None }; NAMES.len()]);
        for (number, line) in (1..).zip(text.lines()) {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, value) = line
                .split_once('=')
                .ok_or(format!("第 {number} 行：应当形如「名称 = 取值」"))?;
            let (name, value) = (name.trim(), value.trim());
            let known = NAMES.iter().position(|known| *known == name);
            let slot = known
                .and_then(|index| given.0.get_mut(index))
                .ok_or(format!("第 {number} 行：无法识别的名称 {name}"))?;
            if slot.replace(value.to_string()).is_some() {
                return Err(format!("第 {number} 行：{name} 已在此前给出"));
            }
        }
        Ok(given)
    }

    /// 名为 `name` 的一项的取值，取走之后不再有。
    fn take(&mut self, name: &str) -> Option<String> {
        let index = NAMES.iter().position(|known| *known == name)?;
        self.0.get_mut(index)?.take()
    }

    fn needed(&mut self, name: &str) -> Result<String, String> {
        let value = self.take(name).ok_or(format!("缺少 {name}"))?;
        if value.is_empty() {
            return Err(format!("{name} 不能为空"));
        }
        Ok(value)
    }

    /// `names` 中的各项均不得给出：给出了其中一项时返回原因，`only` 说明它们在何时使用。
    fn unused(&self, names: &[&str], only: &str) -> Result<(), String> {
        let given = |name: &str| {
            let index = NAMES.iter().position(|known| *known == name);
            index.is_some_and(|index| self.0.get(index).is_some_and(Option::is_some))
        };
        match names.iter().find(|name| given(name)) {
            Some(name) => Err(format!("{name} 只在 {only} 时使用")),
            None => Ok(()),
        }
    }
}

impl AndroidAuto {
    /// 手机一侧的协议是 Android Auto 时的各项。
    fn parse(given: &mut Given) -> Result<AndroidAuto, String> {
        let identity = given.needed("androidauto-identity")?;
        let phone = match given.take("androidauto-phone") {
            Some(phone) => Some(
                phone
                    .parse()
                    .map_err(|_| "androidauto-phone 应当是地址与端口，例如 192.0.2.7:5277")?,
            ),
            None => None,
        };
        let parked = match given.take("androidauto-parked").as_deref() {
            None | Some("no") => false,
            Some("yes") => true,
            Some(_) => return Err("androidauto-parked 应当是 yes 或 no".to_string()),
        };
        Ok(AndroidAuto {
            identity: identity.into(),
            phone,
            parked,
        })
    }
}

impl CarLife {
    /// 手机一侧的协议是 CarLife 时的各项。
    fn parse(given: &mut Given) -> Result<CarLife, String> {
        let encrypts = match given.take("carlife-encryption").as_deref() {
            None | Some("yes") => true,
            Some("no") => false,
            Some(_) => return Err("carlife-encryption 应当是 yes 或 no".to_string()),
        };
        Ok(CarLife { encrypts })
    }
}

impl Config {
    /// 由配置文件的内容得出各项设定。无法得出时返回原因。
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut given = Given::read(text)?;
        // 只为一种协议所用的各项在其他协议之下不得给出；CarPlay 的其余各项随后读出。
        let mut phone = match given.take("phone-protocol").as_deref() {
            None | Some("carplay") => {
                given.unused(&WITH_ANDROID_AUTO, "phone-protocol 为 androidauto")?;
                given.unused(&WITH_CARLIFE, "phone-protocol 为 carlife")?;
                let (device_id, given_pin) = (given.needed("device-id")?, given.needed("pin")?);
                let (least, most) = (PIN_DIGITS.start(), PIN_DIGITS.end());
                let pin = pin(&given_pin).ok_or(format!("pin 应当是 {least} 至 {most} 位数字"))?;
                if hardware(&device_id).is_none() {
                    let example = "device-id 应当是以冒号分隔的六个字节，例如 02:00:5E:10:00:01";
                    return Err(example.to_string());
                }
                Phone::CarPlay(Box::new(CarPlay {
                    device_id,
                    pin,
                    announce: None,
                    identity: None,
                    bluetooth: None,
                }))
            }
            Some("androidauto") => {
                given.unused(&WITH_CARPLAY, "phone-protocol 为 carplay")?;
                given.unused(&WITH_CARLIFE, "phone-protocol 为 carlife")?;
                Phone::AndroidAuto(AndroidAuto::parse(&mut given)?)
            }
            Some("carlife") => {
                given.unused(&WITH_CARPLAY, "phone-protocol 为 carplay")?;
                given.unused(&WITH_ANDROID_AUTO, "phone-protocol 为 androidauto")?;
                Phone::CarLife(CarLife::parse(&mut given)?)
            }
            Some(_) => {
                return Err("phone-protocol 应当是 carplay、androidauto 或 carlife".to_string());
            }
        };
        let car_protocol = match given.take("car-protocol").as_deref() {
            None | Some("easyconn") => CarProtocol::EasyConn,
            Some("carlife") => CarProtocol::CarLife,
            Some(_) => return Err("car-protocol 应当是 easyconn 或 carlife".to_string()),
        };
        let car = match given.take("car") {
            Some(car) => Some(car.parse().map_err(|_| "car 应当是一个 IP 地址")?),
            None => None,
        };
        let neighbours = match given.take("neighbours") {
            Some(table) if table.is_empty() => {
                return Err("neighbours 应当是一个文件的路径".to_string());
            }
            table => table.map(PathBuf::from),
        };
        let with_usb = ["car-usb-attachment", "car-usb-controller"];
        let usb = match given.take("car-usb") {
            Some(functions) => {
                let mut needed = |name: &str| match given.take(name) {
                    Some(value) if !value.is_empty() => Ok(value),
                    Some(_) => Err(format!("{name} 不能为空")),
                    None => Err(format!("car-usb 给出时须给出 {name}")),
                };
                if functions.is_empty() {
                    return Err("car-usb 应当是一个目录的路径".to_string());
                }
                Some(Usb {
                    functions: functions.into(),
                    attachment: needed(with_usb[0])?.into(),
                    controller: needed(with_usb[1])?,
                })
            }
            None => match with_usb.into_iter().find(|name| given.take(name).is_some()) {
                Some(name) => return Err(format!("{name} 只与 car-usb 一并给出")),
                None => None,
            },
        };
        if usb.is_some() {
            if car_protocol != CarProtocol::EasyConn {
                return Err("car-usb 只在 car-protocol 为 easyconn 时使用".to_string());
            }
            if car.is_some() || neighbours.is_some() {
                return Err("car-usb 给出时不得给出 car 与 neighbours".to_string());
            }
        }
        let package = given.take("package");
        if package.as_deref() == Some("") {
            return Err("package 不能为空".to_string());
        }
        let host = given.take("host").unwrap_or(HOST.to_string());
        if host.is_empty() || host.len() > MOST_NAME_BYTES {
            return Err(format!("host 不能为空，至多 {MOST_NAME_BYTES} 个字节"));
        }
        if car_protocol == CarProtocol::CarLife {
            if package.is_some() {
                return Err("package 只在 car-protocol 为 easyconn 时使用".to_string());
            }
            if car.is_none() && neighbours.is_none() {
                return Err("car-protocol 为 carlife 时须给出 car 或 neighbours".to_string());
            }
        }
        let identity = match given.take("identity") {
            Some(directory) if directory.is_empty() => {
                return Err("identity 应当是一个目录的路径".to_string());
            }
            directory => directory.map(PathBuf::from),
        };
        let width_mm = match given.take("screen-width-mm") {
            Some(width) => width
                .parse()
                .map_err(|_| "screen-width-mm 应当是 0 至 65535 的整数")?,
            None => 0,
        };
        let mut flag = |name: &str| match given.take(name).as_deref() {
            None | Some("no") => Ok(false),
            Some("yes") => Ok(true),
            Some(_) => Err(format!("{name} 应当是 yes 或 no")),
        };
        let right_hand_drive = flag("right-hand-drive")?;
        let bluetooth = flag("bluetooth")?;
        let announce = match given.take("announce") {
            Some(address) => Some(
                address
                    .parse()
                    .map_err(|_| "announce 应当是一个 IPv4 地址")?,
            ),
            None => None,
        };
        let multicast = match given.take("multicast") {
            Some(address) => Some(
                address
                    .parse()
                    .map_err(|_| "multicast 应当是一个 IPv4 地址")?,
            ),
            None => None,
        };
        let mut port = |name: &str| match given.take(name).map(|port| port.parse::<u16>()) {
            Some(Ok(port)) if port != 0 => Ok(Some(port)),
            Some(_) => Err(format!("{name} 应当是 1 至 65535 的整数")),
            None => Ok(None),
        };
        let (page, browser) = (port("page")?, port("browser")?);
        if page.is_some() && page == browser {
            return Err("page 与 browser 不能是同一个端口".to_string());
        }
        let bluetooth = match bluetooth {
            true => Some(Bluetooth::parse(&mut given, identity.is_some(), announce)?),
            false => match WITH_BLUETOOTH
                .into_iter()
                .find_map(|name| given.take(name).map(|_| name))
            {
                Some(name) => return Err(format!("{name} 只在 bluetooth 为 yes 时使用")),
                None => None,
            },
        };
        if let Phone::CarPlay(carplay) = &mut phone {
            carplay.announce = announce;
            carplay.identity = identity;
            carplay.bluetooth = bluetooth;
        }
        let shown = name(&given.needed("name")?)
            .ok_or(format!("name 至多 {MOST_NAME_BYTES} 个字节，不含控制字符"))?;
        let common = Common {
            name: shown,
            data: given.needed("data")?.into(),
            car_protocol,
            car,
            neighbours,
            usb,
            package: package.unwrap_or(PACKAGE.to_string()),
            width_mm,
            right_hand_drive,
            host,
            // 服务公布在 `announce` 所在的网络上：没有另行给出时，多播经同一个接口收发。
            // 只提供热点、没有上行网络的设备上，操作系统无法按路由选取接口。
            multicast: multicast.or(announce),
            page,
            browser,
        };
        Ok(Config { phone, common })
    }
}

impl Panel {
    /// 面板的各项。
    fn parse(given: &mut Given) -> Result<Panel, String> {
        let mut path = |name: &str| match given.take(name) {
            Some(path) if path.is_empty() => Err(format!("{name} 应当是一个路径")),
            path => Ok(path.map(PathBuf::from)),
        };
        let (device, light) = (path("pairing-button")?, path("pairing-light")?);
        let key = match given.take("pairing-button-key") {
            Some(_) if device.is_none() => {
                return Err("pairing-button-key 只与 pairing-button 一并给出".to_string());
            }
            Some(key) => {
                let key = key.parse().ok().filter(|key| (1..=MOST_KEY).contains(key));
                key.ok_or(format!("pairing-button-key 应当是 1 至 {MOST_KEY} 的整数"))?
            }
            None => BUTTON_KEY,
        };
        let button = device.map(|device| Button { device, key });
        Ok(Panel { button, light })
    }
}

impl Bluetooth {
    /// 设备具备蓝牙时的各项。给出了配件身份时（`identified`）手机经配件通道被邀请：须给出转接盒在手机所处网络上的地址
    /// `address`，以及热点的名称、密码与信道。没有配件身份时热点可以不给出；给出了其中一项时同样须齐全。
    fn parse(
        given: &mut Given,
        identified: bool,
        address: Option<Ipv4Addr>,
    ) -> Result<Bluetooth, String> {
        let items = ["hotspot-name", "hotspot-password", "hotspot-channel"];
        let [name, password, channel] = items.map(|name| given.take(name));
        let any = name.is_some() || password.is_some() || channel.is_some();
        let missing = |name: &str| match identified {
            true => format!("bluetooth 为 yes 且给出了 identity 时须给出 {name}"),
            false => format!("热点的三项与 announce 须一并给出：缺少 {name}"),
        };
        let hotspot = match identified || any {
            true => {
                let address = address.ok_or_else(|| missing("announce"))?;
                let name = name.ok_or_else(|| missing(items[0]))?;
                let password = password.ok_or_else(|| missing(items[1]))?;
                let channel = channel
                    .ok_or_else(|| missing(items[2]))?
                    .parse()
                    .map_err(|_| "hotspot-channel 应当是 0 至 255 的整数")?;
                let hotspot = Hotspot::new(&name, &password, channel, address)
                    .map_err(|unusable| format!("热点无法使用：{unusable}"))?;
                Some(hotspot)
            }
            false => None,
        };
        let bus = given.take("bus").unwrap_or(BUS.to_string());
        if bus.is_empty() {
            return Err("bus 应当是一个套接字的路径".to_string());
        }
        let interval = match given.take("bluetooth-sniff-interval") {
            Some(millis) => Some(millis.parse().ok().and_then(Interval::from_millis).ok_or(
                format!(
                    "bluetooth-sniff-interval 应当是 {} 至 {} 的整数",
                    Interval::SHORTEST,
                    Interval::LONGEST
                ),
            )?),
            None => None,
        };
        let casting = match (given.take("bluetooth-while-casting").as_deref(), interval) {
            (None | Some("quiet"), interval) => Casting::Quiet(interval.unwrap_or_default()),
            (Some("keep"), None) => Casting::Keep,
            (Some("keep"), Some(_)) => {
                let only = "bluetooth-sniff-interval 只在 bluetooth-while-casting 为 quiet 时使用";
                return Err(only.to_string());
            }
            (Some(_), _) => return Err("bluetooth-while-casting 应当是 quiet 或 keep".to_string()),
        };
        let (shortest, longest) = (SHORTEST_WINDOW.as_secs(), WINDOW.as_secs());
        let window = match given.take("pairing-window") {
            Some(seconds) => {
                let seconds = seconds.parse().ok();
                seconds
                    .filter(|seconds| (shortest..=longest).contains(seconds))
                    .ok_or(format!(
                        "pairing-window 应当是 {shortest} 至 {longest} 的整数"
                    ))?
            }
            None => longest,
        };
        Ok(Bluetooth {
            bus: bus.into(),
            hotspot,
            casting,
            window: Duration::from_secs(window),
            panel: Panel::parse(given)?,
        })
    }
}
