//! 经本机回环地址上的真实套接字：虚拟 iPhone 放映的码流与声音经转接盒送达虚拟亿连车机，车机上的触控送达手机；
//! 配件的身份与已配对的手机保存在目录中，再次运行时沿用；转接盒在网络上公布的服务可以由普通的 DNS 解析程序查到。
//!
//! 各个端口由协议规定，同一台机器上同一时刻只能有一处使用，因此本文件只有一条用例。

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use adapters_linux::storage::Folder;
use adapters_linux::Reactor;
use box_model::audio::{Format, Lane};
use box_model::input::Phase;
use box_model::peer::{CarCommand, CarEvent};
use box_model::video::Size;
use box_ports::storage::load;
use box_runtime::carplay::{IDENTITY, PHONES};
use box_runtime::driver::Driver;
use box_types::Stack;
use castlink_box_lab::run;
use link_mdns::message::{kind, Data, Message, Question};
use link_mdns::name::Name;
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

/// CarPlay 的服务类型在多播 DNS 上的名称。
fn service() -> Name {
    Name::parse("_airplay._tcp.local").expect("可以写成域名")
}

/// 在另一个线程上充当普通的 DNS 解析程序：自一个临时端口向本机的多播 DNS 端口询问 CarPlay 的服务有哪些实例，
/// 返回收到的应答。转接盒开始运行之前的询问没有应答，因此每隔一段时间重新询问。
fn resolver() -> thread::JoinHandle<Message> {
    thread::spawn(|| {
        let socket = UdpSocket::bind((HERE, 0)).expect("可以绑定临时端口");
        let wait = Duration::from_millis(300);
        socket.set_read_timeout(Some(wait)).expect("可以设定时限");
        let asked = Message {
            id: 0x4242,
            questions: vec![Question {
                name: service(),
                kind: kind::PTR,
                unicast: false,
            }],
            ..Message::default()
        };
        for _ in 0..20 {
            socket
                .send_to(&asked.encode(), (HERE, 5353))
                .expect("可以发出");
            let mut buffer = [0; 2048];
            match socket.recv_from(&mut buffer) {
                Ok((length, _)) => return Message::parse(&buffer[..length]).expect("可以读取"),
                Err(_) => thread::sleep(wait),
            }
        }
        panic!("没有得到应答");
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

/// 目录中已配对的手机的数量。
fn paired(data: &Path) -> usize {
    let phones = load(&mut Folder::new(data), &PHONES).expect("可以读回");
    phones.expect("已保存").iter().count()
}

#[test]
fn a_clip_and_a_tone_from_a_phone_reach_the_car_through_the_box_and_a_touch_comes_back() {
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = scratch.join("converted.h264");
    std::fs::write(&clip, stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("可以写入临时目录");
    // 路径交给另一个线程上的虚拟手机使用，须在整个进程期间有效。
    let clip: &'static str = clip.to_str().expect("路径是文字").to_owned().leak();
    let data = scratch.join("converted-data");
    // 上一次运行留下的内容不沿用。
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir(&data).expect("可以建立目录");
    let kept = data.to_str().expect("路径是文字");

    let stop = Arc::new(AtomicBool::new(false));
    let car = car(Arc::clone(&stop));
    let calling = move |seconds: &'static str| {
        [
            "phone",
            "--box",
            "127.0.0.1",
            "--clip",
            clip,
            "--size",
            "1904x672",
            "--fps",
            "25",
            "--seconds",
            seconds,
        ]
    };
    let phone = thread::spawn(move || tool(&calling("8")));
    let resolver = resolver();
    let running = |seconds: &'static str, more: &[&str]| {
        let words = [
            "convert",
            "--car",
            "127.0.0.1",
            "--data",
            kept,
            "--seconds",
            seconds,
            "--package",
            "org.example.box",
        ];
        tool(&[&words[..], more].concat())
    };
    let converting = |seconds: &'static str| running(seconds, &[]);
    // 只有第一次运行在网络上公布服务。
    let (code, told, err) = running("8", &["--announce", "127.0.0.1"]);
    let (phone_code, observed, phone_err) = phone.join().expect("虚拟手机正常结束");
    let answer = resolver.join().expect("解析程序正常结束");
    stop.store(true, Ordering::Relaxed);
    let seen = car.join().expect("虚拟车机正常结束");

    // 转接盒：身份是新生成的，此前没有配对过的手机；手机与车机到齐之后开始一次投屏。
    assert_eq!((code, err.as_str()), (0, ""), "{told:?}");
    assert_eq!(
        told[..3],
        [
            "配件的身份：新生成并已保存",
            "已配对的手机：0 部",
            "在网络上公布：_airplay._tcp，地址 127.0.0.1，端口 7000",
        ]
    );
    // 联调时默认提供浏览器接收端；没有浏览器打开页面，投屏由车机接收。
    assert_eq!(told[3], "浏览器接收端：端口 8080");
    // 解析程序得到的应答：沿用它的编号，指向以转接盒的名称命名的实例，附带实例所在的主机与端口、
    // CarPlay 的各项附加说明与主机的地址。
    let instance = service()
        .under("CastLink 联调".as_bytes())
        .expect("可以写成域名");
    let host = Name::parse("castlink.local").expect("可以写成域名");
    assert_eq!(answer.id, 0x4242);
    let [pointer] = answer.answers.as_slice() else {
        panic!("应当恰好有一条应答：{answer:?}");
    };
    assert_eq!(pointer.data, Data::Ptr(instance.clone()));
    let [srv, txt, address] = answer.additionals.as_slice() else {
        panic!("应当附带三条记录：{answer:?}");
    };
    let located = Data::Srv {
        priority: 0,
        weight: 0,
        port: 7000,
        target: host.clone(),
    };
    assert_eq!((&srv.name, &srv.data), (&instance, &located));
    let Data::Txt(notes) = &txt.data else {
        panic!("应当是附加说明：{txt:?}");
    };
    let notes: Vec<&str> = notes
        .iter()
        .map(|note| std::str::from_utf8(note).expect("是文字"))
        .collect();
    assert_eq!(notes.len(), 8, "{notes:?}");
    assert!(notes.contains(&"deviceid=02:00:5E:10:00:01"), "{notes:?}");
    assert!(notes.contains(&"features=0x5653aee2,0x61"), "{notes:?}");
    // 长期公钥写作 64 个十六进制数字。
    let key = notes.iter().find_map(|note| note.strip_prefix("pk="));
    assert_eq!(key.map(str::len), Some(64), "{notes:?}");
    assert_eq!(
        (&address.name, &address.data),
        (&host, &Data::A(Ipv4Addr::LOCALHOST))
    );
    let started = "投屏开始：画面 1904×672，每秒 30 帧，H.264；";
    let starts = told.iter().filter(|line| line.starts_with(started));
    assert_eq!(starts.count(), 1, "{told:?}");
    assert!(told.contains(&"车机请求的屏区：1908×672".to_string()));
    // 手机在主声音流上以媒体的用途打开的一路声音，在投屏开始之后说明一次；该路上的声音开始到达并交给
    // 车机，其后说明一次。
    let opened = "手机打开声音：媒体（流 100），未压缩 48000 Hz 双声道";
    let arrived = "手机的声音开始到达并交给车机：媒体（流 100）";
    for line in [opened, arrived] {
        let same = told.iter().filter(|told| told.as_str() == line);
        assert_eq!(same.count(), 1, "{told:?}");
    }
    let at = |wanted: &str| told.iter().position(|line| line.starts_with(wanted));
    assert!(
        at(started) < at(opened) && at(opened) < at(arrived),
        "{told:?}"
    );

    // 手机：转接盒给出的画面即码流的大小；车机右下角的一次按下与抬起送达手机。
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

    // 目录中保存了配件的身份与刚配对的手机。
    assert!(matches!(
        load(&mut Folder::new(&data), &IDENTITY),
        Ok(Some(_))
    ));
    assert_eq!(paired(&data), 1);

    // 再次运行，车机不在：沿用保存的身份与已配对的手机，另一部手机完成配对之后，两部手机均在记录中。
    // 没有车机即没有投屏，转接盒以 1 退出；转接盒先结束运行，手机未得到画面，只得知连接断开，同样以 1 退出。
    let phone = thread::spawn(move || tool(&calling("5")));
    let (code, told, err) = converting("4");
    assert_eq!((code, err.as_str()), (1, ""));
    // 手机完成配对与验证之后，转接盒在等待车机。
    assert_eq!(
        told,
        [
            "配件的身份：沿用已保存的一份",
            "已配对的手机：1 部",
            "浏览器接收端：端口 8080",
            "状态：等待车机与手机",
            "状态：等待车机",
        ]
    );
    let (phone_code, observed, _) = phone.join().expect("虚拟手机正常结束");
    // 手机先于转接盒开始运行时，第一次接入可能在转接盒开始监听之前，同样只得知连接断开。
    assert_eq!(phone_code, 1, "{observed:?}");
    assert_eq!(observed.last().map(String::as_str), Some("Gone"));
    assert!(
        observed
            .iter()
            .all(|line| line == "Stopped" || line == "Gone"),
        "{observed:?}"
    );
    assert_eq!(paired(&data), 2);

    // 已配对的手机无法保存（临时文件的名称被一个目录占用）：转接盒仍然运行，手机仍然完成配对，
    // 未能保存一经发生即说明，不等到运行结束。
    std::fs::create_dir(data.join("carplay-phones.new")).expect("可以建立目录");
    let phone = thread::spawn(move || tool(&calling("4")));
    let (code, told, err) = converting("4");
    phone.join().expect("虚拟手机正常结束");
    assert_eq!((code, err.as_str()), (1, ""));
    let unsaved = told
        .iter()
        .position(|line| line.starts_with("已配对的手机未能保存（第 1 次）："));
    let waiting = told.iter().position(|line| line == "状态：等待车机");
    assert!(
        matches!((unsaved, waiting), (Some(unsaved), Some(waiting)) if unsaved < waiting),
        "{told:?}"
    );
    assert_eq!(paired(&data), 2);

    // 保存的内容被改动之后：已配对的手机按没有处理，配件的身份无法读回时不运行。
    std::fs::write(data.join("carplay-phones"), b"damaged").expect("可以写入");
    // 不提供浏览器接收端时没有相应的一行。
    let (code, told, err) = running("1", &["--browser", "off"]);
    assert_eq!((code, err.as_str()), (1, ""));
    assert_eq!(
        told,
        [
            "配件的身份：沿用已保存的一份",
            "已配对的手机无法读回（内容已损坏），按没有处理",
            "状态：等待车机与手机",
        ]
    );
    std::fs::write(data.join("carplay-identity"), b"damaged").expect("可以写入");
    let (code, told, err) = converting("1");
    assert_eq!(
        (code, told.len(), err.as_str()),
        (2, 0, "无法运行：配件的身份无法读回：内容已损坏\n")
    );

    // 目录不存在：新生成的身份无法保存，不运行。
    std::fs::remove_dir_all(&data).expect("可以删除目录");
    let (code, told, err) = converting("1");
    assert_eq!((code, told.len()), (2, 0));
    assert!(err.starts_with("无法运行："), "{err}");
}
