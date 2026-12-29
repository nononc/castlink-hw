//! 由命令行的各个词得出一次运行的参数。

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use box_model::video::Size;
use box_runtime::replay::Clip;
use castlink_box::config::{AndroidAuto, CarLife, CarProtocol};

/// 命令行的用法。
pub const USAGE: &str = "用法：
  castlink-box-lab play    --car <地址> --clip <文件> --size <宽>x<高> --fps <帧率> --seconds <秒数> \
                     [--package <包名>]
  castlink-box-lab convert --car <地址> --data <目录> --seconds <秒数> [--package <包名>] [--pin <口令>] \
                     [--announce <本机的地址>] [--browser <端口>|off]
  castlink-box-lab convert --protocol carlife --car <地址> --data <目录> --seconds <秒数> [--pin <口令>] \
                     [--announce <本机的地址>] [--browser <端口>|off]
  castlink-box-lab convert --phone androidauto --identity <目录> [--dial <地址>:<端口>] [--parked yes|no] \
                     [--protocol carlife] --car <地址> --data <目录> --seconds <秒数> [--package <包名>] \
                     [--browser <端口>|off]
  castlink-box-lab convert --phone carlife [--encryption yes|no] [--protocol carlife] --car <地址> \
                     --data <目录> --seconds <秒数> [--package <包名>] [--browser <端口>|off]
  castlink-box-lab phone   --box <地址> --clip <文件> --size <宽>x<高> --fps <帧率> --seconds <秒数> \
                     [--pin <口令>] [--sound media|call]
  castlink-box-lab phone   --protocol androidauto --box <地址> --clip <文件> --size <宽>x<高> --fps <帧率> \
                     --seconds <秒数>
  castlink-box-lab phone   --protocol carlife --box <地址> --clip <文件> --size <宽>x<高> --fps <帧率> \
                     --seconds <秒数>
  castlink-box-lab car     --box <地址> --seconds <秒数> [--announce <本机的地址>] [--cable yes|no]
  castlink-box-lab car     --protocol carlife --seconds <秒数>
  castlink-box-lab identity --out <目录>";
/// 未指定时邀请中报告的应用包名。
pub const PACKAGE: &str = "org.castlink.box";
/// 未指定时的配对口令。
pub const PIN: &str = "3939";
/// 未指定时浏览器接收端监听的端口：联调时默认提供浏览器接收端。
pub const BROWSER: u16 = 8080;

/// 回放接入、亿连接出：把一段码流投到亿连车机上。
pub struct Play {
    /// 车机的地址。
    pub car: IpAddr,
    /// 邀请中报告的应用包名。
    pub package: String,
    /// 回放的码流。
    pub clip: Clip,
    /// 运行的时长。
    pub duration: Duration,
}

/// 手机一侧的协议，连同只为它所用的各项参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toward {
    CarPlay {
        /// 配对口令。
        pin: String,
        /// 给出时，在网络上公布服务，手机据此找到转接盒；取值是转接盒在手机所处网络上的地址。
        announce: Option<Ipv4Addr>,
    },
    AndroidAuto(AndroidAuto),
    CarLife(CarLife),
}

/// CarPlay、Android Auto 或 CarLife 接入，亿连或 CarLife 接出：等待手机接入，使车机接入，
/// 把手机的内容转给车机。
pub struct Convert {
    /// 手机一侧的协议及其参数。
    pub phone: Toward,
    /// 车机一侧的协议。
    pub protocol: CarProtocol,
    /// 车机的地址。
    pub car: IpAddr,
    /// 亿连的邀请中报告的应用包名。
    pub package: String,
    /// 保存配件的身份、已配对的手机与使用者更改过的设定的目录，须已存在。
    pub data: PathBuf,
    /// 浏览器接收端监听的端口；`--browser off` 时不提供。
    pub browser: Option<u16>,
    /// 运行的时长。
    pub duration: Duration,
}

