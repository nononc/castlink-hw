//! 无线网络的客户端一侧：经 wpa_supplicant 的控制接口加入热点，网关取自内核的路由表。
//!
//! [`Wireless`] 提供无线网络客户端的边界（`box_types::station::Station`）：加入热点经 wpa_supplicant 的
//! 控制套接字进行；是否已取得地址、网关是哪一个，自内核给出的路由表（`/proc/net/route` 或格式相同的文件）读出。
//!
//! 边界与某一种无线网络服务无关：控制接口的协议与路由表的解析分别写在本模块内，换用其他服务
//! （例如 nl80211 或 NetworkManager）时另写一个提供同一道边界的端口即可，其余各层不动。
//!
//! 控制套接字登记在反应器上：控制接口发来事件时唤醒等待。取得地址由操作系统完成，没有事件可等：
//! 等待地址期间，本端口要求反应器的等待每隔一段时间结束一次，届时重新读取路由表。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fmt::Write;
use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant as Monotonic};

use box_ports::Port;
use box_types::station::{Notice, Request, Station};
use box_types::Supply;
use mio::net::UnixDatagram;
use mio::{Interest, Registry, Token};

use crate::reactor::Recall;

/// 套接字登记时使用的标记：事件只用于唤醒等待。
const WAKE: Token = Token(0);

/// 等待控制接口应答一条命令的最长时间。应答经本机的套接字到达，通常远短于此；
/// 超过时判定控制接口没有应答。等待期间驱动不处理其他事情。
const REPLY_WITHIN: Duration = Duration::from_millis(500);

/// 连接上热点之后等待取得地址的最长时间，除非另行设定（[`Wireless::address_within`]）。
const ADDRESS_WITHIN: Duration = Duration::from_secs(30);

/// 等待取得地址期间，相邻两次读取路由表的间隔。
const RECHECK: Duration = Duration::from_millis(250);

/// 一次加入之内，连续多少次扫描没有找到热点即判定未能加入。控制接口在每次扫描没有找到之后
/// 隔一段时间（不另行配置时为 5 秒）再次扫描：热点刚开设、或一次扫描漏过它时，其后的扫描仍会找到。
const ABSENT_SCANS: u32 = 3;

/// 路由表中表示该项为通往网关的一位（`RTF_GATEWAY`）。
const GATEWAY_FLAG: u32 = 0x2;

/// 为本端绑定的控制套接字取一个与同时存在的其他套接字不相同的名称。
static NEXT: AtomicU32 = AtomicU32::new(0);

/// 一条控制接口事件的类别。wpa_supplicant 的非请求消息以 `<优先级>` 开头，其后是事件名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// 已连接上热点。
    Connected,
    /// 与热点断开。
    Disconnected,
    /// 未能加入：关联或认证被拒、密码不符。
    Rejected,
    /// 一次扫描中没有找到该热点。
    Absent,
    /// 其他事件，不据此行事。
    Other,
}

/// 判断一条消息是否为非请求事件：wpa_supplicant 的事件以 `<优先级>` 开头。
fn is_event(message: &str) -> bool {
    message.starts_with('<')
}

/// 一条事件消息的类别。
fn classify(message: &str) -> Event {
    if message.contains("CTRL-EVENT-CONNECTED") {
        Event::Connected
    } else if message.contains("CTRL-EVENT-DISCONNECTED") {
        Event::Disconnected
    } else if message.contains("CTRL-EVENT-SSID-TEMP-DISABLED")
        || message.contains("CTRL-EVENT-ASSOC-REJECT")
        || message.contains("CTRL-EVENT-AUTH-REJECT")
    {
        Event::Rejected
    } else if message.contains("CTRL-EVENT-NETWORK-NOT-FOUND") {
        Event::Absent
    } else {
        Event::Other
    }
}

