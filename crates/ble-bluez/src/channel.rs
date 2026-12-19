//! 经典蓝牙上的配件通道：手机在配件通道的串口服务上建立的连接，作为字节流的端口提供给状态机。
//!
//! 下层是本机的 `bluetoothd`，经 D-Bus 与之往来。状态机要求监听时，向它登记配件一侧的串口服务
//! （[`ACCESSORY`]）；手机连接该服务时，`bluetoothd` 调用本进程的对象，把该连接的套接字交来。此后的字节
//! 直接经该套接字往来，不经总线。
//!
//! - 手机迟迟没有接入时，可以由本机连接手机一侧的服务（[`PHONE`]）：为此另登记一项客户端一侧的服务，
//!   每隔一段时间列出 `bluetoothd` 的对象，对已配对且提供该服务的设备依次要求连接，直到有连接交来为止。
//! - 配对不在本模块之内：登记的服务要求链路已经过认证，只有已配对的设备可以建立连接。
//! - 只有 `bluetoothd` 可以交来连接：登记的调用由哪一方应答，其后只认该方的调用，其他来源的调用一律拒绝。
//! - 任何差错（无法连接总线、总线关闭连接、调用没有应答或被拒绝、`bluetoothd` 退出或撤销登记）之后，
//!   放弃与总线的连接，经过 [`REST`] 重新登记。已交来的连接不经总线，不受影响。
//! - 同时保留的连接至多 [`MOST_LINKS`] 条：超出时关闭其中最早的一条。
//! - 不再保留一条连接时，先结束该连接的两个方向，再关闭描述符：`bluetoothd` 交来连接之后仍持有该套接字，
//!   只关闭本进程的描述符时连接依然存在，手机不知道它已结束，`bluetoothd` 也仍把该设备视为已连接。
//!
//! 本模块不读取时钟、不等待套接字：时刻、与总线的连接、对交来的套接字的等待均由环境（[`Host`]）给出。

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr};
use std::num::NonZeroU32;
use std::os::fd::OwnedFd;
use std::time::Duration;

use box_ports::Port;
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{Instant, Segments, Supply};
use bytes::BytesMut;
use mio::net::UnixStream;
use zbus::message::{Message, Type};
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::Dbus;

/// 配件一侧的串口服务：手机连接它。
pub const ACCESSORY: &str = "00000000-deca-fade-deca-deafdecacaff";
/// 手机一侧的串口服务：手机没有接入时，由本机连接它。
pub const PHONE: &str = "00000000-deca-fade-deca-deafdecacafe";
/// 登记配件一侧的服务时所用的 RFCOMM 信道。
pub const CHANNEL: u16 = 22;
/// 一条调用等待应答的时限。
pub const REPLY: Duration = Duration::from_secs(5);
/// 要求设备连接手机一侧的服务之后等待应答的时限：其间 `bluetoothd` 寻呼该设备。
pub const DIAL: Duration = Duration::from_secs(30);
/// 一次尝试没有成功之后，到下一次尝试的间隔。
pub const REST: Duration = Duration::from_secs(2);
/// 登记之后、或连接断开之后，手机经过这段时间仍没有接入时，由本机连接手机一侧的服务。
pub const DIAL_AFTER: Duration = Duration::from_secs(3);
/// 本机连接手机一侧的服务没有成功时，到下一次的间隔：接连不成功时依次取其后的一项，直至最后一项。
pub const DIAL_AGAIN: [Duration; 4] = [
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(12),
    Duration::from_secs(30),
];
/// 同时保留的连接的条数上限。
pub const MOST_LINKS: usize = 2;
/// 一次自连接读入的字节数上限。
pub const CHUNK: usize = 4096;
/// 一次向状态机索取的待发送数据的字节数上限。
pub const BUDGET: usize = 16 * 1024;

