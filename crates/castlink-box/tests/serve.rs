//! 经操作系统的套接字与文件运行：没有手机与车机时，转接盒读回或生成须保留的内容，然后等待两侧；
//! 配置给出了端口时，浏览器可以打开配置页，其上的运行日志与写出的各行相同，
//! 在其上提出的更改保存之后转接盒重新组装；配置给出了浏览器接收端的端口时，浏览器可以取得接收页面；
//! 参数、配置或环境不可用时说明原因。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。
//! 公布服务由联调工具的用例核对。没有给出车机的地址时，转接盒在多播 DNS 的端口上查找车机；
//! 找到并邀请车机由仿真中的用例核对。配置给出了邻居表时，其中在邀请端口上监听的主机收到邀请。
//! 车机一侧的协议是 CarLife 时，转接盒向车机的地址、或向邻居表中的各台主机发出数据报。
//! 车机经 USB 线缆接入时，转接盒向 FunctionFS 的控制端点写入接口的描述符，并连接控制器。

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use adapters_linux::gadget::{descriptors, strings};
use box_ports::storage::{save, Keeper};
use box_ports::Port;
use box_runtime::carplay::{Phones, PHONES};
use box_runtime::easyconn::CABLE;
use box_runtime::journal::{lines, Seen};
use castlink_box::config::{CarPlay, CarProtocol, Common, Phone, Usb, HOST, PACKAGE};
use castlink_box::{
    run, serve, Config, Troubles, CABLED, CALLING, CALLING_AROUND, PROBING, SEEKING,
    UNREACHABLE_CAR, USAGE,
};

fn common(data: &Path) -> Common {
    Common {
        name: "前排的屏".to_string(),
        data: data.to_path_buf(),
        car_protocol: CarProtocol::EasyConn,
        // 该地址上没有车机：邀请无法送达。
        car: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        neighbours: None,
        usb: None,
        package: PACKAGE.to_string(),
        width_mm: 0,
        right_hand_drive: false,
        host: HOST.to_string(),
        multicast: None,
        page: None,
        browser: None,
    }
}

fn config(data: &Path) -> Config {
    let carplay = CarPlay {
        device_id: "02:00:5E:10:00:01".to_string(),
        pin: "3939".to_string(),
        announce: None,
        identity: None,
        bluetooth: None,
    };
    Config {
        phone: Phone::CarPlay(Box::new(carplay)),
        common: common(data),
    }
}

/// 配置页监听的端口。
const PAGE: u16 = 18473;
/// 浏览器接收端监听的端口。
const VIEW: u16 = 18474;

/// 在另一个线程上充当浏览器：以 GET 打开本机配置页上的 `path`，返回应答的全部字节。
fn browse(path: &'static str) -> thread::JoinHandle<Option<String>> {
    browse_on(PAGE, path)
}

/// 在另一个线程上充当浏览器：以 GET 打开本机端口 `port` 上的 `path`，返回应答的全部字节。
/// 转接盒开始运行之前无法连接，因此每隔一段时间重试；在转接盒运行的一秒之内始终无法连接时没有应答。
fn browse_on(port: u16, path: &'static str) -> thread::JoinHandle<Option<String>> {
    thread::spawn(move || {
        for _ in 0..40 {
            let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
            stream.write_all(request.as_bytes()).expect("可以发出");
            let mut answer = String::new();
            stream.read_to_string(&mut answer).expect("可以读取");
            return Some(answer);
        }
        None
    })
}

/// 车机等待邀请的端口。
const INVITE: u16 = 10930;

/// 在另一个线程上充当等待邀请的车机：在本机的邀请端口上接受连接，返回第一条带有数据的连接上到达的字节。
/// 不带数据即关闭的连接是试探，略过。两秒之内没有数据到达时没有结果。
fn awaiting_invitation() -> thread::JoinHandle<Option<Vec<u8>>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, INVITE)).expect("邀请端口可以监听");
    listener.set_nonblocking(true).expect("可以设定");
    thread::spawn(move || {
        for _ in 0..100 {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            stream.set_nonblocking(false).expect("可以设定");
            let patience = Some(Duration::from_millis(500));
            stream.set_read_timeout(patience).expect("可以设定");
            let mut bytes = [0; 512];
            match stream.read(&mut bytes) {
                Ok(count) if count > 0 => return Some(bytes[..count].to_vec()),
                _ => {}
            }
        }
        None
    })
}

