//! 无线网络客户端的端口 `Wireless`：经本机上一个替身的控制套接字加入热点，路由取自给定的路由表。
//!
//! 替身在另一个线程中绑定一个 Unix 数据报套接字，应答控制命令，并可向本端注入消息；路由表是一个文件，
//! 用例改写它以表示操作系统取得了地址。端口不接触真实的无线网络。

use std::convert::Infallible;
use std::io;
use std::net::Ipv4Addr;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use adapters_linux::{Reactor, Wireless};
use box_ports::Port;
use box_ports::Reactor as _;
use box_types::station::{Notice, Request};
use box_types::Segments;

const CONNECTED: &str = "<3>CTRL-EVENT-CONNECTED - Connection to aa:bb:cc:00:00:01 completed";
const DISCONNECTED: &str = "<3>CTRL-EVENT-DISCONNECTED bssid=aa:bb:cc:00:00:01 reason=3";
const WRONG_KEY: &str =
    "<3>CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"CarAP-1234\" reason=WRONG_KEY";
const ASSOC_REJECT: &str = "<3>CTRL-EVENT-ASSOC-REJECT bssid=aa:bb:cc:00:00:01 status_code=17";
/// 一次扫描中没有找到所配置的热点。
const NOT_FOUND: &str = "<3>CTRL-EVENT-NETWORK-NOT-FOUND";
/// 不引出任何报告的事件。
const SCANNING: &str = "<3>CTRL-EVENT-SCAN-STARTED";

/// 热点一侧的地址，也是加入之后的网关。
const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 1);

/// 等待地址的时限：长于任何一条用例的全程，不使用例因运行缓慢而得出另一种结果。
const PATIENT: Duration = Duration::from_secs(120);

/// 地址按内核在本机上的写法：四个字节按主机的字节序当作一个整数。
fn written(address: Ipv4Addr) -> String {
    format!("{:08X}", u32::from_ne_bytes(address.octets()))
}

const HEADER: &str = "Iface\tDestination\tGateway\t\tFlags\tRefCnt\tUse\tMetric\tMask\n";

/// 尚未取得地址：表中没有 wlan0 的路由，只有另一个接口的。
fn no_address() -> String {
    let uplink = written(Ipv4Addr::new(10, 0, 0, 1));
    format!("{HEADER}eth0\t00000000\t{uplink}\t0003\t0\t0\t0\t00000000\n")
}

/// 已取得地址，尚无默认路由：wlan0 只有通往所在网段的路由。
fn address_only() -> String {
    let network = written(Ipv4Addr::new(192, 168, 2, 0));
    format!(
        "{}wlan0\t{network}\t00000000\t0001\t0\t0\t0\t00FFFFFF\n",
        no_address()
    )
}

/// 已取得地址，默认路由指向 [`ROUTER`]。
fn default_route() -> String {
    let router = written(ROUTER);
    format!(
        "{}wlan0\t00000000\t{router}\t0003\t0\t0\t0\t00000000\n",
        address_only()
    )
}

/// 一条待注入的消息，以及发出之后的回执。
type Injection = (String, Option<Sender<()>>);

