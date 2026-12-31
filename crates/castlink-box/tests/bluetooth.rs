//! 配置给出了配件身份、说明设备具备蓝牙时的运行：配件身份自给出的目录读取，无法读取时不运行，
//! 手机要求配件认证时以其中的证书应答；设备具备蓝牙时，转接盒向 `bluetoothd` 登记配件通道的服务与配对代理，
//! 使用者在配置页上开启配对窗口时，本机的适配器随之可被发现、可以配对。设备具备蓝牙而没有配件身份时，
//! 只登记配对代理，手机不被邀请。配置给出了面板时，按一次按键即开启配对窗口，指示灯随窗口而变；
//! 按键无法打开、指示灯无法设置时各说明一行，转接盒继续运行。最近一次经配件通道接入的手机保存下来，
//! 下一次运行中由本机连接手机时首先连接它；使用者要求忘记手机时，系统中已配对的各台设备一并移除。
//!
//! 系统总线与 `bluetoothd` 由用例扮演：在配置给出的套接字上接受转接盒的连接，应答它的各条调用并逐条记下。
//! 手机经配件通道接入之后的过程由仿真中的用例核对，配件通道与配对的端口各自的用例见 `ble-bluez`。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件中运行转接盒的用例只有一条。

#[path = "../../ble-bluez/tests/support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::io::{pipe, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use adapters_linux::storage::Folder;
use ble_bluez::radio::Interval;
use box_ports::storage::{load, save};
use box_runtime::hotspot::Hotspot;
use box_runtime::journal::{lines, Seen};
use castlink_box::bluetooth::{forgotten, recalled, Remembered, LAST_PHONE, MOST_DEVICE_BYTES};
use castlink_box::config::{
    Bluetooth, Button, CarPlay, CarProtocol, Casting, Common, Panel, Phone, BUTTON_KEY, HOST,
    PACKAGE,
};
use castlink_box::{
    serve, Config, BUTTON, FORGETTING, HUSHING, IDENTIFIED, INVITING, LIGHT, UNHUSHED, UNINVITED,
    UNINVITED_CAUTION,
};
use support::{bus, target, Bus, GUID};
use zbus::message::Message;
use zbus::{Fd, OwnedObjectPath, OwnedVariant, Variant};

/// 配置页监听的端口。
const PAGE: u16 = 18475;
/// 配件一侧的串口服务。
const ACCESSORY: &str = "00000000-deca-fade-deca-deafdecacaff";
/// 手机一侧的串口服务。
const PHONE: &str = "00000000-deca-fade-deca-deafdecacafe";
/// 已配对的两台手机在 `bluetoothd` 中的对象，按对象路径的次序。
const EARLIER: &str = "/org/bluez/hci0/dev_11_11_11_11_11_11";
const LATER: &str = "/org/bluez/hci0/dev_22_22_22_22_22_22";
/// `bluetoothd` 在总线上的名称。
const DAEMON: &str = ":1.3";
/// 本机的适配器。
const ADAPTER: &str = "/org/bluez/hci0";

/// 证书链的占位内容：原样出示，不解析。
const CERTIFICATE: &[u8] = b"a certificate chain";
/// 手机要求配件认证的请求正文：版本 1 与它的临时公钥。
const ATTEST: &str = "01605a725d2a4adfeeb1a29e17edd621c1b7593ee8cdbc44ac6c4ab6e2f805d23c";
/// 一把固定的测试私钥的 X9.63 表示：未压缩的公钥点其后是私钥标量。
const X963: &str = "04af72d91108872406667afd15b6915d032ca9c01753c205800fc007e06faf11c9\
                    208ce889065677e10a43763016c1ff6de98ce1508e9e8cdc188b7367c814289c\
                    112233445566778899aabbccddeeff0123456789abcdeffedcba98765432100f";

fn carplay() -> CarPlay {
    CarPlay {
        device_id: "02:00:5E:10:00:01".to_string(),
        pin: "3939".to_string(),
        announce: None,
        identity: None,
        bluetooth: None,
    }
}

fn config(data: &Path) -> Config {
    let common = Common {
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
    };
    Config {
        phone: Phone::CarPlay(Box::new(carplay())),
        common,
    }
}

/// 按 `config` 运行 `limit`，给出其间写出的各行。
fn told_for(config: &Config, limit: Duration) -> std::io::Result<Vec<String>> {
    let mut told = Vec::new();
    let report = |seen: Seen| told.extend(lines(seen));
    serve(config, Some(limit), report)?;
    Ok(told)
}

