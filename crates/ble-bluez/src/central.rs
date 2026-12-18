//! BlueZ 上中心一侧的后端：经 D-Bus 驱动 `bluetoothd` 查找、连接、订阅与写入。
//!
//! [`Bluez`] 实现 `ble-central` 的 [`Backend`]。查找期间的差错一律不上报：与总线或 `bluetoothd` 的往来中断、
//! 没有网卡、调用被拒绝或在时限之内没有应答、连接未能建立时，停止查找、断开设备，等待一段时间之后重新尝试。
//! 连接建立之后的差错报成一次结束。时刻、与总线的连接以及等待的唤醒由 [`Host`] 提供。
//!
//! 一次尝试的步骤：列出 `bluetoothd` 的对象，取得网卡与已知提供所查找服务的设备；网卡未上电时令其上电；
//! 按服务查找；收到一台提供该服务的设备的广播时停止查找，经低功耗与之连接；连接建立、服务解析完成之后，
//! 取得所查找服务下的特征，报告已连接。

use std::collections::{HashMap, VecDeque};
use std::io;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use ble_central::{Backend, Event};
use box_types::attribute::central::Ending;
use box_types::attribute::{Characteristic, Uuid, MAX_VALUE};
use bytes::{Bytes, BytesMut};
use zbus::message::{Message, Type};
use zbus::{DynamicType, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::Dbus;

/// 一次调用等待应答的时限。
pub const REPLY: Duration = Duration::from_secs(5);
/// 与一台外设建立连接的时限。长于 `bluetoothd` 自身放弃的时限，后者先到时，该步骤由它的应答结束。
pub const LINK: Duration = Duration::from_secs(30);
/// 连接建立之后，服务解析完成的时限。
pub const RESOLVE: Duration = Duration::from_secs(15);
/// 订阅通知或写入一段等待外设应答的时限。
pub const GATT: Duration = Duration::from_secs(10);
/// 一次尝试没有成功之后，到下一次尝试的间隔。
pub const REST: Duration = Duration::from_secs(2);
/// 查找持续这段时间而没有结果时，停止并重新开始：查找被其他原因停止而没有通知时，由此恢复。
pub const RESCAN: Duration = Duration::from_secs(60);
/// 连接建立之后才发现没有所查找的服务的设备，在这段时间之内不再与之连接。
pub const SHUN: Duration = Duration::from_secs(60);
/// 断开之后保留与总线的连接的时长：停止查找、断开设备的调用在此期间送达，此后关闭连接。
pub const LINGER: Duration = Duration::from_secs(2);

/// 没有给出传输单元时单次写入的字节数上限：默认的传输单元为 23 字节，其中 3 字节为首部。
const SMALLEST: usize = 20;
/// 记下的提供所查找服务的设备的个数上限。
const OFFERING: usize = 32;

const BLUEZ: &str = "org.bluez";
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
/// 设备的低功耗一路。经它建立的连接只走低功耗；`bluetoothd` 未开启实验接口时没有它的方法。
const BEARER: &str = "org.bluez.Bearer.LE1";
const SERVICE: &str = "org.bluez.GattService1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

/// 对象上没有所调用的方法或接口时，出错应答的名称。
const UNKNOWN: [&str; 2] = [
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownInterface",
];

/// 要求总线转来 `bluetoothd` 的信号。
const SIGNALS: &str = "type='signal',sender='org.bluez'";
/// 要求总线在 `bluetoothd` 出现或退出时告知。
const OWNER: &str = "type='signal',sender='org.freedesktop.DBus',\
                     interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez'";

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;
type Objects = HashMap<OwnedObjectPath, Interfaces>;

/// 后端所处的环境。
pub trait Host {
    /// 与总线建立一条连接。此后该连接的套接字有动静时，须再次询问本后端。
    fn connect(&mut self) -> io::Result<Dbus>;
    /// 此刻的单调时刻。
    fn now(&mut self) -> Instant;
    /// 至迟在 `at` 再次询问本后端。只对下一次等待有效，后端在每次被询问时重新提出。
    fn recall(&mut self, at: Instant);
}

/// 一条调用的应答的用途。停止查找与断开设备的调用不等待应答，不在其列。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// 要求总线转来信号。
    Matched,
    /// 列出对象，以取得网卡与设备。
    Listed,
    /// 令网卡上电。
    Powered,
    /// 设定查找的条件。
    Filtered,
    /// 开始查找。
    Started,
    /// 经低功耗一路与设备建立连接。
    Linked,
    /// 以不指定哪一路的方式与设备建立连接。
    LinkedAny,
    /// 列出对象，以取得特征。
    Enumerated,
    /// 订阅通知。
    Subscribed,
    /// 写入一段。
    Written,
}

