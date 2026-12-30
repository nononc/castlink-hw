//! 手机一侧的协议是 CarLife 时，经操作系统的套接字与文件运行：转接盒在一个数据报端口上等待，手机发来数据报之后
//! 连接该手机上的六个端口，六条连接建立之后在命令通道上给出协议的版本；手机答复版本相符之后，转接盒报告的
//! 设备信息中型号是它的名称，功能表中是否要求内容加密取自配置，并在启动时说明；
//! 使用者在配置页上更改过的名称得到沿用。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use adapters_linux::storage::Folder;
use box_runtime::carplay::amend;
use box_runtime::console::Change;
use box_runtime::journal::{lines, Seen};
use castlink_box::config::{CarLife, CarProtocol, Common, Phone, HOST, PACKAGE};
use castlink_box::{serve, Config, AWAITING_CALL, SEALING, UNSEALED};

fn config(data: &Path, encrypts: bool) -> Config {
    let common = Common {
        name: "前排的屏".to_string(),
        data: data.to_path_buf(),
        car_protocol: CarProtocol::EasyConn,
        // 该地址上没有车机：邀请无人接受。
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
        phone: Phone::CarLife(CarLife { encrypts }),
        common,
    }
}

/// 供用例使用的临时目录之下名为 `name` 的目录：上一次运行留下的内容不沿用。
fn fresh(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("可以建立目录");
    directory
}

/// 按 `config` 运行一秒：其间写出的各行。
fn told(config: &Config) -> io::Result<Vec<String>> {
    let mut told = Vec::new();
    let limit = Some(Duration::from_secs(1));
    serve(config, limit, |seen: Seen| told.extend(lines(seen)))?;
    Ok(told)
}

/// 手机等待转接盒连接的六个端口，依次承载命令、画面、媒体、播报、语音与触控。
const PORTS: [u16; 6] = [7240, 8240, 9240, 9241, 9242, 9340];
/// 转接盒等待手机发来数据报的端口。
const CALLED: u16 = 7999;
/// 转接盒在命令通道上首先送出的字节：8 字节的包头（正文 4 字节，消息号 0x00018001），正文是协议的版本 1.0。
const VERSION: [u8; 12] = [0, 4, 0, 0, 0, 1, 0x80, 0x01, 0x08, 0x01, 0x10, 0x00];

/// 手机答复版本相符：8 字节的包头（正文 2 字节，消息号 0x00010002），正文是「相符」。
const MATCH: [u8; 10] = [0, 2, 0, 0, 0, 1, 0, 2, 0x08, 0x01];
/// 手机询问转接盒的各项功能：消息号 0x00010051，没有正文。
const FEATURES_WANTED: [u8; 8] = [0, 0, 0, 0, 0, 1, 0, 0x51];
/// 转接盒的设备信息的消息号。
const DEVICE: u32 = 0x0001_8003;
/// 转接盒的功能表的消息号。
const FEATURES: u32 = 0x0001_8052;

/// 转接盒在握手中告知手机的内容。
#[derive(Debug, PartialEq, Eq)]
struct Greeted {
    /// 命令通道上首先到达的字节。
    first: Vec<u8>,
    /// 设备信息的正文中有这段文字。
    named: bool,
    /// 功能表中「内容加密」一项的取值。
    encryption: Option<u8>,
}

/// 命令通道上的下一条消息：消息号与正文。
fn message(command: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    let mut header = [0; 8];
    command.read_exact(&mut header).ok()?;
    let [l0, l1, _, _, i0, i1, i2, i3] = header;
    let mut body = vec![0; usize::from(u16::from_be_bytes([l0, l1]))];
    command.read_exact(&mut body).ok()?;
    Some((u32::from_be_bytes([i0, i1, i2, i3]), body))
}

/// `body` 中 `text` 所在的位置。
fn found(body: &[u8], text: &[u8]) -> Option<usize> {
    body.windows(text.len()).position(|window| window == text)
}

/// 在另一个线程上充当的手机。
struct Calling {
    /// 交出或丢弃时，手机得知转接盒已不再运行。
    ended: mpsc::Sender<()>,
    phone: thread::JoinHandle<Option<Greeted>>,
}

impl Calling {
    /// 转接盒已不再运行：它在运行期间告知手机的内容。
    fn greeted(self) -> Option<Greeted> {
        drop(self.ended);
        self.phone.join().expect("线程正常结束")
    }
}

