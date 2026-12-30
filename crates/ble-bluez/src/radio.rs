//! 射频：画面在送达期间，使蓝牙少占用与无线网络共用的射频。
//!
//! 下层是本机的蓝牙控制器，经两种套接字直接与内核往来（由环境 [`Host`] 打开）：收发 HCI 命令与事件的
//! 原始套接字，以及内核的蓝牙管理接口。与 `bluetoothd` 的往来不经过本模块。
//!
//! 上层要求安静时：
//!
//! - 经管理接口要求停止进行中的查找。
//! - 把寻呼扫描改为间隔较长的交错扫描（[`QUIET_PAGING`]）：本机仍然可被连接，扫描占用射频的时间减少。
//!   此前的取值先行读出，留待恢复。
//! - 对每条已建立的经典连接发出进入 sniff 的命令，间隔由构造时给出（[`Interval`]）。安静期间新建立的经典连接，
//!   在建立 [`PAUSE`] 之后同样发出该命令。对端使一条连接退出 sniff（连接上有数据时如此；本机在该连接上
//!   不是主设备时，对端可以随时如此）之后，隔一段时间再次发出该命令：第一次隔 [`PAUSE`]，此后每次加倍，
//!   至多 [`LONGEST`]。控制器拒绝该命令的连接不再尝试。
//! - 低功耗连接的间隔过小时占满射频。对每条已建立的低功耗连接要求把间隔改到不小于 [`FLOOR`]；
//!   安静期间新建立的、或间隔被改小的低功耗连接，间隔小于 [`FLOOR`] 时在 [`PAUSE`] 之后同样要求。
//!   对端在 [`ANSWER`] 之内没有接受，或接受之后间隔再次变小时，断开该连接。
//!
//! 上层要求恢复时：对安静期间由本模块发出过命令、且没有被对端退出 sniff 的各条经典连接发出退出 sniff 的命令，
//! 把寻呼扫描写回进入安静之前读出的取值（没有读出时写回规范的默认值），然后关闭两个套接字。
//! 低功耗连接的间隔不改回。安静之外本模块不持有套接字，控制器的事件不唤醒转接盒。
//!
//! 本模块不更改适配器经 `bluetoothd` 掌握的任何设置（是否上电、名称、可否被发现、可否配对、可否被连接）：
//! 这些设置归蓝牙配对的端口（[`crate::bonding`]）。配对窗口关闭期间该端口使适配器保持不可被发现，
//! 窗口开启期间可被发现与否以窗口为准，本模块因此不另行关闭「可被发现」，二者不会各自改写同一项设置。
//!
//! 无法执行时不影响上层，只在结果中说明（[`Outcome`]）：
//!
//! - 没有适配器、内核不提供蓝牙、适配器没有启用：安静期间每隔 [`REST`] 再次尝试，适配器可用之后按上述各项进入安静。
//! - 安静期间适配器被移除或停用：同上，并说明一次。
//! - 没有发出命令所需的权限（`CAP_NET_RAW`）：进入安静时即得知，该次安静期间不再尝试。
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
/// 要求对端改动低功耗连接的间隔之后，等待结果的时限。
pub const ANSWER: Duration = Duration::from_secs(10);
/// 低功耗连接的间隔的下限，以 1.25 毫秒为单位：100 毫秒。
pub const FLOOR: u16 = 80;
/// 安静期间寻呼扫描的间隔与窗口（以 0.625 毫秒为单位，各两个字节），以及扫描的类型：交错。
pub const QUIET_PAGING: ([u8; 4], u8) = ([0x00, 0x10, 0x12, 0x00], 0x01);
/// 规范给出的寻呼扫描的默认取值：进入安静之前的取值没有读出时，恢复时写回它。
pub const DEFAULT_PAGING: ([u8; 4], u8) = ([0x00, 0x08, 0x12, 0x00], 0x00);
/// 同时记录的经典连接与低功耗连接各自的条数上限：超出的连接不作处理。
pub const LINKS: usize = 16;
/// 每次被询问时至多处理的包数：其余的留待下一次。
pub const BATCH: usize = 32;
/// 保留的结果的项数。
pub const KEPT: usize = 16;
/// 所管理的适配器的编号。
pub const ADAPTER: u16 = 0;
/// 原始套接字上须接收的各种事件：连接建立、连接断开、命令完成、连接的模式改变、低功耗的各种事件。
pub const EVENTS: [u8; 5] = [CONNECTED, DISCONNECTED, COMPLETED, MODE_CHANGED, LOW_ENERGY];

