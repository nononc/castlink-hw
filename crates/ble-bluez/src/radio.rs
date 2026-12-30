//! 射频：画面在送达期间，使蓝牙少占用与无线网络共用的射频。
//!
//! 下层是本机的蓝牙控制器，经两种套接字直接与内核往来（由环境 [`Host`] 打开）：收发 HCI 命令与事件的
//! 原始套接字，以及内核的蓝牙管理接口。与 `bluetoothd` 的往来不经过本模块。
//!
//! - 上层要求安静时：经管理接口要求停止进行中的查找；对每条已建立的经典连接发出进入 sniff 的命令，
//!   间隔由构造时给出（[`Interval`]）。安静期间新建立的经典连接，在建立 [`PAUSE`] 之后同样发出该命令。
//! - 对端使一条连接退出 sniff（连接上有数据时如此）之后，隔一段时间再次发出该命令：第一次隔 [`PAUSE`]，
//!   此后每次加倍，至多 [`LONGEST`]。控制器拒绝该命令的连接不再尝试。
//! - 上层要求恢复时：对安静期间由本模块发出过命令、且没有被对端退出 sniff 的各条连接发出退出 sniff 的命令，
//!   然后关闭两个套接字。安静之外本模块不持有套接字，控制器的事件不唤醒转接盒。
//! - 本模块不更改适配器的任何设置（是否上电、名称、可否被发现、可否配对、可否被连接）：
//!   这些设置由蓝牙配对的端口（[`crate::bonding`]）经 `bluetoothd` 掌握。
//!
//! 无法执行时不影响上层，只在结果中说明（[`Outcome`]）：
//!
//! - 没有适配器、内核不提供蓝牙、适配器没有启用：安静期间每隔 [`REST`] 再次尝试，适配器可用之后按上述各项进入安静。
//! - 安静期间适配器被移除或停用：同上，并说明一次。
//! - 没有发出命令所需的权限（`CAP_NET_RAW`）：该次安静期间不再尝试。
//! - 没有停止查找所需的权限（`CAP_NET_ADMIN`）：查找不被停止，其余各项仍然进行。
//!
//! 每次进入安静与每次恢复各有一项结果。进入安静的结果在各条命令得到答复、或经过 [`SETTLE`] 之后给出。
//! 结果保留最近的 [`KEPT`] 项，由运行环境取走并写入运行日志（[`Sniffer::said`]、[`Sniffer::since`]）。
//!
//! 控制器与内核发来的包按不可信的输入解析：过短的、无法识别的包不作处理；连接的条数有上限（[`LINKS`]），
//! 每次被询问时处理的包数有上限（[`BATCH`]）。
//!
//! 本模块不读取时钟、不等待套接字：时刻与套接字由环境给出。

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, ErrorKind};
use std::time::Duration;

use box_ports::Port;
use box_types::radio::{Radio, Request};
use box_types::{Instant, Supply};
use rustix::io::Errno;

/// 进入安静的结果至迟在要求提出之后经过该时长给出。
pub const SETTLE: Duration = Duration::from_secs(1);
/// 新建立的连接、被对端退出 sniff 的连接，第一次经过该时长之后发出进入 sniff 的命令。
pub const PAUSE: Duration = Duration::from_secs(2);
/// 再次发出进入 sniff 的命令之前等待的时长的上限。
pub const LONGEST: Duration = Duration::from_secs(64);
/// 适配器不可用时，安静期间到下一次尝试的间隔。
pub const REST: Duration = Duration::from_secs(5);
/// 同时记录的经典连接的条数上限：超出的连接不作处理。
pub const LINKS: usize = 16;
/// 每次被询问时至多处理的包数：其余的留待下一次。
pub const BATCH: usize = 32;
/// 保留的结果的项数。
pub const KEPT: usize = 16;
/// 所管理的适配器的编号。
pub const ADAPTER: u16 = 0;
/// 原始套接字上须接收的各种事件：连接建立、连接断开、连接的模式改变。
pub const EVENTS: [u8; 3] = [CONNECTED, DISCONNECTED, MODE_CHANGED];

