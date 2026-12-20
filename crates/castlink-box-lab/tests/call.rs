//! 经本机回环地址上的真实套接字：一次通话期间，虚拟 iPhone 以 Opus 送出的对方的声音经转接盒到达虚拟亿连车机，
//! 车机麦克风的声音经转接盒编码为 Opus 到达手机；运行日志依次说明该路声音的打开、到达与麦克风声音的送回。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use box_conformance::tone::mostly_tone;
use box_model::audio::{Format, Lane};
use box_model::peer::{CarEvent, PhoneEvent};
use castlink_box_lab::{car, phone, role, run, Role};

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];

/// 通话一路的格式：虚拟亿连车机的通话与麦克风均为 16 千赫、单声道。
const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
/// 一秒的声音的字节数。
const SECOND_OF_SPEECH: usize = 32_000;

/// 时长 `ran` 之内按实际的速率送出的声音至多有多少字节，另计十分之一秒的余量。
///
/// 时长须是实际经过的，而不是要求各方运行的：机器繁忙时各方实际运行得更久。
fn at_most(ran: Duration) -> usize {
    (ran.as_millis() as usize + 100) * SECOND_OF_SPEECH / 1000
}

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 由命令行的各个词得出的一次运行的用途及其参数。
fn parsed(words: &[&str]) -> Role {
    match role(words.iter().map(|word| word.to_string())) {
        Ok(role) => role,
        Err(reason) => panic!("参数应当可用：{reason}"),
    }
}

/// 一段声音略去开头为零的各个采样之后的部分：起播时垫入的静音不是对端送出的声音。
fn sounding(sound: &[u8]) -> &[u8] {
    let (samples, _) = sound.as_chunks::<2>();
    let silent = samples.iter().take_while(|sample| **sample == [0, 0]);
    &sound[2 * silent.count()..]
}

#[test]
fn on_a_call_the_voices_pass_both_ways_through_the_box_and_the_run_log_tells_each_step() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = scratch.join("call.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND])).expect("可以写入临时目录");
    let clip = clip.to_str().expect("路径是文字").to_owned();
    let data = scratch.join("call-data");
    // 上一次运行留下的内容不沿用。
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");
    let kept = data.to_str().expect("路径是文字").to_owned();

    // 虚拟车机：转接盒请求麦克风的声音期间送出正弦波。它观察到的每一件事留待核对。
    let driving = thread::spawn(|| {
        let Role::Car(options) = parsed(&["car", "--box", "127.0.0.1", "--seconds", "8"]) else {
            panic!("应当是车机");
        };
        let (mut seen, began) = (Vec::new(), Instant::now());
        car(options, |event| seen.push(event.clone())).expect("虚拟车机可以运行");
        (seen, began.elapsed())
    });
    // 虚拟手机：放映的同时进行一次通话，以通话的用途送出对方的声音，并使用车机的麦克风。
    // 它稍晚开始：转接盒其时已在监听。
    let calling = thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        let words = [
            "phone",
            "--box",
            "127.0.0.1",
            "--clip",
            &clip,
            "--size",
            "1904x672",
            "--fps",
            "25",
            "--seconds",
            "6",
            "--sound",
            "call",
        ];
        let Role::Phone(options) = parsed(&words) else {
            panic!("应当是手机");
        };
        let (mut seen, began) = (Vec::new(), Instant::now());
        phone(options, |event| seen.push(event.clone())).expect("虚拟手机可以运行");
        (seen, began.elapsed())
    });
    let words = [
        "convert",
        "--car",
        "127.0.0.1",
        "--data",
        &kept,
        "--seconds",
        "7",
        "--package",
        "org.example.box",
        "--browser",
        "off",
    ];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        words.iter().map(|word| word.to_string()),
        &mut out,
        &mut err,
    );
    let (observed, phone_ran) = calling.join().expect("虚拟手机正常结束");
    let (seen, car_ran) = driving.join().expect("虚拟车机正常结束");
    let out = String::from_utf8(out).expect("是文字");
    let told: Vec<&str> = out.lines().collect();

    // 转接盒：投屏开始之后，通话一路的打开、对方声音的到达、麦克风声音的送回各说明一次。
    assert_eq!((code, err.as_slice()), (0, &b""[..]), "{told:?}");
    let opened = "手机打开声音：通话（流 100），Opus 16000 Hz 单声道，解码为 16000 Hz 单声道；\
                  麦克风 16000 Hz 单声道，编码之后送回";
    let arrived = "手机的声音开始到达并交给车机：通话（流 100）";
    let returned = "车机麦克风的声音开始送回手机：通话（流 100）";
    for line in [opened, arrived, returned] {
        let same = told.iter().filter(|told| **told == line);
        assert_eq!(same.count(), 1, "{line}：{told:?}");
    }
    let at = |wanted: &str| told.iter().position(|line| line.starts_with(wanted));
    assert!(at("投屏开始：") < at(opened), "{told:?}");
    assert!(
        at(opened) < at(arrived) && at(opened) < at(returned),
        "{told:?}"
    );

    // 车机：被要求打开麦克风；通话的声音按通话一路的格式开始出声（亿连的车机在播放音乐的通道上播放它），
    // 到达的是手机送出的正弦波。
    assert!(seen.contains(&CarEvent::Listening(true)), "{seen:?}");
    let started = CarEvent::SoundStarted {
        lane: Lane::Media,
        format: SPEECH,
    };
    assert!(seen.contains(&started), "车机没有开始出声");
    let far: Vec<u8> = seen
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
    let far = sounding(&far);
    // 各段按实际的速率送出：不多于车机运行的时长所能容纳的；其中是正弦波的部分不少于半秒。
    assert!(far.len() <= at_most(car_ran), "共 {} 个字节", far.len());
    assert!(mostly_tone(far, SPEECH.sample_rate, SPEECH.channels));

    // 手机：转接盒给出了画面；收到的麦克风的声音是车机送出的正弦波。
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
    assert!(near.len() <= at_most(phone_ran), "共 {} 个字节", near.len());
    assert!(mostly_tone(&near, SPEECH.sample_rate, SPEECH.channels));
}
