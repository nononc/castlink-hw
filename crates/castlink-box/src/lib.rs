//! 装到设备上的可执行文件：CarPlay、Android Auto 或 CarLife 接入，亿连或 CarLife 接出的转接盒，
//! 经操作系统的套接字与文件运行。
//!
//! 现有的组合：手机经网络接入；两侧的协议由配置给出。亿连的车机经邀请接入，它位于配置给出的地址，
//! 配置没有给出时由转接盒在所处的网络上查找（车机自行连接转接盒的热点之后公布它的服务）；CarLife 的车机
//! 由转接盒发出的数据报找到转接盒，数据报发往配置给出的地址，配置没有给出时发往各台邻居；何时投屏由监督器决定；
//! 配置给出了公布所用的地址时，在网络上公布 CarPlay 的服务；配置给出了配置页的端口时，在该端口上提供配置页；
//! 配置给出了浏览器接收端的端口时，在该端口上提供接收页面：车机在场时浏览器观看车机的画面，
//! 车机不在场时浏览器独自接收。
//! 配件的身份与已配对的手机保存在配置给出的目录中：
//! 身份尚未保存过时生成并保存，此后每次运行沿用；已配对的手机有变化时当即保存。
//!
//! 手机要求的配件认证所需的证书与签名取自配置给出的目录（`mfi_identity`）；配置没有给出时，答复是无法认证。
//!
//! 手机一侧的协议是 Android Auto 时，握手所出示的证书与私钥取自配置给出的目录；转接盒在协议规定的端口上
//! 等待手机连接，配置给出了手机的地址时改为主动连接。此时没有配件的身份与已配对的手机，也不公布服务；
//! 手机不经口令配对，配置页上只能更改名称。
//!
//! 手机一侧的协议是 CarLife 时，转接盒在一个数据报端口上等待：手机发来数据报之后，转接盒连接该手机上的
//! 六个端口。内容加密所用的私钥每次组装时现生成，不落盘。此时同样没有配件的身份与已配对的手机，
//! 也不公布服务；配置页上只能更改名称。
//!
//! 配置说明设备具备蓝牙时（蓝牙经系统的 `bluetoothd` 使用，见 `ble_bluez`），配置页上可以开启配对窗口，
//! 窗口开启期间附近的设备可以与转接盒配对。给出了配件身份而没有任何设备与本机的蓝牙保持配对时，
//! 窗口在蓝牙第一次可用时自行开启。同时给出了配件身份时，手机经蓝牙上的配件通道被邀请：
//! 邀请中有转接盒自设的热点与转接盒在其上的地址，手机连接该热点之后接入；只接纳应邀而来的手机。
//! 没有配件身份时不登记配件通道，手机不被邀请，仍经网络自行接入；运行日志与配置页的配对一栏各说明一次。
//! 配置给出了面板上的按键时，使用者按一次按键同样开启配对窗口，窗口已开启时重新计时；给出了指示灯时，
//! 它在窗口开启期间闪烁，完成配对之后常亮片刻。按键无法打开、指示灯无法设置时说明原因，转接盒继续运行。
//! 蓝牙与投屏所用的无线网络共用射频：画面在送达期间，转接盒按配置使蓝牙安静（停止进行中的查找，
//! 放慢寻呼扫描，各条经典连接处于 sniff，低功耗连接采用较长的间隔），投屏结束时恢复；每次进入安静与恢复的结果各说明一行。无法执行时
//! （例如没有所需的权限）说明原因，投屏不受影响。
//!
//! 使用者可以在配置页上更改名称与配对口令、忘记已配对的手机。这些内容在组装时给出：
//! 使用者提出更改时，把更改之后的内容保存到同一目录中，然后重新读回、重新组装（[`serve`]）。
//! 使用者更改过的名称与配对口令优先于配置文件给出的取值。
//!
//! 运行期间得知的每一件事既交给调用方（可执行文件把它写到标准输出），也记入配置页上的运行日志：
//! 设备没有屏幕与串口时，使用者以浏览器查看。
//!
//! 设备可能不具备的硬件各由一层提供，不具备时以缺席的一层代替，其上的各层与配置页据此行事，
//! 无须另行告知。设备不具备蓝牙时没有配对所用的硬件：配置页相应地显示无法配对。
//!
//! 转接盒随时可能断电：没有停止运行的步骤，须保留的内容在变化时即已落盘。未能落盘、配置页的端口
//! 无法监听时，转接盒继续运行，并在运行期间说明（[`Troubles`]）。

pub mod bluetooth;
pub mod config;

use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::{Duration, SystemTime};

use adapters_linux::gadget::Gadget;
use adapters_linux::panel;
use adapters_linux::storage::Folder;
use adapters_linux::{entropy, Arp, Reactor, Tcp, Udp};
use ble_bluez::bonding::Agent;
use ble_bluez::channel::Channel;
use ble_bluez::radio::{self, Sniffer};
use box_model::endpoint::{SinkEnd, SourceEnd};
use box_ports::storage::Keeper;
use box_ports::{Absent, Port, Unidentified};
use box_runtime::androidauto;
use box_runtime::browser::{self, sharing, Shared};
use box_runtime::carlife;
use box_runtime::carlife_host;
use box_runtime::carplay::{
    self, amend, changed, direct, epoch, invited, preferred, restore, service, Identity, Records,
    PHONES,
};
use box_runtime::console::{consoled, Change, Consoled, Managed, Shown, Window};
use box_runtime::discovery::{discoverable, Command, Discoverable, Event, Host, Service};
use box_runtime::driver::Driver;
use box_runtime::easyconn::{self, Invited, Sought, Wired};
use box_runtime::journal::{lines, watch_with, Seen, Watched};
use box_runtime::radio::{hushed, Hushed};
use box_runtime::supervisor::{supervise, Policy, Supervised};
use box_types::bonding::Bonding;
use box_types::panel::Panel;
use box_types::radio::Radio;
use box_types::{Both, Control, Either, Machine, Missing, Passthrough};
use mfi_identity::{Attestor, Signer};