/// 十六进制写成的各个字节。
fn hex(digits: &str) -> Vec<u8> {
    let byte = |at: usize| u8::from_str_radix(&digits[2 * at..2 * at + 2], 16);
    (0..digits.len() / 2)
        .map(|at| byte(at).expect("是十六进制"))
        .collect()
}

/// 在另一个线程上充当手机：在转接盒的控制端口上要求配件认证，返回应答的全部字节。
/// 转接盒开始运行之前无法连接，因此每隔一段时间重试；始终无法连接、或没有应答时没有结果。
fn attested() -> thread::JoinHandle<Option<Vec<u8>>> {
    thread::spawn(|| {
        let body = hex(ATTEST);
        let head = format!(
            "POST /auth-setup RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/octet-stream\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        for _ in 0..40 {
            let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, 7000)) else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            let patience = Some(Duration::from_millis(500));
            stream.set_read_timeout(patience).expect("可以设定");
            stream.write_all(head.as_bytes()).expect("可以发出");
            stream.write_all(&body).expect("可以发出");
            let mut answer = vec![0; 1024];
            let count = stream.read(&mut answer).ok()?;
            answer.truncate(count);
            return Some(answer);
        }
        None
    })
}

/// 应答是否以 `status` 开头，其中是否有证书链的内容。
fn answered(answer: &[u8], status: &str) -> (bool, bool) {
    let certified = answer
        .windows(CERTIFICATE.len())
        .any(|window| window == CERTIFICATE);
    (answer.starts_with(status.as_bytes()), certified)
}

/// `bluetoothd` 收到的调用之中用例核对的部分。
#[derive(Debug, Default)]
struct Heard {
    /// 登记的各项服务：接收连接的对象与服务的标识。
    profiles: Vec<(String, String)>,
    /// 登记的配对代理：它的对象与声明的能力。
    agents: Vec<(String, String)>,
    /// 对适配器各项属性的设置，按先后。
    set: Vec<(String, bool)>,
    /// 为适配器设置的名称。
    named: Vec<String>,
    /// 适配器上已配对且提供手机一侧服务的各台设备。移除的一台不再在其中。
    devices: Vec<String>,
    /// 配件一侧的服务登记之后，经它交来一条连接的设备。交来之后没有。
    hands: Option<String>,
    /// 交来的各条连接在手机的一端：予以保留，连接不断开。
    phones: Vec<UnixStream>,
    /// 被要求连接手机一侧服务的各台设备，按先后。
    dialed: Vec<String>,
    /// 被要求移除的各台设备，按先后。
    removed: Vec<String>,
}

/// 读取握手期间客户端发来的一行，不含行尾。客户端关闭连接或迟迟没有发来时没有。
fn line(stream: &mut UnixStream) -> Option<String> {
    let mut line = Vec::new();
    while !line.ends_with(b"\r\n") {
        let mut byte = [0; 1];
        stream.read_exact(&mut byte).ok()?;
        line.push(byte[0]);
    }
    line.truncate(line.len() - 2);
    String::from_utf8(line).ok()
}

/// 客户端接下来发出的一条消息。客户端关闭连接或迟迟没有发来时没有。
fn next(stream: &mut UnixStream) -> Option<Message> {
    let mut bytes = vec![0; 16];
    stream.read_exact(&mut bytes).ok()?;
    let (_, len) = zbus::message::PrimaryHeader::parse_with_len(&bytes).ok()?;
    bytes.resize(len, 0);
    stream.read_exact(&mut bytes[16..]).ok()?;
    Message::from_parts(bytes, &mut Vec::new()).ok()
}

/// 以 `body` 应答 `call`，应答出自 `bluetoothd`。
fn answers<B>(bus: &mut Bus, call: &Message, body: &B)
where
    B: serde::Serialize + zbus::DynamicType,
{
    let reply = Message::method_return(&call.header()).sender(DAEMON);
    bus.sends(&reply.build(body).expect("可以构造应答"));
}