/// 包的种类：命令与事件。
const COMMAND: u8 = 0x01;
const EVENT: u8 = 0x04;
/// 各种事件的编号。
const CONNECTED: u8 = 0x03;
const DISCONNECTED: u8 = 0x05;
const MODE_CHANGED: u8 = 0x14;
/// 进入与退出 sniff 的操作码。
const SNIFF: u16 = 0x0803;
const EXIT_SNIFF: u16 = 0x0804;
/// 进入 sniff 时的尝试次数与超时，单位同间隔。
const ATTEMPT: u16 = 4;
const TIMEOUT: u16 = 1;
/// 连接的种类中经典的数据连接，与连接的模式中的 sniff。
const ACL: u8 = 0x01;
const SNIFFING: u8 = 0x02;
/// 管理接口：停止查找的命令，命令的两种答复，以及各种状态。
const STOP_DISCOVERY: u16 = 0x0024;
const COMPLETE: u16 = 0x0001;
const STATUS: u16 = 0x0002;
const REJECTED: u8 = 0x0B;
const INVALID_PARAMS: u8 = 0x0D;
const INVALID_INDEX: u8 = 0x11;
const PERMISSION_DENIED: u8 = 0x14;
/// 查找的三种类型：经典与低功耗并行、只有低功耗、只有经典。停止查找的命令须与进行中的类型一致，
/// 因此各发一条：至多一条被接受。
const DISCOVERIES: [u8; 3] = [0x07, 0x06, 0x01];
/// 读取一个包所用的缓冲区的长度：HCI 事件不超过该长度；管理接口的包更长时只用到开头的部分。
const PACKET: usize = 260;

/// sniff 的间隔。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interval {
    /// 以 0.625 毫秒为单位，为偶数。
    slots: u16,
}

impl Interval {
    /// 可取的最短与最长的间隔，以毫秒计。
    pub const SHORTEST: u16 = 100;
    pub const LONGEST: u16 = 1280;

    /// `millis` 毫秒的间隔，须在 [`Interval::SHORTEST`] 与 [`Interval::LONGEST`] 之间；
    /// 向下取到控制器接受的粒度（1.25 毫秒）。
    pub fn from_millis(millis: u16) -> Option<Interval> {
        let allowed = (Self::SHORTEST..=Self::LONGEST).contains(&millis);
        let slots = (u32::from(millis) * 8 / 5) & !1;
        let slots = u16::try_from(slots).ok()?;
        allowed.then_some(Interval { slots })
    }

    /// 该间隔以毫秒计，向下取整。
    pub fn millis(self) -> u16 {
        // 间隔不超过 2048 个单位，乘积不溢出。
        self.slots * 5 / 8
    }
}

impl Default for Interval {
    /// 500 毫秒。
    fn default() -> Self {
        Interval { slots: 800 }
    }
}

/// 逐包收发的套接字，不阻塞。
pub trait Packets {
    /// 读取一个包，写入 `packet` 的开头，返回它的长度。此刻没有包时以 [`ErrorKind::WouldBlock`] 出错。
    fn recv(&mut self, packet: &mut [u8]) -> io::Result<usize>;
    /// 发出一个包。
    fn send(&mut self, packet: &[u8]) -> io::Result<()>;
}

/// 一个控制器的原始套接字。
pub trait Controller: Packets {
    /// 该控制器上已建立的经典数据连接的句柄。
    fn links(&mut self) -> io::Result<Vec<u16>>;
}

/// 本模块所处的环境。
pub trait Host {
    type Controller: Controller;
    type Management: Packets;