use bluetooth::{forgotten, recalled, Controllers, Remembered, SystemBus};
pub use config::Config;
use config::{CarPlay, CarProtocol, Casting, Common, Phone};

/// 命令行的用法。
pub const USAGE: &str = "用法：castlink-box <配置文件>";
/// 配置没有给出车机的地址时的说明。
pub const SEEKING: &str = "没有给出车机的地址：在所处的网络上查找车机";
/// 配置给出了邻居表时说明的一行的开头，其后是邻居表所在的文件。
pub const PROBING: &str = "在邻居中试探等待邀请的车机：";
/// 车机一侧的协议是 CarLife、配置给出了车机的地址时说明的一行的开头，其后是该地址。
pub const CALLING: &str = "车机一侧的协议是 CarLife：向车机发出数据报，车机的地址 ";
/// 车机一侧的协议是 CarLife、配置没有给出车机的地址时说明的一行的开头，其后是邻居表所在的文件。
pub const CALLING_AROUND: &str = "车机一侧的协议是 CarLife：向各台邻居发出数据报，邻居表 ";
/// 车机一侧的协议是 CarLife，而配置既没有给出车机的地址、也没有给出邻居表时的原因：数据报无处可发。
pub const UNREACHABLE_CAR: &str = "车机一侧的协议是 CarLife 时须给出车机的地址或邻居表";
/// 车机经 USB 线缆接入时说明的一行的开头，其后是 FunctionFS 挂载的目录。
pub const CABLED: &str = "车机经 USB 线缆接入：复用通道的接口由该目录提供 ";
/// 配置给出了配件身份时说明的一行的开头，其后是配件身份所在的目录。
pub const IDENTIFIED: &str = "配件身份：取自 ";
/// 配置说明设备具备蓝牙而没有给出配件身份时说明的一行。
pub const UNINVITED: &str = "蓝牙：没有配件身份，附近的设备可以配对，iPhone 不被邀请";
/// 配置说明设备具备蓝牙而没有给出配件身份时，配置页的配对一栏显示的提醒。
pub const UNINVITED_CAUTION: &str =
    "没有配件身份：附近的设备可以与转接盒配对，iPhone 不会经蓝牙被邀请接入。";
/// 配置说明设备具备蓝牙并给出了配件身份时说明的一行的开头，其后是热点的名称与转接盒在其上的地址。
pub const INVITING: &str = "蓝牙：手机经配件通道邀请，连接热点 ";
/// 配置给出了面板上的按键时说明的一行的开头，其后是按键所在的输入设备与键码。
pub const BUTTON: &str = "面板的按键：按一次即开启配对窗口，输入设备 ";
/// 配置给出了面板上的指示灯时说明的一行的开头，其后是指示灯的目录。
pub const LIGHT: &str = "面板的指示灯：配对窗口开启期间闪烁，目录 ";
/// 投屏期间使蓝牙安静时说明的一行的开头，其后是 sniff 的间隔。
pub const HUSHING: &str = "投屏期间蓝牙安静：停止查找，放慢寻呼扫描，经典连接处于 sniff，间隔 ";
/// 投屏期间不改变蓝牙时说明的一行。
pub const UNHUSHED: &str = "投屏期间不改变蓝牙";
/// 使用者要求忘记手机之后的一次组装中、设备具备蓝牙时说明的一行。
pub const FORGETTING: &str = "蓝牙：移除系统中已配对的各台设备";
/// 手机一侧的协议是 Android Auto 时说明的一行的开头，其后是证书与私钥所在的目录。
pub const HOSTING: &str = "手机一侧的协议是 Android Auto：握手所用的证书与私钥取自 ";
/// 手机一侧的协议是 CarLife 时说明的一行的开头，其后是转接盒等待手机发来数据报的端口，
/// 以及是否要求手机加密内容（[`SEALING`] 或 [`UNSEALED`]）。
pub const AWAITING_CALL: &str = "手机一侧的协议是 CarLife：等待手机发来数据报，端口 ";
/// 要求手机加密内容时，[`AWAITING_CALL`] 一行的结尾。
pub const SEALING: &str = "；要求手机加密内容";
/// 不要求手机加密内容时，[`AWAITING_CALL`] 一行的结尾。
pub const UNSEALED: &str = "；不要求手机加密内容";
/// 内容加密所用的私钥无法生成时的原因。
pub const UNKEYED: &str = "内容加密所用的私钥无法生成";
/// 转接盒等待手机连接时说明的一行的开头，其后是端口。
pub const AWAITING_PHONE: &str = "在该端口上等待手机连接：";
/// 转接盒主动连接手机时说明的一行的开头，其后是手机的地址与端口。
pub const DIALLING_PHONE: &str = "主动连接手机：";
/// 配件通道在字节流边界上的端口号。蓝牙上没有端口：该编号只用于在状态机与端口之间指明该路字节流。
pub const CHANNEL: u16 = 1;

/// 对手机扮演 CarPlay 的车机时的设定：各项取自配置，另有读回的配件身份、本次运行的随机数种子，
/// 以及运行环境在单调时刻的起点读到的日历时刻。
pub fn settings(
    common: &Common,
    carplay: &CarPlay,
    identity: Identity,
    seed: [u8; 32],
    started: SystemTime,
) -> carplay::Settings {
    carplay::Settings {
        name: common.name.clone(),
        device_id: carplay.device_id.clone(),
        identity,
        pin: carplay.pin.clone(),
        seed,
        width_mm: common.width_mm,
        right_hand_drive: common.right_hand_drive,
        epoch: epoch(started),
    }
}