/// wpa_supplicant 控制接口的替身：在另一个线程中应答命令，并可向本端注入消息。
struct Fake {
    messages: Sender<Injection>,
    stop: Sender<()>,
    seen: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl Fake {
    /// 在 `path` 处绑定并开始应答。`answer` 对每条命令给出依次发回的各条消息，一条也没有时不应答该命令。
    fn start(path: PathBuf, answer: impl Fn(&str) -> Vec<&'static str> + Send + 'static) -> Fake {
        let (messages, incoming) = mpsc::channel::<Injection>();
        let (stop, stopped) = mpsc::channel::<()>();
        let (ready, started) = mpsc::channel::<()>();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let handle = thread::spawn(move || {
            let _ = std::fs::remove_file(&path);
            let socket = UnixDatagram::bind(&path).expect("可以绑定");
            let brief = Some(Duration::from_millis(5));
            socket.set_read_timeout(brief).expect("可以设定读取的时限");
            ready.send(()).expect("可以通知已就绪");
            let mut client: Option<PathBuf> = None;
            while stopped.try_recv().is_err() {
                while let Ok((message, sent)) = incoming.try_recv() {
                    let client = client.as_ref().expect("本端应当已经发来过命令");
                    socket
                        .send_to(message.as_bytes(), client)
                        .expect("可以发给本端");
                    if let Some(sent) = sent {
                        sent.send(()).expect("可以给出回执");
                    }
                }
                let mut buffer = [0u8; 4096];
                let Ok((len, from)) = socket.recv_from(&mut buffer) else {
                    continue;
                };
                let address = from.as_pathname().expect("本端的套接字有路径");
                client = Some(address.to_path_buf());
                let command = String::from_utf8_lossy(&buffer[..len]).trim().to_string();
                let answers = answer(&command);
                record.lock().expect("可以记录").push(command);
                for message in answers {
                    socket
                        .send_to(message.as_bytes(), address)
                        .expect("可以发给本端");
                }
            }
            let _ = std::fs::remove_file(&path);
        });
        started.recv().expect("替身已就绪");
        Fake {
            messages,
            stop,
            seen,
            handle: Some(handle),
        }
    }

    /// 向本端发出一条不属于任何命令的消息。返回时该消息已在本端的套接字上。
    fn emit(&self, message: &str) {
        let (sent, done) = mpsc::channel();
        self.messages
            .send((message.to_string(), Some(sent)))
            .expect("替身仍在运行");
        done.recv_timeout(Duration::from_secs(30))
            .expect("替身应当发出该消息");
    }

    /// 经过 `after` 之后向本端发出一条不引出报告的事件：用例据此不会停在一次没有时限的等待上。
    fn alarm(&self, after: Duration) {
        let messages = self.messages.clone();
        thread::spawn(move || {
            thread::sleep(after);
            // 用例已结束时替身不再运行，无须发出。
            let _ = messages.send((SCANNING.to_string(), None));
        });
    }

    /// 至此收到的各条命令，按先后。
    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("可以读取").clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(handle) = self.handle.take() {
            // 替身线程中的断言未通过时，用例随之不通过。
            if handle.join().is_err() && !thread::panicking() {
                panic!("替身未能正常结束");
            }
        }
    }
}

/// 对各步命令的常规应答：新建网络给出编号，其余给出 `OK`。
fn usual(command: &str) -> Vec<&'static str> {
    match command {
        "ADD_NETWORK" => vec!["0"],
        _ => vec!["OK"],
    }
}

/// 判断一条命令是否属于某一步。
type Step = fn(&str) -> bool;

/// 除 `refused` 所指的命令被拒之外，其余按常规应答。
fn refusing(refused: Step) -> impl Fn(&str) -> Vec<&'static str> + Send + 'static {
    move |command| {
        if refused(command) {
            vec!["FAIL"]
        } else {
            usual(command)
        }
    }
}

/// 临时目录中供一条用例专用的路径。
fn unique(kind: &str, name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("castlink-{kind}-{}-{name}", std::process::id()))
}

/// 一条用例所用的替身、路由表、反应器与端口。结束时删去路由表。
struct Bench {
    fake: Fake,
    reactor: Reactor,
    wireless: Wireless,
    table: PathBuf,
}

impl Bench {
    /// 替身按 `answer` 应答，路由表的内容为 `table`，等待地址至多 `limit`。控制接口无法打开时出错。
    fn open(
        name: &str,
        table: &str,
        limit: Duration,
        answer: impl Fn(&str) -> Vec<&'static str> + Send + 'static,
    ) -> io::Result<Bench> {
        let path = unique("route", name);
        std::fs::write(&path, table).expect("可以写出路由表");
        let control = unique("wpa", name);
        let fake = Fake::start(control.clone(), answer);
        let reactor = Reactor::new().expect("可以创建反应器");
        let opened = reactor.wireless(&control, path.clone(), "wlan0".to_string());
        if opened.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        Ok(Bench {
            fake,
            wireless: opened?.address_within(limit),
            reactor,
            table: path,
        })
    }

