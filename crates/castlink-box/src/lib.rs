//! 装到设备上的可执行文件：CarPlay 接入、亿连接出的转接盒，经操作系统的套接字与文件运行。
//!
//! 现有的组合：手机经网络接入；车机经邀请接入，它位于配置给出的地址，配置没有给出时由转接盒在所处的网络上
//! 查找（车机自行连接转接盒的热点之后公布它的服务）；何时投屏由监督器决定；
//! 配置给出了公布所用的地址时，在网络上公布 CarPlay 的服务；配置给出了配置页的端口时，在该端口上提供配置页；
//! 配置给出了浏览器接收端的端口时，在该端口上提供接收页面，车机与浏览器之中先有对端的一方接收投屏。
//! 配件的身份与已配对的手机保存在配置给出的目录中：
//! 身份尚未保存过时生成并保存，此后每次运行沿用；已配对的手机有变化时当即保存。
//!
//! 使用者可以在配置页上更改名称与配对口令、忘记已配对的手机。这些内容在组装时给出：
//! 使用者提出更改时，把更改之后的内容保存到同一目录中，然后重新读回、重新组装（[`serve`]）。
//! 使用者更改过的名称与配对口令优先于配置文件给出的取值。
//!
//! 运行期间得知的每一件事既交给调用方（可执行文件把它写到标准输出），也记入配置页上的运行日志：
//! 设备没有屏幕与串口时，使用者以浏览器查看。
//!
//! 设备可能不具备的硬件各由一层提供，不具备时以缺席的一层代替，其上的各层与配置页据此行事，
//! 无须另行告知。现有的设备不具备配对所用的硬件：配置页相应地显示无法配对。
//!
//! 转接盒随时可能断电：没有停止运行的步骤，须保留的内容在变化时即已落盘。未能落盘、配置页的端口
//! 无法监听时，转接盒继续运行，并在运行期间说明（[`Troubles`]）。

pub mod config;

use std::io::{self, Write};
use std::time::{Duration, SystemTime};

use adapters_linux::storage::Folder;
use adapters_linux::{entropy, Arp, Reactor, Tcp, Udp};
use box_ports::storage::Keeper;
use box_ports::{Absent, Port, Unidentified};
use box_runtime::browser;
use box_runtime::carplay::{
    self, amend, epoch, restore, service, Identity, Preferences, Records, PHONES,
};
use box_runtime::carplay_easyconn::{inviting_shared, seeking_shared};
use box_runtime::console::{consoled, Change, Managed, Shown};
use box_runtime::discovery::{discoverable, Command, Event, Host};
use box_runtime::driver::Driver;
use box_runtime::easyconn;
use box_runtime::journal::{lines, watch_with, Seen, Watched};
use box_runtime::supervisor::{supervise, Policy};
use box_types::bonding::Bonding;
use box_types::{Both, Control, Either, Missing};

pub use config::Config;

/// 命令行的用法。
pub const USAGE: &str = "用法：castlink-box <配置文件>";
/// 配置没有给出车机的地址时的说明。
pub const SEEKING: &str = "没有给出车机的地址：在所处的网络上查找车机";
/// 配置给出了邻居表时说明的一行的开头，其后是邻居表所在的文件。
pub const PROBING: &str = "在邻居中试探等待邀请的车机：";

/// 组装所依据的各项设定：使用者在配置页上更改过的名称与配对口令优先于配置给出的取值，其余各项取自配置。
pub fn chosen(config: &Config, preferences: Preferences) -> Config {
    Config {
        name: preferences.name.unwrap_or_else(|| config.name.clone()),
        pin: preferences.pin.unwrap_or_else(|| config.pin.clone()),
        ..config.clone()
    }
}

/// 对手机扮演车机时的设定：各项取自配置，另有读回的配件身份、本次运行的随机数种子，
/// 以及运行环境在单调时刻的起点读到的日历时刻。
pub fn settings(
    config: &Config,
    identity: Identity,
    seed: [u8; 32],
    started: SystemTime,
) -> carplay::Settings {
    carplay::Settings {
        name: config.name.clone(),
        device_id: config.device_id.clone(),
        identity,
        pin: config.pin.clone(),
        seed,
        width_mm: config.width_mm,
        right_hand_drive: config.right_hand_drive,
        epoch: epoch(started),
    }
}