/// CarLife 的车机等待数据报的端口。
const BEACON: u16 = 7999;

/// 在另一个线程上充当等待数据报的 CarLife 车机：在本机的数据报端口上等待，返回到达的第一个数据报的内容。
/// 两秒之内没有数据报到达时没有结果。
fn awaiting_datagram() -> thread::JoinHandle<Option<Vec<u8>>> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, BEACON)).expect("数据报端口可以绑定");
    let patience = Some(Duration::from_secs(2));
    socket.set_read_timeout(patience).expect("可以设定");
    thread::spawn(move || {
        let mut bytes = [0; 64];
        let (count, _) = socket.recv_from(&mut bytes).ok()?;
        Some(bytes[..count].to_vec())
    })
}

/// 按 `config` 运行一秒，给出其间写出的各行。
fn told(config: &Config) -> std::io::Result<Vec<String>> {
    told_for(config, Duration::from_secs(1))
}

/// 按 `config` 运行 `limit`，给出其间写出的各行。
fn told_for(config: &Config, limit: Duration) -> std::io::Result<Vec<String>> {
    let mut told = Vec::new();
    let report = |seen: Seen| told.extend(lines(seen));
    serve(config, Some(limit), report)?;
    Ok(told)
}

/// 充当浏览器向本机的配置页发出一个请求，返回应答的全部字节。无法连接或连接中断时没有应答。
fn exchange(request: &str) -> Option<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, PAGE)).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    (!answer.is_empty()).then_some(answer)
}

/// 反复发出请求 `request`，直到应答使 `done` 成立，返回该应答。转接盒重新组装期间无法连接，因此重试。
fn until(request: &str, done: impl Fn(&str) -> bool) -> String {
    for _ in 0..400 {
        match exchange(request) {
            Some(answer) if done(&answer) => return answer,
            _ => thread::sleep(Duration::from_millis(25)),
        }
    }
    panic!("始终没有得到所等待的应答：{request}");
}

/// 以 GET 打开 `path` 的请求。
fn opening(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\n\r\n")
}

/// 向 `path` 提交表单 `form` 的请求。
fn submitting(path: &str, form: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\nOrigin: http://127.0.0.1:{PAGE}\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    )
}

/// 运行日志页上列出的各行，自上而下（最新的在前），不含各行之前的时刻。
fn journal(html: &str) -> Vec<String> {
    let (_, rest) = html
        .split_once("<ol id=\"lines\"")
        .expect("应当有列出各行的一段");
    let (listed, _) = rest.split_once("</ol>").expect("该段应当结束");
    let line = |line: &str| {
        let (_, text) = line.split_once("</b><span>").expect("每行之前是时刻");
        let text = text.strip_suffix("</span></li>").expect("每行以文字结束");
        text.to_string()
    };
    listed.lines().skip(1).map(line).collect()
}

/// 在另一个线程上充当使用者：在配置页上先后提出四项更改，每一项均等到转接盒重新组装之后再提出下一项。
/// 第一项提出时 `blocker` 使更改无法保存，其后把它移除。返回其间看到的五张网页：
/// 说明即将重新启动的首页、未能保存之后的首页与运行日志页、改名之后的首页、更改口令之后的设定页。
fn change_settings(blocker: PathBuf) -> thread::JoinHandle<[String; 5]> {
    thread::spawn(move || {
        let sent = |answer: &str| answer.starts_with("HTTP/1.1 303 ");
        let applying = |html: &str| html.contains("正在应用新的设定");
        let settled = |html: &str| html.starts_with("HTTP/1.1 200 ") && !applying(html);
        let rename = submitting("/name", "name=%E5%90%8E%E6%8E%92%E7%9A%84%E5%B1%8F");

        until(&rename, sent);
        let told = until(&opening("/"), applying);
        let unchanged = until(&opening("/"), settled);
        let logged = until(&opening("/journal"), |html| html.contains("状态："));
        std::fs::remove_dir(&blocker).expect("可以删除目录");

        until(&rename, sent);
        let renamed = until(&opening("/"), |html| {
            settled(html) && html.contains("<h1>后排的屏</h1>")
        });
        until(&submitting("/pin", "pin=2468"), sent);
        let repinned = until(&opening("/settings"), |html| {
            html.contains("<strong class=\"pin\">2468</strong>")
        });
        until(&submitting("/forget", ""), sent);
        until(&opening("/"), settled);
        [told, unchanged, logged, renamed, repinned]
    })
}