/// 虚拟 iPhone：接入转接盒，放映一段码流与一段声音。
pub struct Phone {
    /// 转接盒的地址。
    pub boxed: IpAddr,
    /// 放映的码流。
    pub clip: Clip,
    /// 配对口令。
    pub pin: String,
    /// 声音是一次通话：以通话的用途送出对方的声音，并使用车机的麦克风。否则以媒体的用途送出一段音调。
    pub call: bool,
    /// 运行的时长。
    pub duration: Duration,
}

/// 虚拟的 Android 手机：以 Android Auto 接入转接盒，放映一段码流与一段音调。
pub struct AndroidPhone {
    /// 转接盒的地址。
    pub boxed: IpAddr,
    /// 放映的码流。
    pub clip: Clip,
    /// 运行的时长。
    pub duration: Duration,
}

/// 虚拟 CarLife 手机：以 CarLife 接入转接盒，放映一段码流与一段音调。
pub struct CarLifePhone {
    /// 转接盒的地址。
    pub boxed: IpAddr,
    /// 放映的码流。
    pub clip: Clip,
    /// 运行的时长。
    pub duration: Duration,
}

/// 虚拟亿连车机：等待邀请，反向连接转接盒，接收画面与声音。
pub struct Car {
    /// 转接盒的地址。
    pub boxed: IpAddr,
    /// 给出时，在网络上公布车机的服务，转接盒据此找到它；取值是车机在该网络上的地址，
    /// 多播经该地址所在的接口收发。
    pub announce: Option<Ipv4Addr>,
    /// 不等待邀请，每隔一秒主动连接转接盒，如同经 USB 线缆接入的车机。
    pub cabled: bool,
    /// 运行的时长。
    pub duration: Duration,
}

/// 虚拟 CarLife 车机：等待转接盒发出的数据报，连接发出它的地址，接收画面与声音。
pub struct CarLifeCar {
    /// 运行的时长。
    pub duration: Duration,
}

/// 现生成一份自签的身份，写入一个目录：供转接盒以 Android Auto 接入虚拟手机时出示。
pub struct Forge {
    /// 写入的目录，须已存在。
    pub out: PathBuf,
}

/// 一次运行的用途及其参数。
pub enum Role {
    Play(Play),
    Convert(Convert),
    Phone(Phone),
    AndroidPhone(AndroidPhone),
    CarLifePhone(CarLifePhone),
    Car(Car),
    CarLifeCar(CarLifeCar),
    Forge(Forge),
}

/// 命令行中成对出现的 `--名称 值`。各项被读取之后从中移除，最后剩余的即为该用途不接受的参数。
struct Given(BTreeMap<String, String>);

impl Given {
    fn read(mut words: impl Iterator<Item = String>) -> Result<Given, String> {
        let mut given = BTreeMap::new();
        while let Some(name) = words.next() {
            let value = words.next().ok_or(format!("{name} 之后缺少取值"))?;
            let name = name
                .strip_prefix("--")
                .ok_or(format!("无法识别的参数 {name}"))?;
            given.insert(name.to_string(), value);
        }
        Ok(Given(given))
    }

    fn optional(&mut self, name: &str) -> Option<String> {
        self.0.remove(name)
    }

    fn needed(&mut self, name: &str) -> Result<String, String> {
        self.optional(name).ok_or(format!("缺少 --{name}"))
    }

    /// 名为 `name` 的地址，`whose` 说明它属于哪一方。
    fn address(&mut self, name: &str, whose: &str) -> Result<IpAddr, String> {
        let text = self.needed(name)?;
        text.parse()
            .map_err(|_| format!("{whose}的地址应当是一个 IP 地址"))
    }

    /// `--announce` 给出的地址；没有该项时为 `None`。
    fn announce(&mut self) -> Result<Option<Ipv4Addr>, String> {
        let address = |text: String| {
            text.parse()
                .map_err(|_| "公布所用的地址应当是一个 IPv4 地址")
        };
        Ok(self.optional("announce").map(address).transpose()?)
    }