    /// 替身按常规应答，路由表的内容为 `table`。
    fn with(name: &str, table: &str) -> Bench {
        Bench::open(name, table, PATIENT, usual).expect("可以打开控制接口")
    }

    /// 替身按常规应答，加入之前地址已在路由表中，默认路由指向 [`ROUTER`]。
    fn usual(name: &str) -> Bench {
        Bench::with(name, &default_route())
    }

    /// 要求加入一个设有密码的热点。
    fn join(&mut self) {
        self.wireless.request(Request::Join {
            ssid: "CarAP-1234".to_string(),
            password: Some("car-secret-1".to_string()),
        });
    }

    /// 操作系统改动了路由表。
    fn routes_become(&self, table: &str) {
        std::fs::write(&self.table, table).expect("可以改写路由表");
    }

    /// 注入一条事件并询问一次：端口读到该事件，此时没有报告。
    fn hears(&mut self, event: &str) {
        self.fake.emit(event);
        assert_eq!(self.wireless.poll(), None, "此时不应当有报告");
    }

    /// 反复询问，直到有报告。
    fn notice(&mut self) -> Notice {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(notice) = self.wireless.poll() {
                return notice;
            }
            assert!(Instant::now() < deadline, "应当有报告");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// 至此收到的最后两条命令令控制接口断开并清除配置的网络。
    fn has_left(&self) {
        let seen = self.fake.seen();
        assert_eq!(seen[seen.len() - 2..], ["DISCONNECT", "REMOVE_NETWORK all"]);
    }

    /// 一段时间之内没有任何报告。
    fn stays_silent(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            assert_eq!(self.wireless.poll(), None, "此时不应当有报告");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// 令反应器等待至多 `at_most`，返回实际等待的时长。
    fn wait(&mut self, at_most: Duration) -> Duration {
        let started = Instant::now();
        let deadline = self.reactor.now() + at_most;
        self.reactor.wait(Some(deadline));
        started.elapsed()
    }

    /// 取尽此前的套接字事件引起的唤醒，再询问一次：此后的等待只取决于端口此刻的要求。
    fn settles(&mut self) {
        self.wait(Duration::ZERO);
        assert_eq!(self.wireless.poll(), None, "此时不应当有报告");
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.table);
    }
}

#[test]
fn joining_a_hotspot_reports_it_joined_together_with_the_gateway() {
    let mut bench = Bench::usual("joined");

    bench.join();
    bench.stays_silent();
    bench.fake.emit(CONNECTED);

    let gateway = Some(ROUTER);
    assert_eq!(bench.wireless.poll(), Some(Notice::Joined { gateway }));
    bench.stays_silent();
}

#[test]
fn the_steps_of_joining_go_out_in_order_and_name_the_network_that_was_created() {
    // 新建的网络编号为 3：此后各步均指明该编号。名称以十六进制给出。
    let answer = |command: &str| match command {
        "ADD_NETWORK" => vec!["3"],
        _ => vec!["OK"],
    };
    let mut bench =
        Bench::open("steps", &default_route(), PATIENT, answer).expect("可以打开控制接口");

    bench.join();

    assert_eq!(
        bench.fake.seen(),
        [
            "ATTACH",
            "REMOVE_NETWORK all",
            "ADD_NETWORK",
            "SET_NETWORK 3 ssid 43617241502d31323334",
            "SET_NETWORK 3 psk \"car-secret-1\"",
            "SELECT_NETWORK 3",
        ]
    );
}

#[test]
fn an_open_hotspot_is_joined_without_a_password() {
    let mut bench = Bench::usual("open");

    bench.wireless.request(Request::Join {
        ssid: "CarAP-open".to_string(),
        password: None,
    });

    // 开放的热点不填密码，而是声明不使用密钥管理。
    assert_eq!(
        bench.fake.seen()[3..],
        [
            "SET_NETWORK 0 ssid 43617241502d6f70656e",
            "SET_NETWORK 0 key_mgmt NONE",
            "SELECT_NETWORK 0",
        ]
    );
    bench.fake.emit(CONNECTED);
    assert!(matches!(bench.notice(), Notice::Joined { .. }));
}

#[test]
fn the_hotspot_is_reported_joined_only_once_the_address_is_there() {
    let mut bench = Bench::with("address", &no_address());

    bench.join();
    bench.hears(CONNECTED);
    // 已连接上热点，操作系统尚未取得地址。
    bench.stays_silent();

    bench.routes_become(&default_route());

    let gateway = Some(ROUTER);
    assert_eq!(bench.notice(), Notice::Joined { gateway });
    bench.stays_silent();
}

#[test]
fn a_default_route_that_follows_the_address_is_still_taken_for_the_gateway() {
    let mut bench = Bench::with("follows", &address_only());

    bench.join();
    // 读到连接的事件时，地址已取得而默认路由尚未加入。
    bench.hears(CONNECTED);
    bench.routes_become(&default_route());

    let gateway = Some(ROUTER);
    assert_eq!(bench.notice(), Notice::Joined { gateway });
}

#[test]
fn an_address_whose_network_has_no_default_route_is_reported_joined_without_a_gateway() {
    let mut bench = Bench::with("no-default", &address_only());

    bench.join();
    bench.hears(CONNECTED);

    assert_eq!(bench.notice(), Notice::Joined { gateway: None });
    bench.stays_silent();
}

#[test]
fn without_an_address_within_the_limit_the_join_fails_and_the_hotspot_is_left() {
    let limit = Duration::from_millis(400);
    let mut bench =
        Bench::open("no-address", &no_address(), limit, usual).expect("可以打开控制接口");

    bench.join();
    let connected = Instant::now();
    bench.hears(CONNECTED);

    assert_eq!(bench.notice(), Notice::Failed);
    assert!(connected.elapsed() >= limit, "时限之前不应当判定未能加入");
    bench.has_left();
    // 已不在加入：地址此后出现也不再报告。
    bench.routes_become(&default_route());
    bench.stays_silent();
}

#[test]
fn an_address_that_is_there_when_the_limit_passes_is_reported_joined() {
    let limit = Duration::from_millis(300);
    let mut bench = Bench::open("at-limit", &no_address(), limit, usual).expect("可以打开控制接口");

    bench.join();
    bench.hears(CONNECTED);
    // 时限已过之后才再次读取：届时地址已取得，没有默认路由。
    thread::sleep(limit + Duration::from_millis(300));
    bench.routes_become(&address_only());

    assert_eq!(
        bench.wireless.poll(),
        Some(Notice::Joined { gateway: None })
    );
}

#[test]
fn a_route_table_that_cannot_be_read_does_not_hold_the_join_back() {
    let mut bench = Bench::usual("no-table");
    std::fs::remove_file(&bench.table).expect("可以删去路由表");

    bench.join();
    bench.fake.emit(CONNECTED);

    assert_eq!(
        bench.wireless.poll(),
        Some(Notice::Joined { gateway: None })
    );
}

#[test]
fn while_the_address_is_awaited_the_wait_of_the_reactor_ends_by_itself() {
    let mut bench = Bench::with("recheck", &no_address());
    bench.join();
    bench.settles();

    // 尚未连接上热点：没有事件时，等待持续到时限。
    assert!(bench.wait(Duration::from_millis(400)) >= Duration::from_millis(380));

    bench.hears(CONNECTED);
    bench.settles();
    // 等待地址期间没有套接字事件可等：等待在再次读取路由表的时刻自行结束，没有时限时同样如此。
    bench.fake.alarm(Duration::from_secs(60));
    let started = Instant::now();
    bench.reactor.wait(None);
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "等待应当自行结束"
    );