/// 在另一个线程上充当手机：在六个端口上等待连接，尚无连接时每隔一段时间向转接盒发出一个数据报；
/// 六条连接均建立之后读取协议的版本，答复相符并询问各项功能，返回转接盒告知的内容，其中查看设备信息里
/// 有没有 `name`。
///
/// 手机的等待没有时限，结果因此与转接盒开始运行之前经过的时长无关：转接盒不再运行时六条连接仍未到齐、
/// 或连接断开时其中一步尚未到达，才没有结果。
fn calling(name: &'static str) -> Calling {
    let listeners = PORTS.map(|port| {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("可以监听");
        listener.set_nonblocking(true).expect("可以设定");
        listener
    });
    let caller = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    let (ended, running) = mpsc::channel::<()>();
    let phone = thread::spawn(move || {
        let mut streams: [Option<TcpStream>; 6] = Default::default();
        let mut over = false;
        for round in 0.. {
            for (listener, slot) in listeners.iter().zip(&mut streams) {
                if let (None, Ok((stream, _))) = (&slot, listener.accept()) {
                    *slot = Some(stream);
                }
            }
            if streams.iter().all(Option::is_some) {
                break;
            }
            // 转接盒不再运行之后已经查看过各个端口：此后不会再有连接。
            if over {
                return None;
            }
            // 转接盒开始运行之前数据报无人接收，因此反复发出。
            if round % 10 == 0 && streams.iter().all(Option::is_none) {
                let _ = caller.send_to(&[1], (Ipv4Addr::LOCALHOST, CALLED));
            }
            let pause = Duration::from_millis(20);
            over = running.recv_timeout(pause) != Err(RecvTimeoutError::Timeout);
        }
        // 读取没有时限：转接盒不再运行时连接断开，读取随之结束。
        let mut command = streams[0].take()?;
        command.set_nonblocking(false).expect("可以设定");
        let mut first = [0; VERSION.len()];
        command.read_exact(&mut first).ok()?;
        command.write_all(&MATCH).ok()?;
        command.write_all(&FEATURES_WANTED).ok()?;
        let (mut named, mut encryption) = (None, None);
        while named.is_none() || encryption.is_none() {
            let (id, body) = message(&mut command)?;
            if id == DEVICE {
                named = Some(found(&body, name.as_bytes()).is_some());
            }
            if id == FEATURES {
                // 功能表中的每一项是名称与取值：取值紧随名称之后，其前是它的字段标记。
                let item = b"CONTENT_ENCRYPTION";
                let value = found(&body, item).map(|at| at + item.len());
                let value = value.and_then(|at| body.get(at..at + 2));
                encryption = Some(value.and_then(|value| match value {
                    [0x10, value] => Some(*value),
                    _ => None,
                }));
            }
        }
        Some(Greeted {
            first: first.to_vec(),
            named: named?,
            encryption: encryption?,
        })
    });
    Calling { ended, phone }
}

#[test]
fn the_box_waits_for_the_call_of_the_phone_dials_its_six_ports_and_gives_its_version() {
    let data = fresh("carlife-host-data");
    let sealing = config(&data, true);

    // 转接盒说明它等待手机发来数据报的端口，以及要求手机加密内容；手机发来数据报之后，
    // 它连接手机上的六个端口，并在命令通道上给出协议的版本。手机答复相符之后，它报告的设备信息中
    // 型号是它的名称，功能表中要求内容加密。
    let greeted = |encryption| {
        Some(Greeted {
            first: VERSION.to_vec(),
            named: true,
            encryption: Some(encryption),
        })
    };
    let phone = calling("前排的屏");
    let said = told(&sealing).expect("可以运行");
    let awaiting = format!("{AWAITING_CALL}{CALLED}{SEALING}");
    assert_eq!(
        said[..2],
        [awaiting.clone(), "状态：等待车机与手机".to_string()]
    );
    assert_eq!(phone.greeted(), greeted(1));
    // 手机没有交出它的设备信息，也没有交来密钥：没有关于手机的任何一行。
    let of_the_phone = said.iter().filter(|line| line.starts_with("手机的"));
    assert_eq!(of_the_phone.count(), 0, "{said:?}");

    // 配置不要求手机加密内容时，启动时的说明与功能表均是不要求，其余相同。
    let phone = calling("前排的屏");
    let said = told(&config(&data, false)).expect("可以运行");
    assert_eq!(said[0], format!("{AWAITING_CALL}{CALLED}{UNSEALED}"));
    assert_eq!(phone.greeted(), greeted(0));

    // 使用者在配置页上更改过名称：启动时说明，并以更改的为准，报告给手机的型号随之改变。
    let renamed = Change::Name("后排的屏".to_string());
    amend(&mut Folder::new(&data), &renamed).expect("可以保存");
    let phone = calling("后排的屏");
    let said = told(&sealing).expect("可以运行");
    assert_eq!(
        said[..2],
        ["使用者更改过的设定：名称「后排的屏」".to_string(), awaiting]
    );
    assert_eq!(phone.greeted(), greeted(1));
}
