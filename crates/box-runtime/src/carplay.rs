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
//!   只接纳应邀而来的手机：邀请失效或用尽之后才来的留在门外，邀请再次发出之后才报告给会话。

use std::io;
use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
use crate::facing::{Hosting, Untold};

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
        let preferences = changed(&self.preferences);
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

/// 说明读回的使用者更改过的设定：更改过哪几项，或无法读回的原因。没有更改过时没有。配对口令不写出。
pub fn changed(preferences: &Result<Preferences, Fault>) -> Option<String> {
    match preferences {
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
    }
}

/// 自存放处读回使用者更改过的设定。尚未保存过时没有更改过的项。
pub fn preferred(disk: &mut impl Disk) -> Result<Preferences, Fault> {
    load(disk, &PREFERENCES).map(Option::unwrap_or_default)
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
    let preferences = preferred(disk);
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

/// 手机经网络自行接入时朝手机的一侧：CarPlay 扮演车机的状态机。下方自左至右依次是：朝手机的字节流、
/// 朝手机的数据报、配对记录的存放处、配件身份。
pub type Direct = Receiver;

/// 组装朝手机的一侧，手机经网络自行接入。`carplay` 是对手机扮演车机时的设定，`phones` 是已配对的手机。
pub fn direct(carplay: Settings, phones: Phones) -> Direct {
    Receiver::new(carplay, phones)
}

/// CarPlay 扮演车机的状态机与配件通道上配件一侧的状态机并排，其上是转告手机去留的一层。
pub type Invited =
    Stack<Beside<Receiver, Accessory>, Usher<SourceEnd, session::Command, session::Event>>;

impl Hosting for Direct {
    type Host = Untold;

    fn host(&self) -> &Untold {
        &Untold
    }

    fn receiver(&self) -> Option<&Receiver> {
        Some(self)
    }
}

impl Hosting for Invited {
    type Host = Untold;

    fn host(&self) -> &Untold {
        &Untold
    }

    fn receiver(&self) -> Option<&Receiver> {
        Some(self.lower().left())
    }
}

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

/// 手机确认收到邀请之后经过该时长，手机才被接纳：在此之前接入的留在门外，到该时刻才接纳。
///
/// 手机须先得知邀请，其后才得到应答。以一部真实的手机联调时，应答先于邀请到达手机、或与之几乎同时到达的
/// 几次，会话建立之后均没有画面。邀请经配件通道送达手机所需的时间并不固定，见到过两秒；手机的确认则说明
/// 它已收到，此后再经过该时长，手机有时间处理该邀请。邀请已发出而手机尚未确认时接入的手机未必是应邀而来：
/// 它可能在得知邀请之前自行接入，因此同样等到该时刻。
pub const SETTLE: Duration = Duration::from_secs(1);

/// 配件通道上报的事件说明邀请此刻是否有效：邀请发出之后有效，发出该邀请的连接结束之后失效。
/// 应邀而来的手机离开之后邀请同样不再有效，由 `Usher` 自行得出。
fn standing(event: &session::Event) -> Option<bool> {
    match event {
        session::Event::Invited => Some(true),
        session::Event::Ended(_) => Some(false),
        session::Event::Linked
        | session::Event::Authenticated
        | session::Event::Identified
        | session::Event::Available
        | session::Event::Delivered => None,
    }
}

/// 配件通道上报的事件是否说明已发出的邀请送达了手机：手机确认收到了带有邀请的包。
fn reached(event: &session::Event) -> bool {
    matches!(event, session::Event::Delivered)
}

/// 组装朝手机的一侧，手机须经配件通道邀请才会发起连接。
///
/// `carplay` 是对手机扮演车机时的设定，`phones` 是已配对的手机。配件在配件通道上报告的名称与硬件地址取自
/// `carplay`：手机凭邀请中的硬件地址认出网络上公布的服务，二者须是同一个标识。设备标识不是硬件地址的形式时没有。
///
/// 只接纳应邀而来的手机，一次邀请只接纳一部。以一部真实的手机联调时观察到：手机收到邀请之后建立的第一条连接
/// 可以投屏；该连接约一分钟得不到应答、或在得到应答之前被关闭时，手机不待新的邀请即自行再来，这样建立的会话
/// 始终没有画面，手机也不会自行离开，把它的连接关闭，它立即再来；收到邀请之后、建立连接之前配件通道断开的
/// 手机稍后按已失效的邀请前来时也是如此。新的邀请送达之后，它此前自行建立的连接可以投屏。手机一侧的原因尚未查明。
/// 不是应邀而来的手机因此留在门外：它的能力在邀请再次发出、手机确认收到并经过 [`SETTLE`] 之后才报告给会话，
/// 手机在此之前等待应答。没有接收端期间，手机约每分钟因等不到应答而离开一次，配件通道随即再次邀请。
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
    let usher = usher.admitting_the_invited(standing, reached, SETTLE);
    let receiver = Receiver::new(carplay, phones);
    Some(Stack::new(Beside::new(receiver, accessory), usher))
}

#[cfg(test)]
mod tests {
    use link_iap2::session::Reason;

    use super::*;

    #[test]
    fn an_invitation_stands_from_the_time_it_is_sent_until_its_connection_ends() {
        assert_eq!(standing(&session::Event::Invited), Some(true));
        let ended = session::Event::Ended(Reason::PeerClosed);
        assert_eq!(standing(&ended), Some(false));

        // 连接建立过程中的各步与邀请是否有效无关：手机在场期间配件通道重新建立时，并没有新的邀请。
        let steps = [
            session::Event::Linked,
            session::Event::Authenticated,
            session::Event::Identified,
            session::Event::Available,
            session::Event::Delivered,
        ];
        for step in steps {
            assert_eq!(standing(&step), None, "{step:?}");
        }
        assert_eq!(SETTLE, Duration::from_secs(1));
    }

    #[test]
    fn an_invitation_has_reached_the_phone_once_the_phone_acknowledges_it() {
        assert!(reached(&session::Event::Delivered));

        // 发出邀请只说明它已发出。
        let others = [
            session::Event::Invited,
            session::Event::Available,
            session::Event::Ended(Reason::PeerClosed),
        ];
        for other in others {
            assert!(!reached(&other), "{other:?}");
        }
    }
}