    // 按驱动的方式运行：询问、等待，如此往复；地址出现之后无须任何事件即得到报告。
    bench.routes_become(&default_route());
    let gateway = Some(ROUTER);
    let reported = loop {
        if let Some(notice) = bench.wireless.poll() {
            break notice;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "应当有报告");
        bench.reactor.wait(None);
    };
    assert_eq!(reported, Notice::Joined { gateway });

    // 已加入之后不再要求等待按时结束。
    bench.settles();
    assert!(bench.wait(Duration::from_millis(400)) >= Duration::from_millis(380));
}

#[test]
fn an_event_on_the_control_socket_ends_the_wait_of_the_reactor() {
    let mut bench = Bench::usual("wake");
    bench.join();
    bench.settles();

    bench.fake.emit(CONNECTED);
    let waited = bench.wait(Duration::from_secs(60));
    assert!(
        waited < Duration::from_secs(30),
        "控制接口的事件应当结束等待"
    );
    assert!(matches!(bench.notice(), Notice::Joined { .. }));
}

#[test]
fn a_wrong_password_reports_that_the_hotspot_was_not_joined() {
    let mut bench = Bench::usual("wrong");

    bench.join();
    bench.fake.emit(WRONG_KEY);

    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
    bench.has_left();
    // 此后的连接事件不属于任何加入。
    bench.hears(CONNECTED);
    bench.stays_silent();
}