/// 在一条连接上充当总线与 `bluetoothd`：完成握手与报到，此后应答各条调用并记入 `heard`，直到客户端关闭连接。
fn attend(socket: UnixStream, heard: &Mutex<Heard>) {
    let mut bus = bus(socket);
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    // 配件通道的端口先商定传递文件描述符，配对的端口不商定。
    if line(&mut bus.0).as_deref() == Some("NEGOTIATE_UNIX_FD") {
        bus.says(b"AGREE_UNIX_FD\r\n");
        assert_eq!(line(&mut bus.0).as_deref(), Some("BEGIN"));
    }
    let owned = |value: Variant<'_>| OwnedVariant::try_from(value).expect("可以取得所有权");
    let at = |path: &str| OwnedObjectPath::try_from(path).expect("路径合乎格式");
    let objects = || {
        let properties = HashMap::from([("Powered".to_string(), owned(Variant::from(true)))]);
        let adapter = HashMap::from([("org.bluez.Adapter1".to_string(), properties)]);
        let mut objects = HashMap::from([(at(ADAPTER), adapter)]);
        for device in &heard.lock().expect("没有线程在持有时崩溃").devices {
            let properties = HashMap::from([
                ("Paired".to_string(), owned(Variant::from(true))),
                ("UUIDs".to_string(), owned(Variant::from(vec![PHONE]))),
            ]);
            let device_interface = HashMap::from([("org.bluez.Device1".to_string(), properties)]);
            objects.insert(at(device), device_interface);
        }
        objects
    };
    while let Some(call) = next(&mut bus.0) {
        // 转接盒对交来的连接的答复：无须应答。
        if call.header().reply_serial().is_some() {
            continue;
        }
        let (path, _, member) = target(&call);
        let body = call.body();
        match member.as_str() {
            "Hello" => bus.returns(&call, &":1.7"),
            "GetManagedObjects" => answers(&mut bus, &call, &(objects(),)),
            "RegisterProfile" => {
                type Registration = (OwnedObjectPath, String, HashMap<String, OwnedVariant>);
                let (object, service, _): Registration = body.deserialize().expect("内容合乎签名");
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                let handed = heard.hands.take_if(|_| service == ACCESSORY);
                heard.profiles.push((object.to_string(), service));
                answers(&mut bus, &call, &());
                if let Some(device) = handed {
                    let (phone, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
                    let nothing: HashMap<String, OwnedVariant> = HashMap::new();
                    let body = (at(&device), Fd::from(given.as_fd()), nothing);
                    bus.calls(
                        object.as_str(),
                        "org.bluez.Profile1",
                        "NewConnection",
                        &body,
                    );
                    heard.phones.push(phone);
                }
            }
            "ConnectProfile" => {
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                heard.dialed.push(path);
                bus.refuses(&call, "org.bluez.Error.Failed", "Host is down");
            }
            "RemoveDevice" => {
                let device: OwnedObjectPath = body.deserialize().expect("内容合乎签名");
                assert_eq!(path, ADAPTER);
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                heard.devices.retain(|one| one != device.as_str());
                heard.removed.push(device.to_string());
                answers(&mut bus, &call, &());
            }
            "RegisterAgent" => {
                let (object, capability): (OwnedObjectPath, String) =
                    body.deserialize().expect("内容合乎签名");
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                heard.agents.push((object.to_string(), capability));
                answers(&mut bus, &call, &());
            }
            "Set" => {
                let (_, name, value): (String, String, OwnedVariant) =
                    body.deserialize().expect("内容合乎签名");
                assert_eq!(path, ADAPTER);
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                match &*value {
                    Variant::Bool(value) => heard.set.push((name, *value)),
                    Variant::Str(text) if name == "Alias" => heard.named.push(text.to_string()),
                    _ => {}
                }
                answers(&mut bus, &call, &());
            }
            _ => answers(&mut bus, &call, &()),
        }
    }
}

/// 在 `socket` 处充当系统总线与 `bluetoothd`，接受转接盒的各条连接。给出它收到的调用。
/// 适配器上已配对的设备是 `devices`；给出 `hands` 时，配件一侧的服务登记之后该设备经它交来一条连接。
fn bluetoothd(socket: &Path, devices: &[&str], hands: Option<&str>) -> Arc<Mutex<Heard>> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).expect("可以在该处监听");
    let heard = Heard {
        devices: devices.iter().map(|device| device.to_string()).collect(),
        hands: hands.map(str::to_string),
        ..Heard::default()
    };
    let heard = Arc::new(Mutex::new(heard));
    let shared = Arc::clone(&heard);
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let heard = Arc::clone(&shared);
            thread::spawn(move || attend(socket, &heard));
        }
    });
    heard
}

/// 充当浏览器向本机的配置页发出一个请求，返回应答的全部字节。无法连接或连接中断时没有应答。
fn exchange(request: &str) -> Option<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, PAGE)).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    (!answer.is_empty()).then_some(answer)
}

