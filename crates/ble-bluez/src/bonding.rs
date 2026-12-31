//! 蓝牙配对：配对窗口开启期间，本机可以被附近的设备发现，并确认它们提出的配对。
//!
//! 下层是本机的 `bluetoothd`，经 D-Bus 与之往来。构造之后即与总线建立连接，向 `bluetoothd` 登记一个配对代理
//! 并要求以它为默认的代理，再取得本机的适配器。适配器已上电时向上报告可用；取得适配器时它没有上电的，
//! 要求它上电一次。适配器不存在、没有上电或无法上电时按不可用处理，它出现、上电时报告可用。
//!
//! - 上层开启配对窗口时，把适配器设为可被发现、可以配对，二者的时限设为不限：窗口何时关闭由上层决定。
//!   上层关闭窗口时把二者设回。
//! - 窗口开启期间，`bluetoothd` 要求确认一次配对时予以确认：转接盒没有屏幕与按键，无从核对对方显示的数字，
//!   确认由使用者在对方的设备上作出。窗口关闭期间一律拒绝。须输入口令的配对不办理。
//! - 设备连接本机的服务、`bluetoothd` 要求准许时，只准许配件通道的服务（[`channel::ACCESSORY`]）：
//!   转接盒不提供其他服务，手机把通话或媒体的声音经蓝牙交给本机时，声音便不再经投屏送出。
//! - 每次成为可用时，先报告所用的适配器上已配对的设备的台数，取自最近一次列出的对象；
//!   被要求忘记已配对的设备时报告的是零。
//! - 一台设备由未配对变为已配对时，向上报告与它完成了配对，及它的名称；名称无法取得时以它的地址代替。
//! - 要求忘记已配对的设备时（[`Agent::forgetting`]），第一次取得适配器之后要求 `bluetoothd` 移除该适配器上
//!   已配对的各台设备：此后它们须重新配对方能连接。
//! - 给出了名称时（[`Agent::named`]），每次成为可用时把适配器在蓝牙上显示的名称设为该名称：
//!   使用者在对方的设备上按它找到本机。没有给出、或适配器不接受该名称时，沿用系统设定的名称。
//! - 每次成为可用时，首先按窗口此刻的状态设置适配器：上一次运行留下的「可被发现」由此清除。
//!   本模块被丢弃时无法再与总线往来，适配器的设置由 `bluetoothd` 保留到下一次运行。
//! - 只有 `bluetoothd` 可以调用配对代理：登记的调用由哪一方应答，其后只认该方的调用与信号，
//!   其他来源的调用一律拒绝，信号不作处理。
//! - 任何差错（无法连接总线、总线关闭连接、调用没有应答或被拒绝、`bluetoothd` 退出或撤销登记）之后，
//!   放弃与总线的连接，经过 [`REST`] 重新开始。变为不可用时向上报告，配对窗口随之关闭：
//!   重新可用之后窗口是关闭的，直到上层再次开启。
//!
//! 本模块不读取时钟、不等待套接字：时刻与总线的连接由环境（[`Host`]）给出。

use std::collections::{HashMap, VecDeque};
use std::io;
use std::time::Duration;

use box_ports::Port;
use box_types::bonding::{Bonding, Notice, Request};
use box_types::{Instant, Supply};
use zbus::message::{Message, Type};
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::calls::{respond, Calls};
use crate::channel;
use crate::dbus::Dbus;

/// 一条调用等待应答的时限。
pub const REPLY: Duration = Duration::from_secs(5);
/// 一次尝试没有成功之后，到下一次尝试的间隔。
pub const REST: Duration = Duration::from_secs(2);
/// 向 `bluetoothd` 登记配对代理时声明的能力：可以显示数字、可以回答是与否。
/// `bluetoothd` 因此把每一次配对交给代理确认。
pub const CAPABILITY: &str = "DisplayYesNo";

/// 本进程在总线上的对象：配对代理。
const AGENT: &str = "/org/castlink/box/agent";