/// 本进程在总线上的两个对象：配件一侧的服务与手机一侧的服务各由一个对象接收交来的连接。
const SERVED: &str = "/org/castlink/box/accessory";
const DIALED: &str = "/org/castlink/box/phone";

const BLUEZ: &str = "org.bluez";
const BLUEZ_PATH: &str = "/org/bluez";
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROFILES: &str = "org.bluez.ProfileManager1";
const PROFILE: &str = "org.bluez.Profile1";
const DEVICE: &str = "org.bluez.Device1";
/// 要求总线在 `bluetoothd` 出现或退出时告知。
const OWNER: &str = "type='signal',sender='org.freedesktop.DBus',\
                     interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez'";
/// 拒绝一条调用时出错应答的名称。
const REJECTED: &str = "org.bluez.Error.Rejected";
const UNKNOWN: &str = "org.freedesktop.DBus.Error.UnknownMethod";

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;
type Objects = HashMap<OwnedObjectPath, Interfaces>;
/// `bluetoothd` 交来一条连接时的内容：设备、该连接的套接字、若干属性。
type Handed = (OwnedObjectPath, zbus::OwnedFd, Properties);

/// 本模块所处的环境。
pub trait Host {
    /// 与总线建立一条连接。此后该连接的套接字有动静时，须再次询问本端口。
    fn connect(&mut self) -> io::Result<Dbus>;
    /// 此刻的单调时刻。
    fn now(&mut self) -> Instant;
    /// 至迟在 `at` 再次询问本端口。只对下一次等待有效，本端口在每次被询问时重新提出。
    fn recall(&mut self, at: Instant);
    /// 接手 `bluetoothd` 交来的一条连接的套接字：改为不阻塞；此后它可读或可写时，须再次询问本端口。
    fn adopt(&mut self, socket: OwnedFd) -> io::Result<UnixStream>;
}

/// 一条调用的应答的用途。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// 要求总线转来信号。
    Matched,
    /// 登记一项服务。
    Registered,
    /// 列出对象，以取得已配对且提供手机一侧服务的设备。
    Listed,
    /// 要求一台设备连接手机一侧的服务。
    Dialed,
}

/// 一条尚未得到应答的调用。
struct Call {
    serial: NonZeroU32,
    role: Role,
    deadline: Instant,
}

/// 与 `bluetoothd` 往来的进展。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// 状态机没有要求监听：不与总线往来。
    Idle,
    /// 上一次尝试没有成功：到该时刻再次尝试。
    Resting(Instant),
    /// 登记的调用已发出，应答尚未到齐。
    Registering,
    /// 已登记：等待 `bluetoothd` 交来连接。
    Serving,
}

/// 一条交来的连接。
struct Link {
    conn: ConnId,
    /// 它属于哪一台设备：`bluetoothd` 的对象路径。
    device: String,
    socket: UnixStream,
    /// 已向状态机取得而尚未写入套接字的字节。
    unsent: Vec<u8>,
}

impl Drop for Link {
    /// 结束该连接的两个方向。描述符随后关闭；`bluetoothd` 持有的描述符由它在得知连接结束之后关闭。
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// 配件通道的端口。
pub struct Channel<H> {
    host: H,
    /// 手机迟迟没有接入时，由本机连接手机一侧的服务。
    dials: bool,
    bus: Option<Dbus>,
    step: Step,
    /// 状态机要求监听的端口：交来的连接报告在该端口上。
    port: Option<u16>,
    /// 应答了登记的调用的一方在总线上的名称：只有它可以交来连接。
    daemon: Option<String>,
    calls: Vec<Call>,
    links: Vec<Link>,
    next_conn: u32,
    /// 到该时刻仍没有连接时，由本机连接手机一侧的服务。
    dial_at: Option<Instant>,
    /// 接连没有成功的次数。
    failed_dials: usize,
    /// 已要求过连接的设备的个数：下一次自其后的一台起。
    dialed: usize,
    notices: VecDeque<Notice>,
}

impl<H: Host> Channel<H> {
    /// 处于环境 `host` 中的端口。状态机要求监听之前不与总线往来。
    /// `dials` 为真时，手机迟迟没有接入的，由本机连接手机一侧的服务。
    pub fn new(host: H, dials: bool) -> Self {
        Channel {
            host,
            dials,
            bus: None,
            step: Step::Idle,
            port: None,
            daemon: None,
            calls: Vec::new(),
            links: Vec::new(),
            next_conn: 0,
            dial_at: None,
            failed_dials: 0,
            dialed: 0,
            notices: VecDeque::new(),
        }
    }