impl Role {
    /// 等待应答的时限。
    fn within(self) -> Duration {
        match self {
            Role::Linked | Role::LinkedAny => LINK,
            Role::Subscribed | Role::Written => GATT,
            Role::Matched
            | Role::Listed
            | Role::Powered
            | Role::Filtered
            | Role::Started
            | Role::Enumerated => REPLY,
        }
    }
}

/// 一条尚未得到应答的调用。
struct Call {
    serial: NonZeroU32,
    role: Role,
    /// 至迟此刻须有应答。
    deadline: Instant,
}

/// 所查找服务下的一条特征。
struct Found {
    uuid: Uuid,
    path: String,
    notifies: bool,
    writes: bool,
    /// 写入是否由外设应答。
    responds: bool,
    /// 该特征所在连接的传输单元，`bluetoothd` 给出时有。
    unit: Option<u16>,
    /// 是否已要求订阅它的通知。
    subscribed: bool,
}

/// 一条已建立的连接。
struct Link {
    device: String,
    found: Vec<Found>,
}

/// 后端所处的步骤。
enum Step {
    /// 没有在查找，也没有连接。
    Idle,
    /// 上一次尝试没有成功，等待下一次。
    Resting,
    /// 已要求列出对象。
    Listing,
    /// 已要求网卡上电。
    Powering,
    /// 正在查找。
    Scanning,
    /// 已要求与设备建立连接。
    Linking { device: String },
    /// 已要求列出对象，以得知服务是否解析完成并取得特征。
    Enumerating { device: String },
    /// 连接已建立，等待服务解析完成。
    Resolving { device: String },
    /// 已连接。
    Connected(Link),
}

impl Step {
    /// 该步骤所针对的设备。
    fn device(&self) -> Option<&str> {
        match self {
            Step::Linking { device }
            | Step::Enumerating { device }
            | Step::Resolving { device } => Some(device),
            Step::Connected(link) => Some(&link.device),
            Step::Idle | Step::Resting | Step::Listing | Step::Powering | Step::Scanning => None,
        }
    }

    /// 是否处于查找并连接的过程之中。
    fn finding(&self) -> bool {
        !matches!(self, Step::Idle | Step::Connected(_))
    }
}

/// BlueZ 上中心一侧的后端。
pub struct Bluez<H> {
    host: H,
    bus: Option<Dbus>,
    /// 所查找的服务。
    service: Uuid,
    step: Step,
    /// 步骤自身的时刻：空闲时为关闭与总线的连接的时刻，等待下一次尝试时为开始的时刻，
    /// 查找与等待服务解析时为放弃该步骤的时刻。其余各步只等待调用的应答，没有自身的时刻。
    until: Option<Instant>,
    /// 所用的网卡。尚未列出对象时为空。
    adapter: String,
    /// 已知提供所查找服务的设备。
    offering: Vec<String>,
    /// 暂不与之连接的设备，各自到某一时刻为止。每一项来自一次建立了的连接，其数量因此受这段时长所限。
    shunned: Vec<(String, Instant)>,
    /// 尚未得到应答的调用。步骤被放弃、或转为与设备建立连接时清空，
    /// 此前的调用的应答因此不再被处理。
    calls: Vec<Call>,
    events: VecDeque<Event>,
}

impl<H: Host> Bluez<H> {
    /// 处于环境 `host` 中的后端。要求连接之前不与总线往来。
    pub fn new(host: H) -> Self {
        Bluez {
            host,
            bus: None,
            service: Uuid(0),
            step: Step::Idle,
            until: None,
            adapter: String::new(),
            offering: Vec::new(),
            shunned: Vec::new(),
            calls: Vec::new(),
            events: VecDeque::new(),
        }
    }