    /// `--browser` 给出的端口：没有该项时为 [`BROWSER`]，取值为 `off` 时没有。
    fn browser(&mut self) -> Result<Option<u16>, String> {
        match self.optional("browser").as_deref() {
            None => Ok(Some(BROWSER)),
            Some("off") => Ok(None),
            Some(port) => match port.parse::<u16>() {
                Ok(port) if port != 0 => Ok(Some(port)),
                _ => Err("浏览器接收端的端口应当是 1 至 65535 的整数，或 off".to_string()),
            },
        }
    }

    /// `--protocol` 给出的车机一侧的协议：没有该项或取值为 `easyconn` 时是亿连，取值为 `carlife` 时是 CarLife。
    fn protocol(&mut self) -> Result<CarProtocol, String> {
        match self.optional("protocol").as_deref() {
            None | Some("easyconn") => Ok(CarProtocol::EasyConn),
            Some("carlife") => Ok(CarProtocol::CarLife),
            Some(_) => Err("车机一侧的协议应当是 easyconn 或 carlife".to_string()),
        }
    }

    /// `--phone` 给出的手机一侧的协议及其参数：没有该项或取值为 `carplay` 时是 CarPlay。
    ///
    /// CarPlay：`--pin` 给出配对口令，`--announce` 给出地址时在网络上公布服务。Android Auto：握手所出示的证书与
    /// 私钥所在的目录由 `--identity` 给出；`--dial` 给出手机的地址与端口时由转接盒主动连接；`--parked yes` 时
    /// 向手机报告车辆停驻。CarLife：`--encryption no` 时不要求手机加密内容。各项只在所属的协议之下接受。
    fn toward(&mut self) -> Result<Toward, String> {
        match self.optional("phone").as_deref() {
            None | Some("carplay") => {
                return Ok(Toward::CarPlay {
                    pin: self.optional("pin").unwrap_or(PIN.to_string()),
                    announce: self.announce()?,
                });
            }
            Some("androidauto") => {}
            Some("carlife") => {
                let encrypts = match self.optional("encryption").as_deref() {
                    None | Some("yes") => true,
                    Some("no") => false,
                    Some(_) => return Err("--encryption 应当是 yes 或 no".to_string()),
                };
                return Ok(Toward::CarLife(CarLife { encrypts }));
            }
            Some(_) => {
                return Err("手机一侧的协议应当是 carplay、androidauto 或 carlife".to_string());
            }
        }
        let phone = match self.optional("dial") {
            Some(phone) => Some(
                phone
                    .parse()
                    .map_err(|_| "手机的地址应当形如 192.0.2.7:5277")?,
            ),
            None => None,
        };
        let parked = match self.optional("parked").as_deref() {
            None | Some("no") => false,
            Some("yes") => true,
            Some(_) => return Err("--parked 应当是 yes 或 no".to_string()),
        };
        Ok(Toward::AndroidAuto(AndroidAuto {
            identity: self.needed("identity")?.into(),
            phone,
            parked,
        }))
    }

    /// `--sound` 给出的声音是否是一次通话：没有该项或取值为 `media` 时不是，取值为 `call` 时是。
    fn call(&mut self) -> Result<bool, String> {
        match self.optional("sound").as_deref() {
            None | Some("media") => Ok(false),
            Some("call") => Ok(true),
            Some(_) => Err("声音应当是 media 或 call".to_string()),
        }
    }

    fn duration(&mut self) -> Result<Duration, String> {
        let seconds = number(&self.needed("seconds")?, "秒数")?;
        Ok(Duration::from_secs(seconds.into()))
    }

    /// 由 `--clip`、`--size`、`--fps` 三项读取码流文件。
    fn clip(&mut self) -> Result<Clip, String> {
        let path = self.needed("clip")?;
        let size = self.needed("size")?;
        let (width, height) = size.split_once('x').ok_or("画面的大小应当形如 1904x672")?;
        let size = Size {
            width: number(width, "宽")?,
            height: number(height, "高")?,
        };
        let frame_rate = self
            .needed("fps")?
            .parse::<u8>()
            .map_err(|_| "帧率应当是 1 至 255 的整数")?;
        let stream = std::fs::read(&path).map_err(|error| format!("无法读取 {path}：{error}"))?;
        Clip::new(size, frame_rate, &stream).map_err(|reason| format!("码流不可用：{reason:?}"))
    }