/// 以给定的各个词运行可执行文件的全部过程，给出退出码与写入错误输出的内容。写入标准输出的内容须为空。
fn failed(words: &[&str]) -> (u8, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let words = words.iter().map(|word| word.to_string());
    let code = run(words, &mut out, &mut err);
    assert_eq!(out, b"");
    (code, String::from_utf8(err).expect("是文字"))
}

#[test]
fn with_nobody_there_the_box_restores_what_it_keeps_and_waits_for_both_sides() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let data = scratch.join("serve-data");
    // 上一次运行留下的内容不沿用。
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");

    // 第一次运行：身份是新生成的。
    let first = told(&config(&data)).expect("可以运行");
    assert_eq!(
        first,
        [
            "配件的身份：新生成并已保存",
            "已配对的手机：0 部",
            "状态：等待车机与手机",
        ]
    );
    // 第二次运行沿用保存的身份。
    let second = told(&config(&data)).expect("可以运行");
    assert_eq!(second[0], "配件的身份：沿用已保存的一份");
    assert_eq!(second[1..], first[1..]);

    // 配置没有给出车机的地址：说明将在网络上查找车机，同样等待两侧。
    let seeking = Config {
        common: Common {
            car: None,
            ..common(&data)
        },
        ..config(&data)
    };
    let third = told(&seeking).expect("可以运行");
    assert_eq!(third[..2], second[..2]);
    assert_eq!(third[2..], [SEEKING, "状态：等待车机与手机"]);

    // 配置另给出了邻居表：其中的一台主机在邀请端口上监听，转接盒先试探、再邀请它，
    // 邀请中是配置给出的应用包名。
    let table = scratch.join("serve-neighbours");
    let rows = "IP address  HW type  Flags  HW address  Mask  Device\n\
                127.0.0.1  0x1  0x2  02:00:00:00:00:01  *  lo\n";
    std::fs::write(&table, rows).expect("可以写出");
    let car = awaiting_invitation();
    let probing = Config {
        common: Common {
            neighbours: Some(table.clone()),
            ..seeking.common.clone()
        },
        ..seeking.clone()
    };
    let probed = told(&probing).expect("可以运行");
    assert_eq!(probed[..3], third[..3]);
    assert_eq!(
        probed[3..],
        [
            format!("{PROBING}{}", table.display()),
            "状态：等待车机与手机".to_string()
        ]
    );
    let invitation = car.join().expect("线程正常结束").expect("车机收到邀请");
    let invitation = String::from_utf8_lossy(&invitation);
    let package = format!("\"packageName\":\"{PACKAGE}\"");
    assert!(invitation.contains(&package), "{invitation}");

    // 车机一侧的协议是 CarLife：转接盒向配置给出的地址发出数据报，车机在该端口上等待。
    let car = awaiting_datagram();
    let calling = Config {
        common: Common {
            car_protocol: CarProtocol::CarLife,
            ..common(&data)
        },
        ..config(&data)
    };
    let called = told(&calling).expect("可以运行");
    assert_eq!(called[..2], second[..2]);
    assert_eq!(
        called[2..],
        [
            format!("{CALLING}127.0.0.1"),
            "状态：等待车机与手机".to_string()
        ]
    );
    assert_eq!(car.join().expect("线程正常结束"), Some(vec![1]));
    // 没有给出车机的地址：数据报发往邻居表中的各台主机。
    let car = awaiting_datagram();
    let around = Config {
        common: Common {
            car: None,
            neighbours: Some(table.clone()),
            ..calling.common.clone()
        },
        ..calling
    };
    let called = told(&around).expect("可以运行");
    assert_eq!(
        called[2..],
        [
            format!("{CALLING_AROUND}{}", table.display()),
            "状态：等待车机与手机".to_string()
        ]
    );
    assert_eq!(car.join().expect("线程正常结束"), Some(vec![1]));
    // 车机的地址与邻居表均没有给出：数据报无处可发，不运行。配置文件中的这种写法在读取时即被拒绝。
    let nowhere = Config {
        common: Common {
            neighbours: None,
            ..around.common.clone()
        },
        ..around
    };
    let error = told(&nowhere).expect_err("数据报无处可发");
    assert_eq!(error.to_string(), UNREACHABLE_CAR);

    // 车机经 USB 线缆接入：转接盒向控制端点写入接口的描述符与字符串，连接控制器，同样等待两侧；
    // 不再运行时自控制器断开。
    let functions = scratch.join("serve-functions");
    let _ = std::fs::remove_dir_all(&functions);
    std::fs::create_dir(&functions).expect("可以建立目录");
    for endpoint in ["ep0", "ep1", "ep2"] {
        std::fs::write(functions.join(endpoint), b"").expect("可以写出");
    }
    let attachment = scratch.join("serve-attachment");
    std::fs::write(&attachment, "\n").expect("可以写出");
    let usb = Usb {
        functions: functions.clone(),
        attachment: attachment.clone(),
        controller: "controller.0".to_string(),
    };
    let cabled = Config {
        common: Common {
            usb: Some(usb),
            ..common(&data)
        },
        ..config(&data)
    };
    let wired = told(&cabled).expect("可以运行");
    assert_eq!(wired[..2], second[..2]);
    assert_eq!(
        wired[2..],
        [
            format!("{CABLED}{}", functions.display()),
            "状态：等待车机与手机".to_string()
        ]
    );
    let written = std::fs::read(functions.join("ep0")).expect("可以读取");
    assert_eq!(written, [descriptors(&CABLE), strings(&CABLE)].concat());
    let attached = std::fs::read_to_string(&attachment).expect("可以读取");
    assert_eq!(attached, "\n");

    // 配置给出了配置页的端口：运行期间浏览器可以打开配置页与它的样式。设备不具备配对所用的硬件。
    let paged = Config {
        common: Common {
            page: Some(PAGE),
            ..common(&data)
        },
        ..config(&data)
    };
    let (home, sheet, logged) = (browse("/"), browse("/style.css"), browse("/journal"));
    let fourth = told(&paged).expect("可以运行");
    assert_eq!(fourth[..2], second[..2]);
    assert_eq!(fourth[2..], ["配置页：端口 18473", "状态：等待车机与手机"]);
    let joined =
        |browser: thread::JoinHandle<Option<String>>| browser.join().expect("线程正常结束");
    let home = joined(home).expect("可以打开配置页");
    assert!(home.starts_with("HTTP/1.1 200 OK\r\n"), "{home}");
    assert!(home.contains("<h1>前排的屏</h1>"), "{home}");
    assert!(home.contains("<h2>等待车机与手机</h2>"), "{home}");
    assert!(home.contains("无法以蓝牙配对"), "{home}");
    let sheet = joined(sheet).expect("可以取得样式");
    assert!(
        sheet.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/css"),
        "{sheet}"
    );
    // 运行日志页上是写出的各行，最新的在前：组装期间说明的各行同样记入。
    let logged = joined(logged).expect("可以打开运行日志页");
    let newest_first: Vec<String> = fourth.iter().rev().cloned().collect();
    assert_eq!(journal(&logged), newest_first);
    // 没有给出端口时不提供配置页：运行期间该端口上始终无人监听。
    let nobody = browse("/");
    told(&config(&data)).expect("可以运行");
    assert_eq!(joined(nobody), None);

    // 配置页的端口已被占用（此处与转接盒自身朝手机的端口相同）：只是没有配置页，转接盒正常运行并说明原因。
    let clashing = Config {
        common: Common {
            page: Some(7000),
            ..common(&data)
        },
        ..config(&data)
    };
    let fifth = told(&clashing).expect("可以运行");
    assert_eq!(
        fifth[..3],
        [&second[..2], &["配置页：端口 7000".to_string()]].concat()
    );
    let [refused, state] = &fifth[3..] else {
        panic!("此后应当是端口的故障与状态：{fifth:?}");
    };
    assert!(
        refused.starts_with("配置页无法监听端口 7000：") && refused.ends_with("；不提供配置页"),
        "{refused}"
    );
    assert_eq!(state, "状态：等待车机与手机");

    // 配置给出了浏览器接收端的端口：运行期间浏览器可以取得接收页面。没有浏览器观看，投屏不因此开始。
    let watched = Config {
        common: Common {
            browser: Some(VIEW),
            ..common(&data)
        },
        ..config(&data)
    };
    let receiving = browse_on(VIEW, "/");
    let sixth = told(&watched).expect("可以运行");
    assert_eq!(sixth[..2], second[..2]);
    assert_eq!(
        sixth[2..],
        ["浏览器接收端：端口 18474", "状态：等待车机与手机"]
    );
    let receiving = joined(receiving).expect("可以取得接收页面");
    assert!(
        receiving.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/html"),
        "{}",
        &receiving[..80]
    );
    assert!(receiving.contains("<canvas id=\"v\">"));
    // 没有给出端口时不提供浏览器接收端。
    let nobody = browse_on(VIEW, "/");
    told(&config(&data)).expect("可以运行");
    assert_eq!(joined(nobody), None);
    // 端口已被占用：只是没有浏览器接收端，转接盒正常运行并说明原因。
    let clashing = Config {
        common: Common {
            browser: Some(7000),
            ..common(&data)
        },
        ..config(&data)
    };
    let seventh = told(&clashing).expect("可以运行");
    let [told_port, refused, state] = &seventh[2..] else {
        panic!("此后应当是端口、端口的故障与状态：{seventh:?}");
    };
    assert_eq!(told_port, "浏览器接收端：端口 7000");
    assert!(
        refused.starts_with("浏览器接收端无法监听端口 7000：")
            && refused.ends_with("；不提供浏览器接收端"),
        "{refused}"
    );
    assert_eq!(state, "状态：等待车机与手机");

    // 已配对的手机未能保存时逐次说明；配置页的端口正常时没有相应的说明。
    let reactor = adapters_linux::Reactor::new().expect("可以创建反应器");
    let mut page = reactor.streams().expect("可以创建端口").optional();
    let missing = scratch.join("serve-missing");
    let _ = std::fs::remove_dir_all(&missing);
    let nowhere = adapters_linux::storage::Folder::new(&missing);
    let mut records = Keeper::new(nowhere, PHONES);
    let mut troubles = Troubles::default();
    assert!(troubles.news(Some(&records), &page).is_empty());
    for times in 1..=2 {
        records.request(Phones::new());
        let said = troubles.news(Some(&records), &page);
        let [unsaved] = said.as_slice() else {
            panic!("应当只有一行：{said:?}");
        };
        let opening = format!("已配对的手机未能保存（第 {times} 次）：");
        assert!(unsaved.starts_with(&opening), "{unsaved}");
        // 每一次故障只说明一次。
        assert!(troubles.news(Some(&records), &page).is_empty());
    }
    // 说明之前，其后的一次保存已经成功：最新的内容已在盘上，无须说明。
    records.request(Phones::new());
    std::fs::create_dir(&missing).expect("可以建立目录");
    records.request(Phones::new());
    assert_eq!(records.failures(), 3);
    assert!(troubles.news(Some(&records), &page).is_empty());
    // 配置页的端口未能监听同样只说明一次，此后已配对的手机未能保存时仍然说明。
    let taken = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
    let port = taken.local_addr().expect("有地址").port();
    page.request(box_types::stream::Request::Listen { port });
    let said = troubles.news(Some(&records), &page);
    let opening = format!("配置页无法监听端口 {port}：");
    assert!(said.len() == 1 && said[0].starts_with(&opening), "{said:?}");
    assert!(troubles.news(Some(&records), &page).is_empty());
    // 浏览器接收端的端口未能监听同样只说明一次；端口正常时没有说明。
    let mut viewers = reactor.streams().expect("可以创建端口").optional();
    assert!(troubles.unwatched(&viewers).is_empty());
    viewers.request(box_types::stream::Request::Listen { port });
    let said = troubles.unwatched(&viewers);
    let opening = format!("浏览器接收端无法监听端口 {port}：");
    assert!(said.len() == 1 && said[0].starts_with(&opening), "{said:?}");
    assert!(troubles.unwatched(&viewers).is_empty());
    std::fs::remove_dir_all(&missing).expect("可以删除目录");
    records.request(Phones::new());
    let said = troubles.news(Some(&records), &page);
    assert!(
        said.len() == 1 && said[0].starts_with("已配对的手机未能保存（第 4 次）："),
        "{said:?}"
    );

    // 配置指定了多播所经的接口：该地址不属于本机的任何接口时，多播组无法加入。
    let astray = Config {
        common: Common {
            car: None,
            multicast: Some(Ipv4Addr::new(192, 0, 2, 77)),
            ..common(&data)
        },
        ..config(&data)
    };
    let stopped = std::panic::catch_unwind(|| told(&astray)).expect_err("应当无法运行");
    let reason = stopped.downcast_ref::<String>().expect("原因是文字");
    let expected = "无法在端口 5353 上加入多播组 224.0.0.251：";
    assert!(reason.starts_with(expected), "{reason}");

    // 目录不存在：新生成的身份无法保存，不运行。
    let missing = scratch.join("serve-missing");
    let error = told(&config(&missing)).expect_err("目录不存在");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);

    // 可执行文件的全部过程：参数、配置文件或配置不可用，或无法运行时，说明原因并以 2 退出。
    assert_eq!(failed(&[]), (2, format!("{USAGE}\n")));
    assert_eq!(failed(&["one", "two"]), (2, format!("{USAGE}\n")));
    let absent = scratch.join("serve-absent.conf");
    let (code, said) = failed(&[absent.to_str().expect("路径是文字")]);
    let unreadable = format!("无法读取 {}：", absent.display());
    assert!(code == 2 && said.starts_with(&unreadable), "{said}");
    let written = scratch.join("serve.conf");
    let path = written.to_str().expect("路径是文字");
    std::fs::write(&written, "name = x\n").expect("可以写入");
    assert_eq!(failed(&[path]), (2, format!("{path}：缺少 device-id\n")));
    let text = format!(
        "name = x\ndevice-id = 02:00:5E:10:00:01\npin = 3939\ncar = 127.0.0.1\ndata = {}\n",
        missing.display()
    );
    std::fs::write(&written, text).expect("可以写入");
    let (code, said) = failed(&[path]);
    assert!(code == 2 && said.starts_with("无法运行："), "{said}");

    // 使用者在配置页上提出更改：转接盒把更改之后的内容保存到目录中，然后重新读回、重新组装。
    // 此前已有一部配对过的手机；第一项更改提出时保存所用的临时文件名被一个目录占用。
    let mut known = Phones::new();
    known.remember(b"phone-a", [7; 32]);
    let mut folder = adapters_linux::storage::Folder::new(&data);
    save(&mut folder, &PHONES, &known).expect("可以保存");
    let blocker = data.join("carplay-preferences.new");
    std::fs::create_dir(&blocker).expect("可以建立目录");
    let user = change_settings(blocker);
    let (limit, began) = (Duration::from_secs(10), std::time::Instant::now());
    let said = told_for(&paged, limit).expect("可以运行");
    // 给定的时长是历次组装合计的时长，不因重新组装而重新计算。
    let spent = began.elapsed();
    assert!(spent < limit + Duration::from_secs(2), "{spent:?}");
    let [told, unchanged, logged, renamed, repinned] = user.join().expect("线程正常结束");

    // 提出之后页面说明即将重新启动；未能保存时按原有的内容重新组装。
    assert!(told.contains("<h1>前排的屏</h1>"), "{told}");
    assert!(unchanged.contains("<h1>前排的屏</h1>"), "{unchanged}");
    assert!(renamed.contains("<h2>等待车机与手机</h2>"), "{renamed}");
    // 名称与口令各自更改之后，另一项保留。
    assert!(repinned.contains("value=\"后排的屏\""), "{repinned}");

    let assembled = |phones: usize, changed: &[&str]| {
        let mut lines = vec![
            "配件的身份：沿用已保存的一份".to_string(),
            format!("已配对的手机：{phones} 部"),
        ];
        if !changed.is_empty() {
            lines.push(format!("使用者更改过的设定：{}", changed.join("、")));
        }
        lines.extend(["配置页：端口 18473", "状态：等待车机与手机"].map(str::to_string));
        lines
    };
    let unsaved = said
        .iter()
        .position(|line| line.starts_with("更改未能保存："))
        .expect("应当说明未能保存");
    let mut expected = assembled(1, &[]);
    expected.push("配置页：名称改为「后排的屏」；重新启动".to_string());
    expected.push(said[unsaved].clone());
    expected.extend(assembled(1, &[]));
    expected.push("配置页：名称改为「后排的屏」；重新启动".to_string());
    expected.extend(assembled(1, &["名称「后排的屏」"]));
    expected.push("配置页：更改配对口令；重新启动".to_string());
    expected.extend(assembled(1, &["名称「后排的屏」", "配对口令"]));
    expected.push("配置页：忘记已配对的手机；重新启动".to_string());
    expected.extend(assembled(0, &["名称「后排的屏」", "配对口令"]));
    assert_eq!(said, expected);
    // 配对口令不写入日志。
    assert!(said.iter().all(|line| !line.contains("2468")), "{said:?}");
    // 重新组装之后的运行日志自提出更改的一行起：此前的各行随上一次组装而去。
    let newest_first: Vec<String> = said[4..10].iter().rev().cloned().collect();
    assert_eq!(journal(&logged), newest_first);
}