/// 手机经网络接入所用的各个端口：字节流、数据报、配对记录的存放处，以及配件身份 `I`。
/// 没有配件身份时 `I` 是 [`Unidentified`]：手机要求会话内的配件认证时，答复是无法认证。
type Network<I> = ((Tcp, Udp), (Keeper<Records, Folder>, I));
/// 设备具备蓝牙时朝手机的各个端口：经网络接入所用的各个端口之后，是配件通道的字节流与配件通道所用的配件身份。
type Wireless = (Network<Attestor>, (Channel<SystemBus>, Attestor));
/// 使蓝牙安静的端口：直接与蓝牙控制器往来。
type Quieter = Sniffer<Controllers>;
/// 设备具备蓝牙时提供配对的一层与管理面板的一层的端口。
type Fitted = (Agent<SystemBus>, panel::Panel);
/// 配置页的各个端口：配置页所用的字节流，以及提供配对的一层与管理面板的一层的端口 `G`；
/// 设备不具备相应的硬件时这两处没有边界。
type Console<G> = (Tcp, G);
/// 转接盒的全部端口：朝手机的各个端口 `P`、朝车机的各个端口 `Q` 与浏览器接收端的字节流、
/// 管理其他无线电的一层的端口 `A`（设备不具备这样的无线电、或配置要求不改变它时该处没有边界）、
/// 配置页的各个端口，以及公布服务所用的数据报。
type Ports<P, Q, A, G> = ((((P, (Q, Tcp)), A), Console<G>), Udp);
/// 车机由转接盒查找时朝车机的各个端口：朝车机的字节流，两处没有边界（设备不具备的低功耗蓝牙与无线网络的
/// 客户端一侧），邀请所用的字节流，以及查找车机所用的各个端口（多播 DNS 所用的数据报、试探邻居所用的字节流、邻居表）。
type Seeking = (Tcp, (Absent, (Absent, (Tcp, (Udp, (Tcp, Arp))))));
/// 车机一侧的协议是 CarLife 时朝车机的各个端口：朝车机的字节流，寻找车机所用的数据报与邻居表。
type Calling = (Tcp, (Udp, Arp));
/// 受监督、带有配置页并在网络上公布服务的转接盒：内容源是 `S`，朝车机的一侧是 `K`，
/// 管理其他无线电的一层是 `R`，提供配对的一层是 `B`，管理面板的一层是 `L`。
type Boxed<S, K, R, B, L> = Discoverable<Consoled<Hushed<Supervised<S, Shared<K>>, R>, B, L>>;

/// 管理其他无线电的一层的端口：其中可以有进入安静与恢复的结果。
trait Airwaves {
    /// 尚未说明过的各项结果，逐行说明；`troubles` 记录已经说明到何处。
    fn aired(&self, troubles: &mut Troubles) -> Vec<String>;
}

/// 该处没有边界时没有结果。
impl Airwaves for Absent {
    fn aired(&self, _troubles: &mut Troubles) -> Vec<String> {
        Vec::new()
    }
}

impl<H: radio::Host> Airwaves for Sniffer<H> {
    fn aired(&self, troubles: &mut Troubles) -> Vec<String> {
        troubles.aired(self)
    }
}

/// 提供配对的一层与管理面板的一层的端口：其中可以有面板的故障。
trait Fittings {
    /// 面板至此记下的各行故障。
    fn faults(&self) -> &[String];
}

/// 这两处没有边界时没有故障。
impl Fittings for (Absent, Absent) {
    fn faults(&self) -> &[String] {
        &[]
    }
}

impl Fittings for Fitted {
    fn faults(&self) -> &[String] {
        self.1.faults()
    }
}

/// 朝手机的各个端口：其中可以有配对记录的存放处。
trait TowardPhone {
    /// 配对记录的存放处。手机一侧的协议没有配对记录时没有。
    fn records(&self) -> Option<&Keeper<Records, Folder>>;

    /// 最近一次经配件通道接入的手机。设备不具备蓝牙、或尚没有手机接入时没有。
    fn dialed(&self) -> Option<&str> {
        None
    }
}

impl<I> TowardPhone for Network<I> {
    fn records(&self) -> Option<&Keeper<Records, Folder>> {
        Some(&self.1 .0)
    }
}

impl TowardPhone for Wireless {
    fn records(&self) -> Option<&Keeper<Records, Folder>> {
        self.0.records()
    }

    fn dialed(&self) -> Option<&str> {
        self.1 .0.last()
    }
}

/// 手机一侧的协议是 Android Auto 时朝手机的只有字节流。
impl TowardPhone for Tcp {
    fn records(&self) -> Option<&Keeper<Records, Folder>> {
        None
    }
}

/// 手机一侧的协议是 CarLife 时朝手机的是字节流与数据报。
impl TowardPhone for (Tcp, Udp) {
    fn records(&self) -> Option<&Keeper<Records, Folder>> {
        None
    }
}

/// 随设备所具备的硬件而不同的部分：朝手机的一侧、提供配对的一层、管理面板的一层，以及管理其他无线电的一层。
struct Equipment<S, P, B, L, G, R, A> {
    /// 朝手机的一侧。
    source: S,
    /// 它下方的各个端口。
    toward_phone: P,
    /// 配对窗口的设定。
    window: Window,
    /// 配置页的配对一栏另行显示的提醒。没有须提醒的事项时没有。
    caution: Option<&'static str>,
    /// 提供配对的一层。设备不具备相应的硬件时是缺席的一层。
    bonding: B,
    /// 管理面板的一层。设备不具备蓝牙时是缺席的一层：面板只用于配对。
    panel: L,
    /// 这两层下方的端口。
    fittings: G,
    /// 管理其他无线电的一层。设备不具备这样的无线电、或配置要求不改变它时是缺席的一层。
    radio: R,
    /// 该层下方的端口。
    airwaves: A,
}

/// 设备不具备蓝牙时的部分。
type Plain<S, P> =
    Equipment<S, P, Missing<Bonding>, Missing<Panel>, (Absent, Absent), Missing<Radio>, Absent>;