    /// 向 `bluetoothd` 发出一条调用。
    fn call<A>(&mut self, path: &str, interface: &str, member: &str, body: &A, role: Role)
    where
        A: serde::Serialize + DynamicType,
    {
        self.send(BLUEZ, path, interface, member, body, role);
    }

    /// 发出一条调用并记下它，应答按 `role` 处理。无法发出时放弃与总线的连接，由 [`Bluez::mend`] 处理后果。
    fn send<A>(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: &A,
        role: Role,
    ) where
        A: serde::Serialize + DynamicType,
    {
        let Some(bus) = self.bus.as_mut() else {
            return;
        };
        match bus.call(destination, path, interface, member, body) {
            Ok(serial) => {
                let deadline = self.host.now() + role.within();
                self.calls.push(Call {
                    serial,
                    role,
                    deadline,
                });
            }
            Err(_) => self.bus = None,
        }
    }

    /// 向 `bluetoothd` 发出一条不带参数、不等待应答的调用：停止查找，或断开设备。
    fn tell(&mut self, path: &str, interface: &str, member: &str) {
        if let Some(bus) = self.bus.as_mut() {
            if bus.call(BLUEZ, path, interface, member, &()).is_err() {
                self.bus = None;
            }
        }
    }

    /// 转入步骤 `step`。
    fn enter(&mut self, step: Step, until: Option<Instant>) {
        self.step = step;
        self.until = until;
    }

    /// 开始一次尝试：没有与总线的连接时建立一条，然后列出 `bluetoothd` 的对象。
    fn attempt(&mut self) {
        self.adapter.clear();
        self.offering.clear();
        if self.bus.is_none() {
            match self.host.connect() {
                Ok(bus) => self.bus = Some(bus),
                Err(_) => return self.rest(),
            }
            for rule in [SIGNALS, OWNER] {
                self.send(BUS, BUS_PATH, BUS, "AddMatch", &rule, Role::Matched);
            }
        }
        self.call("/", MANAGER, "GetManagedObjects", &(), Role::Listed);
        self.enter(Step::Listing, None);
    }

    /// 本次尝试没有成功：等待一段时间之后再试。
    fn rest(&mut self) {
        let until = self.host.now() + REST;
        self.enter(Step::Resting, Some(until));
    }

    /// 转为空闲。与总线的连接保留一段时间，使停止查找、断开设备的调用送达。
    fn idle(&mut self) {
        let until = match self.bus {
            Some(_) => Some(self.host.now() + LINGER),
            None => None,
        };
        self.enter(Step::Idle, until);
    }

    /// 释放：停止查找，断开正在连接或已连接的设备。此前的调用的应答不再被处理。
    fn release(&mut self) {
        if matches!(self.step, Step::Scanning) {
            let adapter = self.adapter.clone();
            self.tell(&adapter, ADAPTER, "StopDiscovery");
        }
        if let Some(device) = self.step.device().map(str::to_string) {
            self.tell(&device, DEVICE, "Disconnect");
        }
        self.calls.clear();
    }

    /// 当前的步骤无法继续。查找期间释放并稍后再试，不上报；已连接时释放并报告结束。
    fn falter(&mut self, ending: Ending) {
        match self.step {
            Step::Idle => {}
            Step::Connected(_) => {
                self.release();
                self.events.push_back(Event::Ended(ending));
                self.idle();
            }
            _ => {
                self.release();
                self.rest();
            }
        }
    }

    /// 与总线的连接已失去、而当前的步骤需要它时，按无法继续处理。
    fn mend(&mut self) {
        let needed = !matches!(self.step, Step::Idle | Step::Resting);
        if self.bus.is_none() && needed {
            self.falter(Ending::Lost);
        }
    }

    /// 处理总线上已到达的消息与已到达的时刻，直到有一件事可报，或此刻没有更多可做的。
    fn turn(&mut self) {
        while self.events.is_empty() {
            let Some(bus) = self.bus.as_mut() else {
                break;
            };
            match bus.recv() {
                Ok(Some(message)) => self.observe(&message),
                Ok(None) => break,
                Err(_) => self.bus = None,
            }
            self.mend();
        }
        let now = self.host.now();
        self.tick(now);
        self.mend();
        if let Some(at) = self.deadline() {
            self.host.recall(at);
        }
    }