const BLUEZ: &str = "org.bluez";
const BLUEZ_PATH: &str = "/org/bluez";
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const AGENTS: &str = "org.bluez.AgentManager1";
const AGENT_INTERFACE: &str = "org.bluez.Agent1";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
/// 要求总线转来的三种信号：`bluetoothd` 出现或退出，它的对象的属性有变化，它的对象出现或消失。
const SIGNALS: [&str; 3] = [
    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
     member='NameOwnerChanged',arg0='org.bluez'",
    "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.Properties',\
     member='PropertiesChanged'",
    "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.ObjectManager'",
];
/// 拒绝一条调用时出错应答的名称。
const REJECTED: &str = "org.bluez.Error.Rejected";
const UNKNOWN: &str = "org.freedesktop.DBus.Error.UnknownMethod";

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;
type Objects = HashMap<OwnedObjectPath, Interfaces>;

/// 本模块所处的环境。
pub trait Host {
    /// 与总线建立一条连接。此后该连接的套接字有动静时，须再次询问本端口。
    fn connect(&mut self) -> io::Result<Dbus>;
    /// 此刻的单调时刻。
    fn now(&mut self) -> Instant;
    /// 至迟在 `at` 再次询问本端口。只对下一次等待有效，本端口在每次被询问时重新提出。
    fn recall(&mut self, at: Instant);
}

/// 一条调用的应答的用途。
#[derive(Clone, PartialEq, Eq)]
enum Role {
    /// 要求总线转来信号。
    Matched,
    /// 登记配对代理。
    Registered,
    /// 要求以登记的代理为默认的代理。
    Defaulted,
    /// 列出对象，以取得适配器。
    Listed,
    /// 设置适配器的一项属性。
    Set,
    /// 设置适配器在蓝牙上显示的名称。
    Aliased,
    /// 要求适配器上电。
    Powered,
    /// 取一台刚完成配对的设备的名称；其中是该设备的对象路径。
    Named(String),
    /// 移除一台已配对的设备。
    Removed,
}

/// 与 `bluetoothd` 往来的进展。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// 到该时刻开始一次尝试。
    Resting(Instant),
    /// 登记的各条调用已发出，尚未全部得到应答。
    Starting,
    /// 已登记，已列出过对象。
    Ready,
}

/// 蓝牙配对的端口。
pub struct Agent<H> {
    host: H,
    bus: Option<Dbus>,
    step: Step,
    /// 应答了登记的调用的一方在总线上的名称：只有它可以调用配对代理。
    daemon: Option<String>,
    calls: Calls<Role, Instant>,
    /// 本机的适配器的对象路径。
    adapter: Option<String>,
    /// 适配器已上电。
    powered: bool,
    /// 最近一次列出对象时，所用的适配器上已配对的设备的台数；当时须移除它们时为零。
    kept: usize,
    /// 最近一次向上报告的是可用。
    usable: bool,
    /// 配对窗口开启。
    open: bool,
    /// 适配器在蓝牙上显示的名称。没有给出时沿用系统设定的名称。
    name: Option<String>,
    /// 取得适配器之后须移除它上面已配对的各台设备。移除的调用发出之后为假。
    forgets: bool,
    notices: VecDeque<Notice>,
}

impl<H: Host> Agent<H> {
    /// 处于环境 `host` 中的端口。第一次被询问时开始与总线往来。
    pub fn new(mut host: H) -> Self {
        let step = Step::Resting(host.now());
        Agent {
            host,
            bus: None,
            step,
            daemon: None,
            calls: Calls::new(),
            adapter: None,
            powered: false,
            kept: 0,
            usable: false,
            open: false,
            name: None,
            forgets: false,
            notices: VecDeque::new(),
        }
    }

    /// 每次成为可用时，把适配器在蓝牙上显示的名称设为 `name`。
    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// 第一次取得适配器之后，要求 `bluetoothd` 移除该适配器上已配对的各台设备。
    pub fn forgetting(mut self) -> Self {
        self.forgets = true;
        self
    }

