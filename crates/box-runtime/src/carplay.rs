//! CarPlay 接入时朝手机的一侧：转接盒对手机扮演车机。
//!
//! - 须保留到下一次上电的内容有三种：配件的长期身份（[`IDENTITY`]）、已配对的手机（[`PHONES`]），
//!   以及使用者在配置页上更改过的设定（[`PREFERENCES`]）。
//!   运行环境在启动时读回三者（[`restore`]），用于组装；已配对的手机有变化时，状态机把整份记录交给
//!   配对记录的存放处。
//! - 名称、配对口令与已配对的手机在组装时给出。使用者在配置页上提出更改时，运行环境把更改之后的内容
//!   保存到存放处（[`amend`]），然后重新读回并重新组装。
//! - 手机经 Wi‑Fi 接入之前须先在网络上找到转接盒：公布的服务由 [`service`] 给出（见 [`crate::discovery`]）。
//! - 无线 CarPlay 须经配件通道请求手机发起（[`invited`]）：CarPlay 扮演车机的状态机与配件通道上配件一侧的
//!   状态机并排，手机的去留由 `box_supervisor::Usher` 转告给后者。下方自左至右依次是：朝手机的字节流、
//!   朝手机的数据报、配对记录的存放处、配件身份、配件通道的字节流、配件通道所用的配件身份；上方是内容源的边界。

use std::io;
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use box_model::endpoint::SourceEnd;
use box_ports::storage::{load, save, Disk, Fault};
use box_ports::Format;
use box_supervisor::Usher;
use box_types::{Beside, Stack};
use link_iap2::accessory::{DeviceId, Wifi};
use link_iap2::session::{self, Accessory, Invitation};
use proto_carplay::info;
use proto_carplay::receiver::{self, Receiver};
use proto_carplay::timing::Stamp;
use proto_carplay::tlv8;

use crate::console::Change;
use crate::discovery::Service;

/// 配件的长期身份，以及已配对的手机。
pub use proto_carplay::pairing::{Identity, Phones};
/// 对手机扮演车机时的设定，以及配对记录的边界。
pub use proto_carplay::receiver::{Records, Settings};

/// 配件的长期身份如何保存。
pub const IDENTITY: Format<Identity> = Format {
    name: "carplay-identity",
    version: Identity::VERSION,
    encode: Identity::encode,
    decode: Identity::decode,
};

/// 已配对的手机如何保存。
pub const PHONES: Format<Phones> = Format {
    name: "carplay-phones",
    version: Phones::VERSION,
    encode: Phones::encode,
    decode: Phones::decode,
};

/// 使用者在配置页上更改过的设定：在手机上显示的名称与配对口令。没有更改过的一项没有取值，
/// 沿用配置给出的。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub name: Option<String>,
    pub pin: Option<String>,
}

impl Preferences {
    /// 保存所用格式的版本。
    pub const VERSION: u16 = 1;
    /// 保存的各项中，名称一项的类型。
    const NAME: u8 = 1;
    /// 保存的各项中，配对口令一项的类型。
    const PIN: u8 = 2;

    /// 编码为保存所用的格式（TLV8）：更改过的各项各占一项。
    pub fn encode(&self) -> Vec<u8> {
        let items = [(Self::NAME, &self.name), (Self::PIN, &self.pin)];
        let given = items
            .into_iter()
            .filter_map(|(kind, value)| Some((kind, value.as_deref()?.as_bytes())));
        let items: Vec<(u8, &[u8])> = given.collect();
        tlv8::serialize(&items)
    }

    /// 由保存的内容解码。版本无法识别，其中有无法识别或重复的项，或某一项不是文字时没有。
    pub fn decode(version: u16, content: &[u8]) -> Option<Preferences> {
        let mut preferences = Preferences::default();
        for (kind, value) in tlv8::parse(content).ok()? {
            let slot = match kind {
                Self::NAME => &mut preferences.name,
                Self::PIN => &mut preferences.pin,
                _ => return None,
            };
            if slot.replace(String::from_utf8(value).ok()?).is_some() {
                return None;
            }
        }
        (version == Self::VERSION).then_some(preferences)
    }
}