    /// 打开编号为 `adapter` 的控制器的原始套接字，只接收 `events` 中的各种事件。
    /// 此后该套接字有动静时，须再次询问本端口。
    fn controller(&mut self, adapter: u16, events: &[u8]) -> io::Result<Self::Controller>;
    /// 打开管理接口的套接字。此后该套接字有动静时，须再次询问本端口。
    fn management(&mut self) -> io::Result<Self::Management>;
    /// 此刻的单调时刻。
    fn now(&mut self) -> Instant;
    /// 至迟在 `at` 再次询问本端口。只对下一次等待有效，本端口在每次被询问时重新提出。
    fn recall(&mut self, at: Instant);
}

/// 无法执行的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    /// 没有所需的权限。
    Denied,
    /// 没有适配器，或它已被移除。
    Absent,
    /// 适配器没有启用。
    Down,
    /// 其他差错，其中是操作系统给出的说明。
    Other(String),
}

impl Obstacle {
    fn of(error: &io::Error) -> Obstacle {
        let code = error.raw_os_error();
        let is = |errno: Errno| code == Some(errno.raw_os_error());
        if error.kind() == ErrorKind::PermissionDenied {
            Obstacle::Denied
        } else if is(Errno::NODEV) || is(Errno::PIPE) {
            Obstacle::Absent
        } else if is(Errno::NETDOWN) {
            Obstacle::Down
        } else {
            Obstacle::Other(error.to_string())
        }
    }
}

impl fmt::Display for Obstacle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Obstacle::Denied => f.write_str("没有权限（须有 CAP_NET_RAW）"),
            Obstacle::Absent => f.write_str("没有蓝牙适配器"),
            Obstacle::Down => f.write_str("蓝牙适配器没有启用"),
            Obstacle::Other(error) => write!(f, "{error}"),
        }
    }
}

/// 要求停止查找的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Discovery {
    /// 进行中的查找已被要求停止。
    Stopped,
    /// 没有进行中的查找。
    Idle,
    /// 没有所需的权限。
    Denied,
    /// 没有适配器。
    Absent,
    /// 管理接口无法使用，或没有在时限之内答复。
    Unknown,
}

impl fmt::Display for Discovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Discovery::Stopped => "查找已停止",
            Discovery::Idle => "没有进行中的查找",
            Discovery::Denied => "查找未能停止：没有权限（须有 CAP_NET_ADMIN）",
            Discovery::Absent => "查找未能停止：没有蓝牙适配器",
            Discovery::Unknown => "查找是否停止不明：管理接口没有答复",
        })
    }
}

/// 一次进入安静或恢复的结果，或安静期间适配器的变故。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 进入了安静。
    Quieted {
        discovery: Discovery,
        /// 已建立的经典连接的条数，以及其中已确认进入 sniff 的条数；无法执行时是原因。
        links: Result<(usize, usize), Obstacle>,
        /// sniff 的间隔。
        interval: Interval,
    },
    /// 安静期间无法继续：此后的连接不再进入 sniff，直到适配器重新可用（原因是没有权限时，直到下一次安静）。
    Lost(Obstacle),
    /// 已恢复：其中是被要求退出 sniff 的连接的条数。
    Restored { links: usize },
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Quieted {
                discovery,
                links: Ok((0, _)),
                ..
            } => write!(f, "蓝牙进入安静：{discovery}；没有经典连接"),
            Outcome::Quieted {
                discovery,
                links: Ok((links, sniffing)),
                interval,
            } => write!(
                f,
                "蓝牙进入安静：{discovery}；{links} 条经典连接中 {sniffing} 条进入 sniff，间隔 {} 毫秒",
                interval.millis()
            ),
            Outcome::Quieted {
                discovery,
                links: Err(obstacle),
                ..
            } => write!(
                f,
                "蓝牙未能安静：{discovery}；经典连接无法进入 sniff：{obstacle}"
            ),
            Outcome::Lost(obstacle) => {
                write!(f, "蓝牙的安静中止：{obstacle}")
            }
            Outcome::Restored { links: 0 } => f.write_str("蓝牙恢复：没有连接须退出 sniff"),
            Outcome::Restored { links } => write!(f, "蓝牙恢复：{links} 条经典连接退出 sniff"),
        }
    }
}