/// 反复发出请求 `request`，直到应答使 `done` 成立，返回该应答。
fn until(request: &str, done: impl Fn(&str) -> bool) -> String {
    for _ in 0..200 {
        match exchange(request) {
            Some(answer) if done(&answer) => return answer,
            _ => thread::sleep(Duration::from_millis(25)),
        }
    }
    panic!("始终没有得到所等待的应答：{request}");
}

/// 在另一个线程上充当使用者：等到配置页上可以开始配对，开启配对窗口，返回开启之前与之后的首页。
fn open_the_window() -> thread::JoinHandle<[String; 2]> {
    thread::spawn(|| {
        let home = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\n\r\n");
        let pair = format!(
            "POST /pair HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\nOrigin: http://127.0.0.1:{PAGE}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0\r\n\r\n"
        );
        let before = until(&home, |html| html.contains("开始配对"));
        until(&pair, |answer| answer.starts_with("HTTP/1.1 303 "));
        let after = until(&home, |html| html.contains("配对窗口已开启"));
        [before, after]
    })
}

/// 面板的按键（键码 408）按下（`value` 为 1）或抬起（为 0）的一个事件，按内核在本机上的写法：
/// 时刻的两栏各占一个机器字，此处为零。
fn pressing(value: i32) -> Vec<u8> {
    #[cfg(target_pointer_width = "64")]
    let mut event = vec![0; 16];
    #[cfg(target_pointer_width = "32")]
    let mut event = vec![0; 8];
    event.extend(1u16.to_ne_bytes());
    event.extend(BUTTON_KEY.to_ne_bytes());
    event.extend(value.to_ne_bytes());
    event
}

/// 取首页的请求。
fn home_request() -> String {
    format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\n\r\n")
}

/// 首页上配对窗口剩余的秒数。
fn left(html: &str) -> u64 {
    let (_, rest) = html.split_once("data-left=\"").expect("窗口已开启");
    let (seconds, _) = rest.split_once('"').expect("属性完整");
    seconds.parse().expect("是整数")
}

