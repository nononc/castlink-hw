//! 手机一侧的协议是 Android Auto 时，经操作系统的套接字与文件运行：握手所出示的证书与私钥取自配置给出的目录，
//! 目录不可用时不运行并说明原因；转接盒在协议规定的端口上等待手机，连接建立之后随即报告协议的版本；
//! 配置给出了手机的地址时改为主动连接；使用者在配置页上更改过的名称得到沿用。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use adapters_linux::storage::Folder;
use box_runtime::androidauto::Forged;
use box_runtime::carplay::amend;
use box_runtime::console::Change;
use box_runtime::journal::{lines, Seen};
use castlink_box::config::{AndroidAuto, CarProtocol, Common, Phone, HOST, PACKAGE};
use castlink_box::{serve, Config, AWAITING_PHONE, CALLING, DIALLING_PHONE, HOSTING};

fn config(data: &Path, identity: &Path) -> Config {
    let common = Common {
        name: "前排的屏".to_string(),
        data: data.to_path_buf(),
        car_protocol: CarProtocol::CarLife,
        // 该地址上没有车机：数据报无人接收。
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
    let android = AndroidAuto {
        identity: identity.to_path_buf(),
        phone: None,
        parked: false,
    };
    Config {
        phone: Phone::AndroidAuto(android),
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

/// 转接盒在一条新建立的连接上首先送出的字节：一帧之中是协议的版本 1.6。
const VERSION: [u8; 10] = [0, 3, 0, 6, 0, 1, 0, 1, 0, 6];

/// 在另一个线程上充当手机：连接转接盒等待手机的端口，返回连接上首先到达的字节。
/// 转接盒开始运行之前无法连接，因此每隔一段时间重试；始终无法连接时没有结果。
fn joining() -> thread::JoinHandle<Option<Vec<u8>>> {
    thread::spawn(|| {
        for _ in 0..40 {
            let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, 5288)) else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            let mut bytes = [0; VERSION.len()];
            stream.read_exact(&mut bytes).expect("可以读取");
            return Some(bytes.to_vec());
        }
        None
    })
}

/// 在另一个线程上充当等待车机连接的手机：在 `listener` 上接受一条连接，返回其上首先到达的字节。
/// 两秒之内没有连接时没有结果。
fn awaiting(listener: TcpListener) -> thread::JoinHandle<Option<Vec<u8>>> {
    listener.set_nonblocking(true).expect("可以设定");
    thread::spawn(move || {
        for _ in 0..100 {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            stream.set_nonblocking(false).expect("可以设定");
            let mut bytes = [0; VERSION.len()];
            stream.read_exact(&mut bytes).expect("可以读取");
            return Some(bytes.to_vec());
        }
        None
    })
}

#[test]
fn the_box_shows_the_identity_from_its_directory_and_waits_for_the_phone_or_dials_it() {
    let (data, identity) = (fresh("androidauto-data"), fresh("androidauto-identity"));
    let waiting = config(&data, &identity);

    // 目录中没有证书与私钥：不运行，说明无法读取的是哪一份。
    let error = told(&waiting).expect_err("身份无法读取");
    let missing = identity.join("certificate.pem");
    let opening = format!("无法读取 {}：", missing.display());
    assert!(error.to_string().starts_with(&opening), "{error}");

    // 目录中是一份现生成的身份：转接盒在协议规定的端口上等待手机，连接建立之后随即报告协议的版本。
    let forged = Forged::new([5; 32], 1024, "box").expect("生成身份");
    let (certificate, key) = forged.pem();
    std::fs::write(&missing, certificate).expect("可以写入");
    std::fs::write(identity.join("key.pem"), key).expect("可以写入");
    let phone = joining();
    let said = told(&waiting).expect("可以运行");
    let hosting = format!("{HOSTING}{}", identity.display());
    assert_eq!(
        said[..4],
        [
            hosting.clone(),
            format!("{AWAITING_PHONE}5288"),
            format!("{CALLING}127.0.0.1"),
            "状态：等待车机与手机".to_string(),
        ]
    );
    assert_eq!(phone.join().expect("线程正常结束"), Some(VERSION.to_vec()));
    // 版本得不到答复的连接不引出任何一行。
    assert_eq!(said.len(), 4, "{said:?}");

    // 配置给出了手机的地址：转接盒主动连接，不再监听。
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以监听");
    let at: SocketAddr = listener.local_addr().expect("有地址");
    let phone = awaiting(listener);
    let dialling = Config {
        phone: Phone::AndroidAuto(AndroidAuto {
            identity: identity.clone(),
            phone: Some(at),
            parked: true,
        }),
        ..waiting.clone()
    };
    let said = told(&dialling).expect("可以运行");
    assert_eq!(
        said[..2],
        [hosting.clone(), format!("{DIALLING_PHONE}{at}")]
    );
    assert_eq!(phone.join().expect("线程正常结束"), Some(VERSION.to_vec()));
    let refused = TcpStream::connect((Ipv4Addr::LOCALHOST, 5288));
    assert!(refused.is_err(), "主动连接手机时不应当监听");

    // 使用者在配置页上更改过名称：启动时说明，并以更改的为准。
    let renamed = Change::Name("后排的屏".to_string());
    amend(&mut Folder::new(&data), &renamed).expect("可以保存");
    let said = told(&waiting).expect("可以运行");
    assert_eq!(
        said[..2],
        ["使用者更改过的设定：名称「后排的屏」".to_string(), hosting]
    );
}