    /// 最早的一个时限。
    fn deadline(&self) -> Option<Instant> {
        let calls = self.calls.iter().map(|call| call.deadline);
        calls.chain(self.until).min()
    }

    /// 处理已到达的时刻。
    fn tick(&mut self, now: Instant) {
        if self.calls.iter().any(|call| now >= call.deadline) {
            return self.falter(Ending::Lost);
        }
        if self.until.is_some_and(|until| now >= until) {
            match self.step {
                Step::Idle => {
                    self.bus = None;
                    self.until = None;
                }
                Step::Resting => self.attempt(),
                // 查找持续了一段时间而没有结果，或服务在时限之内没有解析完成。
                _ => self.falter(Ending::Lost),
            }
        }
    }

    /// 处理总线上的一条消息。
    fn observe(&mut self, message: &Message) {
        match message.message_type() {
            Type::MethodReturn | Type::Error => self.answered(message),
            Type::Signal => self.signalled(message),
            _ => {}
        }
    }

    /// 处理一条应答。不是当前步骤中的调用的应答不作处理。
    fn answered(&mut self, message: &Message) {
        let header = message.header();
        let serial = header.reply_serial();
        let Some(at) = self
            .calls
            .iter()
            .position(|call| Some(call.serial) == serial)
        else {
            return;
        };
        let role = self.calls.swap_remove(at).role;
        if message.message_type() == Type::Error {
            let name = header.error_name().map_or("", |name| name.as_str());
            return self.refused(role, name, message);
        }
        match role {
            Role::Listed => self.listed(message),
            Role::Powered => self.scan(),
            Role::Linked | Role::LinkedAny => self.linked(),
            Role::Enumerated => self.enumerated(message),
            Role::Subscribed => self.events.push_back(Event::Subscribed),
            Role::Written => self.events.push_back(Event::Written),
            Role::Matched | Role::Filtered | Role::Started => {}
        }
    }

    /// 处理一条出错的应答。
    fn refused(&mut self, role: Role, name: &str, message: &Message) {
        match role {
            // 已在查找：与成功相同。
            Role::Started if name == "org.bluez.Error.InProgress" => {}
            // `bluetoothd` 没有只走低功耗的连接方法：改用不指定哪一路的连接。
            Role::Linked if UNKNOWN.contains(&name) => self.link_any(),
            Role::Linked | Role::LinkedAny if name == "org.bluez.Error.AlreadyConnected" => {
                self.linked()
            }
            Role::Subscribed | Role::Written => self.falter(ending(name, message)),
            _ => self.falter(Ending::Lost),
        }
    }

    /// 对象已列出：取得网卡与已知的设备，然后令网卡上电、与在场的设备连接，或开始查找。
    fn listed(&mut self, message: &Message) {
        let objects = message.body().deserialize::<Objects>().ok();
        let Some(survey) = objects.and_then(|objects| survey(&objects, self.service)) else {
            // 应答不合格式，或没有网卡。
            return self.falter(Ending::Lost);
        };
        self.adapter = survey.adapter;
        self.offering = survey.offering;
        let present = survey
            .present
            .into_iter()
            .find(|device| !self.shuns(device));
        match (survey.powered, present) {
            (false, _) => {
                let adapter = self.adapter.clone();
                let on = (ADAPTER, "Powered", Variant::from(true));
                self.call(&adapter, PROPERTIES, "Set", &on, Role::Powered);
                self.enter(Step::Powering, None);
            }
            (true, Some(device)) => self.link(device),
            (true, None) => self.scan(),
        }
    }

    /// 按服务开始查找。
    fn scan(&mut self) {
        let adapter = self.adapter.clone();
        let filter = HashMap::from([
            ("UUIDs", Variant::from(vec![text(self.service)])),
            ("Transport", Variant::from("le")),
        ]);
        self.call(
            &adapter,
            ADAPTER,
            "SetDiscoveryFilter",
            &filter,
            Role::Filtered,
        );
        self.call(&adapter, ADAPTER, "StartDiscovery", &(), Role::Started);
        let until = self.host.now() + RESCAN;
        self.enter(Step::Scanning, Some(until));
    }