/// 使用者更改过的设定如何保存。
pub const PREFERENCES: Format<Preferences> = Format {
    name: "carplay-preferences",
    version: Preferences::VERSION,
    encode: Preferences::encode,
    decode: Preferences::decode,
};

/// 单调时刻的起点对应的时刻，采用时间同步所用的表示。`started` 是运行环境在该起点读到的日历时刻；
/// 它早于 1970 年时按 1970 年计。
pub fn epoch(started: SystemTime) -> Stamp {
    Stamp::unix(started.duration_since(UNIX_EPOCH).unwrap_or_default())
}

/// 启动时自存放处读回的内容。
pub struct Restored {
    pub identity: Identity,
    /// 配件的身份此前尚未保存过，是本次生成并保存的。
    pub fresh: bool,
    /// 已配对的手机。无法读回时是原因：此时按没有已配对的手机处理，手机须重新配对。
    pub phones: Result<Phones, Fault>,
    /// 使用者更改过的设定。无法读回时是原因：此时按没有更改过处理，沿用配置给出的取值。
    pub preferences: Result<Preferences, Fault>,
}

impl Restored {
    /// 逐行说明读回的结果：配件的身份、已配对的手机；使用者更改过设定，或更改过的设定无法读回时另有一行。
    /// 配对口令不写出。
    pub fn lines(&self) -> Vec<String> {
        let identity = if self.fresh {
            "配件的身份：新生成并已保存"
        } else {
            "配件的身份：沿用已保存的一份"
        };
        let phones = match &self.phones {
            Ok(phones) => format!("已配对的手机：{} 部", phones.iter().count()),
            Err(fault) => format!("已配对的手机无法读回（{fault}），按没有处理"),
        };
        let preferences = match &self.preferences {
            Ok(preferences) => {
                let name = preferences.name.as_ref();
                let name = name.map(|name| format!("名称「{name}」"));
                let pin = preferences.pin.as_ref().map(|_| "配对口令".to_string());
                let changed: Vec<String> = name.into_iter().chain(pin).collect();
                let told = format!("使用者更改过的设定：{}", changed.join("、"));
                (!changed.is_empty()).then_some(told)
            }
            Err(fault) => Some(format!(
                "使用者更改过的设定无法读回（{fault}），沿用配置给出的取值"
            )),
        };
        let lines = [Some(identity.to_string()), Some(phones), preferences];
        lines.into_iter().flatten().collect()
    }

    /// 已配对的手机；无法读回时没有。
    pub fn known(&self) -> Phones {
        self.phones.as_ref().cloned().unwrap_or_default()
    }

    /// 使用者更改过的设定；无法读回时没有更改过的项。
    pub fn chosen(&self) -> Preferences {
        self.preferences.as_ref().cloned().unwrap_or_default()
    }
}

/// 自存放处读回配件的身份、已配对的手机与使用者更改过的设定。身份尚未保存过时，以 `random` 给出的
/// 随机字节生成并保存。
///
/// 配件的身份无法读回、无法生成或无法保存时返回错误：以另一份身份运行会使已配对的手机全部失效。
pub fn restore(
    disk: &mut impl Disk,
    random: impl FnOnce() -> io::Result<([u8; 16], [u8; 32])>,
) -> io::Result<Restored> {
    let (identity, fresh) = match load(disk, &IDENTITY) {
        Ok(Some(identity)) => (identity, false),
        Ok(None) => {
            let (id, secret) = random()?;
            let identity = Identity::generate(id, secret);
            save(disk, &IDENTITY, &identity)?;
            (identity, true)
        }
        Err(fault) => {
            let reason = format!("配件的身份无法读回：{fault}");
            return Err(io::Error::other(reason));
        }
    };
    let phones = load(disk, &PHONES).map(Option::unwrap_or_default);
    let preferences = load(disk, &PREFERENCES).map(Option::unwrap_or_default);
    Ok(Restored {
        identity,
        fresh,
        phones,
        preferences,
    })
}