/// 路由表中与一个接口有关的内容。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Routes {
    /// 表中有经由该接口的路由：操作系统为接口配置地址时即加入通往所在网段的路由，
    /// 有路由因此说明地址已取得。
    configured: bool,
    /// 该接口的默认路由所指的网关。
    gateway: Option<Ipv4Addr>,
}

/// 读出路由表中与接口 `interface` 有关的内容。
///
/// 表的第一行是表头；此后每行一项，各栏以空白分隔，依次是接口、目的地址、网关、标志……前四栏之外不读取，
/// 不合乎该格式的行略过。默认路由的目的地址为零，标志中带有通往网关的一位。
/// 内核把地址的四个字节按主机的字节序当作一个整数，以十六进制写出；读回时同样按主机的字节序取出四个字节。
fn routes(table: &str, interface: &str) -> Routes {
    let entry = |line: &str| {
        let mut columns = line.split_whitespace();
        let iface = columns.next()?;
        let destination = columns.next()?;
        let gateway = u32::from_str_radix(columns.next()?, 16).ok()?;
        let flags = u32::from_str_radix(columns.next()?, 16).ok()?;
        let default = destination == "00000000" && flags & GATEWAY_FLAG != 0;
        let gateway = default.then(|| Ipv4Addr::from(gateway.to_ne_bytes()));
        (iface == interface).then_some(gateway)
    };
    let mut found = Routes::default();
    for gateway in table.lines().skip(1).filter_map(entry) {
        found.configured = true;
        found.gateway = found.gateway.or(gateway);
    }
    found
}

/// 各字节的十六进制写法，小写，不带分隔。
fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// wpa_supplicant 的控制接口：本端绑定一个套接字，连接到它的控制套接字，并请求接收非请求事件。
struct Control {
    socket: UnixDatagram,
    /// 本端绑定的套接字的路径，用过之后删去。
    bound: PathBuf,
    /// 读到的、尚未取走的非请求事件。
    events: VecDeque<String>,
}

impl Control {
    /// 连接到 `server` 处的控制套接字，登记本端的套接字，并请求接收非请求事件。
    fn open(registry: &Registry, server: &Path) -> io::Result<Self> {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let bound = std::env::temp_dir().join(format!("castlink-wpa-{}-{id}", std::process::id()));
        let _ = std::fs::remove_file(&bound);
        let socket = UnixDatagram::bind(&bound)?;
        // 此后任一步失败时，本端绑定的套接字随 `control` 一并删去。
        let mut control = Control {
            socket,
            bound,
            events: VecDeque::new(),
        };
        control.socket.connect(server)?;
        registry.register(&mut control.socket, WAKE, Interest::READABLE)?;
        if control.command("ATTACH")? != "OK" {
            return Err(io::Error::other("控制接口拒绝接收事件"));
        }
        Ok(control)
    }

    /// 发送一条命令并取得应答。其间到达的非请求事件记下，供此后取走。
    ///
    /// 控制接口的应答不带编号：发出命令之后到达的第一条不是事件的消息即作为它的应答。
    fn command(&mut self, request: &str) -> io::Result<String> {
        self.socket.send(request.as_bytes())?;
        let deadline = Monotonic::now() + REPLY_WITHIN;
        loop {
            match self.receive() {
                Some(message) if is_event(&message) => self.events.push_back(message),
                Some(message) => return Ok(message),
                None if Monotonic::now() >= deadline => {
                    return Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "控制接口未在限期内应答",
                    ));
                }
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// 取一条已到达的消息，移除末尾的空白与空字节。此刻没有时没有。
    fn receive(&mut self) -> Option<String> {
        let mut buffer = [0u8; 4096];
        let len = self.socket.recv(&mut buffer).ok()?;
        let text = String::from_utf8_lossy(&buffer[..len]);
        let trimmed = text.trim_end_matches(|c: char| c == '\0' || c.is_whitespace());
        Some(trimmed.to_string())
    }

    /// 读出套接字上已到达的全部消息：事件记下，不属于任何命令的应答丢弃。
    fn settle(&mut self) {
        while let Some(message) = self.receive() {
            if is_event(&message) {
                self.events.push_back(message);
            }
        }
    }

    /// 取走此刻的全部非请求事件：此前记下的，以及套接字上已到达的。
    fn drain(&mut self) -> Vec<String> {
        self.settle();
        self.events.drain(..).collect()
    }

    /// 丢弃此刻的全部非请求事件。
    fn discard(&mut self) {
        self.settle();
        self.events.clear();
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.bound);
    }
}