    /// 停止查找，与设备 `device` 建立连接。
    ///
    /// 连接经设备的低功耗一路建立：外设兼有经典蓝牙、且以公开地址广播时，不指定哪一路的连接会被
    /// `bluetoothd` 建立在经典蓝牙上，其上没有所查找的服务。
    fn link(&mut self, device: String) {
        let adapter = self.adapter.clone();
        self.tell(&adapter, ADAPTER, "StopDiscovery");
        // 查找的各条调用此后不再相干：其应答不再处理，也不再等待。
        self.calls.clear();
        self.call(&device, BEARER, "Connect", &(), Role::Linked);
        self.enter(Step::Linking { device }, None);
    }

    /// 以不指定哪一路的方式与正在连接的设备建立连接。
    fn link_any(&mut self) {
        let device = self.step.device().unwrap_or_default().to_string();
        self.call(&device, DEVICE, "Connect", &(), Role::LinkedAny);
    }

    /// 此后一段时间之内不再与设备 `device` 连接。
    fn shun(&mut self, device: &str) {
        let until = self.host.now() + SHUN;
        self.shunned.push((device.to_string(), until));
    }

    /// 此刻是否不与设备 `device` 连接。
    fn shuns(&mut self, device: &str) -> bool {
        let now = self.host.now();
        self.shunned.retain(|(_, until)| now < *until);
        self.shunned.iter().any(|(shunned, _)| shunned == device)
    }

    /// 与设备的连接已建立。
    fn linked(&mut self) {
        let device = self.step.device().unwrap_or_default().to_string();
        self.enumerate(device);
    }

    /// 列出对象，以得知设备 `device` 的服务是否解析完成，并取得特征。
    fn enumerate(&mut self, device: String) {
        self.call("/", MANAGER, "GetManagedObjects", &(), Role::Enumerated);
        self.enter(Step::Enumerating { device }, None);
    }

    /// 对象已列出：服务解析完成时取得特征并报告已连接，尚未完成时等待。
    fn enumerated(&mut self, message: &Message) {
        let device = self.step.device().unwrap_or_default().to_string();
        let Ok(objects) = message.body().deserialize::<Objects>() else {
            return self.falter(Ending::Lost);
        };
        let resolved = objects
            .iter()
            .find(|(path, _)| path.as_str() == device)
            .and_then(|(_, interfaces)| interfaces.get(DEVICE))
            .map(|properties| flag(properties, "ServicesResolved") == Some(true));
        match resolved {
            Some(false) => {
                let until = self.host.now() + RESOLVE;
                self.enter(Step::Resolving { device }, Some(until));
            }
            Some(true) => match characteristics(&objects, &device, self.service) {
                Some(found) => self.established(device, found),
                // 该设备上没有所查找的服务：一段时间之内不再与之连接，以免反复打扰它。
                None => {
                    self.shun(&device);
                    self.falter(Ending::Lost);
                }
            },
            // 该设备已不存在。
            None => self.falter(Ending::Lost),
        }
    }

    /// 报告已连接。
    fn established(&mut self, device: String, found: Vec<Found>) {
        let limit = found
            .iter()
            .filter_map(|found| found.unit)
            .min()
            .map_or(SMALLEST, |unit| usize::from(unit).saturating_sub(3))
            .clamp(SMALLEST, MAX_VALUE);
        let characteristics = found
            .iter()
            .map(|found| Characteristic {
                uuid: found.uuid,
                notifies: found.notifies,
                writes: found.writes,
            })
            .collect();
        self.enter(Step::Connected(Link { device, found }), None);
        self.events.push_back(Event::Connected {
            characteristics,
            limit,
        });
    }

