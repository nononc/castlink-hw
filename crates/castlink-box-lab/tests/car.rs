//! 经本机回环地址上的真实套接字：虚拟亿连车机被邀请、收到回放的码流；公布它的服务时，解析程序可以问到。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::net::{Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use castlink_box_lab::{run, service, HOST, INSTANCE};
use link_mdns::message::{kind, Data, Message, Question};
use link_mdns::name::Name;

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 以给定的各个词运行工具的全部过程，给出退出码、写入标准输出的各行与写入错误输出的内容。
fn tool(words: &[&str]) -> (u8, Vec<String>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let words = words.iter().map(|word| word.to_string());
    let code = run(words, &mut out, &mut err);
    let out = String::from_utf8(out).expect("是文字");
    let lines = out.lines().map(str::to_string).collect();
    (code, lines, String::from_utf8(err).expect("是文字"))
}

/// 充当普通的 DNS 解析程序：自一个临时端口向本机的多播 DNS 端口询问车机的服务有哪些实例，
/// 每 200 毫秒询问一次，直到得到应答。
fn resolved() -> Message {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
    let timeout = Some(Duration::from_millis(200));
    socket.set_read_timeout(timeout).expect("可以设定时限");
    let asked = Message {
        id: 0x4242,
        questions: vec![Question {
            name: Name::parse("_EasyConn._tcp.local").expect("可以写成域名"),
            kind: kind::PTR,
            unicast: false,
        }],
        ..Message::default()
    };
    let mut buffer = [0u8; 1500];
    for _ in 0..40 {
        let sent = socket.send_to(&asked.encode(), (Ipv4Addr::LOCALHOST, 5353));
        sent.expect("可以发出");
        if let Ok((len, _)) = socket.recv_from(&mut buffer) {
            return Message::parse(&buffer[..len]).expect("应答可以读取");
        }
    }
    panic!("车机的服务在时限内没有应答");
}

#[test]
fn the_virtual_car_takes_a_replayed_stream_and_can_announce_itself() {
    let clip = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("car.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    let clip = clip.to_str().expect("路径是文字").to_string();

    // 虚拟车机运行 6 秒；其间回放的码流投给它。
    let driving = thread::spawn(|| tool(&["car", "--box", "127.0.0.1", "--seconds", "6"]));
    let playing = [
        "play",
        "--car",
        "127.0.0.1",
        "--clip",
        &clip,
        "--size",
        "1904x672",
        "--fps",
        "25",
        "--seconds",
        "4",
    ];
    let (played, _, play_err) = tool(&playing);
    let (code, told, err) = driving.join().expect("虚拟车机正常结束");

    assert_eq!((played, play_err.as_str()), (0, ""));
    // 车机收到了画面：以 0 退出。它写出一次投屏的开始，画面不逐帧写出。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert!(
        told.iter().any(|line| line.starts_with("Began")),
        "{told:?}"
    );
    assert!(told.len() < 20, "画面不应当逐帧写出：{} 行", told.len());

    // 没有被邀请的车机没有画面可收：以 1 退出。
    let (idle, _, _) = tool(&["car", "--box", "127.0.0.1", "--seconds", "1"]);
    assert_eq!(idle, 1);

    // 公布所用的地址同时指定多播所经的接口：该地址不属于本机时，多播组无法加入。
    let astray = ["car", "--box", "127.0.0.1", "--seconds", "1"];
    let astray = [&astray[..], &["--announce", "192.0.2.77"]].concat();
    let stopped = std::panic::catch_unwind(|| tool(&astray)).expect_err("应当无法运行");
    let reason = stopped.downcast_ref::<String>().expect("原因是文字");
    assert!(
        reason.starts_with("无法在端口 5353 上加入多播组"),
        "{reason}"
    );

    // 公布服务：多播经给出的地址所在的接口收发。指定接口的选项在模拟的目标平台上不可用，该部分只在本机运行。
    if cfg!(native) {
        let announcing = ["car", "--box", "127.0.0.1", "--seconds", "3"];
        let announcing = [&announcing[..], &["--announce", "127.0.0.1"]].concat();
        let driving = thread::spawn(move || tool(&announcing));
        let answer = resolved();
        driving.join().expect("虚拟车机正常结束");

        let offered = service();
        let instance = format!("{INSTANCE}.{}.local", offered.kind);
        let instance = Name::parse(&instance).expect("可以写成域名");
        let [pointer] = answer.answers.as_slice() else {
            panic!("应当恰好有一条应答：{answer:?}");
        };
        assert_eq!(pointer.data, Data::Ptr(instance));
        let [srv, txt, address] = answer.additionals.as_slice() else {
            panic!("应当附带三条记录：{answer:?}");
        };
        let host = Name::parse(&format!("{HOST}.local")).expect("可以写成域名");
        let located = Data::Srv {
            priority: 0,
            weight: 0,
            port: offered.port,
            target: host,
        };
        assert_eq!(srv.data, located);
        assert_eq!(txt.data, Data::Txt(vec![b"port=10930".to_vec()]));
        assert_eq!(address.data, Data::A(Ipv4Addr::LOCALHOST));
    }
}