#[test]
fn the_identity_is_read_from_its_directory_and_bluetooth_is_used_through_bluetoothd() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let data = scratch.join("bluetooth-data");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");
    // 第一次运行生成并保存配件的长期身份，此后各次运行沿用。配置没有给出配件身份：手机要求配件认证时无法认证。
    told_for(&config(&data), Duration::from_millis(300)).expect("可以运行");
    let phone = attested();
    let restored = told_for(&config(&data), Duration::from_millis(600)).expect("可以运行");
    let answer = phone.join().expect("线程正常结束").expect("应当得到应答");
    assert_eq!(answered(&answer, "RTSP/1.0 501 "), (true, false));

    // 配件身份所在的目录中没有身份文件：不运行，说明是哪一份文件。
    let identity = scratch.join("bluetooth-identity");
    let _ = std::fs::remove_dir_all(&identity);
    std::fs::create_dir(&identity).expect("可以建立目录");
    let identified = Config {
        phone: Phone::CarPlay(Box::new(CarPlay {
            identity: Some(identity.clone()),
            ..carplay()
        })),
        ..config(&data)
    };
    let error = told_for(&identified, Duration::from_millis(300)).expect_err("应当无法运行");
    let expected = format!(
        "配件身份无法读取（{}）：certificate.p7b 不存在或无法读取",
        identity.display()
    );
    assert_eq!(error.to_string(), expected);

    // 证书与私钥齐备：说明配件身份取自何处；手机要求配件认证时，应答中是该目录中的证书。
    std::fs::write(identity.join("certificate.p7b"), CERTIFICATE).expect("可以写出");
    std::fs::write(identity.join("private.x963"), hex(X963)).expect("可以写出");
    let phone = attested();
    let said = told_for(&identified, Duration::from_millis(600)).expect("可以运行");
    let from = format!("{IDENTIFIED}{}", identity.display());
    assert_eq!(said[..2], restored[..2]);
    assert_eq!(
        said[2..],
        [from.clone(), "状态：等待车机与手机".to_string()]
    );
    let answer = phone.join().expect("线程正常结束").expect("应当得到应答");
    assert_eq!(answered(&answer, "RTSP/1.0 200 "), (true, true));

    // 设备具备蓝牙而没有给出配件身份：不运行。
    let address = Ipv4Addr::new(192, 168, 50, 1);
    let hotspot = Hotspot::new("CastLink 前排", "box-secret-1", 36, address).expect("热点可用");
    let socket = scratch.join("bluetooth-bus");
    let bluetooth = Some(Bluetooth {
        bus: socket.clone(),
        hotspot: Some(hotspot),
        casting: Casting::Quiet(Interval::default()),
        window: Duration::from_secs(180),
        panel: Panel::default(),
    });
    let paged = Common {
        page: Some(PAGE),
        ..config(&data).common
    };
    let wireless = Config {
        phone: Phone::CarPlay(Box::new(CarPlay {
            identity: Some(identity.clone()),
            bluetooth: bluetooth.clone(),
            ..carplay()
        })),
        common: paged.clone(),
    };
    // 没有配件身份的一份配置另把配对窗口设为一分钟，并带有面板：按键的事件经一条管道送来，
    // 指示灯是临时目录中的几个文件，起初是上一次运行留下的闪烁。
    let (keys, mut finger) = pipe().expect("可以创建管道");
    let device = PathBuf::from(format!("/proc/self/fd/{}", keys.as_raw_fd()));
    let lamp = scratch.join("bluetooth-lamp");
    let _ = std::fs::remove_dir_all(&lamp);
    std::fs::create_dir(&lamp).expect("可以建立目录");
    for (name, content) in [
        ("trigger", "timer"),
        ("brightness", "1"),
        ("max_brightness", "1"),
    ] {
        std::fs::write(lamp.join(name), content).expect("可以写出");
    }
    let lit = || {
        let read = |name: &str| std::fs::read_to_string(lamp.join(name)).expect("可以读取");
        (read("trigger"), read("brightness"))
    };
    let panel = Panel {
        button: Some(Button {
            device: device.clone(),
            key: BUTTON_KEY,
        }),
        light: Some(lamp.clone()),
    };
    let brief = bluetooth.map(|bluetooth| Bluetooth {
        window: Duration::from_secs(60),
        panel,
        ..bluetooth
    });
    let unidentified = Config {
        phone: Phone::CarPlay(Box::new(CarPlay {
            bluetooth: brief,
            ..carplay()
        })),
        common: paged,
    };

    // 总线的套接字处无人监听：转接盒正常运行，配置页上无法配对。
    let _ = std::fs::remove_file(&socket);
    let home = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\n\r\n");
    let visitor = thread::spawn(move || until(&home, |html| html.contains("<h1>")));
    let said = told_for(&wireless, Duration::from_secs(1)).expect("可以运行");
    let inviting = format!("{INVITING}CastLink 前排，转接盒的地址 192.168.50.1");
    assert_eq!(said[..2], restored[..2]);
    assert_eq!(
        said[2..],
        [
            from.clone(),
            inviting.clone(),
            format!("{HUSHING}500 毫秒"),
            "配置页：端口 18475".to_string(),
            "状态：等待车机与手机".to_string(),
        ]
    );
    // 配置要求投屏期间不改变蓝牙时，说明的是该项。
    let Phone::CarPlay(kept) = wireless.phone.clone() else {
        unreachable!("手机一侧的协议是 CarPlay");
    };
    let kept = *kept;
    // 这份配置另给出了并不存在的按键与指示灯：各说明一行，转接盒继续运行。
    let absent = Panel {
        button: Some(Button {
            device: scratch.join("no-such-keys"),
            key: BUTTON_KEY,
        }),
        light: Some(scratch.join("no-such-lamp")),
    };
    let keeping = kept.bluetooth.map(|bluetooth| Bluetooth {
        casting: Casting::Keep,
        panel: absent,
        ..bluetooth
    });
    let untouched = Config {
        phone: Phone::CarPlay(Box::new(CarPlay {
            bluetooth: keeping,
            ..kept
        })),
        common: wireless.common.clone(),
    };
    let said = told_for(&untouched, Duration::from_millis(600)).expect("可以运行");
    assert_eq!(said[4], UNHUSHED);
    let (no_keys, no_lamp) = (scratch.join("no-such-keys"), scratch.join("no-such-lamp"));
    let prefixes = [
        format!("{BUTTON}{}，键码 408", no_keys.display()),
        format!("{LIGHT}{}", no_lamp.display()),
        "配置页：端口 18475".to_string(),
        format!("面板的按键无法打开（{}）：", no_keys.display()),
        format!("面板的指示灯无法设置（{}）：", no_lamp.display()),
        "状态：等待车机与手机".to_string(),
    ];
    assert_eq!(said.len(), 5 + prefixes.len(), "{said:?}");
    for (line, prefix) in said[5..].iter().zip(&prefixes) {
        assert!(line.starts_with(prefix), "{said:?}");
    }
    // 热点的密码不写入日志。
    assert!(
        said.iter().all(|line| !line.contains("box-secret-1")),
        "{said:?}"
    );
    // 没有配件身份而配置要求投屏期间不改变蓝牙：两项各说明一行，转接盒同样运行。
    let Phone::CarPlay(plain) = untouched.phone.clone() else {
        unreachable!("手机一侧的协议是 CarPlay");
    };
    let uninvited = Config {
        phone: Phone::CarPlay(Box::new(CarPlay {
            identity: None,
            ..*plain
        })),
        common: untouched.common.clone(),
    };
    let said = told_for(&uninvited, Duration::from_millis(600)).expect("可以运行");
    assert_eq!(said[2..4], [UNINVITED, UNHUSHED], "{said:?}");
    let home = visitor.join().expect("线程正常结束");
    assert!(home.contains("无法以蓝牙配对"), "{home}");
    // 给出了配件身份时页面上没有缺少身份的提醒。
    assert!(!home.contains("没有配件身份"), "{home}");

    // `bluetoothd` 在总线上：转接盒登记配件通道的两项服务与配对代理，给适配器取名，并把它设为不可被发现、不可配对；
    // 没有任何设备与适配器保持配对：配对窗口自行开启，使用者无须在配置页上要求，适配器随之可被发现、可以配对。
    // 手机经网络要求配件认证时同样以该目录中的证书应答。
    let heard = bluetoothd(&socket, &[], None);
    let opened = |html: &str| html.contains("配对窗口已开启");
    let visitor = thread::spawn(move || until(&home_request(), opened));
    let phone = attested();
    told_for(&wireless, Duration::from_secs(3)).expect("可以运行");
    let answer = phone.join().expect("线程正常结束").expect("应当得到应答");
    assert_eq!(answered(&answer, "RTSP/1.0 200 "), (true, true));
    let after = visitor.join().expect("线程正常结束");
    assert!(after.contains("结束配对"), "{after}");
    // 窗口开启的时长取自配置：三分钟。
    assert!((170..=180).contains(&left(&after)), "{after}");
    let heard = heard.lock().expect("没有线程在持有时崩溃");
    let mut profiles = heard.profiles.clone();
    profiles.sort();
    let registered = |object: &str, service: &str| (object.to_string(), service.to_string());
    assert_eq!(
        profiles,
        [
            registered(
                "/org/castlink/box/accessory",
                "00000000-deca-fade-deca-deafdecacaff"
            ),
            registered(
                "/org/castlink/box/phone",
                "00000000-deca-fade-deca-deafdecacafe"
            ),
        ]
    );
    assert_eq!(
        heard.agents,
        [registered("/org/castlink/box/agent", "DisplayYesNo")]
    );
    // 适配器在蓝牙上显示的名称是转接盒的名称。
    assert_eq!(heard.named, ["前排的屏"]);
    let set = |name: &str, value: bool| (name.to_string(), value);
    assert_eq!(
        heard.set,
        [
            set("Discoverable", false),
            set("Pairable", false),
            set("Pairable", true),
            set("Discoverable", true),
        ]
    );
    assert_eq!(heard.removed, [] as [&str; 0]);
    drop(heard);

    // 设备具备蓝牙而没有配件身份：说明手机不被邀请；不登记配件通道的服务，配对代理仍然登记，
    // 使用者仍可在配置页上开启配对窗口；手机经网络要求配件认证时无法认证。
    // 使用者随后在页面上结束配对，再按一次面板的按键：窗口再次开启，指示灯闪烁。
    let heard = bluetoothd(&socket, &[], None);
    let (user, phone) = (open_the_window(), attested());
    let presser = thread::spawn(move || {
        let [before, after] = user.join().expect("线程正常结束");
        let unpair = format!(
            "POST /unpair HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\nOrigin: http://127.0.0.1:{PAGE}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0\r\n\r\n"
        );
        until(&unpair, |answer| answer.starts_with("HTTP/1.1 303 "));
        until(&home_request(), |html| html.contains("开始配对"));
        let events = [pressing(1), pressing(0)].concat();
        finger.write_all(&events).expect("可以写入");
        let pressed = until(&home_request(), |html| html.contains("配对窗口已开启"));
        // 写入端保留到运行结束：按键所在的设备不到结尾。
        ([before, after, pressed], finger)
    });
    let said = told_for(&unidentified, Duration::from_secs(4)).expect("可以运行");
    assert_eq!(said[..2], restored[..2]);
    assert_eq!(
        said[2..7],
        [
            UNINVITED.to_string(),
            format!("{HUSHING}500 毫秒"),
            format!("{BUTTON}{}，键码 408", device.display()),
            format!("{LIGHT}{}", lamp.display()),
            "配置页：端口 18475".to_string(),
        ]
    );
    assert!(
        !said.iter().any(|line| line.starts_with("面板的按键无法")),
        "{said:?}"
    );
    assert_eq!(
        UNINVITED,
        "蓝牙：没有配件身份，附近的设备可以配对，iPhone 不被邀请"
    );
    let answer = phone.join().expect("线程正常结束").expect("应当得到应答");
    assert_eq!(answered(&answer, "RTSP/1.0 501 "), (true, false));
    // 没有配件身份时窗口不自行开启：使用者看到的是可以开始配对。
    let ([before, after, pressed], finger) = presser.join().expect("线程正常结束");
    drop(finger);
    // 按键开启的窗口同样是一分钟；运行结束时窗口仍然开启，指示灯在闪烁。
    assert!((50..=60).contains(&left(&pressed)), "{pressed}");
    assert_eq!(lit(), ("timer".to_string(), "0".to_string()));
    assert!(!before.contains("无法以蓝牙配对"), "{before}");
    // 配对一栏说明没有配件身份，窗口开启之后仍然说明。
    for html in [&before, &after, &pressed] {
        assert_eq!(html.matches(UNINVITED_CAUTION).count(), 1, "{html}");
    }
    assert_eq!(
        UNINVITED_CAUTION,
        "没有配件身份：附近的设备可以与转接盒配对，iPhone 不会经蓝牙被邀请接入。"
    );
    assert!(after.contains("结束配对"), "{after}");
    // 窗口开启的时长取自配置：一分钟。
    assert!((50..=60).contains(&left(&after)), "{after}");
    let heard = heard.lock().expect("没有线程在持有时崩溃");
    assert_eq!(heard.profiles, []);
    assert_eq!(
        heard.agents,
        [registered("/org/castlink/box/agent", "DisplayYesNo")]
    );
    assert_eq!(heard.named, ["前排的屏"]);
    assert_eq!(
        heard.set,
        [
            set("Discoverable", false),
            set("Pairable", false),
            set("Pairable", true),
            set("Discoverable", true),
            set("Discoverable", false),
            set("Pairable", false),
            set("Pairable", true),
            set("Discoverable", true),
        ]
    );
    assert_eq!(heard.dialed, [] as [&str; 0]);
    drop(heard);

    // 两台已配对的手机之中，对象路径在后的一台经配件通道接入：它被保存下来。
    assert_eq!(recalled(&mut Folder::new(&data)), None);
    let heard = bluetoothd(&socket, &[EARLIER, LATER], Some(LATER));
    let said = told_for(&wireless, Duration::from_millis(1500)).expect("可以运行");
    assert!(!said.iter().any(|line| line == FORGETTING), "{said:?}");
    assert_eq!(recalled(&mut Folder::new(&data)).as_deref(), Some(LATER));
    let heard = heard.lock().expect("没有线程在持有时崩溃");
    assert_eq!(heard.removed, [] as [&str; 0]);
    // 已有设备与适配器保持配对：配对窗口不自行开启。
    assert_eq!(
        heard.set,
        [set("Discoverable", false), set("Pairable", false)]
    );
    drop(heard);

    // 下一次运行中手机没有接入：由本机连接时首先连接保存的一台。此后使用者要求忘记手机：
    // 系统中已配对的两台设备一并移除，保存的一台同时清除。
    let heard = bluetoothd(&socket, &[EARLIER, LATER], None);
    let watched = Arc::clone(&heard);
    let user = thread::spawn(move || {
        let dialed = || {
            !watched
                .lock()
                .expect("没有线程在持有时崩溃")
                .dialed
                .is_empty()
        };
        for _ in 0..400 {
            if dialed() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let before = watched
            .lock()
            .expect("没有线程在持有时崩溃")
            .removed
            .clone();
        let forget = format!(
            "POST /forget HTTP/1.1\r\nHost: 127.0.0.1:{PAGE}\r\nOrigin: http://127.0.0.1:{PAGE}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0\r\n\r\n"
        );
        until(&forget, |answer| answer.starts_with("HTTP/1.1 303 "));
        before
    });
    let said = told_for(&wireless, Duration::from_secs(7)).expect("可以运行");
    let before = user.join().expect("线程正常结束");
    assert_eq!(before, [] as [&str; 0]);
    let told = said.iter().filter(|line| *line == FORGETTING).count();
    assert_eq!(told, 1, "{said:?}");
    let heard = heard.lock().expect("没有线程在持有时崩溃");
    assert_eq!(heard.dialed.first().map(String::as_str), Some(LATER));
    assert_eq!(heard.removed, [EARLIER, LATER]);
    // 忘记之后没有设备保持配对：重新组装的转接盒自行开启配对窗口。
    assert_eq!(
        heard.set,
        [
            set("Discoverable", false),
            set("Pairable", false),
            set("Discoverable", false),
            set("Pairable", false),
            set("Pairable", true),
            set("Discoverable", true),
        ]
    );
    assert_eq!(recalled(&mut Folder::new(&data)), None);
    let kept = load(&mut Folder::new(&data), &LAST_PHONE).expect("可以读回");
    assert_eq!(kept, Some(None));
}