    /// 此刻保留的连接的条数。
    pub fn links(&self) -> usize {
        self.links.len()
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
        let Some(bus) = self.bus.as_mut() else {
            return;
        };
        match bus.call(destination, path, interface, member, body) {
            Ok(serial) => {
                let within = if role == Role::Dialed { DIAL } else { REPLY };
                let deadline = self.host.now() + within;
                self.calls.push(Call {
                    serial,
                    role,
                    deadline,
                });
            }
            Err(_) => self.bus = None,
        }
    }

    /// 登记一项服务：`path` 是接收连接的对象，`uuid` 是服务，`role` 是本机在其中的一侧。
    fn register(&mut self, path: &str, uuid: &str, served: bool) {
        let Ok(object) = ObjectPath::try_from(path) else {
            return;
        };
        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("Name", Variant::from("Wireless iAP"));
        options.insert("RequireAuthentication", Variant::from(true));
        if served {
            options.insert("Role", Variant::from("server"));
            options.insert("Channel", Variant::from(CHANNEL));
            options.insert("RequireAuthorization", Variant::from(false));
        } else {
            options.insert("Role", Variant::from("client"));
        }
        let body = (object, uuid, options);
        let role = Role::Registered;
        self.call(BLUEZ, BLUEZ_PATH, PROFILES, "RegisterProfile", &body, role);
    }

    /// 开始一次尝试：与总线建立连接，登记服务。
    fn attempt(&mut self) {
        self.calls.clear();
        self.daemon = None;
        self.bus = self.host.connect().ok().map(Dbus::accepting_fds);
        self.call(BUS, BUS_PATH, BUS, "AddMatch", &OWNER, Role::Matched);
        self.register(SERVED, ACCESSORY, true);
        if self.dials {
            self.register(DIALED, PHONE, false);
        }
        self.step = Step::Registering;
        self.mend();
    }

    /// 放弃与总线的连接，经过 [`REST`] 再次尝试。
    fn rest(&mut self) {
        self.bus = None;
        self.calls.clear();
        self.daemon = None;
        self.dial_at = None;
        self.step = Step::Resting(self.host.now() + REST);
    }

    /// 与总线的连接已不可用而仍须登记时，转为等待下一次尝试。
    fn mend(&mut self) {
        let needed = matches!(self.step, Step::Registering | Step::Serving);
        if self.bus.is_none() && needed {
            self.rest();
        }
    }

    /// 没有连接时，约定由本机连接手机一侧的服务的时刻；有连接时取消。
    fn appoint(&mut self, after: Duration) {
        let wanted = self.dials && self.step == Step::Serving && self.links.is_empty();
        self.dial_at = wanted.then(|| self.host.now() + after);
    }

    /// 本机连接手机一侧的服务没有带来连接：按接连如此的次数约定下一次。
    /// 此刻已有连接时不计：连接已经建立，不论经由哪一次要求。
    fn redial(&mut self) {
        if !self.links.is_empty() {
            return;
        }
        let waits = DIAL_AGAIN;
        let wait = waits.get(self.failed_dials).or(waits.last()).copied();
        self.failed_dials = self.failed_dials.saturating_add(1);
        self.appoint(wait.unwrap_or(REST));
    }