    /// 各项均已读取：仍有剩余时，指出其中一项。
    fn done(self) -> Result<(), String> {
        match self.0.into_keys().next() {
            Some(name) => Err(format!("无法识别的参数 --{name}")),
            None => Ok(()),
        }
    }
}

fn number(text: &str, what: &str) -> Result<u16, String> {
    text.parse().map_err(|_| format!("{what}不是整数：{text}"))
}

fn play(given: &mut Given) -> Result<Role, String> {
    Ok(Role::Play(Play {
        clip: given.clip()?,
        car: given.address("car", "车机")?,
        package: given.optional("package").unwrap_or(PACKAGE.to_string()),
        duration: given.duration()?,
    }))
}

fn convert(given: &mut Given) -> Result<Role, String> {
    let phone = given.toward()?;
    let protocol = given.protocol()?;
    // 应用包名只用于亿连的邀请：车机一侧是其他协议时不接受该项。
    let package = match protocol {
        CarProtocol::EasyConn => given.optional("package"),
        CarProtocol::CarLife => None,
    };
    Ok(Role::Convert(Convert {
        phone,
        protocol,
        car: given.address("car", "车机")?,
        package: package.unwrap_or(PACKAGE.to_string()),
        data: given.needed("data")?.into(),
        browser: given.browser()?,
        duration: given.duration()?,
    }))
}

fn phone(given: &mut Given) -> Result<Role, String> {
    // Android Auto 与 CarLife 的虚拟手机没有配对口令，声音只以媒体的用途送出：不接受这两项。
    match given.optional("protocol").as_deref() {
        None | Some("carplay") => {}
        Some("androidauto") => {
            return Ok(Role::AndroidPhone(AndroidPhone {
                clip: given.clip()?,
                boxed: given.address("box", "转接盒")?,
                duration: given.duration()?,
            }));
        }
        Some("carlife") => {
            return Ok(Role::CarLifePhone(CarLifePhone {
                clip: given.clip()?,
                boxed: given.address("box", "转接盒")?,
                duration: given.duration()?,
            }));
        }
        Some(_) => return Err("手机的协议应当是 carplay、androidauto 或 carlife".to_string()),
    }
    Ok(Role::Phone(Phone {
        clip: given.clip()?,
        boxed: given.address("box", "转接盒")?,
        pin: given.optional("pin").unwrap_or(PIN.to_string()),
        call: given.call()?,
        duration: given.duration()?,
    }))
}

fn car(given: &mut Given) -> Result<Role, String> {
    // CarLife 的车机由转接盒发出的数据报得知转接盒的地址，也不公布服务：只接受运行的时长。
    if given.protocol()? == CarProtocol::CarLife {
        let duration = given.duration()?;
        return Ok(Role::CarLifeCar(CarLifeCar { duration }));
    }
    Ok(Role::Car(Car {
        boxed: given.address("box", "转接盒")?,
        announce: given.announce()?,
        cabled: match given.optional("cable").as_deref() {
            None | Some("no") => false,
            Some("yes") => true,
            Some(_) => return Err("--cable 应当是 yes 或 no".to_string()),
        },
        duration: given.duration()?,
    }))
}

fn forge(given: &mut Given) -> Result<Role, String> {
    Ok(Role::Forge(Forge {
        out: given.needed("out")?.into(),
    }))
}

/// 由命令行的各个词（不含程序名）得出一次运行的用途及其参数，其间读取码流文件。无法得出时返回原因。
pub fn role(mut words: impl Iterator<Item = String>) -> Result<Role, String> {
    let purpose = words.next().ok_or("缺少用途")?;
    let read = match purpose.as_str() {
        "play" => play,
        "convert" => convert,
        "phone" => phone,
        "car" => car,
        "identity" => forge,
        other => return Err(format!("无法识别的用途 {other}")),
    };
    let mut given = Given::read(words)?;
    let role = read(&mut given)?;
    given.done()?;
    Ok(role)
}
