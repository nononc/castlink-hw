//! 经本机回环地址上的真实套接字：手机以 Android Auto 接入、转接盒以 CarLife 接出时，现生成的身份写入一个目录，
//! 转接盒握手时出示其中的证书；虚拟的 Android 手机放映的码流与声音经转接盒送达虚拟 CarLife 车机，
//! 车机上的触控送达手机，运行日志说明对手机的了解。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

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
use castlink_box_lab::run;
use proto_carlife::head_unit::{Awaiting, Manner};

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 虚拟车机的显示区域的大小，也是画面的大小：协议规定的几种大小之一。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 在另一个线程上经真实的套接字运行虚拟 CarLife 车机，直到 `stop` 被置位；返回它看到的事件。
/// 它在数据报端口上等待，收到数据报之后连接发出它的地址。收到第一帧画面之后，它在屏幕的右下角按下并抬起一次。
fn car(stop: Arc<AtomicBool>) -> thread::JoinHandle<Vec<CarEvent>> {
    thread::spawn(move || {
        let reactor = Reactor::new().expect("可以创建反应器");
        let ports = (
            reactor.streams().expect("可以创建端口"),
            reactor.datagrams(),
        );
        let mut driver = Driver::new(Awaiting::new(Manner::default()), ports, reactor);
        driver.command(CarCommand::Arrive);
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
fn a_clip_and_a_tone_from_an_android_phone_reach_a_carlife_car_through_the_box() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = scratch.join("converted-androidauto.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    let clip: &'static str = clip.to_str().expect("路径是文字").to_owned().leak();
    let data = fresh("converted-androidauto-data");
    let identity = fresh("converted-androidauto-identity");

    // 握手所出示的身份现生成，写入一个目录：证书与私钥各一份。
    let (code, written, err) = tool(&["identity", "--out", identity]);
    assert_eq!((code, err.as_str()), (0, ""));
    let expected = ["certificate.pem", "key.pem"].map(|name| format!("已写出 {identity}/{name}"));
    assert_eq!(written, expected);
    // 写出的两份文件可以作为握手所出示的身份读入。
    let read = box_runtime::androidauto::identity(std::path::Path::new(identity));
    assert!(read.is_ok(), "写出的身份应当可以读入");
    // 目录不存在时无从写出。
    let (code, written, err) = tool(&["identity", "--out", "/nonexistent/castlink"]);
    assert_eq!((code, written.len()), (2, 0));
    assert!(err.starts_with("无法运行："), "{err}");

    let stop = Arc::new(AtomicBool::new(false));
    let car = car(Arc::clone(&stop));
    let showing = thread::spawn(move || {
        let words = ["phone", "--protocol", "androidauto", "--box", "127.0.0.1"];
        let clip = ["--clip", clip, "--size", "1280x720", "--fps", "25"];
        tool(&[&words[..], &clip, &["--seconds", "8"]].concat())
    });
    let words = ["convert", "--phone", "androidauto", "--identity", identity];
    let car_side = ["--protocol", "carlife", "--car", "127.0.0.1"];
    let rest = ["--data", data, "--seconds", "8", "--browser", "off"];
    let (code, told, err) = tool(&[&words[..], &car_side, &rest].concat());
    let (phone_code, observed, phone_err) = showing.join().expect("虚拟手机正常结束");
    stop.store(true, Ordering::Relaxed);
    let seen = car.join().expect("虚拟车机正常结束");

    // 转接盒：说明握手所用的身份取自何处、在哪个端口上等待手机；手机接入之后，对它的了解各说明一行；
    // 手机与车机到齐之后开始一次投屏。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert_eq!(
        told[..3],
        [
            format!("手机一侧的协议是 Android Auto：握手所用的证书与私钥取自 {identity}"),
            "在该端口上等待手机连接：5288".to_string(),
            "车机一侧的协议是 CarLife：向车机发出数据报，车机的地址 127.0.0.1".to_string(),
        ]
    );
    let once = |line: &str| {
        let same = told.iter().filter(|told| told.as_str() == line);
        assert_eq!(same.count(), 1, "{line}：{told:?}");
    };
    once("手机：协议的版本 1.6");
    once("与手机的握手完成：此后的内容以 ChaCha20-Poly1305 加密");
    once("手机的名称：CastLink 联调的虚拟手机");
    once("车机的显示区域：1280×720，没有要求帧率");
    let started = "投屏开始：画面 1280×720，每秒 30 帧，H.264；";
    let starts = told.iter().filter(|line| line.starts_with(started));
    assert_eq!(starts.count(), 1, "{told:?}");
    once("第一帧画面已交给车机");

    // 手机：转接盒给出的画面即车机的显示区域的大小；车机右下角的一次按下与抬起送达手机。
    assert_eq!((phone_code, phone_err.as_str()), (0, ""), "{observed:?}");
    let planned = "Planned { size: Size { width: 1280, height: 720 }, frame_rate: 30 }";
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
    // 声音：媒体一路以 48 千赫、双声道开始出声，到达的采样即手机的音调。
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