    /// 处理一条信号。
    fn signalled(&mut self, message: &Message) {
        let header = message.header();
        let path = header.path().map_or("", |path| path.as_str());
        let interface = header.interface().map_or("", |name| name.as_str());
        let member = header.member().map_or("", |name| name.as_str());
        let body = message.body();
        match (interface, member) {
            (MANAGER, "InterfacesAdded") => {
                if let Ok((object, interfaces)) =
                    body.deserialize::<(OwnedObjectPath, Interfaces)>()
                {
                    if let Some(properties) = interfaces.get(DEVICE) {
                        self.device(object.as_str(), properties);
                    }
                }
            }
            (MANAGER, "InterfacesRemoved") => {
                if let Ok((object, interfaces)) =
                    body.deserialize::<(OwnedObjectPath, Vec<String>)>()
                {
                    self.removed(object.as_str(), &interfaces);
                }
            }
            (PROPERTIES, "PropertiesChanged") => {
                if let Ok((interface, changed, _)) =
                    body.deserialize::<(String, Properties, Vec<String>)>()
                {
                    match interface.as_str() {
                        DEVICE => self.device(path, &changed),
                        ADAPTER => self.adapter(path, &changed),
                        CHARACTERISTIC => self.value(path, &changed),
                        _ => {}
                    }
                }
            }
            (BUS, "NameOwnerChanged") => {
                if let Ok((name, _, owner)) = body.deserialize::<(String, String, String)>() {
                    // `bluetoothd` 已退出。
                    if name == BLUEZ && owner.is_empty() {
                        self.falter(Ending::Lost);
                    }
                }
            }
            _ => {}
        }
    }

    /// 一台设备出现，或它的属性有变化。`properties` 是出现时的全部属性，或变化了的属性。
    fn device(&mut self, path: &str, properties: &Properties) {
        if self.step.device() == Some(path) {
            let resolved = matches!(self.step, Step::Resolving { .. })
                && flag(properties, "ServicesResolved") == Some(true);
            if flag(properties, "Connected") == Some(false) {
                self.falter(Ending::Lost);
            } else if resolved {
                self.enumerate(path.to_string());
            }
            return;
        }
        if !self.step.finding() || !beneath(path, &self.adapter) {
            return;
        }
        if properties.contains_key("UUIDs") {
            self.offering.retain(|known| known != path);
            if offers(properties, self.service) && self.offering.len() < OFFERING {
                self.offering.push(path.to_string());
            }
        }
        // 带有信号强度或服务列表的变化来自刚收到的广播：该设备此刻在场。
        let heard = properties.contains_key("RSSI") || properties.contains_key("UUIDs");
        let offering = self.offering.iter().any(|known| known == path);
        if heard && offering && matches!(self.step, Step::Scanning) && !self.shuns(path) {
            self.link(path.to_string());
        }
    }

    /// 一个对象的若干接口已不存在。
    fn removed(&mut self, path: &str, interfaces: &[String]) {
        let gone = |name: &str| interfaces.iter().any(|interface| interface == name);
        self.offering.retain(|known| known != path);
        let adapter = self.step.finding() && gone(ADAPTER) && path == self.adapter;
        let device = gone(DEVICE) && self.step.device() == Some(path);
        if adapter || device {
            self.falter(Ending::Lost);
        }
    }

    /// 网卡的属性有变化。
    fn adapter(&mut self, path: &str, properties: &Properties) {
        if !self.step.finding() || path != self.adapter {
            return;
        }
        let off = flag(properties, "Powered") == Some(false);
        // 查找不是应本后端的要求停止的：开始查找的调用已得到应答之后才作此判断。
        let starting = self.calls.iter().any(|call| call.role == Role::Started);
        let stopped = matches!(self.step, Step::Scanning)
            && !starting
            && flag(properties, "Discovering") == Some(false);
        if off || stopped {
            self.falter(Ending::Lost);
        }
    }

    /// 一条特征的属性有变化：已订阅的特征的值变化即一次通知。
    fn value(&mut self, path: &str, properties: &Properties) {
        let Step::Connected(link) = &self.step else {
            return;
        };
        let subscribed = link
            .found
            .iter()
            .find(|found| found.path == path && found.subscribed);
        let (Some(found), Some(value)) = (subscribed, bytes(properties, "Value")) else {
            return;
        };
        if value.len() <= MAX_VALUE {
            self.events.push_back(Event::Notified {
                characteristic: found.uuid,
                value: BytesMut::from(&value[..]),
            });
        }
    }
}