#[test]
fn the_phone_that_connected_last_is_kept_in_the_data_folder() {
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bluetooth-last-phone");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");
    let folder = || Folder::new(&data);
    let kept = || std::fs::read(data.join(LAST_PHONE.name)).ok();

    // 没有保存过：没有；要求忘记时不建立文件。
    assert_eq!(recalled(&mut folder()), None);
    forgotten(&mut folder()).expect("可以忘记");
    assert_eq!(kept(), None);

    // 没有手机接入、或与已经保存的相同时不保存；有变化时保存。
    let mut remembered = Remembered::new(folder(), None);
    assert_eq!(remembered.news(None), [] as [&str; 0]);
    assert_eq!(kept(), None);
    assert_eq!(remembered.news(Some(EARLIER)), [] as [&str; 0]);
    assert_eq!(recalled(&mut folder()).as_deref(), Some(EARLIER));
    let first = kept();
    std::fs::remove_file(data.join(LAST_PHONE.name)).expect("可以删除");
    assert_eq!(remembered.news(Some(EARLIER)), [] as [&str; 0]);
    assert_eq!(kept(), None);
    assert_eq!(remembered.news(Some(LATER)), [] as [&str; 0]);
    assert_eq!(recalled(&mut folder()).as_deref(), Some(LATER));
    assert_ne!(kept(), first);

    // 已经保存的一台由上一次运行给出时同样不重复保存。
    std::fs::remove_file(data.join(LAST_PHONE.name)).expect("可以删除");
    let mut remembered = Remembered::new(folder(), Some(LATER));
    assert_eq!(remembered.news(Some(LATER)), [] as [&str; 0]);
    assert_eq!(kept(), None);

    // 要求忘记：保存的一台清除。
    save(&mut folder(), &LAST_PHONE, &Some(LATER.to_string())).expect("可以保存");
    forgotten(&mut folder()).expect("可以忘记");
    assert_eq!(
        load(&mut folder(), &LAST_PHONE).expect("可以读回"),
        Some(None)
    );

    // 未能保存：说明一次，该台不再重试。
    let missing = data.join("missing");
    let mut remembered = Remembered::new(Folder::new(&missing), None);
    let news = remembered.news(Some(EARLIER));
    assert_eq!(news.len(), 1, "{news:?}");
    assert!(news[0].starts_with("最近接入的手机未能保存："), "{news:?}");
    assert_eq!(remembered.news(Some(EARLIER)), [] as [&str; 0]);

    // 读回的内容须是一条对象路径，长度有上限；版本不相符时不采用。
    let decode = LAST_PHONE.decode;
    assert_eq!(decode(1, b""), Some(None));
    assert_eq!(
        decode(1, EARLIER.as_bytes()),
        Some(Some(EARLIER.to_string()))
    );
    assert_eq!(decode(2, EARLIER.as_bytes()), None);
    assert_eq!(decode(1, b"org/bluez"), None);
    assert_eq!(decode(1, b"/org/bluez/hci0/dev 1"), None);
    assert_eq!(decode(1, "/org/bluez/手机".as_bytes()), None);
    let longest = format!("/{}", "a".repeat(MOST_DEVICE_BYTES - 1));
    assert_eq!(decode(1, longest.as_bytes()), Some(Some(longest.clone())));
    assert_eq!(decode(1, format!("{longest}a").as_bytes()), None);
    assert_eq!((LAST_PHONE.encode)(&None), b"");
    assert_eq!(
        (LAST_PHONE.encode)(&Some(LATER.to_string())),
        LATER.as_bytes()
    );
}
