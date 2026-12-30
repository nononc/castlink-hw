//! 配置给出了配件身份、说明设备具备蓝牙时的运行：配件身份自给出的目录读取，无法读取时不运行，
//! 手机要求配件认证时以其中的证书应答；设备具备蓝牙时，转接盒向 `bluetoothd` 登记配件通道的服务与配对代理，
//! 使用者在配置页上开启配对窗口时，本机的适配器随之可被发现、可以配对。
//!
//! 系统总线与 `bluetoothd` 由用例扮演：在配置给出的套接字上接受转接盒的连接，应答它的各条调用并逐条记下。
//! 手机经配件通道接入之后的过程由仿真中的用例核对，配件通道与配对的端口各自的用例见 `ble-bluez`。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

#[path = "../../ble-bluez/tests/support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ble_bluez::radio::Interval;
use box_runtime::hotspot::Hotspot;
use box_runtime::journal::{lines, Seen};
use castlink_box::config::{
    Bluetooth, CarPlay, CarProtocol, Casting, Common, Phone, HOST, PACKAGE,
};
use castlink_box::{serve, Config, HUSHING, IDENTIFIED, INVITING, UNHUSHED};
use support::{bus, target, Bus, GUID};
use zbus::message::Message;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

/// 配置页监听的端口。
const PAGE: u16 = 18475;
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
        phone: Phone::CarPlay(carplay()),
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
    let objects = || {
        let powered = OwnedVariant::try_from(Variant::from(true)).expect("可以取得所有权");
        let properties = HashMap::from([("Powered".to_string(), powered)]);
        let adapter = HashMap::from([("org.bluez.Adapter1".to_string(), properties)]);
        let path = OwnedObjectPath::try_from(ADAPTER).expect("路径合乎格式");
        HashMap::from([(path, adapter)])
    };
    while let Some(call) = next(&mut bus.0) {
        let (path, _, member) = target(&call);
        let body = call.body();
        match member.as_str() {
            "Hello" => bus.returns(&call, &":1.7"),
            "GetManagedObjects" => answers(&mut bus, &call, &(objects(),)),
            "RegisterProfile" => {
                type Registration = (OwnedObjectPath, String, HashMap<String, OwnedVariant>);
                let (object, service, _): Registration = body.deserialize().expect("内容合乎签名");
                let mut heard = heard.lock().expect("没有线程在持有时崩溃");
                heard.profiles.push((object.to_string(), service));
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
fn bluetoothd(socket: &Path) -> Arc<Mutex<Heard>> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).expect("可以在该处监听");
    let heard = Arc::new(Mutex::new(Heard::default()));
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
        phone: Phone::CarPlay(CarPlay {
            identity: Some(identity.clone()),
            ..carplay()
        }),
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
        hotspot,
        casting: Casting::Quiet(Interval::default()),
    });
    let paged = Common {
        page: Some(PAGE),
        ..config(&data).common
    };
    let wireless = Config {
        phone: Phone::CarPlay(CarPlay {
            identity: Some(identity.clone()),
            bluetooth: bluetooth.clone(),
            ..carplay()
        }),
        common: paged.clone(),
    };
    let unidentified = Config {
        phone: Phone::CarPlay(CarPlay {
            bluetooth,
            ..carplay()
        }),
        common: paged,
    };
    let error = told_for(&unidentified, Duration::from_millis(300)).expect_err("应当无法运行");
    assert_eq!(error.to_string(), "设备具备蓝牙时须给出配件身份所在的目录");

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
    let keeping = kept.bluetooth.map(|bluetooth| Bluetooth {
        casting: Casting::Keep,
        ..bluetooth
    });
    let untouched = Config {
        phone: Phone::CarPlay(CarPlay {
            bluetooth: keeping,
            ..kept
        }),
        common: wireless.common.clone(),
    };
    let said = told_for(&untouched, Duration::from_millis(600)).expect("可以运行");
    assert_eq!(said[4], UNHUSHED);
    assert_eq!(said.len(), 7);
    // 热点的密码不写入日志。
    assert!(
        said.iter().all(|line| !line.contains("box-secret-1")),
        "{said:?}"
    );
    let home = visitor.join().expect("线程正常结束");
    assert!(home.contains("无法以蓝牙配对"), "{home}");

    // `bluetoothd` 在总线上：转接盒登记配件通道的两项服务与配对代理，给适配器取名，并把它设为不可被发现、不可配对；
    // 使用者在配置页上开启配对窗口之后，适配器可被发现、可以配对。
    // 手机经网络要求配件认证时同样以该目录中的证书应答。
    let heard = bluetoothd(&socket);
    let (user, phone) = (open_the_window(), attested());
    told_for(&wireless, Duration::from_secs(3)).expect("可以运行");
    let answer = phone.join().expect("线程正常结束").expect("应当得到应答");
    assert_eq!(answered(&answer, "RTSP/1.0 200 "), (true, true));
    let [before, after] = user.join().expect("线程正常结束");
    assert!(!before.contains("无法以蓝牙配对"), "{before}");
    assert!(after.contains("结束配对"), "{after}");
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
}