    /// 一条调用得到了应答。
    fn answered(&mut self, role: Role, reply: &Message) {
        let failed = reply.message_type() == Type::Error;
        match role {
            Role::Matched => {}
            Role::Registered if failed => self.rest(),
            Role::Registered => {
                let sender = reply.header().sender().map(|name| name.to_string());
                self.daemon = self.daemon.take().or(sender);
                // 各项服务均已登记之后才等待连接。
                let pending = |call: &Call| call.role == Role::Registered;
                if !self.calls.iter().any(pending) {
                    self.step = Step::Serving;
                    self.failed_dials = 0;
                    self.appoint(DIAL_AFTER);
                }
            }
            Role::Listed if failed => self.redial(),
            Role::Listed => {
                let body = reply.body();
                let objects = body.deserialize::<(Objects,)>().map(|(objects,)| objects);
                self.dial(&objects.unwrap_or_default());
            }
            // `bluetoothd` 先把建立的连接交来，然后才应答；它认为该设备已经连接时同样应答成功，却不交来连接。
            // 应答到达时没有连接的，到约定的时刻再次连接。
            Role::Dialed => self.redial(),
        }
    }

    /// 已配对且提供手机一侧服务的设备之中，要求下一台连接该服务。没有这样的设备时稍后再列出。
    /// 列出对象期间已有连接交来时不再要求。
    fn dial(&mut self, objects: &Objects) {
        if !self.links.is_empty() {
            return;
        }
        let candidate = |(path, interfaces): (&OwnedObjectPath, &Interfaces)| {
            let device = interfaces.get(DEVICE)?;
            (paired(device) && offers(device)).then(|| path.to_string())
        };
        let mut candidates: Vec<String> = objects.iter().filter_map(candidate).collect();
        candidates.sort();
        let Some(index) = self.dialed.checked_rem(candidates.len()) else {
            return self.redial();
        };
        self.dialed = self.dialed.wrapping_add(1);
        let Some(device) = candidates.get(index) else {
            return self.redial();
        };
        self.call(
            BLUEZ,
            device,
            DEVICE,
            "ConnectProfile",
            &PHONE,
            Role::Dialed,
        );
        self.mend();
    }

    /// 总线上到达了一条消息：调用的应答，`bluetoothd` 的调用，或它出现、退出的信号。
    fn heard(&mut self, message: &Message) {
        let header = message.header();
        if let Some(serial) = header.reply_serial() {
            let found = self.calls.iter().position(|call| call.serial == serial);
            if let Some(index) = found {
                let role = self.calls.swap_remove(index).role;
                self.answered(role, message);
            }
            return;
        }
        match message.message_type() {
            Type::MethodCall => self.asked(message),
            Type::Signal => {
                let member = header.member().map(|name| name.to_string());
                let body = message.body();
                let changed = body.deserialize::<(String, String, String)>();
                // `bluetoothd` 退出或重新启动：登记已经失效。
                if member.as_deref() == Some("NameOwnerChanged")
                    && changed.is_ok_and(|(name, _, _)| name == BLUEZ)
                {
                    self.rest();
                }
            }
            _ => {}
        }
    }