/// 加入热点的进展。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// 既未在加入，也未加入任何热点。
    Idle,
    /// 正在加入，尚未连接上热点。`absent` 是自开始加入或上一次连接上热点以来，没有找到热点的扫描的次数。
    Joining { absent: u32 },
    /// 已连接上热点，尚未得出地址的结论。自 `since` 起等待，在 `next` 再次读取路由表；
    /// `configured` 表示上一次读取时该接口已有路由而没有默认路由。
    Associated {
        since: Monotonic,
        next: Monotonic,
        configured: bool,
    },
    /// 已加入。
    Joined,
}

/// 经 wpa_supplicant 的控制接口提供无线网络客户端的边界。
///
/// - 加入热点：先清除此前配置的网络，再新建一个网络、填入名称与密码（开放的热点以 `key_mgmt NONE` 表示），
///   然后选用它。名称以十六进制给出，其中的任何字节因此都不影响命令的解析。
///   控制接口拒绝其中任一步、或半秒之内没有应答时，报告未能加入；等待应答期间驱动不处理其他事情。
/// - 连接上热点（`CTRL-EVENT-CONNECTED`）之后等待操作系统取得地址，其间每隔四分之一秒读取一次路由表：
///   出现该接口的默认路由时报告已加入，网关即该路由所指的地址；该接口已有路由、隔了一次读取仍没有
///   默认路由的，报告已加入而没有网关。等待至多一段时间（[`Wireless::address_within`]），届时该接口
///   仍没有任何路由的，令控制接口断开并报告未能加入。路由表无法读取时无从得知地址：连接上热点即报告
///   已加入，没有网关。
/// - 路由表中的内容由操作系统维护：此前所在的网络留下的路由在操作系统清除之前同样会被读到。
/// - 关联或认证被拒、密码不符（`CTRL-EVENT-SSID-TEMP-DISABLED`、`-ASSOC-REJECT`、`-AUTH-REJECT`）时，
///   令控制接口断开并报告未能加入。控制接口在被拒之后自行重试：不令其断开时，它此后仍可能连接上该热点。
/// - 一次扫描没有找到热点（`CTRL-EVENT-NETWORK-NOT-FOUND`）不作结果，控制接口随后再次扫描。
///   一次加入之内连续三次扫描均没有找到时，令控制接口断开并报告未能加入；连接上热点之后重新计数。
/// - 尚未报告已加入期间的断开不作结果：切换热点时会先与原热点断开，连接上之后又断开的，由控制接口重新连接。
/// - 已加入之后断开（`CTRL-EVENT-DISCONNECTED`）报告热点已不再可用。
/// - 再次要求加入、或要求离开时，此前加入的或正在加入的先行放弃：其结果不再报告，
///   此前到达而尚未处理的事件一并丢弃。
pub struct Wireless {
    control: Control,
    routes: PathBuf,
    interface: String,
    state: State,
    notices: VecDeque<Notice>,
    recall: Recall,
    address_within: Duration,
}

impl Wireless {
    /// 经 `control` 处的控制套接字加入热点，自 `routes` 处的路由表读取接口 `interface` 的路由。
    /// 等待地址期间经 `recall` 要求反应器的等待按时结束。
    pub(crate) fn new(
        registry: &Registry,
        recall: Recall,
        control: &Path,
        routes: PathBuf,
        interface: String,
    ) -> io::Result<Self> {
        Ok(Wireless {
            control: Control::open(registry, control)?,
            routes,
            interface,
            state: State::Idle,
            notices: VecDeque::new(),
            recall,
            address_within: ADDRESS_WITHIN,
        })
    }