    /// 发出一条调用并记下它，应答按 `role` 处理。无法发出时放弃与总线的连接。
    fn call<A>(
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
        let deadline = self.host.now() + REPLY;
        let target = (destination, path, interface, member);
        self.calls.send(&mut self.bus, target, body, role, deadline);
    }

    /// 开始一次尝试：与总线建立连接，要求转来信号，登记配对代理。
    fn attempt(&mut self) {
        self.bus = self.host.connect().ok();
        for rule in SIGNALS {
            self.call(BUS, BUS_PATH, BUS, "AddMatch", &rule, Role::Matched);
        }
        if let Ok(agent) = ObjectPath::try_from(AGENT) {
            let body = (agent, CAPABILITY);
            self.call(
                BLUEZ,
                BLUEZ_PATH,
                AGENTS,
                "RegisterAgent",
                &body,
                Role::Registered,
            );
        }
        self.step = Step::Starting;
        self.mend();
    }

    /// 放弃与总线的连接，经过 [`REST`] 再次尝试。此前可用时，向上报告不可用。
    fn rest(&mut self) {
        self.bus = None;
        self.calls.clear();
        self.daemon = None;
        self.adapter = None;
        self.powered = false;
        self.step = Step::Resting(self.host.now() + REST);
        self.tell();
    }

    /// 与总线的连接已不可用时，转为等待下一次尝试。
    fn mend(&mut self) {
        if self.bus.is_none() && !matches!(self.step, Step::Resting(_)) {
            self.rest();
        }
    }

    /// 可用与否有变化时向上报告：已登记、已取得适配器且它已上电时可用。
    /// 变为不可用时配对窗口随之关闭；变为可用时设置适配器的名称，并按窗口此刻的状态设置适配器。
    fn tell(&mut self) {
        // 适配器的上电只在取得它之后才得知，重新开始时清除。
        let usable = self.powered;
        if usable == self.usable {
            return;
        }
        self.usable = usable;
        if usable {
            self.notices.push_back(Notice::Bonds(self.kept));
        }
        self.notices.push_back(Notice::Usable(usable));
        if usable {
            if let Some(name) = self.name.clone() {
                self.put("Alias", Variant::from(name), Role::Aliased);
            }
            self.apply();
        } else {
            self.open = false;
        }
    }

    /// 设置适配器的一项属性，应答按 `role` 处理。
    fn put(&mut self, name: &str, value: Variant<'_>, role: Role) {
        let Some(adapter) = self.adapter.clone() else {
            return;
        };
        let body = (ADAPTER, name, value);
        self.call(BLUEZ, &adapter, PROPERTIES, "Set", &body, role);
    }

    /// 设置适配器的一项属性。适配器不接受时重新开始。
    fn set(&mut self, name: &str, value: Variant<'_>) {
        self.put(name, value, Role::Set);
    }

    /// 按配对窗口此刻的状态设置适配器：开启时可被发现、可以配对，二者的时限不限；关闭时二者均否。
    fn apply(&mut self) {
        if self.open {
            self.set("DiscoverableTimeout", Variant::from(0u32));
            self.set("PairableTimeout", Variant::from(0u32));
            self.set("Pairable", Variant::from(true));
            self.set("Discoverable", Variant::from(true));
        } else {
            self.set("Discoverable", Variant::from(false));
            self.set("Pairable", Variant::from(false));
        }
        self.mend();
    }