/// 一条经典连接在安静期间的情形。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 尚未发出进入 sniff 的命令：到该时刻发出。
    Due(Instant),
    /// 命令已发出，控制器尚未告知结果。
    Asked,
    /// 已进入 sniff。
    Sniffing,
    /// 控制器拒绝了命令：不再尝试。
    Refused,
}

/// 一条已建立的经典连接。
struct Link {
    handle: u16,
    mode: Mode,
    /// 下一次被对端退出 sniff 之后，再次发出命令之前等待的时长。
    pause: Duration,
}

/// 进入安静之后尚未给出的结果。
struct Settling {
    /// 至迟在该时刻给出。
    deadline: Instant,
    /// 进入安静时已建立的各条连接的句柄。
    entered: Vec<u16>,
}

/// 停止查找的各条命令的答复。
struct Stopping<M> {
    socket: M,
    /// 尚未得到答复的命令的条数。
    pending: usize,
    /// 已得到的各项答复的状态。
    statuses: Vec<u8>,
}

/// 射频的端口：使蓝牙在画面送达期间少占用射频。
pub struct Sniffer<H: Host> {
    host: H,
    interval: Interval,
    /// 上层最近一次的要求是安静。
    quiet: bool,
    /// 安静期间的原始套接字。无法打开、已出错或没有权限时没有。
    controller: Option<H::Controller>,
    links: Vec<Link>,
    /// 适配器不可用时，下一次尝试的时刻。
    retry: Option<Instant>,
    stopping: Option<Stopping<H::Management>>,
    /// 停止查找的结果。
    discovery: Discovery,
    /// 进入安静时无法执行的原因。
    obstacle: Option<Obstacle>,
    settling: Option<Settling>,
    /// 最近的各项结果，写成文字。
    recent: VecDeque<String>,
    /// 至今给出的结果的项数。
    said: u64,
}

impl<H: Host> Sniffer<H> {
    /// 处于环境 `host` 中的端口；sniff 的间隔是 `interval`。上层要求安静之前不打开套接字。
    pub fn new(host: H, interval: Interval) -> Self {
        Sniffer {
            host,
            interval,
            quiet: false,
            controller: None,
            links: Vec::new(),
            retry: None,
            stopping: None,
            discovery: Discovery::Unknown,
            obstacle: None,
            settling: None,
            recent: VecDeque::new(),
            said: 0,
        }
    }

    /// 至今给出的结果的项数。
    pub fn said(&self) -> u64 {
        self.said
    }

    /// 第 `seen` 项之后的各项结果，写成文字，按先后；其中只有最近的 [`KEPT`] 项。
    pub fn since(&self, seen: u64) -> impl Iterator<Item = &str> {
        let fresh = self.said.saturating_sub(seen);
        let fresh = usize::try_from(fresh).unwrap_or(usize::MAX);
        let skipped = self.recent.len().saturating_sub(fresh);
        self.recent.iter().skip(skipped).map(String::as_str)
    }

    fn tell(&mut self, outcome: &Outcome) {
        if self.recent.len() == KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(outcome.to_string());
        self.said += 1;
    }

    /// 向 `handle` 发出进入 sniff 的命令。
    fn sniff(&mut self, handle: u16) -> io::Result<()> {
        let mut packet = [0; 14];
        let [low, high] = SNIFF.to_le_bytes();
        packet[..4].copy_from_slice(&[COMMAND, low, high, 10]);
        let fields = [
            handle,
            self.interval.slots,
            self.interval.slots,
            ATTEMPT,
            TIMEOUT,
        ];
        for (slot, field) in packet[4..].as_chunks_mut::<2>().0.iter_mut().zip(fields) {
            slot.copy_from_slice(&field.to_le_bytes());
        }
        match self.controller.as_mut() {
            Some(controller) => controller.send(&packet),
            None => Ok(()),
        }
    }