/// 办理使用者在配置页上提出的一项更改：把更改之后的内容保存到存放处，此后读回并重新组装的转接盒采用它。
///
/// 更改名称或配对口令时，此前更改过的另一项保留；此前保存的设定无法读回时按没有更改过处理。
/// 忘记已配对的手机即保存一份空的记录。
pub fn amend(disk: &mut impl Disk, change: &Change) -> io::Result<()> {
    let kept = load(disk, &PREFERENCES).ok().flatten();
    let mut preferences = kept.unwrap_or_default();
    match change {
        Change::Name(name) => preferences.name = Some(name.clone()),
        Change::Pin(pin) => preferences.pin = Some(pin.clone()),
        Change::Forget => return save(disk, &PHONES, &Phones::new()),
    }
    save(disk, &PREFERENCES, &preferences)
}

/// 手机经 Wi‑Fi 接入之前据以找到转接盒的服务，由对手机扮演车机时的设定得出：
/// 实例的名称是在手机上显示的名称，端口是手机建立控制连接的端口。
pub fn service(carplay: &Settings) -> Service {
    let notes = info::notes(&carplay.device_id, &carplay.identity);
    let note = |(key, value): (&str, String)| (key.to_string(), value);
    Service {
        instance: carplay.name.clone(),
        kind: info::SERVICE.to_string(),
        port: receiver::CONTROL,
        txt: notes.into_iter().map(note).collect(),
    }
}

/// CarPlay 扮演车机的状态机与配件通道上配件一侧的状态机并排，其上是转告手机去留的一层。
pub type Invited =
    Stack<Beside<Receiver, Accessory>, Usher<SourceEnd, session::Command, session::Event>>;

/// 请求手机发起无线 CarPlay 所需的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wireless {
    /// 在该端口上等待手机经配件通道接入。
    pub channel: u16,
    /// 转接盒在手机将要接入的网络上的地址。
    pub address: IpAddr,
    /// 要求手机先连接的热点。手机已在同一网络时为 `None`。
    pub hotspot: Option<Wifi>,
}

/// 由设备标识的文字（六个字节的十六进制，以冒号分隔）得出硬件地址。形式不符时没有。
pub fn hardware(device_id: &str) -> Option<DeviceId> {
    let mut bytes = device_id.split(':').map(|pair| {
        let digits = pair.len() == 2 && pair.bytes().all(|digit| digit.is_ascii_hexdigit());
        u8::from_str_radix(pair, 16).ok().filter(|_| digits)
    });
    let id = [(); 6].map(|()| bytes.next().flatten());
    let [Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)] = id else {
        return None;
    };
    bytes.next().is_none().then_some([a, b, c, d, e, f])
}

/// 组装朝手机的一侧，手机须经配件通道邀请才会发起连接。
///
/// `carplay` 是对手机扮演车机时的设定，`phones` 是已配对的手机。配件在配件通道上报告的名称与硬件地址取自
/// `carplay`：手机凭邀请中的硬件地址认出网络上公布的服务，二者须是同一个标识。设备标识不是硬件地址的形式时没有。
pub fn invited(carplay: Settings, phones: Phones, wireless: Wireless) -> Option<Invited> {
    let accessory = Accessory::new(session::Settings {
        port: wireless.channel,
        name: carplay.name.clone(),
        id: hardware(&carplay.device_id)?,
    });
    let invitation = Invitation {
        address: wireless.address.to_string(),
        port: receiver::CONTROL,
        wifi: wireless.hotspot,
    };
    let usher = Usher::new(
        Vec::from([session::Command::Invite(invitation)]),
        session::Command::Joined,
        session::Command::Left,
    );
    let receiver = Receiver::new(carplay, phones);
    Some(Stack::new(Beside::new(receiver, accessory), usher))
}