#[test]
fn a_refused_association_reports_failure_and_stops_the_control_interface_from_retrying() {
    let mut bench = Bench::usual("assoc-reject");

    bench.join();
    bench.fake.emit(ASSOC_REJECT);

    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
    // 控制接口在关联被拒之后自行重试：清除配置的网络使其停止。
    bench.has_left();
    bench.hears(CONNECTED);
    bench.stays_silent();
}

#[test]
fn a_scan_that_does_not_find_the_hotspot_is_not_yet_a_result() {
    let mut bench = Bench::usual("absent-twice");

    bench.join();
    // 控制接口在每次扫描没有找到热点之后再次扫描：热点在其后的扫描中出现时仍然加入。
    bench.hears(NOT_FOUND);
    bench.hears(NOT_FOUND);
    bench.stays_silent();
    bench.fake.emit(CONNECTED);

    let gateway = Some(ROUTER);
    assert_eq!(bench.wireless.poll(), Some(Notice::Joined { gateway }));
}

#[test]
fn three_scans_in_a_row_that_do_not_find_the_hotspot_fail_the_join_and_leave() {
    let mut bench = Bench::usual("absent-thrice");

    bench.join();
    bench.hears(NOT_FOUND);
    // 相邻两次扫描之间的其他事件不打断计数。
    bench.hears(SCANNING);
    bench.hears(NOT_FOUND);
    bench.hears(SCANNING);
    bench.fake.emit(NOT_FOUND);

    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
    bench.has_left();
    // 已不在加入：此后的事件不引出报告。
    bench.hears(NOT_FOUND);
    bench.hears(CONNECTED);
    bench.stays_silent();
}

#[test]
fn connecting_to_the_hotspot_starts_the_count_of_fruitless_scans_anew() {
    let mut bench = Bench::with("absent-connected", &no_address());

    bench.join();
    bench.hears(NOT_FOUND);
    bench.hears(NOT_FOUND);
    bench.hears(CONNECTED);
    // 取得地址之前断开，控制接口重新扫描：此前没有找到热点的两次不计入。
    bench.hears(DISCONNECTED);
    bench.hears(NOT_FOUND);
    bench.hears(NOT_FOUND);
    bench.stays_silent();

    bench.fake.emit(NOT_FOUND);
    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
}