/// 设备具备蓝牙时的部分：管理其他无线电的一层是 `R`，它下方的端口是 `A`。
type Paired<S, P, R, A> = Equipment<S, P, Passthrough<Bonding>, Passthrough<Panel>, Fitted, R, A>;

impl<S, P> Plain<S, P> {
    /// 设备不具备蓝牙时的部分：朝手机的一侧是 `source`，它下方的各个端口是 `toward_phone`；
    /// 提供配对的一层、管理面板的一层与管理其他无线电的一层缺席。
    fn plain(source: S, toward_phone: P) -> Self {
        Equipment {
            source,
            toward_phone,
            window: Window::default(),
            caution: None,
            bonding: Missing::new(),
            panel: Missing::new(),
            fittings: (Absent, Absent),
            radio: Missing::new(),
            airwaves: Absent,
        }
    }
}

impl<S, P> Paired<S, P, Missing<Radio>, Absent> {
    /// 设备具备蓝牙、投屏期间不改变它时的部分：朝手机的一侧是 `source`，它下方的各个端口是 `toward_phone`，
    /// 配对与面板经端口 `fittings` 使用，配对窗口的设定是 `window`；管理其他无线电的一层缺席。
    fn pairing(source: S, toward_phone: P, fittings: Fitted, window: Window) -> Self {
        Equipment {
            source,
            toward_phone,
            window,
            caution: None,
            bonding: Passthrough::new(),
            panel: Passthrough::new(),
            fittings,
            radio: Missing::new(),
            airwaves: Absent,
        }
    }

    /// 配置页的配对一栏另行显示提醒 `caution`。
    fn cautioned(mut self, caution: &'static str) -> Self {
        self.caution = Some(caution);
        self
    }

    /// 投屏期间另经端口 `airwaves` 使蓝牙安静。
    fn hushed(self, airwaves: Quieter) -> Paired<S, P, Passthrough<Radio>, Quieter> {
        Equipment {
            source: self.source,
            toward_phone: self.toward_phone,
            window: self.window,
            caution: self.caution,
            bonding: self.bonding,
            panel: self.panel,
            fittings: self.fittings,
            radio: Passthrough::new(),
            airwaves,
        }
    }
}

/// 一次组装中在朝车机的一侧之外已经备好的各部分。
struct Prepared<'a, S, P, B, L, G, R, A> {
    /// 随设备所具备的硬件而不同的部分。
    equipment: Equipment<S, P, B, L, G, R, A>,
    /// 配置页上显示的内容中由组装处给出的各项。
    shown: Shown<'a>,
    /// 配置页所用的字节流。
    page: Tcp,
    /// 浏览器接收端的设定。
    watched: browser::Settings,
    /// 浏览器接收端的字节流。
    viewers: Tcp,
    /// 公布服务的状态机应答时随机推迟所用的种子。
    seed: u64,
    /// 公布服务所用的数据报。
    found: Udp,
    /// 起初下达的公布服务的命令。不公布时没有。
    publish: Option<Command>,
}

/// 端口的故障中已经说明过的部分：每一次故障只说明一次。
#[derive(Debug, Default)]
pub struct Troubles {
    /// 已配对的手机未能保存的次数。
    unsaved: u64,
    /// 配置页未能监听的端口数。
    unheard: usize,
    /// 浏览器接收端未能监听的端口数。
    unwatched: usize,
    /// 管理其他无线电的一层已经说明过的结果的项数。
    aired: u64,
    /// 面板已经说明过的故障的行数。
    faulted: usize,
}

impl Troubles {
    /// 上一次调用以来新出现的故障，逐行说明：已配对的手机未能保存；配置页的端口未能监听。
    ///
    /// 两者均不使转接盒停止运行：前者只是无法保留到下一次上电，后者只是没有配置页。
    /// 没有新的故障时不占用堆：每一轮驱动之间均调用一次。
    ///
    /// `records` 是配对记录的存放处；手机一侧的协议没有配对记录时没有。
    pub fn news(&mut self, records: Option<&Keeper<Records, Folder>>, page: &Tcp) -> Vec<String> {
        let mut news = Vec::new();
        let times = records.map_or(0, Keeper::failures);
        if times > self.unsaved {
            self.unsaved = times;
            // 其后的一次保存已经成功时，最新的内容已在盘上，无须说明。
            if let Some(error) = records.and_then(Keeper::failure) {
                news.push(format!("已配对的手机未能保存（第 {times} 次）：{error}"));
            }
        }
        for (port, error) in &page.refused()[self.unheard..] {
            news.push(format!("配置页无法监听端口 {port}：{error}；不提供配置页"));
        }
        self.unheard = page.refused().len();
        news
    }

    /// 上一次调用以来新出现的故障：浏览器接收端的端口未能监听。转接盒继续运行，只是没有浏览器接收端。
    pub fn unwatched(&mut self, viewers: &Tcp) -> Vec<String> {
        let refused = viewers.refused();
        let news = refused.iter().skip(self.unwatched).map(|(port, error)| {
            format!("浏览器接收端无法监听端口 {port}：{error}；不提供浏览器接收端")
        });
        let news = news.collect();
        self.unwatched = refused.len();
        news
    }

    /// 面板至此记下的各行故障 `faults` 之中，上一次调用以来新出现的各行。转接盒继续运行，
    /// 只是出了故障的按键或指示灯不再使用。没有新的故障时不占用堆。
    pub fn faulted(&mut self, faults: &[String]) -> Vec<String> {
        let news = faults.iter().skip(self.faulted).cloned().collect();
        self.faulted = faults.len();
        news
    }

    /// 上一次调用以来蓝牙进入安静与恢复的各项结果，逐行说明。它们不是故障，经同一途径说明：
    /// 射频的边界没有报告。没有新的结果时不占用堆。
    pub fn aired<H: radio::Host>(&mut self, radio: &Sniffer<H>) -> Vec<String> {
        let news = radio.since(self.aired).map(str::to_string).collect();
        self.aired = radio.said();
        news
    }
}