    /// 总线转来了一条调用。只有 `bluetoothd` 对本进程的两个对象的调用得到办理。
    fn asked(&mut self, call: &Message) {
        let header = call.header();
        let path = header.path().map(|path| path.to_string());
        let ours = matches!(path.as_deref(), Some(SERVED | DIALED));
        let sender = header.sender().map(|name| name.to_string());
        let trusted = sender.is_some() && sender == self.daemon;
        let profile = header
            .interface()
            .is_some_and(|name| name.as_str() == PROFILE);
        let member = header.member().map(|name| name.to_string());
        let outcome = match member.as_deref() {
            _ if !(ours && trusted && profile) => Err(REJECTED),
            Some("NewConnection") => self.handed(call),
            Some("RequestDisconnection") => {
                let body = call.body();
                if let Ok((device,)) = body.deserialize::<(OwnedObjectPath,)>() {
                    self.release(device.as_str());
                }
                Ok(())
            }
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
        let Some(bus) = self.bus.as_mut() else {
            return;
        };
        let sent = match outcome {
            Ok(()) => bus.reply(call, &()),
            Err(name) => bus.refuse(call, name, "refused"),
        };
        if sent.is_err() {
            self.bus = None;
            self.mend();
        }
    }

    /// `bluetoothd` 交来了一条连接。
    fn handed(&mut self, call: &Message) -> Result<(), &'static str> {
        let body = call.body();
        let (device, socket, _): Handed = body.deserialize().map_err(|_| REJECTED)?;
        let port = self.port.ok_or(REJECTED)?;
        let socket = self.host.adopt(socket.into()).map_err(|_| REJECTED)?;
        while self.links.len() >= MOST_LINKS {
            let earliest = self.links.remove(0);
            self.notices.push_back(Notice::Closed {
                conn: earliest.conn,
            });
        }
        self.next_conn = self.next_conn.wrapping_add(1);
        let conn = ConnId(self.next_conn);
        self.links.push(Link {
            conn,
            device: device.to_string(),
            socket,
            unsent: Vec::new(),
        });
        self.dial_at = None;
        self.failed_dials = 0;
        let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        self.notices
            .push_back(Notice::Accepted { port, conn, from });
        Ok(())
    }

    /// `bluetoothd` 要求断开一台设备的连接：关闭并报告。
    fn release(&mut self, device: &str) {
        let (gone, kept): (Vec<Link>, Vec<Link>) = std::mem::take(&mut self.links)
            .into_iter()
            .partition(|link| link.device == device);
        self.links = kept;
        for link in gone {
            self.notices.push_back(Notice::Closed { conn: link.conn });
        }
        self.appoint(DIAL_AFTER);
    }