    /// 一条调用得到了应答。
    fn answered(&mut self, role: Role, reply: &Message) {
        if reply.message_type() == Type::Error {
            return match role {
                // 设备的名称无法取得：以它的地址代替。
                Role::Named(device) => self.bonded(address(&device)),
                // 适配器无法上电：按不可用处理，等待它上电。
                Role::Powered => {}
                // 适配器不接受给出的名称：沿用系统设定的名称，配对不受影响。
                Role::Aliased => {}
                // 设备已不存在，或无法移除：配对不受影响。
                Role::Removed => {}
                _ => self.rest(),
            };
        }
        match role {
            // 适配器上电之后，`bluetoothd` 以信号告知。
            Role::Matched | Role::Set | Role::Powered | Role::Aliased | Role::Removed => {}
            Role::Registered => {
                let sender = reply.header().sender().map(|name| name.to_string());
                self.daemon = sender;
                if let Ok(agent) = ObjectPath::try_from(AGENT) {
                    let role = Role::Defaulted;
                    self.call(
                        BLUEZ,
                        BLUEZ_PATH,
                        AGENTS,
                        "RequestDefaultAgent",
                        &agent,
                        role,
                    );
                }
                self.mend();
            }
            Role::Defaulted => self.list(),
            Role::Listed => {
                let body = reply.body();
                let objects = body.deserialize::<(Objects,)>().map(|(objects,)| objects);
                self.survey(&objects.unwrap_or_default());
            }
            Role::Named(device) => {
                let body = reply.body();
                let name = match body.deserialize::<(OwnedVariant,)>() {
                    Ok((value,)) => text(&value),
                    Err(_) => None,
                };
                self.bonded(name.unwrap_or_else(|| address(&device)));
            }
        }
    }

    /// 列出 `bluetoothd` 的对象。
    fn list(&mut self) {
        self.call(BLUEZ, "/", MANAGER, "GetManagedObjects", &(), Role::Listed);
        self.mend();
    }

    /// 自列出的对象取得适配器：此前的适配器仍在时沿用，否则取路径最小的一个。它没有上电时要求它上电。
    fn survey(&mut self, objects: &Objects) {
        let adapter = |(path, interfaces): (&OwnedObjectPath, &Interfaces)| {
            let properties = interfaces.get(ADAPTER)?;
            Some((path.to_string(), truth(properties, "Powered") == Some(true)))
        };
        let mut adapters: Vec<(String, bool)> = objects.iter().filter_map(adapter).collect();
        adapters.sort();
        let kept = |(path, _): &&(String, bool)| Some(path) == self.adapter.as_ref();
        let chosen = adapters.iter().find(kept).or(adapters.first()).cloned();
        self.powered = chosen.as_ref().is_some_and(|(_, powered)| *powered);
        self.adapter = chosen.map(|(path, _)| path);
        self.step = Step::Ready;
        self.kept = match (&self.adapter, self.forgets) {
            (Some(adapter), false) => paired(objects, adapter).len(),
            (Some(_), true) | (None, _) => 0,
        };
        self.forget(objects);
        if let Some(adapter) = self.adapter.clone().filter(|_| !self.powered) {
            let body = (ADAPTER, "Powered", Variant::from(true));
            self.call(BLUEZ, &adapter, PROPERTIES, "Set", &body, Role::Powered);
            self.mend();
        }
        self.tell();
    }

    /// 须忘记已配对的设备时，要求 `bluetoothd` 移除所用的适配器上已配对的各台设备。只办理一次。
    fn forget(&mut self, objects: &Objects) {
        let Some(adapter) = self.adapter.clone().filter(|_| self.forgets) else {
            return;
        };
        self.forgets = false;
        for device in paired(objects, &adapter) {
            self.call(
                BLUEZ,
                &adapter,
                ADAPTER,
                "RemoveDevice",
                &device,
                Role::Removed,
            );
        }
        self.mend();
    }

    /// 与一台设备完成了配对。
    fn bonded(&mut self, name: String) {
        self.notices.push_back(Notice::Bonded { name });
    }

    /// 总线上到达了一条消息：调用的应答，`bluetoothd` 的调用，或转来的信号。
    fn heard(&mut self, message: &Message) {
        let header = message.header();
        if header.reply_serial().is_some() {
            if let Some(role) = self.calls.answered(message) {
                self.answered(role, message);
            }
            return;
        }
        match message.message_type() {
            Type::MethodCall => self.asked(message),
            Type::Signal => {
                let member = header.member().map(|name| name.to_string());
                let path = header.path().map(|path| path.to_string());
                // 名称的更替由总线告知，其余的信号须出自 `bluetoothd`。
                let sender = header.sender().map(|name| name.to_string());
                let renamed = member.as_deref() == Some("NameOwnerChanged");
                let genuine = match renamed {
                    true => sender.as_deref() == Some(BUS),
                    false => sender.is_some() && sender == self.daemon,
                };
                if genuine {
                    self.signalled(message, member.as_deref(), path.as_deref());
                }
            }
            _ => {}
        }
    }