/// 一次运行的条件。
struct Terms<'a> {
    /// 运行到该时长为止；没有时一直运行。
    limit: Option<Duration>,
    /// 存放处所在的目录：最近接入的手机有变化时保存到其中。
    data: &'a Path,
    /// 组装期间已经交给 `report` 的各行：记入运行日志。
    preface: &'a [String],
}

/// 驱动组装好的转接盒 `machine`：`ports` 自左至右是朝手机的各个端口、朝车机的各个端口、
/// 浏览器接收端的字节流、配置页的各个端口与公布服务所用的数据报。
/// 给出 `publish` 时先下达该命令；按 `terms` 运行，其间得知的每一件事交给 `report`。
/// 使用者在配置页上提出更改时不再运行，返回该项更改。
fn attend<M, P, Q, A, G>(
    machine: M,
    ports: Ports<P, Q, A, G>,
    reactor: Reactor,
    publish: Option<Command>,
    terms: Terms,
    report: &mut dyn FnMut(Seen),
) -> Option<Change>
where
    M: Watched<Up = Both<Managed, Control<Command, Event>>>,
    P: TowardPhone,
    A: Airwaves,
    G: Fittings,
    Ports<P, Q, A, G>: Port<M::Down>,
{
    let ((((toward_phone, _), _), _), _) = &ports;
    let mut remembered = Remembered::new(Folder::new(terms.data), toward_phone.dialed());
    let mut driver = Driver::new(machine, ports, reactor);
    if let Some(publish) = publish {
        driver.command(Either::Right(publish));
    }
    if let Some(note) = M::note(Seen::Told(terms.preface)) {
        driver.command(note);
    }
    let until = terms.limit.map(|limit| driver.now() + limit);
    let mut troubles = Troubles::default();
    let inspect = |ports: &Ports<P, Q, A, G>| {
        let ((((toward_phone, (_, viewers)), airwaves), (page, fittings)), _) = ports;
        let mut news = troubles.news(toward_phone.records(), page);
        news.append(&mut troubles.faulted(fittings.faults()));
        news.append(&mut troubles.unwatched(viewers));
        news.append(&mut airwaves.aired(&mut troubles));
        news.append(&mut remembered.news(toward_phone.dialed()));
        news
    };
    watch_with(&mut driver, until, inspect, &mut *report)
}

/// 按 `config` 组装并运行；其间得知的每一件事交给 `report`。给出 `limit` 时运行该时长后返回，
/// 否则一直运行。
///
/// 使用者在配置页上提出更改时，把更改之后的内容保存到存放处，然后重新读回、重新组装并继续运行：
/// 此前的各条连接随之断开，由对端重新接入。更改未能保存时说明原因，按原有的内容重新组装。
///
/// 监听的端口无法绑定时 panic；反应器或端口无法创建、配件的身份无法读回或保存时返回错误；
/// 车机一侧的协议是 CarLife 而车机的地址与邻居表均没有给出时同样返回错误。
pub fn serve(
    config: &Config,
    limit: Option<Duration>,
    mut report: impl FnMut(Seen),
) -> io::Result<()> {
    let began = std::time::Instant::now();
    // 上一次组装结束之后交给 `report` 的各行：记入下一次组装的运行日志。
    let mut carried = Vec::new();
    // CarLife 内容加密所用的私钥：第一次用到时生成，此后各次组装共用。
    let mut private = None;
    // 上一次组装因使用者要求忘记手机而结束：下一次组装一并移除系统中的蓝牙配对。
    let mut forget = false;
    loop {
        let left = limit.map(|limit| limit.saturating_sub(began.elapsed()));
        let changed = assemble(config, left, carried, forget, &mut private, &mut report)?;
        let Some(change) = changed else {
            return Ok(());
        };
        carried = lines(Seen::Asked(&change));
        forget = change == Change::Forget;
        let mut folder = Folder::new(&config.common.data);
        let saved = amend(&mut folder, &change);
        let saved = saved.and_then(|()| match forget {
            true => forgotten(&mut folder),
            false => Ok(()),
        });
        if let Err(error) = saved {
            let unsaved = format!("更改未能保存：{error}");
            report(Seen::Told(std::slice::from_ref(&unsaved)));
            carried.push(unsaved);
        }
    }
}

/// 自 `directory` 读取配件身份，构成提供配件身份的端口：答复就绪时唤醒 `reactor`。无法读取时返回错误。
fn attestor(directory: &Path, reactor: &Reactor) -> io::Result<Attestor> {
    let signer = Signer::from_directory(directory).map_err(|error| {
        let directory = directory.display();
        io::Error::other(format!("配件身份无法读取（{directory}）：{error}"))
    })?;
    Attestor::new(signer, box_ports::Reactor::waker(reactor))
}

/// 一次组装中与手机一侧的协议、与设备所具备的硬件均无关的部分。
struct Assembly<'a> {
    /// 与手机一侧的协议无关的各项设定，其中使用者更改过的名称已经采用。
    common: &'a Common,
    /// 配对口令，其中使用者更改过的已经采用。手机不经口令配对时没有。
    pin: Option<&'a str>,
    reactor: Reactor,
    /// 在网络上公布的服务，手机据以找到转接盒：转接盒在手机所处网络上的地址，以及该服务。不公布时没有。
    publish: Option<(Ipv4Addr, Service)>,
    limit: Option<Duration>,
    /// 此前已经交给 `report` 的各行，连同组装期间说明的各行：记入运行日志。
    preface: Vec<String>,
    report: &'a mut dyn FnMut(Seen),
}