/// 朝手机的各个端口：字节流、数据报、配对记录的存放处，以及配件身份。设备没有配件身份：
/// 手机要求会话内的配件认证时，答复是无法认证。
type TowardPhone = ((Tcp, Udp), (Keeper<Records, Folder>, Unidentified));
/// 配置页的各个端口：配置页所用的字节流；提供配对的一层的端口，设备不具备相应的硬件，该处没有边界。
type Console = (Tcp, Absent);
/// 转接盒的全部端口：朝手机的各个端口、朝车机的各个端口 `Q` 与浏览器接收端的字节流、配置页的各个端口，
/// 以及公布服务所用的数据报。
type Ports<Q> = (((TowardPhone, (Q, Tcp)), Console), Udp);

/// 设备不具备配对所用的硬件：以缺席的一层代替。
fn bonding() -> Missing<Bonding> {
    Missing::new()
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
}

impl Troubles {
    /// 上一次调用以来新出现的故障，逐行说明：已配对的手机未能保存；配置页的端口未能监听。
    ///
    /// 两者均不使转接盒停止运行：前者只是无法保留到下一次上电，后者只是没有配置页。
    /// 没有新的故障时不占用堆：每一轮驱动之间均调用一次。
    pub fn news(&mut self, records: &Keeper<Records, Folder>, page: &Tcp) -> Vec<String> {
        let mut news = Vec::new();
        let times = records.failures();
        if times > self.unsaved {
            self.unsaved = times;
            // 其后的一次保存已经成功时，最新的内容已在盘上，无须说明。
            if let Some(error) = records.failure() {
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
}

/// 驱动组装好的转接盒 `machine`：`ports` 自左至右是朝手机的各个端口、朝车机的各个端口、
/// 浏览器接收端的字节流、配置页的各个端口与公布服务所用的数据报。
/// 给出 `publish` 时先下达该命令；`preface` 是组装期间已经交给 `report` 的各行，记入运行日志；
/// 运行到 `limit`，没有时一直运行；其间得知的每一件事交给 `report`。
/// 使用者在配置页上提出更改时不再运行，返回该项更改。
fn attend<M, Q>(
    machine: M,
    ports: Ports<Q>,
    reactor: Reactor,
    publish: Option<Command>,
    limit: Option<Duration>,
    preface: &[String],
    report: &mut dyn FnMut(Seen),
) -> Option<Change>
where
    M: Watched<Up = Both<Managed, Control<Command, Event>>>,
    Ports<Q>: Port<M::Down>,
{
    let mut driver = Driver::new(machine, ports, reactor);
    if let Some(publish) = publish {
        driver.command(Either::Right(publish));
    }
    if let Some(note) = M::note(Seen::Told(preface)) {
        driver.command(note);
    }
    let until = limit.map(|limit| driver.now() + limit);
    let mut troubles = Troubles::default();
    let inspect = |ports: &Ports<Q>| {
        let ((((_, (records, _)), (_, viewers)), (page, _)), _) = ports;
        let mut news = troubles.news(records, page);
        news.append(&mut troubles.unwatched(viewers));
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
/// 监听的端口无法绑定时 panic；反应器或端口无法创建、配件的身份无法读回或保存时返回错误。
pub fn serve(
    config: &Config,
    limit: Option<Duration>,
    mut report: impl FnMut(Seen),
) -> io::Result<()> {
    let began = std::time::Instant::now();
    // 上一次组装结束之后交给 `report` 的各行：记入下一次组装的运行日志。
    let mut carried = Vec::new();
    loop {
        let left = limit.map(|limit| limit.saturating_sub(began.elapsed()));
        let Some(change) = assemble(config, left, carried, &mut report)? else {
            return Ok(());
        };
        carried = lines(Seen::Asked(&change));
        if let Err(error) = amend(&mut Folder::new(&config.data), &change) {
            let unsaved = format!("更改未能保存：{error}");
            report(Seen::Told(std::slice::from_ref(&unsaved)));
            carried.push(unsaved);
        }
    }
}

/// 读回须保留的内容，按 `config` 与其中使用者更改过的设定组装并运行，至 `limit` 为止；
/// 使用者在配置页上提出更改时不再运行，返回该项更改。`preface` 是此前已经交给 `report` 的各行，
/// 连同组装期间说明的各行记入运行日志。
fn assemble(
    config: &Config,
    limit: Option<Duration>,
    mut preface: Vec<String>,
    mut report: impl FnMut(Seen),
) -> io::Result<Option<Change>> {
    let reactor = Reactor::new()?;
    let mut folder = Folder::new(&config.data);
    let restored = restore(&mut folder, || Ok((entropy()?, entropy()?)))?;
    // 组装期间说明的各行：交给调用方，并留待记入运行日志。
    let mut say = |lines: &[String]| {
        preface.extend_from_slice(lines);
        report(Seen::Told(lines));
    };
    say(&restored.lines());

    let config = &chosen(config, restored.chosen());
    let phones = restored.known();
    let settings = settings(config, restored.identity, entropy()?, reactor.started());
    let offered = service(&settings);
    if let Some(address) = config.multicast {
        reactor.multicast_via(address);
    }
    let publish = config.announce.map(|address| {
        let told = format!(
            "在网络上公布：{}，地址 {address}，端口 {}",
            offered.kind, offered.port
        );
        say(&[told]);
        let host = Host {
            name: config.host.clone(),
            address,
        };
        let service = offered;
        Command::Publish { host, service }
    });
    // 配置没有给出配置页的端口时不提供配置页。
    if let Some(port) = config.page {
        say(&[format!("配置页：端口 {port}")]);
    }
    let shown = Shown {
        name: &config.name,
        pin: &config.pin,
    };
    let port = config.page;
    // 配置页是选配的功能：它的端口无法监听时只是没有配置页，投屏不受影响。
    let console: Console = (reactor.streams()?.optional(), Absent);
    // 浏览器接收端同样是选配的功能。没有浏览器打开页面时它只占用监听的端口。
    if let Some(port) = config.browser {
        say(&[format!("浏览器接收端：端口 {port}")]);
    }
    let watched = browser::Settings::on(config.browser, &config.name);
    let viewers = reactor.streams()?.optional();
    let toward_car = easyconn::Settings::default();
    let seed = u64::from_le_bytes(entropy()?);
    let records: Keeper<Records, Folder> = Keeper::new(folder, PHONES);
    let phone = (
        (reactor.streams()?, reactor.datagrams()),
        (records, Unidentified::default()),
    );
    let (sink, invites, found) = (reactor.streams()?, reactor.streams()?, reactor.datagrams());
    match config.car {
        Some(car) => {
            let package = &config.package;
            let converting = inviting_shared(settings, phones, toward_car, car, package, watched);
            let supervised = supervise(converting, Policy::default());
            let machine = discoverable(consoled(supervised, shown, port, bonding()), seed);
            let ports = (((phone, ((sink, invites), viewers)), console), found);
            let told = attend(
                machine,
                ports,
                reactor,
                publish,
                limit,
                &preface,
                &mut report,
            );
            Ok(told)
        }
        None => {
            say(&[SEEKING.to_string()]);
            if let Some(table) = &config.neighbours {
                say(&[format!("{PROBING}{}", table.display())]);
            }
            let converting = seeking_shared(settings, phones, toward_car, &config.package, watched);
            let supervised = supervise(converting, Policy::default());
            let machine = discoverable(consoled(supervised, shown, port, bonding()), seed);
            // 查找车机所用的各个端口：多播 DNS 所用的数据报、试探邻居所用的字节流、邻居表。
            let neighbours = Arp::new(config.neighbours.clone());
            let finding = (reactor.datagrams(), (reactor.streams()?, neighbours));
            // 设备不具备低功耗蓝牙与无线网络的客户端一侧：相应的两处没有端口。
            let car = (sink, (Absent, (Absent, (invites, finding))));
            let ports = (((phone, (car, viewers)), console), found);
            let told = attend(
                machine,
                ports,
                reactor,
                publish,
                limit,
                &preface,
                &mut report,
            );
            Ok(told)
        }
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