#[test]
fn joining_again_starts_the_count_of_fruitless_scans_anew() {
    let mut bench = Bench::usual("absent-again");

    bench.join();
    bench.hears(NOT_FOUND);
    bench.hears(NOT_FOUND);
    bench.join();
    bench.hears(NOT_FOUND);
    bench.hears(NOT_FOUND);
    bench.stays_silent();

    bench.fake.emit(NOT_FOUND);
    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
}

#[test]
fn a_rejection_while_the_address_is_awaited_reports_that_the_hotspot_was_not_joined() {
    let mut bench = Bench::with("rejected-late", &no_address());

    bench.join();
    bench.hears(CONNECTED);
    bench.fake.emit(WRONG_KEY);

    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
    bench.has_left();
    bench.routes_become(&default_route());
    bench.stays_silent();
}

#[test]
fn a_step_the_control_interface_refuses_reports_failure_at_once() {
    let refused: [(&str, Step); 5] = [
        ("refused-remove", |command| {
            command.starts_with("REMOVE_NETWORK")
        }),
        ("refused-add", |command| command == "ADD_NETWORK"),
        ("refused-ssid", |command| {
            command.starts_with("SET_NETWORK 0 ssid")
        }),
        // 例如密码短于控制接口接受的长度。
        ("refused-psk", |command| {
            command.starts_with("SET_NETWORK 0 psk")
        }),
        ("refused-select", |command| {
            command.starts_with("SELECT_NETWORK")
        }),
    ];
    for (name, step) in refused {
        let mut bench =
            Bench::open(name, &default_route(), PATIENT, refusing(step)).expect("可以打开控制接口");

        bench.join();

        assert_eq!(bench.wireless.poll(), Some(Notice::Failed), "{name}");
        // 没有在加入：此后的连接事件不引出报告。
        bench.hears(CONNECTED);
        bench.stays_silent();
    }
}

#[test]
fn a_step_the_control_interface_does_not_answer_reports_failure() {
    let answer = |command: &str| match command {
        "ADD_NETWORK" => Vec::new(),
        _ => usual(command),
    };
    let mut bench =
        Bench::open("unanswered", &default_route(), PATIENT, answer).expect("可以打开控制接口");

    bench.join();

    assert_eq!(bench.wireless.poll(), Some(Notice::Failed));
    // 没有应答的一步之后不再下达其余各步。
    assert_eq!(
        bench.fake.seen().last().map(String::as_str),
        Some("ADD_NETWORK")
    );
}

#[test]
fn a_late_answer_to_an_earlier_command_is_not_taken_for_the_answer_to_the_next() {
    let mut bench = Bench::usual("late");

    // 不属于任何命令的应答到达之后才要求加入：它不作为第一步的应答。
    bench.fake.emit("FAIL");
    bench.join();
    bench.fake.emit(CONNECTED);

    assert!(matches!(bench.wireless.poll(), Some(Notice::Joined { .. })));
}

#[test]
fn a_message_that_is_neither_an_event_nor_an_answer_to_a_command_is_discarded() {
    let mut bench = Bench::usual("stray");

    bench.hears("OK");
    bench.stays_silent();

    bench.join();
    bench.fake.emit(CONNECTED);
    assert!(matches!(bench.wireless.poll(), Some(Notice::Joined { .. })));
}

#[test]
fn an_event_that_arrives_between_a_command_and_its_answer_is_kept() {
    // 选用网络的应答之前，连接的事件先行到达。
    let answer = |command: &str| {
        if command.starts_with("SELECT_NETWORK") {
            vec![CONNECTED, "OK"]
        } else {
            usual(command)
        }
    };
    let mut bench =
        Bench::open("between", &default_route(), PATIENT, answer).expect("可以打开控制接口");

    bench.join();

    assert!(matches!(bench.wireless.poll(), Some(Notice::Joined { .. })));
}