impl<H: Host> Backend for Bluez<H> {
    fn connect(&mut self, service: Uuid) {
        self.release();
        self.events.clear();
        self.shunned.clear();
        self.service = service;
        self.attempt();
        self.mend();
    }

    fn subscribe(&mut self, characteristic: Uuid) {
        let Step::Connected(link) = &mut self.step else {
            return;
        };
        let found = link
            .found
            .iter_mut()
            .find(|found| found.uuid == characteristic && found.notifies);
        let Some(found) = found else {
            return self.falter(Ending::Lost);
        };
        found.subscribed = true;
        let path = found.path.clone();
        self.call(&path, CHARACTERISTIC, "StartNotify", &(), Role::Subscribed);
        self.mend();
    }

    fn write(&mut self, characteristic: Uuid, value: Bytes) {
        let Step::Connected(link) = &self.step else {
            return;
        };
        let found = link
            .found
            .iter()
            .find(|found| found.uuid == characteristic && found.writes);
        let Some(found) = found else {
            return self.falter(Ending::Lost);
        };
        let path = found.path.clone();
        let kind = if found.responds { "request" } else { "command" };
        let options = HashMap::from([("type", Variant::from(kind))]);
        let body = (&value[..], options);
        self.call(&path, CHARACTERISTIC, "WriteValue", &body, Role::Written);
        self.mend();
    }

    fn disconnect(&mut self) {
        self.release();
        self.events.clear();
        self.idle();
    }

    fn poll(&mut self) -> Option<Event> {
        if self.events.is_empty() {
            self.turn();
        }
        self.events.pop_front()
    }
}

/// 列出的对象中与查找有关的内容。
struct Survey {
    adapter: String,
    powered: bool,
    /// 已知提供所查找服务的设备。
    offering: Vec<String>,
    /// 其中此刻在场的各台，最宜连接的在前。
    present: Vec<String>,
}

/// 自列出的对象中取得网卡与提供服务 `service` 的设备。没有网卡时没有。有多块网卡时取路径最小的。
fn survey(objects: &Objects, service: Uuid) -> Option<Survey> {
    let (adapter, properties) = objects
        .iter()
        .filter_map(|(path, interfaces)| Some((path.as_str(), interfaces.get(ADAPTER)?)))
        .min_by_key(|(path, _)| *path)?;
    let mut devices: Vec<(&str, &Properties)> = objects
        .iter()
        .filter_map(|(path, interfaces)| Some((path.as_str(), interfaces.get(DEVICE)?)))
        .filter(|(path, device)| beneath(path, adapter) && offers(device, service))
        .collect();
    devices.sort_by_key(|(path, _)| *path);
    devices.truncate(OFFERING);
    // 信号强的在前；强度相同时路径小的在前。
    let mut present: Vec<(std::cmp::Reverse<i32>, &str)> = devices
        .iter()
        .filter_map(|(path, device)| Some((std::cmp::Reverse(presence(device)?), *path)))
        .collect();
    present.sort();
    Some(Survey {
        adapter: adapter.to_string(),
        powered: flag(properties, "Powered") == Some(true),
        offering: devices.iter().map(|(path, _)| path.to_string()).collect(),
        present: present.iter().map(|(_, path)| path.to_string()).collect(),
    })
}

/// 一台设备此刻在场的程度：已连接的最高，其余按收到其广播的信号强度；既未连接、也没有收到广播的不在场。
fn presence(device: &Properties) -> Option<i32> {
    if flag(device, "Connected") == Some(true) {
        return Some(i32::MAX);
    }
    match device.get("RSSI").map(|value| &**value) {
        Some(Variant::I16(strength)) => Some(i32::from(*strength)),
        _ => None,
    }
}