    /// 总线转来了一条信号。
    fn signalled(&mut self, signal: &Message, member: Option<&str>, path: Option<&str>) {
        let body = signal.body();
        match member {
            // `bluetoothd` 退出或重新启动：登记已经失效。
            Some("NameOwnerChanged") => {
                let changed = body.deserialize::<(String, String, String)>();
                if changed.is_ok_and(|(name, _, _)| name == BLUEZ) {
                    self.rest();
                }
            }
            Some("PropertiesChanged") => {
                let Ok((interface, changed, _)) =
                    body.deserialize::<(String, Properties, Vec<String>)>()
                else {
                    return;
                };
                let ours = path.is_some() && path == self.adapter.as_deref();
                if interface == ADAPTER && ours {
                    if let Some(powered) = truth(&changed, "Powered") {
                        self.powered = powered;
                        self.tell();
                    }
                } else if interface == DEVICE && truth(&changed, "Paired") == Some(true) {
                    if let Some(device) = path {
                        let role = Role::Named(device.to_string());
                        let body = (DEVICE, "Alias");
                        self.call(BLUEZ, device, PROPERTIES, "Get", &body, role);
                        self.mend();
                    }
                }
            }
            // 适配器出现或消失：重新列出对象。
            Some("InterfacesAdded") => {
                let added = body.deserialize::<(OwnedObjectPath, Interfaces)>();
                if added.is_ok_and(|(_, interfaces)| interfaces.contains_key(ADAPTER)) {
                    self.relist();
                }
            }
            Some("InterfacesRemoved") => {
                let removed = body.deserialize::<(OwnedObjectPath, Vec<String>)>();
                if removed.is_ok_and(|(_, interfaces)| interfaces.iter().any(|one| one == ADAPTER))
                {
                    self.relist();
                }
            }
            _ => {}
        }
    }

    /// 已登记之后适配器有变化：重新列出对象。登记尚未完成时，完成之后自会列出。
    fn relist(&mut self) {
        let listing = self.calls.awaiting(|role| *role == Role::Listed);
        if self.step == Step::Ready && !listing {
            self.list();
        }
    }

    /// 总线转来了一条调用。只有 `bluetoothd` 对配对代理的调用得到办理。
    fn asked(&mut self, call: &Message) {
        let header = call.header();
        let path = header.path().map(|path| path.to_string());
        let ours = path.as_deref() == Some(AGENT);
        let sender = header.sender().map(|name| name.to_string());
        let trusted = sender.is_some() && sender == self.daemon;
        let agent = header
            .interface()
            .is_some_and(|name| name.as_str() == AGENT_INTERFACE);
        let member = header.member().map(|name| name.to_string());
        let outcome = match member.as_deref() {
            _ if !(ours && trusted && agent) => Err(REJECTED),
            // 确认一次配对：只在配对窗口开启期间。
            Some("RequestConfirmation" | "RequestAuthorization") if self.open => Ok(()),
            Some("RequestConfirmation" | "RequestAuthorization") => Err(REJECTED),
            // 设备连接本机的服务：只准许配件通道的服务。
            Some("AuthorizeService") => {
                let body = call.body();
                let asked = body.deserialize::<(OwnedObjectPath, String)>();
                let ours = |(_, service): (OwnedObjectPath, String)| {
                    service.eq_ignore_ascii_case(channel::ACCESSORY)
                };
                if asked.is_ok_and(ours) {
                    Ok(())
                } else {
                    Err(REJECTED)
                }
            }
            // 须输入或显示口令的配对不办理。
            Some("RequestPinCode" | "RequestPasskey" | "DisplayPasskey" | "DisplayPinCode") => {
                Err(REJECTED)
            }
            Some("Cancel") => Ok(()),
            // `bluetoothd` 撤销了登记。
            Some("Release") => {
                self.reply(call, Ok(()));
                return self.rest();
            }
            _ => Err(UNKNOWN),
        };
        self.reply(call, outcome);
    }