/// 包的种类：命令与事件。
const COMMAND: u8 = 0x01;
const EVENT: u8 = 0x04;
/// 各种事件的编号。
const CONNECTED: u8 = 0x03;
const DISCONNECTED: u8 = 0x05;
const COMPLETED: u8 = 0x0E;
const MODE_CHANGED: u8 = 0x14;
const LOW_ENERGY: u8 = 0x3E;
/// 低功耗的事件中的三种：连接建立、连接的参数已更新、连接建立（带有更多内容的形式）。
const LOW_CONNECTED: u8 = 0x01;
const LOW_UPDATED: u8 = 0x03;
const LOW_CONNECTED_ENHANCED: u8 = 0x0A;
/// 各条命令的操作码：断开连接，进入与退出 sniff，读写寻呼扫描的间隔与窗口、读写它的类型，
/// 更新低功耗连接的参数。
const DISCONNECT: u16 = 0x0406;
const SNIFF: u16 = 0x0803;
const EXIT_SNIFF: u16 = 0x0804;
const READ_PAGING: u16 = 0x0C1B;
const WRITE_PAGING: u16 = 0x0C1C;
const READ_PAGING_KIND: u16 = 0x0C46;
const WRITE_PAGING_KIND: u16 = 0x0C47;
const UPDATE: u16 = 0x2013;
/// 断开低功耗连接时给出的原因：由本端的使用者结束。
const ENDED_BY_USER: u8 = 0x13;
/// 要求低功耗连接采用的参数：间隔的范围（以 1.25 毫秒为单位，120 至 150 毫秒），不跳过连接事件，
/// 监督超时（以 10 毫秒为单位，6 秒），连接事件的长度不作要求。
const ASKED_PACE: [u16; 6] = [96, 120, 0, 600, 0, 0];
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

/// 一条连接的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bearer {
    /// 经典蓝牙的数据连接。
    Classic,
    /// 低功耗连接。
    LowEnergy,
}

/// 一个控制器的原始套接字。
pub trait Controller: Packets {
    /// 该控制器上已建立的经典数据连接与低功耗连接的句柄与种类。
    fn links(&mut self) -> io::Result<Vec<(u16, Bearer)>>;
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

/// 放慢寻呼扫描的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paging {
    /// 已改为间隔较长的交错扫描。
    Slowed,
    /// 控制器拒绝了命令。
    Refused,
    /// 控制器没有在时限之内答复。
    Unknown,
}

impl fmt::Display for Paging {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Paging::Slowed => "寻呼扫描已放慢",
            Paging::Refused => "寻呼扫描未能放慢：控制器拒绝",
            Paging::Unknown => "寻呼扫描是否放慢不明：控制器没有答复",
        })
    }
}

/// 进入安静时对各条连接的处置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quieted {
    pub paging: Paging,
    /// 已建立的经典连接的条数，以及其中已确认进入 sniff 的条数。
    pub classic: (usize, usize),
    /// 被要求放大间隔的低功耗连接的条数。
    pub low_energy: usize,
}

/// 一次进入安静或恢复的结果，或安静期间的变故。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 进入了安静。
    Quieted {
        discovery: Discovery,
        /// 对控制器的各项处置；无法向它发出命令时是原因。
        controller: Result<Quieted, Obstacle>,
        /// sniff 的间隔。
        interval: Interval,
    },
    /// 安静期间无法继续：此后的连接不再处置，直到适配器重新可用（原因是没有权限时，直到下一次安静）。
    Lost(Obstacle),
    /// 一条低功耗连接的间隔未能放大，已要求断开。
    Severed,
    /// 已恢复：被要求退出 sniff 的经典连接的条数，以及寻呼扫描是否已写回。
    Restored { links: usize, paging: bool },
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Quieted {
                discovery,
                controller: Ok(quieted),
                interval,
            } => {
                write!(f, "蓝牙进入安静：{discovery}；{}；", quieted.paging)?;
                match quieted.classic {
                    (0, _) => f.write_str("没有经典连接")?,
                    (links, sniffing) => write!(
                        f,
                        "{links} 条经典连接中 {sniffing} 条进入 sniff，间隔 {} 毫秒",
                        interval.millis()
                    )?,
                }
                match quieted.low_energy {
                    0 => Ok(()),
                    links => write!(f, "；{links} 条低功耗连接被要求放大间隔"),
                }
            }
            Outcome::Quieted {
                discovery,
                controller: Err(obstacle),
                ..
            } => write!(
                f,
                "蓝牙未能安静：{discovery}；无法向控制器发出命令：{obstacle}"
            ),
            Outcome::Lost(obstacle) => write!(f, "蓝牙的安静中止：{obstacle}"),
            Outcome::Severed => f.write_str("一条低功耗连接的间隔未能放大：已断开该连接"),
            Outcome::Restored { links, paging } => {
                f.write_str("蓝牙恢复：")?;
                match (links, paging) {
                    (0, false) => f.write_str("没有须恢复的设置"),
                    (0, true) => f.write_str("寻呼扫描已写回"),
                    (links, false) => write!(f, "{links} 条经典连接退出 sniff"),
                    (links, true) => write!(f, "{links} 条经典连接退出 sniff，寻呼扫描已写回"),
                }
            }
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