impl Assembly<'_> {
    /// 说明组装期间的若干行：交给调用方，并留待记入运行日志。
    fn say(&mut self, lines: &[String]) {
        self.preface.extend_from_slice(lines);
        (self.report)(Seen::Told(lines));
    }

    /// 设备具备蓝牙时与配件身份无关的各个端口：蓝牙配对的端口与面板的端口，以及配置要求投屏期间使蓝牙安静时的射频端口。
    /// 经 `bluetooth` 给出的系统总线使用 `bluetoothd`；`forget` 为真时一并移除系统中已配对的各台设备。
    fn bluetooth(
        &mut self,
        bluetooth: &config::Bluetooth,
        forget: bool,
    ) -> io::Result<(Fitted, Option<Quieter>)> {
        let bus = SystemBus::new(self.reactor.outlet()?, &bluetooth.bus);
        // 使用者在手机上按转接盒的名称找到它：适配器在蓝牙上显示的名称取同一个名称。
        let pairing = Agent::new(bus).named(&self.common.name);
        // 忘记手机时连同系统中的蓝牙配对：否则手机仍可经蓝牙接入，而转接盒已不接纳它。
        let pairing = match forget {
            true => {
                self.say(&[FORGETTING.to_string()]);
                pairing.forgetting()
            }
            false => pairing,
        };
        let quiet = match bluetooth.casting {
            Casting::Quiet(interval) => {
                self.say(&[format!("{HUSHING}{} 毫秒", interval.millis())]);
                let controllers = Controllers::new(self.reactor.outlet()?);
                Some(Sniffer::new(controllers, interval))
            }
            Casting::Keep => {
                self.say(&[UNHUSHED.to_string()]);
                None
            }
        };
        let mut panel = self.reactor.panel();
        if let Some(button) = &bluetooth.panel.button {
            let device = button.device.display();
            self.say(&[format!("{BUTTON}{device}，键码 {}", button.key)]);
            panel = panel.with_button(&button.device, button.key);
        }
        if let Some(light) = &bluetooth.panel.light {
            self.say(&[format!("{LIGHT}{}", light.display())]);
            panel = panel.with_light(light);
        }
        Ok(((pairing, panel), quiet))
    }

    /// 以 `equipment` 组装并运行，至 `limit` 为止；使用者在配置页上提出更改时不再运行，返回该项更改。
    fn run<S, P, B, L, G, R, A>(
        mut self,
        equipment: Equipment<S, P, B, L, G, R, A>,
    ) -> io::Result<Option<Change>>
    where
        S: Machine<Up = SourceEnd>,
        P: TowardPhone,
        B: Machine<Up = Bonding>,
        L: Machine<Up = Panel>,
        G: Fittings,
        R: Machine<Up = Radio>,
        A: Airwaves,
        Boxed<S, Invited, R, B, L>: Watched<Up = Both<Managed, Control<Command, Event>>>,
        Ports<P, (Tcp, Tcp), A, G>: Port<<Boxed<S, Invited, R, B, L> as Machine>::Down>,
        Boxed<S, Sought, R, B, L>: Watched<Up = Both<Managed, Control<Command, Event>>>,
        Ports<P, Seeking, A, G>: Port<<Boxed<S, Sought, R, B, L> as Machine>::Down>,
        Boxed<S, Wired, R, B, L>: Watched<Up = Both<Managed, Control<Command, Event>>>,
        Ports<P, Gadget, A, G>: Port<<Boxed<S, Wired, R, B, L> as Machine>::Down>,
        Boxed<S, carlife::Wireless, R, B, L>: Watched<Up = Both<Managed, Control<Command, Event>>>,
        Ports<P, Calling, A, G>: Port<<Boxed<S, carlife::Wireless, R, B, L> as Machine>::Down>,
    {
        let config = self.common;
        if let Some(address) = config.multicast {
            self.reactor.multicast_via(address);
        }
        let publish = self.publish.take();
        let publish = publish.map(|(address, service)| {
            let told = format!(
                "在网络上公布：{}，地址 {address}，端口 {}",
                service.kind, service.port
            );
            self.say(&[told]);
            let host = Host {
                name: config.host.clone(),
                address,
            };
            Command::Publish { host, service }
        });
        // 配置没有给出配置页的端口时不提供配置页。
        if let Some(port) = config.page {
            self.say(&[format!("配置页：端口 {port}")]);
        }
        let shown = Shown {
            name: &config.name,
            pin: self.pin,
            caution: equipment.caution,
        };
        // 配置页是选配的功能：它的端口无法监听时只是没有配置页，投屏不受影响。
        let page = self.reactor.streams()?.optional();
        // 浏览器接收端同样是选配的功能。没有浏览器打开页面时它只占用监听的端口。
        if let Some(port) = config.browser {
            self.say(&[format!("浏览器接收端：端口 {port}")]);
        }
        let watched = browser::Settings::on(config.browser, &config.name);
        let viewers = self.reactor.streams()?.optional();
        let seed = u64::from_le_bytes(entropy()?);
        let found = self.reactor.datagrams();
        let prepared = Prepared {
            equipment,
            shown,
            page,
            watched,
            viewers,
            seed,
            found,
            publish,
        };
        if config.car_protocol == CarProtocol::CarLife {
            let calling = match (config.car, &config.neighbours) {
                (Some(car), _) => format!("{CALLING}{car}"),
                (None, Some(table)) => format!("{CALLING_AROUND}{}", table.display()),
                (None, None) => return Err(io::Error::other(UNREACHABLE_CAR)),
            };
            self.say(&[calling]);
            let toward_car = carlife::Settings::new(entropy()?);
            let toward_car = carlife::wireless(config.car, toward_car);
            let neighbours = Arp::new(config.neighbours.clone());
            let car: Calling = (
                self.reactor.streams()?,
                (self.reactor.datagrams(), neighbours),
            );
            return Ok(self.drive(prepared, toward_car, car));
        }
        let toward_car = easyconn::Settings::default();
        if let Some(usb) = &config.usb {
            self.say(&[format!("{CABLED}{}", usb.functions.display())]);
            let outlet = self.reactor.outlet()?;
            let (attachment, controller) = (usb.attachment.clone(), usb.controller.clone());
            let cable = Gadget::open(
                &usb.functions,
                attachment,
                controller,
                &easyconn::CABLE,
                &outlet,
            )?;
            let toward_car = easyconn::wired(entropy()?, toward_car);
            return Ok(self.drive(prepared, toward_car, cable));
        }
        let (sink, invites) = (self.reactor.streams()?, self.reactor.streams()?);
        let Some(car) = config.car else {
            self.say(&[SEEKING.to_string()]);
            if let Some(table) = &config.neighbours {
                self.say(&[format!("{PROBING}{}", table.display())]);
            }
            let toward_car = easyconn::sought(&config.package, toward_car);
            // 查找车机所用的各个端口：多播 DNS 所用的数据报、试探邻居所用的字节流、邻居表。
            let neighbours = Arp::new(config.neighbours.clone());
            let finding = (
                self.reactor.datagrams(),
                (self.reactor.streams()?, neighbours),
            );
            // 设备不具备低功耗蓝牙与无线网络的客户端一侧：相应的两处没有端口。
            let car: Seeking = (sink, (Absent, (Absent, (invites, finding))));
            return Ok(self.drive(prepared, toward_car, car));
        };
        let toward_car = easyconn::invited(car, &config.package, toward_car);
        Ok(self.drive(prepared, toward_car, (sink, invites)))
    }

    /// 把 `prepared` 与朝车机的一侧 `toward_car`、它下方的各个端口 `car` 组装成转接盒并运行，至 `limit` 为止；
    /// 使用者在配置页上提出更改时不再运行，返回该项更改。
    fn drive<S, P, B, L, G, R, A, K, Q>(
        self,
        prepared: Prepared<S, P, B, L, G, R, A>,
        toward_car: K,
        car: Q,
    ) -> Option<Change>
    where
        S: Machine<Up = SourceEnd>,
        P: TowardPhone,
        B: Machine<Up = Bonding>,
        L: Machine<Up = Panel>,
        G: Fittings,
        R: Machine<Up = Radio>,
        A: Airwaves,
        K: Machine<Up = SinkEnd>,
        Boxed<S, K, R, B, L>: Watched<Up = Both<Managed, Control<Command, Event>>>,
        Ports<P, Q, A, G>: Port<<Boxed<S, K, R, B, L> as Machine>::Down>,
    {
        let config = self.common;
        let equipment = prepared.equipment;
        let converting = sharing(equipment.source, toward_car, prepared.watched);
        // 类型参数须写明：留待推断时，约束中转接盒整体的形式被取作此处的参数。
        let supervised = supervise::<S, Shared<K>>(converting, Policy::default());
        let supervised = hushed(supervised, equipment.radio);
        let managed = consoled(
            supervised,
            prepared.shown,
            config.page,
            equipment.window,
            equipment.bonding,
            equipment.panel,
        );
        let machine = discoverable(managed, prepared.seed);
        let toward = (
            (equipment.toward_phone, (car, prepared.viewers)),
            equipment.airwaves,
        );
        let console = (prepared.page, equipment.fittings);
        let ports = ((toward, console), prepared.found);
        let terms = Terms {
            limit: self.limit,
            data: &config.data,
            preface: &self.preface,
        };
        attend(
            machine,
            ports,
            self.reactor,
            prepared.publish,
            terms,
            self.report,
        )
    }
}

