//! 经本机回环地址上的真实套接字：回放的码流投到虚拟亿连车机上。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use adapters_linux::Reactor;
use box_model::peer::CarEvent;
use box_model::video::Size;
use box_runtime::driver::Driver;
use box_types::Stack;
use castlink_box_lab::run;
use proto_easyconn::head_unit::{Car, Interpreter, Manner};

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 车机的屏区为 1908×672 时亿连采用的码流尺寸。
const SIZE: Size = Size {
    width: 1904,
    height: 672,
};
const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 在另一个线程上经真实的套接字运行虚拟亿连车机，直到 `stop` 被置位；返回它看到的事件。
fn car(stop: Arc<AtomicBool>) -> thread::JoinHandle<Vec<CarEvent>> {
    thread::spawn(move || {
        let reactor = Reactor::new().expect("可以创建反应器");
        let streams = reactor.streams().expect("可以创建端口");
        let manner = Manner::default();
        let machine = Stack::new(Car::new(HERE, manner.clone()), Interpreter::new(&manner));
        let mut driver = Driver::new(machine, streams, reactor);
        let mut seen = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let soon = driver.now() + Duration::from_millis(50);
            driver.turn_until(soon);
            seen.extend(driver.take_events());
        }
        seen
    })
}

#[test]
fn a_replayed_stream_reaches_the_virtual_car_over_real_sockets() {
    let stop = Arc::new(AtomicBool::new(false));
    let car = car(Arc::clone(&stop));
    let clip = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("loopback.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    let clip = clip.to_str().expect("路径是文字");
    let words = |seconds: &'static str| {
        [
            "play",
            "--car",
            "127.0.0.1",
            "--clip",
            clip,
            "--size",
            "1904x672",
            "--fps",
            "25",
            "--seconds",
            seconds,
            "--package",
            "org.example.box",
        ]
        .map(str::to_owned)
        .into_iter()
    };

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(words("4"), &mut out, &mut err);
    stop.store(true, Ordering::Relaxed);
    let seen = car.join().expect("虚拟车机正常结束");

    assert_eq!(
        (code, err.as_slice()),
        (0, &b""[..]),
        "有画面送给车机时以 0 退出"
    );
    let out = String::from_utf8(out).expect("是文字");
    let told: Vec<&str> = out.lines().collect();
    // 状态自等待车机起，至车机被邀请并接入之后开始一次投屏为止；画面是码流的尺寸。其间未曾下达开始的命令。
    let starts: Vec<usize> = (0..told.len())
        .filter(|index| told[*index].starts_with("投屏开始："))
        .collect();
    let [started] = starts.as_slice() else {
        panic!("应当恰好开始一次投屏：{told:?}");
    };
    assert!(
        told[*started].starts_with("投屏开始：画面 1904×672，每秒 25 帧，H.264；"),
        "{}",
        told[*started]
    );
    let states: Vec<&str> = told
        .iter()
        .copied()
        .filter(|line| line.starts_with("状态："))
        .collect();
    assert_eq!(
        states,
        [
            "状态：等待车机与手机",
            "状态：等待车机",
            "状态：车机与手机均已到齐",
            "状态：已开始投屏，等待画面",
            "状态：正在投屏"
        ]
    );
    assert_eq!(told.last(), Some(&"状态：正在投屏"));
    assert_eq!(told[started - 1], "状态：车机与手机均已到齐");
    // 对车机的了解随它的报告逐步增加：握手中的报告先到，视频配置后到；每一行只给出一次。
    // 两者之间的一行只在二者未于同一轮中到达时出现：经真实的套接字运行时，二者可能一并到达。
    let position = |wanted: &str| told.iter().position(|line| *line == wanted);
    let identifiers = "标识（不写出取值）：编号已报告，蓝牙地址未报告，配对码未报告";
    let concluded = "结论：码流 1904×672，每秒至多 30 帧，触控有，麦克风有，9 秒没有数据时判定掉线";
    let requested = position("车机请求的屏区：1908×672");
    assert!(position(identifiers).is_some());
    assert!(position(identifiers) < requested);
    if let Some(unconfigured) = position("车机尚未给出视频配置") {
        assert!(position(identifiers) < Some(unconfigured));
        assert!(Some(unconfigured) < requested);
    }
    assert_eq!(position(concluded), Some(started - 2));
    for (index, line) in told.iter().enumerate() {
        assert_eq!(position(line), Some(index), "重复给出的一行：{line}");
    }
    assert!(!out.contains("HU-TEST"));
    // 画面之外：开头得知画面的大小；投屏的一方运行结束、连接随之关闭时，得知连接已断开。
    let (shown, rest): (Vec<_>, Vec<_>) = seen
        .iter()
        .partition(|event| matches!(event, CarEvent::Picture { .. }));
    assert_eq!(rest, [&CarEvent::Began { size: SIZE }, &CarEvent::Gone]);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    let pictures: Vec<(bool, &[u8])> = shown
        .into_iter()
        .map(|event| match event {
            CarEvent::Picture { keyframe, data } => (*keyframe, &data[..]),
            other => panic!("只应当有画面：{other:?}"),
        })
        .collect();
    assert!(
        pictures.len() >= 9,
        "三帧的码流应当循环多次：{}",
        pictures.len()
    );
    assert_eq!(
        pictures[0],
        (true, &stream(&[SPS, PPS, KEY])[..]),
        "第一帧是附带参数集的关键帧"
    );
    // 车机未及取走的帧由接收端按它的规则丢弃，因此只核对每一帧都是码流中的某一帧。
    let known = [
        stream(&[SPS, PPS, KEY]),
        stream(&[SECOND]),
        stream(&[THIRD]),
    ];
    for (index, (_, data)) in pictures.iter().enumerate() {
        assert!(
            known.iter().any(|frame| frame == data),
            "第 {index} 帧不是码流中的任何一帧"
        );
    }

    // 车机不在时：邀请无法送达，一直在等待车机，没有投屏，以 1 退出。
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(run(words("1"), &mut out, &mut err), 1);
    assert_eq!(
        (
            String::from_utf8(out).expect("是文字").as_str(),
            err.as_slice()
        ),
        ("状态：等待车机与手机\n状态：等待车机\n", &b""[..])
    );
}