    /// 对到达时刻的各条连接发出进入 sniff 的命令。无法发出时放弃该套接字，返回原因。
    fn ask(&mut self, now: Instant) -> Result<(), Obstacle> {
        for index in 0..self.links.len() {
            let Some(link) = self.links.get(index) else {
                break;
            };
            if !matches!(link.mode, Mode::Due(at) if at <= now) {
                continue;
            }
            let handle = link.handle;
            if let Err(error) = self.sniff(handle) {
                return Err(self.abandon(&error));
            }
            if let Some(link) = self.links.get_mut(index) {
                link.mode = Mode::Asked;
            }
        }
        Ok(())
    }

    /// 放弃原始套接字。原因不是没有权限时，经过 [`REST`] 再次尝试。
    fn abandon(&mut self, error: &io::Error) -> Obstacle {
        let obstacle = Obstacle::of(error);
        self.controller = None;
        self.links.clear();
        self.retry = (obstacle != Obstacle::Denied).then(|| self.host.now() + REST);
        obstacle
    }

    /// 要求停止进行中的查找。
    fn stop_discovery(&mut self) {
        self.discovery = Discovery::Unknown;
        let Ok(mut socket) = self.host.management() else {
            return;
        };
        let [low, high] = STOP_DISCOVERY.to_le_bytes();
        let [index_low, index_high] = ADAPTER.to_le_bytes();
        for kind in DISCOVERIES {
            let command = [low, high, index_low, index_high, 1, 0, kind];
            if socket.send(&command).is_err() {
                return;
            }
        }
        self.stopping = Some(Stopping {
            socket,
            pending: DISCOVERIES.len(),
            statuses: Vec::with_capacity(DISCOVERIES.len()),
        });
    }

    /// 打开原始套接字，对已建立的各条经典连接发出进入 sniff 的命令。
    fn engage(&mut self) -> Result<Vec<u16>, Obstacle> {
        let now = self.host.now();
        let opened = self.host.controller(ADAPTER, &EVENTS);
        let mut controller = opened.map_err(|error| self.abandon(&error))?;
        let listed = controller.links();
        self.controller = Some(controller);
        let handles = listed.map_err(|error| self.abandon(&error))?;
        let link = |handle: &u16| Link {
            handle: *handle,
            mode: Mode::Due(now),
            pause: PAUSE,
        };
        self.links = handles.iter().take(LINKS).map(link).collect();
        self.retry = None;
        self.ask(now)?;
        Ok(self.links.iter().map(|link| link.handle).collect())
    }

    /// 进入安静：停止查找，使各条连接进入 sniff。结果在各条命令得到答复之后给出。
    fn enter(&mut self) {
        self.stop_discovery();
        let entered = match self.engage() {
            Ok(entered) => {
                self.obstacle = None;
                entered
            }
            Err(obstacle) => {
                self.obstacle = Some(obstacle);
                Vec::new()
            }
        };
        self.settling = Some(Settling {
            deadline: self.host.now() + SETTLE,
            entered,
        });
    }

    /// 适配器不可用之后再次尝试。仍不可用时不给出结果。
    fn reenter(&mut self) {
        match self.engage() {
            Ok(entered) => {
                self.stop_discovery();
                self.obstacle = None;
                self.settling = Some(Settling {
                    deadline: self.host.now() + SETTLE,
                    entered,
                });
            }
            Err(Obstacle::Denied) => self.tell(&Outcome::Lost(Obstacle::Denied)),
            Err(_) => {}
        }
    }

    /// 停止查找的各项答复归结成的结果。
    fn discovered(statuses: &[u8], pending: usize) -> Discovery {
        let any = |status: u8| statuses.contains(&status);
        let idle = |status: &u8| [REJECTED, INVALID_PARAMS].contains(status);
        if any(0) {
            Discovery::Stopped
        } else if any(PERMISSION_DENIED) {
            Discovery::Denied
        } else if any(INVALID_INDEX) {
            Discovery::Absent
        } else if pending == 0 && statuses.iter().all(idle) {
            Discovery::Idle
        } else {
            Discovery::Unknown
        }
    }

