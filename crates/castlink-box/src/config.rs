//! 配置：转接盒运行所需的各项设定，由一份文本文件给出。
//!
//! 文件每行一项，形如 `名称 = 取值`；名称与取值两端的空白不计，空行与以 `#` 开头的行不计。各项如下：
//!
//! | 名称 | 含义 | 未给出时 |
//! | --- | --- | --- |
//! | `name` | 在手机上显示的名称；使用者在配置页上更改之后以更改的为准 | 必须给出 |
//! | `device-id` | 设备标识：六个字节的十六进制，以冒号分隔 | 必须给出 |
//! | `pin` | 配对口令；使用者在配置页上更改之后以更改的为准 | 必须给出 |
//! | `data` | 保存配件的身份与已配对的手机的目录，须已存在 | 必须给出 |
//! | `car` | 车机的地址 | 在所处的网络上查找车机 |
//! | `neighbours` | 邻居表所在的文件，格式同 Linux 的 `/proc/net/arp`；查找车机时另行试探其中各台主机的邀请端口 | 不试探 |
//! | `package` | 邀请车机时报告的应用包名 | [`PACKAGE`] |
//! | `screen-width-mm` | 屏幕的物理宽度，单位为毫米 | 按默认的宽度报告 |
//! | `right-hand-drive` | 方向盘是否位于右侧：`yes` 或 `no` | `no` |
//! | `host` | 转接盒在网络上的主机名 | [`HOST`] |
//! | `announce` | 转接盒在手机所处网络上的地址；给出时在该网络上公布服务 | 不公布 |
//! | `multicast` | 公布服务与查找车机所用的多播经该本机地址所在的接口收发，通常与 `announce` 相同 | 由操作系统按路由选取接口 |
//! | `page` | 配置页监听的端口；给出时可以用浏览器打开转接盒的地址，查看它的状态并更改设定 | 不提供配置页 |
//! | `browser` | 浏览器接收端监听的端口；给出时可以用浏览器打开转接盒的地址加该端口，观看投屏并以触摸或鼠标操作 | 不提供浏览器接收端 |

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use box_runtime::carplay::hardware;

/// 未给出时邀请车机所报告的应用包名。
pub const PACKAGE: &str = "org.castlink.box";
/// 未给出时转接盒在网络上的主机名。
pub const HOST: &str = "castlink";

/// 转接盒运行所需的各项设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// 在手机上显示的名称。
    pub name: String,
    /// 设备标识，格式同以冒号分隔的 MAC 地址。
    pub device_id: String,
    /// 配对口令。
    pub pin: String,
    /// 保存配件的身份与已配对的手机的目录，须已存在。
    pub data: PathBuf,
    /// 车机的地址。没有给出时在所处的网络上查找车机。
    pub car: Option<IpAddr>,
    /// 邻居表所在的文件。给出时，查找车机期间另行试探其中各台主机的邀请端口。
    pub neighbours: Option<PathBuf>,
    /// 邀请车机时报告的应用包名。
    pub package: String,
    /// 屏幕的物理宽度，单位为毫米；为零时按默认的宽度报告。
    pub width_mm: u16,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
    /// 转接盒在网络上的主机名。
    pub host: String,
    /// 给出时，在网络上公布服务；取值是转接盒在手机所处网络上的地址。
    pub announce: Option<Ipv4Addr>,
    /// 给出时，公布服务与查找车机所用的多播经该本机地址所在的接口收发；没有给出时由操作系统按路由选取接口。
    pub multicast: Option<Ipv4Addr>,
    /// 给出时，在该端口上提供配置页。
    pub page: Option<u16>,
    /// 给出时，在该端口上提供浏览器接收端。
    pub browser: Option<u16>,
}

/// 各项的名称，按说明中的次序。
const NAMES: [&str; 14] = [
    "name",
    "device-id",
    "pin",
    "data",
    "car",
    "neighbours",
    "package",
    "screen-width-mm",
    "right-hand-drive",
    "host",
    "announce",
    "multicast",
    "page",
    "browser",
];

/// 文件中给出的各项取值，次序同 [`NAMES`]。
struct Given([Option<String>; NAMES.len()]);

impl Given {
    /// 逐行读取。无法读取时返回原因，其中指明行号。
    fn read(text: &str) -> Result<Given, String> {
        let mut given = Given(Default::default());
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
}

impl Config {
    /// 由配置文件的内容得出各项设定。无法得出时返回原因。
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut given = Given::read(text)?;
        let device_id = given.needed("device-id")?;
        if hardware(&device_id).is_none() {
            return Err("device-id 应当是以冒号分隔的六个字节，例如 02:00:5E:10:00:01".to_string());
        }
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
        let width_mm = match given.take("screen-width-mm") {
            Some(width) => width
                .parse()
                .map_err(|_| "screen-width-mm 应当是 0 至 65535 的整数")?,
            None => 0,
        };
        let right_hand_drive = match given.take("right-hand-drive").as_deref() {
            None | Some("no") => false,
            Some("yes") => true,
            Some(_) => return Err("right-hand-drive 应当是 yes 或 no".to_string()),
        };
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
        Ok(Config {
            name: given.needed("name")?,
            device_id,
            pin: given.needed("pin")?,
            data: given.needed("data")?.into(),
            car,
            neighbours,
            package: given.take("package").unwrap_or(PACKAGE.to_string()),
            width_mm,
            right_hand_drive,
            host: given.take("host").unwrap_or(HOST.to_string()),
            announce,
            multicast,
            page,
            browser,
        })
    }
}