    /// 应答总线转来的一条调用。无法发出时放弃与总线的连接。
    fn reply(&mut self, call: &Message, outcome: Result<(), &str>) {
        respond(&mut self.bus, call, outcome);
        self.mend();
    }

    /// 处理已到达的时刻与总线上已到达的一条消息。做了事时为真。
    fn advance(&mut self) -> bool {
        let now = self.host.now();
        if matches!(self.step, Step::Resting(until) if until <= now) {
            self.attempt();
            return true;
        }
        // 调用迟迟没有应答：按总线不可用处理。
        if self.calls.overdue(now).is_some() {
            self.rest();
            return true;
        }
        match self.bus.as_mut().map(Dbus::recv) {
            Some(Ok(Some(message))) => {
                self.heard(&message);
                true
            }
            Some(Ok(None)) | None => false,
            Some(Err(_)) => {
                self.bus = None;
                self.mend();
                true
            }
        }
    }

    /// 向环境提出下一次询问的时刻：各条调用的时限与下一次尝试的时刻之中最早的。
    fn arm(&mut self) {
        let resting = match self.step {
            Step::Resting(until) => Some(until),
            Step::Starting | Step::Ready => None,
        };
        let deadline = self.calls.earliest();
        if let Some(at) = deadline.into_iter().chain(resting).min() {
            self.host.recall(at);
        }
    }
}

impl<H: Host> Port<Bonding> for Agent<H> {
    fn request(&mut self, request: Request) {
        // 不可用期间窗口是关闭的：上层此时的要求无从办理。
        if self.usable {
            self.open = request == Request::Open;
            self.apply();
        }
        self.arm();
    }

    fn poll(&mut self) -> Option<Notice> {
        loop {
            if let Some(notice) = self.notices.pop_front() {
                self.arm();
                return Some(notice);
            }
            if !self.advance() {
                self.arm();
                return None;
            }
        }
    }

    fn pull(&mut self, _supply: &mut dyn Supply<core::convert::Infallible>) -> bool {
        false
    }
}

/// 列出的对象中适配器 `adapter` 上已配对的各台设备，按对象路径的次序。
fn paired(objects: &Objects, adapter: &str) -> Vec<OwnedObjectPath> {
    let under = format!("{adapter}/");
    let paired = |(path, interfaces): (&OwnedObjectPath, &Interfaces)| {
        let device = interfaces.get(DEVICE)?;
        let ours = path.as_str().starts_with(&under);
        (ours && truth(device, "Paired") == Some(true)).then(|| path.clone())
    };
    let mut devices: Vec<OwnedObjectPath> = objects.iter().filter_map(paired).collect();
    devices.sort_by(|one, other| one.as_str().cmp(other.as_str()));
    devices
}

/// 一组属性中名为 `name` 的一项，须是真假值。
fn truth(properties: &Properties, name: &str) -> Option<bool> {
    match properties.get(name).map(|value| &**value) {
        Some(Variant::Bool(value)) => Some(*value),
        _ => None,
    }
}

/// 一项属性的值，须是不为空的文字。
fn text(value: &OwnedVariant) -> Option<String> {
    match &**value {
        Variant::Str(text) if !text.is_empty() => Some(text.to_string()),
        // `Get` 的应答把值再包一层。
        Variant::Variant(inner) => match &**inner {
            Variant::Str(text) if !text.is_empty() => Some(text.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// 设备的地址，取自它的对象路径的末段：`dev_AA_BB_…` 写作 `AA:BB:…`。
fn address(device: &str) -> String {
    let last = device.rsplit('/').next().unwrap_or_default();
    last.strip_prefix("dev_").unwrap_or(last).replace('_', ":")
}