    /// 进入安静的结果已经齐备、或已到时限时给出。`force` 为真时立即给出。
    fn settle(&mut self, force: bool) {
        let Some(settling) = self.settling.as_ref() else {
            return;
        };
        let answered = |handle: &u16| {
            let link = self.links.iter().find(|link| link.handle == *handle);
            !link.is_some_and(|link| link.mode == Mode::Asked)
        };
        let ready = self.stopping.is_none() && settling.entered.iter().all(answered);
        if !(force || ready || settling.deadline <= self.host.now()) {
            return;
        }
        if let Some(stopping) = self.stopping.take() {
            self.discovery = Self::discovered(&stopping.statuses, stopping.pending);
        }
        let sniffing = |handle: &&u16| {
            let link = self.links.iter().find(|link| link.handle == **handle);
            link.is_some_and(|link| link.mode == Mode::Sniffing)
        };
        let links = match self.obstacle.take() {
            Some(obstacle) => Err(obstacle),
            None => {
                let entered = &settling.entered;
                Ok((entered.len(), entered.iter().filter(sniffing).count()))
            }
        };
        self.settling = None;
        let outcome = Outcome::Quieted {
            discovery: self.discovery,
            links,
            interval: self.interval,
        };
        self.tell(&outcome);
    }

    /// 恢复：使本模块置于 sniff 的各条连接退出，关闭套接字。
    fn leave(&mut self) {
        self.settle(true);
        let mut links = 0;
        if let Some(mut controller) = self.controller.take() {
            let ours = |link: &&Link| matches!(link.mode, Mode::Asked | Mode::Sniffing);
            for link in self.links.iter().filter(ours) {
                let [low, high] = EXIT_SNIFF.to_le_bytes();
                let [handle_low, handle_high] = link.handle.to_le_bytes();
                let packet = [COMMAND, low, high, 2, handle_low, handle_high];
                if controller.send(&packet).is_err() {
                    break;
                }
                links += 1;
            }
        }
        self.links.clear();
        self.retry = None;
        self.stopping = None;
        self.tell(&Outcome::Restored { links });
    }

    /// 控制器发来了一个事件。
    fn heard(&mut self, packet: &[u8]) {
        let [EVENT, code, length, parameters @ ..] = packet else {
            return;
        };
        let parameters = parameters.get(..usize::from(*length)).unwrap_or(parameters);
        let now = self.host.now();
        match (*code, parameters) {
            (CONNECTED, [0, low, high, _, _, _, _, _, _, ACL, ..]) => {
                let handle = u16::from_le_bytes([*low, *high]) & 0x0FFF;
                let known = self.links.iter().any(|link| link.handle == handle);
                if !known && self.links.len() < LINKS {
                    self.links.push(Link {
                        handle,
                        mode: Mode::Due(now + PAUSE),
                        pause: PAUSE,
                    });
                }
            }
            (DISCONNECTED, [0, low, high, ..]) => {
                let handle = u16::from_le_bytes([*low, *high]) & 0x0FFF;
                self.links.retain(|link| link.handle != handle);
            }
            (MODE_CHANGED, [status, low, high, mode, ..]) => {
                let handle = u16::from_le_bytes([*low, *high]) & 0x0FFF;
                let found = self.links.iter_mut().find(|link| link.handle == handle);
                let Some(link) = found else {
                    return;
                };
                link.mode = match (*status, *mode) {
                    (0, SNIFFING) => Mode::Sniffing,
                    // 对端使连接退出了 sniff：隔一段时间再次发出命令，间隔逐次加倍。
                    (0, _) if matches!(link.mode, Mode::Asked | Mode::Sniffing) => {
                        let pause = link.pause;
                        link.pause = (pause * 2).min(LONGEST);
                        Mode::Due(now + pause)
                    }
                    (0, _) => link.mode,
                    (_, _) if link.mode == Mode::Asked => Mode::Refused,
                    (_, _) => link.mode,
                };
            }
            _ => {}
        }
    }