    /// 连接上热点之后等待取得地址的最长时间改为 `limit`。不设定时为 30 秒。
    pub fn address_within(mut self, limit: Duration) -> Self {
        self.address_within = limit;
        self
    }

    /// 放弃此前加入的或正在加入的热点：不再报告它的结果。已到达的消息属于它，一并丢弃：
    /// 其中的事件不计入此后的加入，此前超时的命令迟到的应答不作为此后命令的应答。
    fn abandon(&mut self) {
        self.notices.clear();
        self.control.discard();
        self.state = State::Idle;
    }

    /// 配置并选用名为 `ssid` 的网络。任一步未得到 `OK` 时视为未能加入。
    fn join(&mut self, ssid: &str, password: Option<&str>) {
        self.abandon();
        match self.configure(ssid, password) {
            Ok(()) => self.state = State::Joining { absent: 0 },
            Err(()) => self.notices.push_back(Notice::Failed),
        }
    }

    /// 向控制接口下达配置并选用网络的各步。任一步失败时返回错误。
    fn configure(&mut self, ssid: &str, password: Option<&str>) -> Result<(), ()> {
        self.ok("REMOVE_NETWORK all")?;
        let id = self
            .reply("ADD_NETWORK")
            .and_then(|reply| reply.parse::<u32>().ok());
        let Some(id) = id else {
            return Err(());
        };
        self.ok(&format!("SET_NETWORK {id} ssid {}", hex(ssid.as_bytes())))?;
        match password {
            Some(password) => self.ok(&format!("SET_NETWORK {id} psk \"{password}\""))?,
            None => self.ok(&format!("SET_NETWORK {id} key_mgmt NONE"))?,
        }
        self.ok(&format!("SELECT_NETWORK {id}"))
    }

    /// 下达一条命令，取得应答；控制接口出错时没有。
    fn reply(&mut self, request: &str) -> Option<String> {
        self.control.command(request).ok()
    }

    /// 下达一条应得到 `OK` 的命令。不是 `OK`（含出错）时返回错误。
    fn ok(&mut self, request: &str) -> Result<(), ()> {
        match self.reply(request) {
            Some(reply) if reply == "OK" => Ok(()),
            _ => Err(()),
        }
    }

    /// 令控制接口断开并清除配置的网络。
    fn release(&mut self) {
        let _ = self.control.command("DISCONNECT");
        let _ = self.control.command("REMOVE_NETWORK all");
    }

    /// 未能加入：令控制接口断开，使其不再尝试，然后报告。
    fn fail(&mut self) {
        self.state = State::Idle;
        self.release();
        self.notices.push_back(Notice::Failed);
    }

    /// 已加入：报告一次，连同网关。
    fn joined(&mut self, gateway: Option<Ipv4Addr>) {
        self.state = State::Joined;
        self.notices.push_back(Notice::Joined { gateway });
    }

    /// 已连接上热点、自 `since` 起等待地址：读取路由表，得出结论，或继续等待。
    /// `configured` 表示上一次读取时该接口已有路由而没有默认路由。
    fn address(&mut self, since: Monotonic, configured: bool) {
        let now = Monotonic::now();
        let table = std::fs::read_to_string(&self.routes).ok();
        let Some(found) = table.map(|table| routes(&table, &self.interface)) else {
            // 路由表无法读取：无从得知地址，不再等待。
            return self.joined(None);
        };
        let expired = now.duration_since(since) >= self.address_within;
        if found.gateway.is_some() {
            self.joined(found.gateway);
        } else if found.configured && (configured || expired) {
            // 地址已取得，隔了一次读取仍没有默认路由：该网络不提供网关。
            self.joined(None);
        } else if expired {
            self.fail();
        } else {
            let next = now + RECHECK;
            let configured = found.configured;
            self.state = State::Associated {
                since,
                next,
                configured,
            };
            self.recall.by(next);
        }
    }