#[test]
fn a_disconnect_before_the_hotspot_is_reported_joined_is_not_a_result() {
    let mut bench = Bench::with("early", &no_address());

    bench.join();
    // 切换热点时先与原热点断开：尚未连接上时的断开不作结果。
    bench.hears(DISCONNECTED);
    bench.hears(CONNECTED);
    // 连接上之后、取得地址之前断开：由控制接口重新连接，其间不读取路由表。
    bench.hears(DISCONNECTED);
    bench.routes_become(&default_route());
    bench.stays_silent();

    bench.fake.emit(CONNECTED);
    let gateway = Some(ROUTER);
    assert_eq!(bench.wireless.poll(), Some(Notice::Joined { gateway }));
}

#[test]
fn a_disconnect_after_joining_reports_the_hotspot_lost() {
    let mut bench = Bench::usual("lost");

    bench.join();
    bench.fake.emit(CONNECTED);
    assert!(matches!(bench.wireless.poll(), Some(Notice::Joined { .. })));

    bench.fake.emit(DISCONNECTED);
    assert_eq!(bench.wireless.poll(), Some(Notice::Lost));
    // 已不再加入：此后的断开不再报告。
    bench.hears(DISCONNECTED);
    bench.stays_silent();
}

#[test]
fn leaving_abandons_the_join_and_its_result_is_not_reported() {
    let mut bench = Bench::usual("leave");

    bench.join();
    // 连接的事件已到达、尚未被读到时离开。
    bench.fake.emit(CONNECTED);
    bench.wireless.request(Request::Leave);

    bench.stays_silent();
    bench.has_left();
}

#[test]
fn leaving_while_the_address_is_awaited_ends_the_waiting() {
    let mut bench = Bench::with("leave-waiting", &no_address());

    bench.join();
    bench.hears(CONNECTED);
    bench.wireless.request(Request::Leave);

    // 地址此后出现也不再报告，也不再要求等待按时结束。
    bench.routes_become(&default_route());
    bench.stays_silent();
    bench.settles();
    assert!(bench.wait(Duration::from_millis(400)) >= Duration::from_millis(380));
}

#[test]
fn joining_again_abandons_the_earlier_join_and_reports_only_the_later_one() {
    let mut bench = Bench::usual("again");

    bench.join();
    // 前一次未能加入的事件已到达、尚未被读到时再次要求加入：只报告后一次的结果。
    bench.fake.emit(WRONG_KEY);
    bench.join();
    bench.stays_silent();
    bench.fake.emit(CONNECTED);

    assert!(matches!(bench.wireless.poll(), Some(Notice::Joined { .. })));
    bench.stays_silent();
}

#[test]
fn events_without_a_join_are_not_reported() {
    let mut bench = Bench::usual("idle");

    bench.hears(CONNECTED);
    bench.hears(DISCONNECTED);
    bench.hears(WRONG_KEY);
    for _ in 0..3 {
        bench.hears(NOT_FOUND);
    }

    bench.stays_silent();
    // 没有在加入时不向控制接口下达任何命令。
    assert_eq!(bench.fake.seen(), ["ATTACH"]);
}

#[test]
fn the_boundary_has_no_lanes_so_nothing_is_pulled() {
    let mut bench = Bench::usual("lanes");

    let mut never = |lane: Infallible, _: usize, _: &mut Segments| match lane {};
    assert!(!bench.wireless.pull(&mut never));
}

#[test]
fn a_control_interface_that_refuses_to_send_events_or_is_not_there_cannot_be_opened() {
    let refused = refusing(|command| command == "ATTACH");
    assert!(Bench::open("attach", &default_route(), PATIENT, refused).is_err());

    // 该路径上没有控制套接字。
    let absent = unique("wpa", "absent");
    let routes = PathBuf::from("/proc/net/route");
    let reactor = Reactor::new().expect("可以创建反应器");
    let opened = reactor.wireless(&absent, routes, "wlan0".to_string());
    assert!(opened.is_err());
}
