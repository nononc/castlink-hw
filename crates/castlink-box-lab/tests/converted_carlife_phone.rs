//! 经本机回环地址上的真实套接字：手机以 CarLife 接入、转接盒以亿连接出时，虚拟 CarLife 手机放映的码流与声音
//! 经转接盒送达虚拟亿连车机，车机上的触控送达手机，运行日志说明对手机的了解。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use adapters_linux::Reactor;
use box_model::audio::{Format, Lane};
use box_model::input::Phase;
use box_model::peer::{CarCommand, CarEvent};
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

/// 车机的屏区为 1908×672 时亿连采用的码流尺寸：转接盒把它作为显示区域的大小报告给手机。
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
/// 收到第一帧画面之后，它在屏幕的右下角按下并抬起一次。
fn car(stop: Arc<AtomicBool>) -> thread::JoinHandle<Vec<CarEvent>> {
    thread::spawn(move || {
        let reactor = Reactor::new().expect("可以创建反应器");
        let streams = reactor.streams().expect("可以创建端口");
        let manner = Manner::default();
        let machine = Stack::new(Car::new(HERE, manner.clone()), Interpreter::new(&manner));
        let mut driver = Driver::new(machine, streams, reactor);
        let mut seen: Vec<CarEvent> = Vec::new();
        let mut tapped = false;
        while !stop.load(Ordering::Relaxed) {
            let soon = driver.now() + Duration::from_millis(50);
            driver.turn_until(soon);
            seen.extend(driver.take_events());
            let shown = |event: &CarEvent| matches!(event, CarEvent::Picture { .. });
            if !tapped && seen.iter().any(shown) {
                tapped = true;
                for phase in [Phase::Began, Phase::Ended] {
                    driver.command(CarCommand::Tap {
                        pointer: 0,
                        phase,
                        x: SIZE.width - 1,
                        y: SIZE.height - 1,
                    });
                }
            }
        }
        seen
    })
}

/// 以给定的各个词运行工具，返回退出码、写出的各行与写入错误输出的内容。
fn tool(words: &[&str]) -> (u8, Vec<String>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        words.iter().map(|word| word.to_string()),
        &mut out,
        &mut err,
    );
    let out = String::from_utf8(out).expect("是文字");
    let lines = out.lines().map(str::to_owned).collect();
    (code, lines, String::from_utf8(err).expect("是文字"))
}

/// 供用例使用的临时目录之下名为 `name` 的目录：上一次运行留下的内容不沿用。
fn fresh(name: &str) -> &'static str {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("可以建立目录");
    // 路径交给另一个线程使用，须在整个进程期间有效。
    directory.to_str().expect("路径是文字").to_owned().leak()
}

#[test]
fn a_clip_and_a_tone_from_a_carlife_phone_reach_an_easyconn_car_through_the_box() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = scratch.join("converted-carlife-phone.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    let clip: &'static str = clip.to_str().expect("路径是文字").to_owned().leak();
    let data = fresh("converted-carlife-phone-data");

    let stop = Arc::new(AtomicBool::new(false));
    let car = car(Arc::clone(&stop));
    let showing = thread::spawn(move || {
        let words = ["phone", "--protocol", "carlife", "--box", "127.0.0.1"];
        let clip = ["--clip", clip, "--size", "1904x672", "--fps", "25"];
        tool(&[&words[..], &clip, &["--seconds", "8"]].concat())
    });
    let words = ["convert", "--phone", "carlife", "--car", "127.0.0.1"];
    let rest = ["--data", data, "--seconds", "8", "--browser", "off"];
    let (code, told, err) = tool(&[&words[..], &rest].concat());
    let (phone_code, observed, phone_err) = showing.join().expect("虚拟手机正常结束");
    stop.store(true, Ordering::Relaxed);
    let seen = car.join().expect("虚拟车机正常结束");

    // 转接盒：说明它在哪个数据报端口上等待手机、要求手机加密内容；手机接入之后，对它的了解各说明一行；
    // 手机与车机到齐之后开始一次投屏。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert_eq!(
        told[0],
        "手机一侧的协议是 CarLife：等待手机发来数据报，端口 7999；要求手机加密内容"
    );
    let once = |line: &str| {
        let same = told.iter().filter(|told| told.as_str() == line);
        assert_eq!(same.count(), 1, "{line}：{told:?}");
    };
    once(
        "手机的设备信息：系统 Android 14，品牌 Example，制造商 Example，\
         型号 CastLink 联调的虚拟手机，投屏应用的版本 1.0",
    );
    once("与手机之间的内容加密已生效");
    once("手机输出的画面：1904×672");
    once("车机请求的屏区：1908×672");
    let started = "投屏开始：画面 1904×672，每秒 30 帧，H.264；";
    let starts = told.iter().filter(|line| line.starts_with(started));
    assert_eq!(starts.count(), 1, "{told:?}");
    once("第一帧画面已交给车机");

    // 手机：转接盒给出的画面即车机要求的码流尺寸；车机右下角的一次按下与抬起送达手机。
    assert_eq!((phone_code, phone_err.as_str()), (0, ""), "{observed:?}");
    let planned = "Planned { size: Size { width: 1904, height: 672 }, frame_rate: 30 }";
    assert!(observed.contains(&planned.to_string()), "{observed:?}");
    let touches: Vec<&String> = observed
        .iter()
        .filter(|line| line.starts_with("Touched"))
        .collect();
    assert_eq!(
        touches,
        [
            "Touched { pointer: 0, phase: Began, x: 65535, y: 65535 }",
            "Touched { pointer: 0, phase: Ended, x: 65535, y: 65535 }",
        ]
    );

    // 车机：得知画面的大小，收到的第一帧是附带参数集的关键帧，此后各帧均是码流中的某一帧。
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    let pictures: Vec<&[u8]> = seen
        .iter()
        .filter_map(|event| match event {
            CarEvent::Picture { data, .. } => Some(&data[..]),
            _ => None,
        })
        .collect();
    assert!(pictures.len() >= 25, "只有 {} 帧", pictures.len());
    let known = [
        stream(&[SPS, PPS, KEY]),
        stream(&[SECOND]),
        stream(&[THIRD]),
    ];
    assert_eq!(pictures[0], known[0]);
    for (index, data) in pictures.iter().enumerate() {
        assert!(
            known.iter().any(|frame| frame == data),
            "第 {index} 帧不是码流中的任何一帧"
        );
    }
    // 声音：媒体一路以 48 千赫、双声道开始出声，到达的采样中有手机的音调（不全是垫入的静音）。
    let started = CarEvent::SoundStarted {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    };
    assert!(seen.contains(&started), "车机没有开始出声");
    let heard: Vec<u8> = seen
        .iter()
        .filter_map(|event| match event {
            CarEvent::Sound {
                lane: Lane::Media,
                data,
            } => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert!(heard.len() >= 48_000 * 4, "只有 {} 个字节", heard.len());
    let samples = heard.as_chunks::<2>().0.iter();
    let levels = samples.map(|sample| i16::from_le_bytes(*sample));
    assert_eq!(
        (levels.clone().min(), levels.max()),
        (Some(-7_200), Some(7_200)),
        "音调的谷与峰"
    );
}