    /// 自各条连接读入：读到的字节报告给状态机；对端关闭或连接失效时报告关闭。读到了内容时为真。
    fn listen(&mut self) -> bool {
        let mut lost = Vec::new();
        let mut heard = false;
        for link in &mut self.links {
            let mut chunk = [0u8; CHUNK];
            match link.socket.read(&mut chunk) {
                Ok(0) => lost.push(link.conn),
                Ok(len) => {
                    let bytes = BytesMut::from(chunk.get(..len).unwrap_or_default());
                    let conn = link.conn;
                    self.notices.push_back(Notice::Data { conn, bytes });
                    heard = true;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                // 被信号打断：下一次再读。
                Err(error) if error.kind() == ErrorKind::Interrupted => heard = true,
                Err(_) => lost.push(link.conn),
            }
        }
        for conn in &lost {
            self.links.retain(|link| link.conn != *conn);
            self.notices.push_back(Notice::Closed { conn: *conn });
        }
        if !lost.is_empty() {
            self.appoint(DIAL_AFTER);
        }
        heard || !lost.is_empty()
    }

    /// 处理已到达的时刻与总线上已到达的一条消息。做了事时为真。
    fn advance(&mut self) -> bool {
        let now = self.host.now();
        if matches!(self.step, Step::Resting(until) if until <= now) {
            self.attempt();
            return true;
        }
        // 调用迟迟没有应答：要求设备连接的一条按没有成功处理，其余的按总线不可用处理。
        if let Some(index) = self.calls.iter().position(|call| call.deadline <= now) {
            match self.calls.swap_remove(index).role {
                Role::Dialed | Role::Listed => self.redial(),
                Role::Matched | Role::Registered => self.rest(),
            }
            return true;
        }
        if self.dial_at.is_some_and(|at| at <= now) {
            self.dial_at = None;
            self.call(BLUEZ, "/", MANAGER, "GetManagedObjects", &(), Role::Listed);
            self.mend();
            return true;
        }
        let received = match self.bus.as_mut().map(Dbus::recv) {
            Some(Ok(Some(message))) => Some(message),
            Some(Ok(None)) | None => None,
            Some(Err(_)) => {
                self.bus = None;
                self.mend();
                return true;
            }
        };
        match received {
            Some(message) => {
                self.heard(&message);
                true
            }
            None => self.listen(),
        }
    }

    /// 向环境提出下一次询问的时刻：各条调用的时限、下一次尝试的时刻、由本机连接的时刻之中最早的。
    fn arm(&mut self) {
        let resting = match self.step {
            Step::Resting(until) => Some(until),
            Step::Idle | Step::Registering | Step::Serving => None,
        };
        let deadlines = self.calls.iter().map(|call| call.deadline);
        let earliest = deadlines.chain(resting).chain(self.dial_at).min();
        if let Some(at) = earliest {
            self.host.recall(at);
        }
    }

    /// 把一条连接上待发送的字节写入套接字，至套接字暂不接收为止。连接失效时为假。
    fn flush(link: &mut Link) -> bool {
        while !link.unsent.is_empty() {
            match link.socket.write(&link.unsent) {
                Ok(0) => return false,
                Ok(written) => {
                    link.unsent.drain(..written.min(link.unsent.len()));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }
}

impl<H: Host> Port<Streams> for Channel<H> {
    fn request(&mut self, request: Request) {
        match request {
            Request::Listen { port } => {
                self.port = Some(port);
                if self.step == Step::Idle {
                    self.attempt();
                }
            }
            // 撤销登记：放弃与总线的连接。已交来的连接不受影响。
            Request::Unlisten { port } if self.port == Some(port) => {
                self.port = None;
                self.bus = None;
                self.calls.clear();
                self.daemon = None;
                self.dial_at = None;
                self.step = Step::Idle;
            }
            Request::Unlisten { .. } => {}
            // 配件通道上的连接只由 `bluetoothd` 交来。
            Request::Connect { request, .. } => {
                self.notices.push_back(Notice::ConnectFailed { request });
            }
            Request::Close { conn } => {
                self.links.retain(|link| link.conn != conn);
                self.appoint(DIAL_AFTER);
            }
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

    fn pull(&mut self, supply: &mut dyn Supply<ConnId>) -> bool {
        let mut pulled = false;
        let mut lost = Vec::new();
        for link in &mut self.links {
            // 上一次没有写完的字节在前；写完之后才再索取。
            if !Self::flush(link) {
                lost.push(link.conn);
                continue;
            }
            if !link.unsent.is_empty() {
                continue;
            }
            let mut out = Segments::new();
            supply.pull(link.conn, BUDGET, &mut out);
            for part in out.parts() {
                link.unsent.extend_from_slice(part);
            }
            pulled |= !link.unsent.is_empty();
            if !Self::flush(link) {
                lost.push(link.conn);
            }
        }
        let failed = !lost.is_empty();
        for conn in lost {
            self.links.retain(|link| link.conn != conn);
            self.notices.push_back(Notice::Closed { conn });
        }
        // 连接的失效在写入时发现，与读取时发现的相同：约定由本机连接手机一侧的服务的时刻。
        if failed {
            self.appoint(DIAL_AFTER);
            self.arm();
        }
        pulled
    }
}

/// 设备已配对。
fn paired(device: &Properties) -> bool {
    matches!(
        device.get("Paired").map(|value| &**value),
        Some(Variant::Bool(true))
    )
}

/// 设备提供手机一侧的服务。标识的写法不区分大小写。
fn offers(device: &Properties) -> bool {
    let Some(Variant::Array(services)) = device.get("UUIDs").map(|value| &**value) else {
        return false;
    };
    services.inner().iter().any(|service| match service {
        Variant::Str(uuid) => uuid.as_str().eq_ignore_ascii_case(PHONE),
        _ => false,
    })
}