/// 设备 `device` 上服务 `service` 下的特征，按路径排列。该设备上没有这项服务时没有。
fn characteristics(objects: &Objects, device: &str, service: Uuid) -> Option<Vec<Found>> {
    let offered = objects
        .iter()
        .filter(|(path, interfaces)| {
            beneath(path.as_str(), device)
                && interfaces
                    .get(SERVICE)
                    .is_some_and(|properties| identity(properties) == Some(service))
        })
        .map(|(path, _)| path.as_str())
        .min()?;
    let mut found: Vec<Found> = objects
        .iter()
        .filter_map(|(path, interfaces)| {
            let properties = interfaces.get(CHARACTERISTIC)?;
            if object(properties, "Service") != Some(offered) {
                return None;
            }
            let flags = strings(properties, "Flags");
            let has = |flag: &str| flags.contains(&flag);
            Some(Found {
                uuid: identity(properties)?,
                path: path.to_string(),
                notifies: has("notify") || has("indicate"),
                writes: has("write") || has("write-without-response"),
                responds: has("write"),
                unit: unit(properties),
                subscribed: false,
            })
        })
        .collect();
    found.sort_by(|one, other| one.path.cmp(&other.path));
    Some(found)
}

/// 出错应答所对应的结束原因。
fn ending(name: &str, message: &Message) -> Ending {
    let text = message.body().deserialize::<String>().unwrap_or_default();
    let unpaired = name == "org.bluez.Error.NotAuthorized"
        || name.starts_with("org.bluez.Error.Authentication")
        || (name == "org.bluez.Error.NotPermitted" && text == "Not paired");
    if unpaired {
        Ending::Unpaired
    } else {
        Ending::Lost
    }
}

/// 路径 `path` 是否在 `parent` 之下。
fn beneath(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// 属性 `name` 的值。
fn property<'a>(properties: &'a Properties, name: &str) -> Option<&'a Variant<'static>> {
    properties.get(name).map(|value| &**value)
}

/// 布尔属性的值。
fn flag(properties: &Properties, name: &str) -> Option<bool> {
    match property(properties, name)? {
        Variant::Bool(value) => Some(*value),
        _ => None,
    }
}

/// 字符串属性的值。
fn string<'a>(properties: &'a Properties, name: &str) -> Option<&'a str> {
    match property(properties, name)? {
        Variant::Str(value) => Some(value.as_str()),
        _ => None,
    }
}

/// 对象路径属性的值。
fn object<'a>(properties: &'a Properties, name: &str) -> Option<&'a str> {
    match property(properties, name)? {
        Variant::ObjectPath(value) => Some(value.as_str()),
        _ => None,
    }
}

/// 字符串数组属性的各项。
fn strings<'a>(properties: &'a Properties, name: &str) -> Vec<&'a str> {
    match property(properties, name) {
        Some(Variant::Array(values)) => values
            .inner()
            .iter()
            .filter_map(|value| match value {
                Variant::Str(value) => Some(value.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 字节数组属性的值。
fn bytes(properties: &Properties, name: &str) -> Option<Vec<u8>> {
    match property(properties, name)? {
        Variant::Array(values) => values
            .inner()
            .iter()
            .map(|value| match value {
                Variant::U8(byte) => Some(*byte),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// 特征所在连接的传输单元。
fn unit(properties: &Properties) -> Option<u16> {
    match property(properties, "MTU")? {
        Variant::U16(value) => Some(*value),
        _ => None,
    }
}

/// 服务或特征的标识。
fn identity(properties: &Properties) -> Option<Uuid> {
    parse(string(properties, "UUID")?)
}

/// 设备是否提供服务 `service`。
fn offers(device: &Properties, service: Uuid) -> bool {
    strings(device, "UUIDs")
        .into_iter()
        .any(|uuid| parse(uuid) == Some(service))
}

/// 标识的文字写法：小写的十六进制数字，按 8-4-4-4-12 分段。
fn text(uuid: Uuid) -> String {
    let digits = format!("{:032x}", uuid.0);
    [
        &digits[..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..],
    ]
    .join("-")
}

/// 读出文字写法的标识，大小写均可。不合写法时没有。
fn parse(text: &str) -> Option<Uuid> {
    let mut value = 0u128;
    let mut digits = 0;
    for (at, character) in text.chars().enumerate() {
        if matches!(at, 8 | 13 | 18 | 23) {
            if character != '-' {
                return None;
            }
        } else {
            value = (value << 4) | u128::from(character.to_digit(16)?);
            digits += 1;
        }
    }
    (digits == 32).then_some(Uuid(value))
}