/// 一条低功耗连接的间隔的情形。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// 间隔过小或尚不得知：到该时刻要求对端改动。
    Due(Instant),
    /// 已要求改动：至迟在该时刻须有结果。
    Asked(Instant),
    /// 间隔不小于下限。
    Settled,
}

/// 一条须留意间隔的低功耗连接。
struct Low {
    handle: u16,
    pace: Pace,
    /// 已要求过改动：此后间隔再次过小时断开该连接。
    asked: bool,
}

/// 寻呼扫描的处置。
#[derive(Default)]
struct Scan {
    /// 进入安静之前读出的间隔与窗口、类型。
    activity: Option<[u8; 4]>,
    kind: Option<u8>,
    /// 读取的两条命令各自尚未得到答复。
    reading: (bool, bool),
    /// 写入的命令已发出：恢复时须写回。
    written: bool,
    /// 写入的命令中尚未得到答复的条数。
    pending: usize,
    /// 控制器拒绝了写入。
    refused: bool,
}

/// 进入安静之后尚未给出的结果。
struct Settling {
    /// 至迟在该时刻给出。
    deadline: Instant,
    /// 进入安静时已建立的各条经典连接的句柄。
    entered: Vec<u16>,
    /// 进入安静时被要求放大间隔的低功耗连接的条数。
    low_energy: usize,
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
    lows: Vec<Low>,
    scan: Scan,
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

/// 事件中的句柄：只有低十二位。
fn handle(low: u8, high: u8) -> u16 {
    u16::from_le_bytes([low, high]) & 0x0FFF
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
            lows: Vec::new(),
            scan: Scan::default(),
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

    /// 向控制器发出操作码为 `opcode`、参数为 `parameters` 的命令。没有套接字时不发出。
    fn issue(&mut self, opcode: u16, parameters: &[u8]) -> io::Result<()> {
        let Some(controller) = self.controller.as_mut() else {
            return Ok(());
        };
        let mut packet = [0; 4 + 14];
        let [low, high] = opcode.to_le_bytes();
        let length = parameters.len().min(packet.len() - 4);
        packet[..4].copy_from_slice(&[COMMAND, low, high, length as u8]);
        packet[4..4 + length].copy_from_slice(&parameters[..length]);
        controller.send(&packet[..4 + length])
    }

    /// 发出一条参数是若干个两字节整数的命令。
    fn issue_words(&mut self, opcode: u16, words: &[u16]) -> io::Result<()> {
        let mut parameters = [0; 14];
        let mut length = 0;
        for (slot, word) in parameters.as_chunks_mut::<2>().0.iter_mut().zip(words) {
            *slot = word.to_le_bytes();
            length += 2;
        }
        self.issue(opcode, &parameters[..length])
    }

    /// 放弃原始套接字。原因不是没有权限时，经过 [`REST`] 再次尝试。
    fn abandon(&mut self, error: &io::Error) -> Obstacle {
        let obstacle = Obstacle::of(error);
        self.controller = None;
        self.links.clear();
        self.lows.clear();
        self.scan = Scan::default();
        self.retry = (obstacle != Obstacle::Denied).then(|| self.host.now() + REST);
        obstacle
    }

    /// 对到达时刻的各条经典连接发出进入 sniff 的命令，对到达时刻的各条低功耗连接要求放大间隔；
    /// 要求之后没有在时限之内得到结果的低功耗连接予以断开。无法发出时放弃该套接字，返回原因。
    fn ask(&mut self, now: Instant) -> Result<(), Obstacle> {
        let slots = self.interval.slots;
        for index in 0..self.links.len() {
            let due = |link: &Link| matches!(link.mode, Mode::Due(at) if at <= now);
            let Some(handle) = self.links.get(index).filter(|link| due(link)) else {
                continue;
            };
            let words = [handle.handle, slots, slots, ATTEMPT, TIMEOUT];
            if let Err(error) = self.issue_words(SNIFF, &words) {
                return Err(self.abandon(&error));
            }
            if let Some(link) = self.links.get_mut(index) {
                link.mode = Mode::Asked;
            }
        }
        for index in 0..self.lows.len() {
            let Some(low) = self.lows.get(index) else {
                break;
            };
            let handle = low.handle;
            match low.pace {
                Pace::Due(at) if at <= now => {
                    let [least, most, latency, supervision, shortest, longest] = ASKED_PACE;
                    let words = [handle, least, most, latency, supervision, shortest, longest];
                    if let Err(error) = self.issue_words(UPDATE, &words) {
                        return Err(self.abandon(&error));
                    }
                    if let Some(low) = self.lows.get_mut(index) {
                        low.pace = Pace::Asked(now + ANSWER);
                        low.asked = true;
                    }
                }
                Pace::Asked(until) if until <= now => self.sever(handle)?,
                Pace::Due(_) | Pace::Asked(_) | Pace::Settled => {}
            }
        }
        Ok(())
    }

    /// 断开一条间隔未能放大的低功耗连接。
    fn sever(&mut self, handle: u16) -> Result<(), Obstacle> {
        let [low, high] = handle.to_le_bytes();
        if let Err(error) = self.issue(DISCONNECT, &[low, high, ENDED_BY_USER]) {
            return Err(self.abandon(&error));
        }
        self.lows.retain(|low| low.handle != handle);
        self.tell(&Outcome::Severed);
        Ok(())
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

    /// 读出寻呼扫描此刻的取值，然后改为安静期间的取值。控制器按发出的先后执行各条命令。
    fn slow_paging(&mut self) -> io::Result<()> {
        let (activity, kind) = QUIET_PAGING;
        self.issue(READ_PAGING, &[])?;
        self.issue(READ_PAGING_KIND, &[])?;
        self.scan.reading = (true, true);
        self.issue(WRITE_PAGING, &activity)?;
        self.issue(WRITE_PAGING_KIND, &[kind])?;
        self.scan.written = true;
        self.scan.pending = 2;
        Ok(())
    }

    /// 打开原始套接字，放慢寻呼扫描，对已建立的各条连接发出命令。给出其中经典连接的句柄与低功耗连接的条数。
    fn engage(&mut self) -> Result<(Vec<u16>, usize), Obstacle> {
        let now = self.host.now();
        let opened = self.host.controller(ADAPTER, &EVENTS);
        let mut controller = opened.map_err(|error| self.abandon(&error))?;
        let listed = controller.links();
        self.controller = Some(controller);
        let listed = listed.map_err(|error| self.abandon(&error))?;
        self.retry = None;
        self.scan = Scan::default();
        self.slow_paging().map_err(|error| self.abandon(&error))?;
        let of = |wanted: Bearer| {
            let kept = listed.iter().filter(move |(_, bearer)| *bearer == wanted);
            kept.map(|(handle, _)| *handle).take(LINKS)
        };
        let link = |handle: u16| Link {
            handle,
            mode: Mode::Due(now),
            pause: PAUSE,
        };
        // 已建立的低功耗连接的间隔无从读出：一律要求改到下限以上。
        let low = |handle: u16| Low {
            handle,
            pace: Pace::Due(now),
            asked: false,
        };
        self.links = of(Bearer::Classic).map(link).collect();
        self.lows = of(Bearer::LowEnergy).map(low).collect();
        self.ask(now)?;
        let classic = self.links.iter().map(|link| link.handle).collect();
        Ok((classic, self.lows.len()))
    }

    /// 自此刻起等待进入安静的结果。
    fn await_outcome(&mut self, entered: Vec<u16>, low_energy: usize) {
        self.settling = Some(Settling {
            deadline: self.host.now() + SETTLE,
            entered,
            low_energy,
        });
    }

    /// 进入安静：停止查找，放慢寻呼扫描，处置各条连接。结果在各条命令得到答复之后给出。
    fn enter(&mut self) {
        self.stop_discovery();
        match self.engage() {
            Ok((entered, low_energy)) => {
                self.obstacle = None;
                self.await_outcome(entered, low_energy);
            }
            Err(obstacle) => {
                self.obstacle = Some(obstacle);
                self.await_outcome(Vec::new(), 0);
            }
        }
    }

    /// 适配器不可用之后再次尝试。仍不可用时不给出结果。
    fn reenter(&mut self) {
        match self.engage() {
            Ok((entered, low_energy)) => {
                self.stop_discovery();
                self.obstacle = None;
                self.await_outcome(entered, low_energy);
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
        let ready = self.stopping.is_none()
            && self.scan.pending == 0
            && settling.entered.iter().all(answered);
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
        let paging = match (self.scan.refused, self.scan.pending) {
            (true, _) => Paging::Refused,
            (false, 0) => Paging::Slowed,
            (false, _) => Paging::Unknown,
        };
        let controller = match self.obstacle.take() {
            Some(obstacle) => Err(obstacle),
            None => Ok(Quieted {
                paging,
                classic: (
                    settling.entered.len(),
                    settling.entered.iter().filter(sniffing).count(),
                ),
                low_energy: settling.low_energy,
            }),
        };
        self.settling = None;
        let outcome = Outcome::Quieted {
            discovery: self.discovery,
            controller,
            interval: self.interval,
        };
        self.tell(&outcome);
    }

    /// 进入安静之前寻呼扫描的取值。没有读出、或读出的恰是安静期间的取值（上一次运行没有写回）时，
    /// 是规范的默认值。
    fn paging_before(&self) -> ([u8; 4], u8) {
        match (self.scan.activity, self.scan.kind) {
            (Some(activity), Some(kind)) if (activity, kind) != QUIET_PAGING => (activity, kind),
            _ => DEFAULT_PAGING,
        }
    }

    /// 恢复：使本模块置于 sniff 的各条连接退出，写回寻呼扫描，关闭套接字。
    fn leave(&mut self) {
        self.settle(true);
        let ours = |link: &Link| matches!(link.mode, Mode::Asked | Mode::Sniffing);
        let handles: Vec<u16> = self
            .links
            .iter()
            .filter(|link| ours(link))
            .map(|link| link.handle)
            .collect();
        let mut links = 0;
        for handle in handles {
            if self.issue_words(EXIT_SNIFF, &[handle]).is_err() {
                self.controller = None;
            }
            links += usize::from(self.controller.is_some());
        }
        let (activity, kind) = self.paging_before();
        let rewrite = self.scan.written && self.controller.is_some();
        let paging = rewrite
            && self.issue(WRITE_PAGING, &activity).is_ok()
            && self.issue(WRITE_PAGING_KIND, &[kind]).is_ok();
        self.controller = None;
        self.links.clear();
        self.lows.clear();
        self.scan = Scan::default();
        self.retry = None;
        self.stopping = None;
        self.tell(&Outcome::Restored { links, paging });
    }

    /// 控制器答复了一条命令：`opcode` 是它的操作码，`status` 是结果，`values` 是返回的内容。
    fn completed(&mut self, opcode: u16, status: u8, values: &[u8]) {
        let scan = &mut self.scan;
        match (opcode, values) {
            (READ_PAGING, values) if scan.reading.0 => {
                scan.reading.0 = false;
                if let (0, [a, b, c, d, ..]) = (status, values) {
                    scan.activity = Some([*a, *b, *c, *d]);
                }
            }
            (READ_PAGING_KIND, values) if scan.reading.1 => {
                scan.reading.1 = false;
                if let (0, [kind, ..]) = (status, values) {
                    scan.kind = Some(*kind);
                }
            }
            (WRITE_PAGING | WRITE_PAGING_KIND, _) if scan.pending > 0 => {
                scan.pending -= 1;
                scan.refused |= status != 0;
            }
            _ => {}
        }
    }

    /// 一条低功耗连接的间隔是 `interval`（以 1.25 毫秒为单位）。
    fn paced(&mut self, handle: u16, interval: u16, now: Instant) -> Result<(), Obstacle> {
        let room = self.lows.len() < LINKS;
        let found = self.lows.iter_mut().find(|low| low.handle == handle);
        match (found, interval >= FLOOR) {
            (Some(low), true) => low.pace = Pace::Settled,
            // 已要求过改动，而间隔仍然过小或再次变小。
            (Some(low), false) if low.asked => return self.sever(handle),
            (Some(_), false) => {}
            (None, false) if room => self.lows.push(Low {
                handle,
                pace: Pace::Due(now + PAUSE),
                asked: false,
            }),
            (None, _) => {}
        }
        Ok(())
    }

    /// 控制器发来了一个事件。
    fn heard(&mut self, packet: &[u8]) -> Result<(), Obstacle> {
        let [EVENT, code, length, parameters @ ..] = packet else {
            return Ok(());
        };
        let parameters = parameters.get(..usize::from(*length)).unwrap_or(parameters);
        let now = self.host.now();
        match (*code, parameters) {
            (CONNECTED, [0, low, high, _, _, _, _, _, _, ACL, ..]) => {
                let handle = handle(*low, *high);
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
                let handle = handle(*low, *high);
                self.links.retain(|link| link.handle != handle);
                self.lows.retain(|link| link.handle != handle);
            }
            (COMPLETED, [_, low, high, status, values @ ..]) => {
                self.completed(u16::from_le_bytes([*low, *high]), *status, values);
            }
            (MODE_CHANGED, [status, low, high, mode, ..]) => {
                let handle = handle(*low, *high);
                let found = self.links.iter_mut().find(|link| link.handle == handle);
                let Some(link) = found else {
                    return Ok(());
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
            // 低功耗连接建立：间隔在两种形式中的位置不同。
            (LOW_ENERGY, [LOW_CONNECTED, 0, low, high, rest @ ..]) => {
                if let Some([first, second]) = rest.get(8..10) {
                    let interval = u16::from_le_bytes([*first, *second]);
                    self.paced(handle(*low, *high), interval, now)?;
                }
            }
            (LOW_ENERGY, [LOW_CONNECTED_ENHANCED, 0, low, high, rest @ ..]) => {
                if let Some([first, second]) = rest.get(20..22) {
                    let interval = u16::from_le_bytes([*first, *second]);
                    self.paced(handle(*low, *high), interval, now)?;
                }
            }
            (LOW_ENERGY, [LOW_UPDATED, 0, low, high, first, second, ..]) => {
                let interval = u16::from_le_bytes([*first, *second]);
                self.paced(handle(*low, *high), interval, now)?;
            }
            // 对端拒绝了改动：间隔未变，按仍然过小处理。
            (LOW_ENERGY, [LOW_UPDATED, _, low, high, ..]) => {
                let handle = handle(*low, *high);
                let asked = |low: &Low| low.handle == handle && matches!(low.pace, Pace::Asked(_));
                if self.lows.iter().any(asked) {
                    self.sever(handle)?;
                }
            }
            _ => {}
        }
        Ok(())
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
            self.reenter();
        }
        let mut packet = [0; PACKET];
        for _ in 0..BATCH {
            let Some(controller) = self.controller.as_mut() else {
                break;
            };
            let heard = match controller.recv(&mut packet) {
                Ok(length) => {
                    let packet = packet.get(..length).unwrap_or(&packet);
                    self.heard(packet)
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => Ok(()),
                Err(error) => Err(self.abandon(&error)),
            };
            if let Err(obstacle) = heard {
                self.lost(obstacle);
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

    /// 向环境提出下一次询问的时刻：结果的时限、下一次尝试的时刻、各条连接发出命令的时刻
    /// 与等待对端改动间隔的时限之中最早的。
    fn arm(&mut self) {
        let settling = self.settling.as_ref().map(|settling| settling.deadline);
        let due = |link: &Link| match link.mode {
            Mode::Due(at) => Some(at),
            Mode::Asked | Mode::Sniffing | Mode::Refused => None,
        };
        let paced = |low: &Low| match low.pace {
            Pace::Due(at) | Pace::Asked(at) => Some(at),
            Pace::Settled => None,
        };
        let links = self.links.iter().filter_map(due);
        let lows = self.lows.iter().filter_map(paced);
        let earliest = links.chain(lows).chain(settling).chain(self.retry);
        if let Some(at) = earliest.min() {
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
