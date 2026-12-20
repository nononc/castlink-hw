//! 经本机回环地址上的真实套接字：转接盒以 CarLife 接出时，虚拟 CarLife 车机由转接盒发出的数据报找到转接盒，
//! 虚拟 iPhone 放映的码流与声音经转接盒送达车机，车机上的触控送达手机，运行日志说明车机报告的内容；
//! 一次通话期间，联调工具的虚拟 CarLife 车机送出的麦克风的声音经转接盒编码为 Opus 到达手机。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use adapters_linux::Reactor;
use box_conformance::tone::mostly_tone;
use box_model::audio::{Format, Lane};
use box_model::input::Phase;
use box_model::peer::{CarCommand, CarEvent, PhoneEvent};
use box_model::video::Size;
use box_runtime::driver::Driver;
use castlink_box_lab::{phone, role, run, Role};
use proto_carlife::head_unit::{Awaiting, Manner};

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 虚拟车机的显示区域的大小，也是画面的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

/// 麦克风的声音按 16 千赫、单声道、16 位计，一秒的字节数。
const SECOND_OF_SPEECH: usize = 32_000;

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

#[test]
fn a_clip_and_a_tone_from_a_phone_reach_a_carlife_car_through_the_box_and_a_touch_comes_back() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = scratch.join("converted-carlife.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    // 路径交给另一个线程上的虚拟手机使用，须在整个进程期间有效。
    let clip: &'static str = clip.to_str().expect("路径是文字").to_owned().leak();
    let data = scratch.join("converted-carlife-data");
    // 上一次运行留下的内容不沿用。
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");
    let kept: &'static str = data.to_str().expect("路径是文字").to_owned().leak();
    let calling = move |seconds: &'static str| {
        [
            "phone",
            "--box",
            "127.0.0.1",
            "--clip",
            clip,
            "--size",
            "1280x720",
            "--fps",
            "25",
            "--seconds",
            seconds,
        ]
    };
    let converting = move |seconds: &'static str| {
        let words = ["convert", "--protocol", "carlife", "--car", "127.0.0.1"];
        tool(&[&words[..], &["--data", kept, "--seconds", seconds]].concat())
    };

    let stop = Arc::new(AtomicBool::new(false));
    let car = car(Arc::clone(&stop));
    let showing = thread::spawn(move || tool(&calling("8")));
    let (code, told, err) = converting("8");
    let (phone_code, observed, phone_err) = showing.join().expect("虚拟手机正常结束");
    stop.store(true, Ordering::Relaxed);
    let seen = car.join().expect("虚拟车机正常结束");

    // 转接盒：向车机的地址发出数据报；车机接入之后，它报告的内容与由此得出的结论各说明一行；
    // 手机与车机到齐之后开始一次投屏。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert_eq!(
        told[..4],
        [
            "配件的身份：新生成并已保存",
            "已配对的手机：0 部",
            "浏览器接收端：端口 8080",
            "车机一侧的协议是 CarLife：向车机发出数据报，车机的地址 127.0.0.1",
        ]
    );
    let once = |line: &str| {
        let same = told.iter().filter(|told| told.as_str() == line);
        assert_eq!(same.count(), 1, "{line}：{told:?}");
    };
    once("车机：协议的版本 1.0");
    once("车机的设备信息：系统 Android 未报告，品牌 未报告，制造商 Example，型号 Head Unit");
    once("车机的功能表：麦克风 0，声音的传送方式 0，媒体声音的采样率 0，内容加密 不要求");
    once("车机的显示区域：1280×720，没有要求帧率");
    once(
        "结论：画面可选 1280×720、800×450、1920×1080、800×480，每秒至多 30 帧，\
         参数集只随第一个关键帧给出，声音经本连接播放，麦克风有，内容不加密",
    );
    let started = "投屏开始：画面 1280×720，每秒 30 帧，H.264；";
    let starts = told.iter().filter(|line| line.starts_with(started));
    assert_eq!(starts.count(), 1, "{told:?}");
    // 手机在主声音流上以媒体的用途打开的一路声音，在投屏开始之后说明一次；该路上的声音开始到达并交给
    // 车机，其后说明一次。
    let opened = "手机打开声音：媒体（流 100），未压缩 48000 Hz 双声道";
    let arrived = "手机的声音开始到达并交给车机：媒体（流 100）";
    once(opened);
    once(arrived);
    let at = |wanted: &str| told.iter().position(|line| line.starts_with(wanted));
    assert!(
        at(started) < at(opened) && at(opened) < at(arrived),
        "{told:?}"
    );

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

    // 一次通话，车机是联调工具的虚拟 CarLife 车机：它同样由数据报找到转接盒；转接盒请求麦克风的声音期间，
    // 它送出正弦波。虚拟手机放映的同时以通话的用途送出对方的声音，并使用车机的麦克风。
    let driving = thread::spawn(|| tool(&["car", "--protocol", "carlife", "--seconds", "7"]));
    let calling = thread::spawn(move || {
        let words = [&calling("6")[..], &["--sound", "call"]].concat();
        let Ok(Role::Phone(options)) = role(words.iter().map(|word| word.to_string())) else {
            panic!("应当得出虚拟手机的参数");
        };
        let (mut seen, began) = (Vec::new(), Instant::now());
        phone(options, |event| seen.push(event.clone())).expect("虚拟手机可以运行");
        (seen, began.elapsed())
    });
    let (code, told, err) = converting("6");
    let (observed, phone_ran) = calling.join().expect("虚拟手机正常结束");
    let (driven, witnessed, car_err) = driving.join().expect("虚拟车机正常结束");

    // 转接盒：沿用保存的身份；通话一路的打开、对方声音的到达、麦克风声音的送回各说明一次。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert_eq!(told[0], "配件的身份：沿用已保存的一份");
    let once = |line: &str| {
        let same = told.iter().filter(|told| told.as_str() == line);
        assert_eq!(same.count(), 1, "{line}：{told:?}");
    };
    once(
        "手机打开声音：通话（流 100），Opus 16000 Hz 单声道，解码为 16000 Hz 单声道；\
         麦克风 16000 Hz 单声道，编码之后送回",
    );
    once("手机的声音开始到达并交给车机：通话（流 100）");
    once("车机麦克风的声音开始送回手机：通话（流 100）");

    // 车机：收到了画面，以 0 退出。它写出投屏的开始、麦克风的开关与通话的声音在语音通道上开始出声；
    // 画面与声音不逐一写出。
    assert_eq!((driven, car_err.as_str()), (0, ""), "{witnessed:?}");
    assert_eq!(
        witnessed.first().map(String::as_str),
        Some("Began { size: Size { width: 1280, height: 720 } }")
    );
    let voiced = "SoundStarted { lane: Voice, format: Format { sample_rate: 16000, channels: 1 } }";
    for line in ["Listening(true)", voiced] {
        assert!(witnessed.iter().any(|said| said == line), "{witnessed:?}");
    }
    assert!(
        witnessed.len() < 20,
        "画面与声音不应当逐一写出：{} 行",
        witnessed.len()
    );

    // 手机：转接盒给出了画面；收到的麦克风的声音是车机送出的正弦波，其中是正弦波的部分不少于半秒。
    // 各段按实际的速率送出：不多于手机实际运行的时长所能容纳的，另计十分之一秒的余量。机器繁忙时
    // 手机实际运行得比要求的更久，因此以实际经过的时长为准。
    let planned = |event: &PhoneEvent| matches!(event, PhoneEvent::Planned { .. });
    assert!(observed.iter().any(planned), "{observed:?}");
    let near: Vec<u8> = observed
        .iter()
        .filter_map(|event| match event {
            PhoneEvent::Voice(data) => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let most = (phone_ran.as_millis() as usize + 100) * SECOND_OF_SPEECH / 1000;
    assert!(near.len() <= most, "共 {} 个字节", near.len());
    assert!(mostly_tone(&near, 16_000, 1));

    // 没有转接盒发出数据报时，车机无从得知转接盒的地址，没有画面可收：以 1 退出。
    let (idle, witnessed, _) = tool(&["car", "--protocol", "carlife", "--seconds", "1"]);
    assert_eq!((idle, witnessed.len()), (1, 0));
}