/// 读回须保留的内容，按 `config` 与其中使用者更改过的设定组装并运行，至 `limit` 为止；
/// 使用者在配置页上提出更改时不再运行，返回该项更改。`preface` 是此前已经交给 `report` 的各行，
/// 连同组装期间说明的各行记入运行日志。`forget` 为真时，设备具备蓝牙则一并移除系统中已配对的各台设备。
/// `private` 是 CarLife 内容加密所用的私钥：要求内容加密而尚未生成时生成并保存于其中。
fn assemble(
    config: &Config,
    limit: Option<Duration>,
    preface: Vec<String>,
    forget: bool,
    private: &mut Option<carlife_host::Private>,
    report: &mut dyn FnMut(Seen),
) -> io::Result<Option<Change>> {
    let reactor = Reactor::new()?;
    let mut folder = Folder::new(&config.common.data);
    let carplay = match &config.phone {
        Phone::CarPlay(carplay) => carplay,
        Phone::AndroidAuto(android) => {
            // 没有配件的身份与已配对的手机：须保留的只有使用者更改过的设定，其中只有名称有用。
            let preferences = preferred(&mut folder);
            let told = changed(&preferences);
            let common = &config.common.chosen(&preferences.unwrap_or_default());
            let identity = androidauto::identity(&android.identity)?;
            let settings = androidauto::Settings {
                seed: entropy()?,
                identity,
                suites: Vec::new(),
                name: common.name.clone(),
                unit: androidauto::unit(&common.name),
                width_mm: common.width_mm,
                right_hand_drive: common.right_hand_drive,
                parked: android.parked,
                dial: android.phone,
            };
            let mut assembly = Assembly {
                common,
                pin: None,
                publish: None,
                reactor,
                limit,
                preface,
                report,
            };
            assembly.say(&Vec::from_iter(told));
            let reaching = match android.phone {
                Some(phone) => format!("{DIALLING_PHONE}{phone}"),
                None => format!("{AWAITING_PHONE}{}", androidauto::PORT),
            };
            let hosting = format!("{HOSTING}{}", android.identity.display());
            assembly.say(&[hosting, reaching]);
            let toward_phone = assembly.reactor.streams()?;
            return assembly.run(Equipment::plain(
                androidauto::Source::new(settings),
                toward_phone,
            ));
        }
        Phone::CarLife(carlife) => {
            // 同样没有配件的身份与已配对的手机：须保留的只有使用者更改过的名称。
            let preferences = preferred(&mut folder);
            let told = changed(&preferences);
            let common = &config.common.chosen(&preferences.unwrap_or_default());
            let settings = carlife_host::Settings {
                encrypts: carlife.encrypts,
                ..carlife_host::settings(&common.name)
            };
            if carlife.encrypts && private.is_none() {
                let fresh = carlife_host::Private::from_seed(entropy()?);
                *private = Some(fresh.ok_or(io::Error::other(UNKEYED))?);
            }
            let private = private.clone().filter(|_| carlife.encrypts);
            let mut assembly = Assembly {
                common,
                pin: None,
                publish: None,
                reactor,
                limit,
                preface,
                report,
            };
            assembly.say(&Vec::from_iter(told));
            let sealing = if carlife.encrypts { SEALING } else { UNSEALED };
            let awaiting = format!("{AWAITING_CALL}{}{sealing}", carlife_host::PORT);
            assembly.say(&[awaiting]);
            let toward_phone = (assembly.reactor.streams()?, assembly.reactor.datagrams());
            return assembly.run(Equipment::plain(
                carlife_host::Source::new(settings, private),
                toward_phone,
            ));
        }
    };
    let restored = restore(&mut folder, || Ok((entropy()?, entropy()?)))?;
    let restored_lines = restored.lines();
    // 使用者更改过的名称与配对口令优先于配置给出的取值。
    let preferences = restored.chosen();
    let common = &config.common.chosen(&preferences);
    let carplay = &carplay.chosen(&preferences);
    let phones = restored.known();
    let started = reactor.started();
    let settings = settings(common, carplay, restored.identity, entropy()?, started);
    let mut assembly = Assembly {
        common,
        pin: Some(&carplay.pin),
        publish: carplay
            .announce
            .map(|address| (address, service(&settings))),
        reactor,
        limit,
        preface,
        report,
    };
    assembly.say(&restored_lines);

    let last = recalled(&mut folder);
    let records: Keeper<Records, Folder> = Keeper::new(folder, PHONES);
    let network = (assembly.reactor.streams()?, assembly.reactor.datagrams());
    let Some(bluetooth) = &carplay.bluetooth else {
        // 设备不具备蓝牙：手机经网络自行接入，提供配对的一层缺席。
        let source = direct(settings, phones);
        return match &carplay.identity {
            Some(directory) => {
                let identity = attestor(directory, &assembly.reactor)?;
                assembly.say(&[format!("{IDENTIFIED}{}", directory.display())]);
                assembly.run(Equipment::plain(source, (network, (records, identity))))
            }
            None => {
                let toward_phone = (network, (records, Unidentified::default()));
                assembly.run(Equipment::plain(source, toward_phone))
            }
        };
    };
    // 没有任何设备与本机的蓝牙保持配对时配对窗口自行开启；没有配件身份时不自行开启，
    // 由使用者在配置页上开启。
    let window = Window {
        lasts: bluetooth.window,
        unprompted: carplay.identity.is_some(),
    };
    let Some(directory) = carplay.identity.as_deref() else {
        // 设备具备蓝牙而没有配件身份：附近的设备可以配对，手机不被邀请，经网络自行接入。
        // 只接纳应邀手机的一层与配件通道均不组装。
        assembly.say(&[UNINVITED.to_string()]);
        let toward_phone = (network, (records, Unidentified::default()));
        let (fittings, quiet) = assembly.bluetooth(bluetooth, forget)?;
        let source = direct(settings, phones);
        let equipment =
            Equipment::pairing(source, toward_phone, fittings, window).cautioned(UNINVITED_CAUTION);
        return match quiet {
            Some(airwaves) => assembly.run(equipment.hushed(airwaves)),
            None => assembly.run(equipment),
        };
    };
    // 设备具备蓝牙并有配件身份：手机经配件通道邀请，配件通道与朝手机的一侧各用一份配件身份。
    let identity = || attestor(directory, &assembly.reactor);
    let (for_phone, for_channel) = (identity()?, identity()?);
    assembly.say(&[format!("{IDENTIFIED}{}", directory.display())]);
    let hotspot = bluetooth.hotspot.as_ref();
    let hotspot = hotspot.ok_or(io::Error::other("经配件通道邀请手机时须给出热点"))?;
    let wireless = hotspot.for_phone(CHANNEL);
    let source = invited(settings, phones, wireless)
        .ok_or(io::Error::other("设备标识不是硬件地址的形式"))?;
    let told = format!(
        "{INVITING}{}，转接盒的地址 {}",
        hotspot.name(),
        hotspot.address()
    );
    assembly.say(&[told]);
    // 由本机连接手机时，首先连接上一次运行中最近接入的一台。
    let bus = SystemBus::new(assembly.reactor.outlet()?, &bluetooth.bus);
    let channel = Channel::new(bus, true).preferring(last);
    let toward_phone = ((network, (records, for_phone)), (channel, for_channel));
    let (fittings, quiet) = assembly.bluetooth(bluetooth, forget)?;
    let equipment = Equipment::pairing(source, toward_phone, fittings, window);
    match quiet {
        Some(airwaves) => assembly.run(equipment.hushed(airwaves)),
        None => assembly.run(equipment),
    }
}

/// 可执行文件的全部过程：`words`（不含程序名）给出配置文件的路径；按其中的设定一直运行，
/// 把运行期间得知的事逐行写入 `out`。
///
/// 正常运行时不返回。参数或配置不可用、或无法运行时返回退出码 2，原因写入 `err`。
pub fn run(
    mut words: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let config = match (words.next(), words.next()) {
        (Some(path), None) => std::fs::read_to_string(&path)
            .map_err(|error| format!("无法读取 {path}：{error}"))
            .and_then(|text| Config::parse(&text).map_err(|reason| format!("{path}：{reason}"))),
        _ => Err(USAGE.to_string()),
    };
    // 说明无法写出时无从另行报告。
    let ran = config.and_then(|config| {
        let tell = |seen: Seen| {
            for line in lines(seen) {
                let _ = writeln!(out, "{line}");
            }
        };
        serve(&config, None, tell).map_err(|error| format!("无法运行：{error}"))
    });
    if let Err(reason) = ran {
        let _ = writeln!(err, "{reason}");
    }
    2
}