    /// 等待地址期间：到达再次读取路由表的时刻时读取，否则要求反应器的等待届时结束。
    fn await_address(&mut self) {
        let State::Associated {
            since,
            next,
            configured,
        } = self.state
        else {
            return;
        };
        if Monotonic::now() < next {
            self.recall.by(next);
        } else {
            self.address(since, configured);
        }
    }

    /// 处理一条事件：按当前的进展给出报告。
    fn observe(&mut self, event: Event) {
        match (self.state, event) {
            (State::Joining { .. }, Event::Connected) => self.address(Monotonic::now(), false),
            // 连接上之后、取得地址之前断开：由控制接口重新连接，届时重新等待地址。
            (State::Associated { .. }, Event::Disconnected) => {
                self.state = State::Joining { absent: 0 };
            }
            (State::Joining { .. } | State::Associated { .. }, Event::Rejected) => self.fail(),
            (State::Joining { absent }, Event::Absent) => {
                let absent = absent + 1;
                if absent < ABSENT_SCANS {
                    self.state = State::Joining { absent };
                } else {
                    self.fail();
                }
            }
            (State::Joined, Event::Disconnected) => {
                self.state = State::Idle;
                self.notices.push_back(Notice::Lost);
            }
            _ => {}
        }
    }
}

impl Port<Station> for Wireless {
    fn request(&mut self, request: Request) {
        match request {
            Request::Join { ssid, password } => self.join(&ssid, password.as_deref()),
            Request::Leave => {
                self.abandon();
                self.release();
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        if self.notices.is_empty() {
            for message in self.control.drain() {
                self.observe(classify(&message));
            }
            self.await_address();
        }
        self.notices.pop_front()
    }

    fn pull(&mut self, _supply: &mut dyn Supply<Infallible>) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内核在本机上写出一个地址的方式：四个字节按主机的字节序当作一个整数。
    fn written(address: Ipv4Addr) -> String {
        format!("{:08X}", u32::from_ne_bytes(address.octets()))
    }

    /// 接口已有路由，网关为 `gateway`。
    fn configured(gateway: Option<Ipv4Addr>) -> Routes {
        Routes {
            configured: true,
            gateway,
        }
    }

    #[test]
    fn the_default_route_of_the_interface_gives_the_gateway() {
        let router = Ipv4Addr::new(192, 168, 2, 1);
        let table = format!(
            "Iface\tDestination\tGateway\t\tFlags\tRefCnt\tUse\tMetric\tMask\n\
             wlan0\t{}\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
             wlan0\t00000000\t{}\t0003\t0\t0\t0\t00000000\n",
            written(Ipv4Addr::new(192, 168, 2, 0)),
            written(router),
        );
        assert_eq!(routes(&table, "wlan0"), configured(Some(router)));
    }

    /// 192.168.2.1 由内核写出的文字：同一个地址在两种字节序的机器上写法不同。
    #[cfg(target_endian = "little")]
    const ROUTER_AS_WRITTEN: &str = "0102A8C0";
    #[cfg(target_endian = "big")]
    const ROUTER_AS_WRITTEN: &str = "C0A80201";

    #[test]
    fn an_address_is_read_in_the_byte_order_of_the_machine() {
        let table = format!(
            "Iface\tDestination\tGateway\tFlags\nwlan0\t00000000\t{ROUTER_AS_WRITTEN}\t0003\n"
        );
        let router = Ipv4Addr::new(192, 168, 2, 1);
        assert_eq!(routes(&table, "wlan0"), configured(Some(router)));
    }

    #[test]
    fn with_several_default_routes_the_first_one_gives_the_gateway() {
        let first = Ipv4Addr::new(192, 168, 2, 1);
        let table = format!(
            "Iface\tDestination\tGateway\tFlags\n\
             wlan0\t00000000\t{}\t0003\n\
             wlan0\t00000000\t{}\t0003\n",
            written(first),
            written(Ipv4Addr::new(192, 168, 2, 254)),
        );
        assert_eq!(routes(&table, "wlan0"), configured(Some(first)));
    }

    #[test]
    fn routes_that_are_not_the_default_show_the_address_was_obtained_but_give_no_gateway() {
        let table = format!(
            "Iface\tDestination\tGateway\t\tFlags\n\
             wlan0\t00000000\t{}\t0001\n\
             wlan0\t{}\t{}\t0003\n",
            written(Ipv4Addr::new(192, 168, 2, 1)),
            written(Ipv4Addr::new(10, 0, 0, 0)),
            written(Ipv4Addr::new(192, 168, 2, 9)),
        );
        // 第一项的目的地址为零而不带网关位；第二项带网关位而目的地址不为零。
        assert_eq!(routes(&table, "wlan0"), configured(None));
    }

    #[test]
    fn the_routes_of_another_interface_do_not_count() {
        let other = Ipv4Addr::new(192, 168, 4, 1);
        let table = format!(
            "Iface\tDestination\tGateway\tFlags\neth0\t00000000\t{}\t0003\n",
            written(other),
        );
        assert_eq!(routes(&table, "wlan0"), Routes::default());
        assert_eq!(routes(&table, "eth0"), configured(Some(other)));
    }

    #[test]
    fn the_header_and_rows_that_are_not_entries_are_passed_over() {
        assert_eq!(routes("", "wlan0"), Routes::default());
        // 表头的位置上即使是一项合乎格式的内容，也不读取。
        let header_only = format!("wlan0\t00000000\t{ROUTER_AS_WRITTEN}\t0003\n");
        assert_eq!(routes(&header_only, "wlan0"), Routes::default());
        // 栏数不足、网关或标志不是十六进制数的行略过。
        let odd = "\
header\n\
wlan0\n\
wlan0\t00000000\n\
wlan0\t00000000\t00000000\n\
wlan0\t00000000\tZZZZ\t0003\n\
wlan0\t00000000\t00000000\tZZZZ\n";
        assert_eq!(routes(odd, "wlan0"), Routes::default());
    }

    #[test]
    fn a_name_is_written_as_the_hexadecimal_of_its_bytes() {
        assert_eq!(hex(b"CarAP-1234"), "43617241502d31323334");
        // 引号、空白与非 ASCII 的字节同样逐字节写出。
        assert_eq!(hex("a\" 车".as_bytes()), "612220e8bda6");
        assert_eq!(hex(b""), "");
    }

    #[test]
    fn events_are_told_apart_by_name_and_unsolicited_messages_begin_with_a_priority() {
        assert!(is_event(
            "<3>CTRL-EVENT-CONNECTED - Connection to aa:bb completed"
        ));
        assert!(!is_event("OK"));
        assert!(!is_event("0"));

        assert_eq!(
            classify("<3>CTRL-EVENT-CONNECTED - Connection completed"),
            Event::Connected
        );
        assert_eq!(
            classify("<3>CTRL-EVENT-DISCONNECTED bssid=aa:bb reason=3"),
            Event::Disconnected
        );
        assert_eq!(
            classify("<3>CTRL-EVENT-SSID-TEMP-DISABLED id=0 reason=WRONG_KEY"),
            Event::Rejected
        );
        assert_eq!(
            classify("<3>CTRL-EVENT-ASSOC-REJECT bssid=aa:bb status_code=17"),
            Event::Rejected
        );
        assert_eq!(
            classify("<3>CTRL-EVENT-AUTH-REJECT aa:bb auth_type=0 status_code=1"),
            Event::Rejected
        );
        assert_eq!(classify("<3>CTRL-EVENT-NETWORK-NOT-FOUND"), Event::Absent);
        assert_eq!(classify("<3>CTRL-EVENT-SCAN-STARTED"), Event::Other);
    }
}