    /// 管理接口发来了一个包：只处理停止查找的答复。
    fn answered(&mut self, packet: &[u8]) {
        let [event_low, event_high, _, _, _, _, low, high, status, ..] = packet else {
            return;
        };
        let event = u16::from_le_bytes([*event_low, *event_high]);
        let opcode = u16::from_le_bytes([*low, *high]);
        let Some(stopping) = self.stopping.as_mut() else {
            return;
        };
        if [COMPLETE, STATUS].contains(&event) && opcode == STOP_DISCOVERY && stopping.pending > 0 {
            stopping.pending -= 1;
            stopping.statuses.push(*status);
        }
    }

    /// 处理已到达的时刻与两个套接字上已到达的包。
    fn advance(&mut self) {
        let now = self.host.now();
        if self.quiet && self.controller.is_none() && self.retry.is_some_and(|at| at <= now) {
            self.retry = Some(now + REST);
            self.reenter();
        }
        let mut packet = [0; PACKET];
        for _ in 0..BATCH {
            let Some(controller) = self.controller.as_mut() else {
                break;
            };
            match controller.recv(&mut packet) {
                Ok(length) => {
                    let packet = packet.get(..length).unwrap_or(&packet);
                    self.heard(packet);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    let obstacle = self.abandon(&error);
                    self.lost(obstacle);
                }
            }
        }
        if let Err(obstacle) = self.ask(now) {
            self.lost(obstacle);
        }
        for _ in 0..BATCH {
            let Some(stopping) = self.stopping.as_mut() else {
                break;
            };
            match stopping.socket.recv(&mut packet) {
                Ok(length) => {
                    let packet = packet.get(..length).unwrap_or(&packet);
                    self.answered(packet);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                // 管理接口出错：查找是否停止不明。
                Err(_) => {
                    self.discovery = Discovery::Unknown;
                    self.stopping = None;
                }
            }
            if let Some(stopping) = self.stopping.take_if(|stopping| stopping.pending == 0) {
                self.discovery = Self::discovered(&stopping.statuses, 0);
            }
        }
        self.settle(false);
    }

    /// 安静期间原始套接字不再可用。进入安静的结果尚未给出时，原因并入该结果。
    fn lost(&mut self, obstacle: Obstacle) {
        match self.settling.as_mut() {
            Some(settling) => {
                settling.entered.clear();
                self.obstacle = Some(obstacle);
            }
            None => self.tell(&Outcome::Lost(obstacle)),
        }
    }

    /// 向环境提出下一次询问的时刻：结果的时限、下一次尝试的时刻与各条连接发出命令的时刻之中最早的。
    fn arm(&mut self) {
        let settling = self.settling.as_ref().map(|settling| settling.deadline);
        let due = |link: &Link| match link.mode {
            Mode::Due(at) => Some(at),
            Mode::Asked | Mode::Sniffing | Mode::Refused => None,
        };
        let links = self.links.iter().filter_map(due);
        if let Some(at) = links.chain(settling).chain(self.retry).min() {
            self.host.recall(at);
        }
    }
}

impl<H: Host> Port<Radio> for Sniffer<H> {
    fn request(&mut self, request: Request) {
        match request {
            Request::Quiet if !self.quiet => {
                self.quiet = true;
                self.enter();
                self.settle(false);
            }
            Request::Restore if self.quiet => {
                self.quiet = false;
                self.leave();
            }
            Request::Quiet | Request::Restore => {}
        }
        self.arm();
    }

    fn poll(&mut self) -> Option<core::convert::Infallible> {
        if self.quiet {
            self.advance();
            self.arm();
        }
        None
    }

    fn pull(&mut self, _supply: &mut dyn Supply<core::convert::Infallible>) -> bool {
        false
    }
}
