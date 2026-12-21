//! 由命令行的各个词得出一次运行的用途及其参数。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use castlink_box::config::{AndroidAuto, CarLife, CarProtocol};
use castlink_box_lab::{
    role, run, Convert, Phone, Play, Role, Toward, BROWSER, PACKAGE, PIN, USAGE,
};

/// 一段可以回放的码流：参数集与一个关键帧。
const STREAM: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0xAC, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0, 0, 0, 1, 0x65, 0x88,
    0x84,
];

/// 把码流写入供用例使用的临时目录，返回文件的路径。
fn clip(name: &str, stream: &[u8]) -> String {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, stream).expect("可以写入临时目录");
    path.to_str().expect("路径是文字").to_owned()
}

fn parsed(words: &[&str]) -> Result<Role, String> {
    role(words.iter().map(|word| word.to_string()))
}

/// 各种用途必须给出的各项及其取值；码流文件的路径为 `clip`。
fn needed<'a>(purpose: &str, clip: &'a str) -> Vec<(&'static str, &'a str)> {
    let stream = [("--clip", clip), ("--size", "1904x672"), ("--fps", "30")];
    match purpose {
        "play" => [
            &[("--car", "192.0.2.7")],
            &stream[..],
            &[("--seconds", "20")],
        ]
        .concat(),
        "convert" => vec![
            ("--car", "192.0.2.7"),
            ("--data", "/var/lib/box"),
            ("--seconds", "20"),
        ],
        _ => [
            &[("--box", "192.0.2.9")],
            &stream[..],
            &[("--seconds", "20")],
        ]
        .concat(),
    }
}

/// 一组完整的参数，其中名为 `name` 的一项换成 `value`；`value` 为 `None` 时不给出该项。
fn with(purpose: &str, clip: &str, name: &str, value: Option<&str>) -> Result<Role, String> {
    let mut words = vec![purpose];
    for (given, default) in needed(purpose, clip) {
        match (given == name, value) {
            (true, None) => {}
            (true, Some(value)) => words.extend([given, value]),
            (false, _) => words.extend([given, default]),
        }
    }
    parsed(&words)
}

fn reason(result: Result<Role, String>) -> String {
    result.err().expect("应当无法得出参数")
}

fn play(result: Result<Role, String>) -> Play {
    match result {
        Ok(Role::Play(options)) => options,
        _ => panic!("应当得出回放的参数"),
    }
}

fn convert(result: Result<Role, String>) -> Convert {
    match result {
        Ok(Role::Convert(options)) => options,
        _ => panic!("应当得出转换的参数"),
    }
}

fn phone(result: Result<Role, String>) -> Phone {
    match result {
        Ok(Role::Phone(options)) => options,
        _ => panic!("应当得出虚拟手机的参数"),
    }
}

fn address(text: &str) -> IpAddr {
    text.parse().expect("是地址")
}

#[test]
fn a_complete_command_line_for_playing_gives_the_options_and_the_package_has_a_default() {
    let clip = clip("complete.h264", STREAM);

    let given = play(with("play", &clip, "", None));

    assert_eq!(given.car, address("192.0.2.7"));
    assert_eq!(given.duration, Duration::from_secs(20));
    assert_eq!(given.package, PACKAGE);
    assert_eq!(given.clip.frames(), 1);

    let named = play(parsed(&[
        "play",
        "--package",
        "org.example.box",
        "--seconds",
        "3",
        "--fps",
        "25",
        "--size",
        "1280x720",
        "--clip",
        &clip,
        "--car",
        "::1",
    ]));
    assert_eq!(named.package, "org.example.box");
    assert_eq!(named.duration, Duration::from_secs(3));
    assert!(named.car.is_ipv6());
}

#[test]
fn a_complete_command_line_for_converting_gives_the_options_with_defaults_for_package_and_pin() {
    let given = convert(with("convert", "", "", None));

    assert_eq!(given.car, address("192.0.2.7"));
    assert_eq!(given.data, PathBuf::from("/var/lib/box"));
    assert_eq!(given.duration, Duration::from_secs(20));
    assert_eq!(given.package, PACKAGE);
    // 手机一侧的协议是 CarPlay，配对口令取默认的；未要求时不在网络上公布服务。浏览器接收端默认提供。
    let carplay = |pin: &str, announce| Toward::CarPlay {
        pin: pin.to_string(),
        announce,
    };
    assert_eq!(given.phone, carplay(PIN, None));
    assert_eq!(given.browser, Some(BROWSER));
    assert_eq!(BROWSER, 8080);

    let named = convert(parsed(&[
        "convert",
        "--pin",
        "4826",
        "--seconds",
        "5",
        "--data",
        "kept",
        "--package",
        "org.example.box",
        "--car",
        "192.0.2.8",
        "--announce",
        "192.0.2.1",
    ]));
    assert_eq!(named.package, "org.example.box");
    assert_eq!(named.data, PathBuf::from("kept"));
    let announce = Some(Ipv4Addr::new(192, 0, 2, 1));
    assert_eq!(named.phone, carplay("4826", announce));
}

#[test]
fn the_browser_receiver_can_be_moved_to_another_port_or_turned_off() {
    let with_browser = |value: &'static str| {
        let words = [
            "convert",
            "--car",
            "192.0.2.7",
            "--data",
            "kept",
            "--seconds",
            "5",
            "--browser",
            value,
        ];
        parsed(&words)
    };

    assert_eq!(convert(with_browser("9000")).browser, Some(9000));
    assert_eq!(convert(with_browser("65535")).browser, Some(65_535));
    assert_eq!(convert(with_browser("off")).browser, None);
    for value in ["0", "65536", "on", "", "-1"] {
        assert_eq!(
            reason(with_browser(value)),
            "浏览器接收端的端口应当是 1 至 65535 的整数，或 off",
            "{value}"
        );
    }
}

#[test]
fn a_complete_command_line_for_a_phone_gives_the_options_and_the_pin_has_a_default() {
    let clip = clip("phone.h264", STREAM);

    let given = phone(with("phone", &clip, "", None));

    assert_eq!(given.boxed, address("192.0.2.9"));
    assert_eq!(given.duration, Duration::from_secs(20));
    assert_eq!(given.pin, PIN);
    assert_eq!(given.clip.frames(), 1);
    assert!(!given.call);

    let mut words = vec!["phone", "--pin", "4826"];
    words.extend(
        needed("phone", &clip)
            .into_iter()
            .flat_map(<[&str; 2]>::from),
    );
    assert_eq!(phone(parsed(&words)).pin, "4826");
}

#[test]
fn the_sound_of_a_phone_is_a_tone_played_as_media_unless_it_is_said_to_be_a_call() {
    let clip = clip("sound.h264", STREAM);
    let sound = |value: &'static str| {
        let mut words = vec!["phone", "--sound", value];
        words.extend(
            needed("phone", &clip)
                .into_iter()
                .flat_map(<[&str; 2]>::from),
        );
        parsed(&words)
    };

    assert!(!phone(sound("media")).call);
    assert!(phone(sound("call")).call);
    assert_eq!(reason(sound("music")), "声音应当是 media 或 call");
    // 其他用途不接受该项。
    let words = [
        "car",
        "--box",
        "192.0.2.9",
        "--seconds",
        "20",
        "--sound",
        "call",
    ];
    assert_eq!(reason(parsed(&words)), "无法识别的参数 --sound");
}

#[test]
fn what_is_missing_or_malformed_is_named() {
    let clip = clip("named.h264", STREAM);

    for purpose in ["play", "convert", "phone"] {
        for (name, _) in needed(purpose, &clip) {
            assert_eq!(
                reason(with(purpose, &clip, name, None)),
                format!("缺少 {name}"),
                "{purpose}"
            );
        }
    }
    for (purpose, name, value, said) in [
        ("play", "--size", "1904", "画面的大小应当形如 1904x672"),
        ("play", "--size", "widex672", "宽不是整数：wide"),
        ("phone", "--size", "1904x70000", "高不是整数：70000"),
        ("play", "--fps", "300", "帧率应当是 1 至 255 的整数"),
        ("phone", "--fps", "fast", "帧率应当是 1 至 255 的整数"),
        (
            "play",
            "--car",
            "head-unit.local",
            "车机的地址应当是一个 IP 地址",
        ),
        (
            "convert",
            "--car",
            "head-unit.local",
            "车机的地址应当是一个 IP 地址",
        ),
        (
            "phone",
            "--box",
            "box.local",
            "转接盒的地址应当是一个 IP 地址",
        ),
        ("play", "--seconds", "-1", "秒数不是整数：-1"),
        ("convert", "--seconds", "soon", "秒数不是整数：soon"),
    ] {
        assert_eq!(
            reason(with(purpose, &clip, name, Some(value))),
            said,
            "{purpose} {name} {value}"
        );
    }
    // 公布所用的地址只能是 IPv4 地址。
    for value in ["box.local", "2001:db8::1"] {
        let mut words = vec!["convert", "--announce", value];
        words.extend(
            needed("convert", &clip)
                .into_iter()
                .flat_map(<[&str; 2]>::from),
        );
        assert_eq!(
            reason(parsed(&words)),
            "公布所用的地址应当是一个 IPv4 地址",
            "{value}"
        );
    }
    assert_eq!(reason(parsed(&["play", "--car"])), "--car 之后缺少取值");
    assert_eq!(
        reason(parsed(&["play", "car", "192.0.2.7"])),
        "无法识别的参数 car"
    );
}

#[test]
fn a_purpose_that_is_missing_or_unknown_and_an_option_the_purpose_does_not_take_are_named() {
    let clip = clip("purpose.h264", STREAM);

    assert_eq!(reason(parsed(&[])), "缺少用途");
    assert_eq!(
        reason(parsed(&["--car", "192.0.2.7"])),
        "无法识别的用途 --car"
    );
    assert_eq!(reason(parsed(&["mirror"])), "无法识别的用途 mirror");

    // 每种用途只接受它用到的各项。
    for (purpose, name) in [
        ("play", "--data"),
        ("play", "--announce"),
        ("convert", "--clip"),
        ("phone", "--car"),
    ] {
        let mut words = vec![purpose, name, "extra"];
        words.extend(
            needed(purpose, &clip)
                .into_iter()
                .flat_map(<[&str; 2]>::from),
        );
        assert_eq!(
            reason(parsed(&words)),
            format!("无法识别的参数 {name}"),
            "{purpose}"
        );
    }
}

#[test]
fn a_clip_that_cannot_be_read_or_replayed_is_refused_with_the_reason() {
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-such-clip.h264");
    let missing = missing.to_str().expect("路径是文字");
    for purpose in ["play", "phone"] {
        let said = reason(with(purpose, missing, "", None));
        assert!(said.starts_with(&format!("无法读取 {missing}：")), "{said}");
    }

    // 只有参数集而没有任何一帧的码流。
    let empty = clip("empty.h264", &STREAM[..16]);
    let said = reason(with("play", &empty, "", None));
    assert!(said.starts_with("码流不可用："), "{said}");
}

#[test]
fn with_unusable_arguments_the_tool_says_why_and_how_it_is_used_and_exits_with_two() {
    let (mut out, mut err) = (Vec::new(), Vec::new());

    let words = ["play", "--car"].map(str::to_string);
    let code = run(words.into_iter(), &mut out, &mut err);

    assert_eq!(code, 2);
    assert_eq!(out, b"");
    assert_eq!(
        String::from_utf8(err).expect("是文字"),
        format!("--car 之后缺少取值\n{USAGE}\n")
    );
}

#[test]
fn a_command_line_for_the_car_says_where_the_box_is_and_may_ask_to_announce() {
    let given = |more: &[&str]| {
        let words = ["car", "--box", "192.0.2.1", "--seconds", "20"];
        let words = [&words[..], more].concat();
        role(words.into_iter().map(str::to_string))
    };
    let Ok(Role::Car(plain)) = given(&[]) else {
        panic!("应当得出虚拟车机的参数");
    };
    let boxed: IpAddr = Ipv4Addr::new(192, 0, 2, 1).into();
    assert_eq!(
        (plain.boxed, plain.announce, plain.duration),
        (boxed, None, Duration::from_secs(20))
    );
    let Ok(Role::Car(announcing)) = given(&["--announce", "192.0.2.2"]) else {
        panic!("应当得出虚拟车机的参数");
    };
    assert_eq!(announcing.announce, Some(Ipv4Addr::new(192, 0, 2, 2)));

    let reason = |result: Result<Role, String>| result.err().expect("应当无法采用");
    let astray = reason(given(&["--announce", "car.local"]));
    assert_eq!(astray, "公布所用的地址应当是一个 IPv4 地址");
    assert_eq!(reason(given(&["--clip", "x"])), "无法识别的参数 --clip");
    let missing = role(["car", "--seconds", "20"].into_iter().map(str::to_string));
    assert_eq!(reason(missing), "缺少 --box");
}

#[test]
fn the_protocol_toward_the_car_is_easyconn_unless_carlife_is_asked_for() {
    let clip = clip("protocol.h264", STREAM);
    let converting = |more: &[&'static str]| {
        let words = [
            "convert",
            "--car",
            "192.0.2.7",
            "--data",
            "kept",
            "--seconds",
            "5",
        ];
        parsed(&[&words[..], more].concat())
    };

    assert_eq!(convert(converting(&[])).protocol, CarProtocol::EasyConn);
    let named = convert(converting(&["--protocol", "easyconn"]));
    assert_eq!(named.protocol, CarProtocol::EasyConn);
    let carlife = convert(converting(&["--protocol", "carlife"]));
    assert_eq!(carlife.protocol, CarProtocol::CarLife);
    assert_eq!(carlife.car, address("192.0.2.7"));
    for unknown in ["CarLife", "hicar", ""] {
        assert_eq!(
            reason(converting(&["--protocol", unknown])),
            "车机一侧的协议应当是 easyconn 或 carlife",
            "{unknown}"
        );
    }
    // 应用包名只用于亿连的邀请：以 CarLife 接出时不接受该项。
    let packaged = ["--protocol", "carlife", "--package", "org.example.box"];
    assert_eq!(reason(converting(&packaged)), "无法识别的参数 --package");
    let packaged = ["--protocol", "easyconn", "--package", "org.example.box"];
    assert_eq!(convert(converting(&packaged)).package, "org.example.box");

    // 其余用途没有朝车机的一侧可选：回放不接受该项，虚拟手机的该项是它自身的协议。
    let given = |purpose: &'static str| {
        let mut words = vec![purpose, "--protocol", "carlife"];
        words.extend(
            needed(purpose, &clip)
                .into_iter()
                .flat_map(<[&str; 2]>::from),
        );
        reason(parsed(&words))
    };
    assert_eq!(given("play"), "无法识别的参数 --protocol");
    let mut words = vec!["phone", "--protocol", "hicar"];
    words.extend(
        needed("phone", &clip)
            .into_iter()
            .flat_map(<[&str; 2]>::from),
    );
    assert_eq!(
        reason(parsed(&words)),
        "手机的协议应当是 carplay、androidauto 或 carlife"
    );
}

#[test]
fn the_protocol_toward_the_phone_is_carplay_unless_another_is_asked_for() {
    let converting = |more: &[&'static str]| {
        let words = [
            "convert",
            "--car",
            "192.0.2.7",
            "--data",
            "kept",
            "--seconds",
            "5",
        ];
        parsed(&[&words[..], more].concat())
    };
    let carplay = Toward::CarPlay {
        pin: PIN.to_string(),
        announce: None,
    };
    assert_eq!(convert(converting(&[])).phone, carplay);
    assert_eq!(convert(converting(&["--phone", "carplay"])).phone, carplay);
    for unknown in ["AndroidAuto", "hicar", ""] {
        assert_eq!(
            reason(converting(&["--phone", unknown])),
            "手机一侧的协议应当是 carplay、androidauto 或 carlife",
            "{unknown}"
        );
    }

    // 握手所出示的证书与私钥所在的目录必须给出；转接盒默认等待手机连接，报告行驶期间的各项限制。
    let android = ["--phone", "androidauto"];
    assert_eq!(reason(converting(&android)), "缺少 --identity");
    let identified = ["--phone", "androidauto", "--identity", "/etc/androidauto"];
    let given = convert(converting(&identified));
    let expected = AndroidAuto {
        identity: PathBuf::from("/etc/androidauto"),
        phone: None,
        parked: false,
    };
    assert_eq!(given.phone, Toward::AndroidAuto(expected.clone()));
    assert_eq!(given.protocol, CarProtocol::EasyConn);

    let more = |more: &[&'static str]| converting(&[&identified[..], more].concat());
    let dialling = convert(more(&["--dial", "192.0.2.7:5277", "--parked", "yes"]));
    let expected = AndroidAuto {
        phone: Some("192.0.2.7:5277".parse().expect("是地址与端口")),
        parked: true,
        ..expected
    };
    assert_eq!(dialling.phone, Toward::AndroidAuto(expected.clone()));
    let parked = convert(more(&["--parked", "no"])).phone;
    let expected = AndroidAuto {
        phone: None,
        parked: false,
        ..expected
    };
    assert_eq!(parked, Toward::AndroidAuto(expected));
    assert_eq!(
        reason(more(&["--dial", "192.0.2.7"])),
        "手机的地址应当形如 192.0.2.7:5277"
    );
    assert_eq!(
        reason(more(&["--parked", "maybe"])),
        "--parked 应当是 yes 或 no"
    );
    for (name, value) in [("--pin", "4826"), ("--announce", "192.0.2.1")] {
        let refused = reason(more(&[name, value]));
        assert_eq!(refused, format!("无法识别的参数 {name}"));
    }
    // 车机一侧的协议仍然可选。
    let carlife = convert(more(&["--protocol", "carlife"]));
    assert_eq!(carlife.protocol, CarProtocol::CarLife);

    // 这三项只在手机一侧的协议是 Android Auto 时接受。
    let options = [
        ("--identity", "/etc/androidauto"),
        ("--dial", "192.0.2.7:5277"),
        ("--parked", "yes"),
    ];
    for (name, value) in options {
        let refused = reason(converting(&[name, value]));
        assert_eq!(refused, format!("无法识别的参数 {name}"));
    }
}

#[test]
fn a_phone_on_carlife_is_asked_to_encrypt_unless_told_otherwise() {
    let converting = |more: &[&'static str]| {
        let words = ["convert", "--phone", "carlife", "--car", "192.0.2.7"];
        let rest = ["--data", "kept", "--seconds", "5"];
        parsed(&[&words[..], &rest, more].concat())
    };
    // 默认要求手机加密内容；车机一侧默认是亿连。
    let given = convert(converting(&[]));
    assert_eq!(given.phone, Toward::CarLife(CarLife { encrypts: true }));
    assert_eq!(given.protocol, CarProtocol::EasyConn);
    let encrypting = |value: &'static str| convert(converting(&["--encryption", value])).phone;
    assert_eq!(
        encrypting("yes"),
        Toward::CarLife(CarLife { encrypts: true })
    );
    assert_eq!(
        encrypting("no"),
        Toward::CarLife(CarLife { encrypts: false })
    );
    assert_eq!(
        reason(converting(&["--encryption", "maybe"])),
        "--encryption 应当是 yes 或 no"
    );
    // 车机一侧的协议仍然可选。
    let carlife = convert(converting(&["--protocol", "carlife"]));
    assert_eq!(carlife.protocol, CarProtocol::CarLife);

    // 只为其他协议所用的各项此时不接受。
    let others = [
        ("--pin", "4826"),
        ("--announce", "192.0.2.1"),
        ("--identity", "/etc/androidauto"),
        ("--dial", "192.0.2.7:5277"),
        ("--parked", "yes"),
    ];
    for (name, value) in others {
        let refused = reason(converting(&[name, value]));
        assert_eq!(refused, format!("无法识别的参数 {name}"));
    }
    // 该项只在手机一侧的协议是 CarLife 时接受。
    let words = ["convert", "--car", "192.0.2.7", "--data", "kept"];
    let rest = ["--seconds", "5", "--encryption", "no"];
    let refused = reason(parsed(&[&words[..], &rest].concat()));
    assert_eq!(refused, "无法识别的参数 --encryption");
}

#[test]
fn a_virtual_carlife_phone_takes_where_the_box_is_and_what_it_presents() {
    let clip = clip("carlife.h264", STREAM);
    let mut words = vec!["phone", "--protocol", "carlife"];
    words.extend(
        needed("phone", &clip)
            .into_iter()
            .flat_map(<[&str; 2]>::from),
    );
    let Ok(Role::CarLifePhone(given)) = parsed(&words) else {
        panic!("应当得出虚拟 CarLife 手机的参数");
    };
    assert_eq!(given.boxed, address("192.0.2.9"));
    assert_eq!(given.duration, Duration::from_secs(20));
    // 它没有配对口令，声音只以媒体的用途送出。
    for (name, value) in [("--pin", "4826"), ("--sound", "call")] {
        let more = [&words[..], &[name, value]].concat();
        assert_eq!(reason(parsed(&more)), format!("无法识别的参数 {name}"));
    }
}

#[test]
fn a_virtual_android_phone_takes_where_the_box_is_and_what_it_presents() {
    let clip = clip("android.h264", STREAM);
    let mut words = vec!["phone", "--protocol", "androidauto"];
    words.extend(
        needed("phone", &clip)
            .into_iter()
            .flat_map(<[&str; 2]>::from),
    );
    let Ok(Role::AndroidPhone(given)) = parsed(&words) else {
        panic!("应当得出虚拟的 Android 手机的参数");
    };
    assert_eq!(given.boxed, address("192.0.2.9"));
    assert_eq!(given.duration, Duration::from_secs(20));
    // 它没有配对口令，声音只以媒体的用途送出。
    for (name, value) in [("--pin", "4826"), ("--sound", "call")] {
        let more = [&words[..], &[name, value]].concat();
        assert_eq!(reason(parsed(&more)), format!("无法识别的参数 {name}"));
    }
    // 没有该项或取值为 carplay 时是虚拟 iPhone。
    words[2] = "carplay";
    assert_eq!(phone(parsed(&words)).pin, PIN);
}

#[test]
fn an_identity_is_written_to_the_directory_given() {
    let Ok(Role::Forge(given)) = parsed(&["identity", "--out", "/etc/androidauto"]) else {
        panic!("应当得出生成身份的参数");
    };
    assert_eq!(given.out, PathBuf::from("/etc/androidauto"));
    assert_eq!(reason(parsed(&["identity"])), "缺少 --out");
    let more = ["identity", "--out", "/x", "--seconds", "5"];
    assert_eq!(reason(parsed(&more)), "无法识别的参数 --seconds");
}

#[test]
fn a_carlife_car_takes_only_how_long_it_runs() {
    let given = |more: &[&'static str]| {
        let words = ["car", "--protocol", "carlife"];
        parsed(&[&words[..], more].concat())
    };

    let Ok(Role::CarLifeCar(car)) = given(&["--seconds", "20"]) else {
        panic!("应当得出虚拟 CarLife 车机的参数");
    };
    assert_eq!(car.duration, Duration::from_secs(20));
    assert_eq!(reason(given(&[])), "缺少 --seconds");
    // 它由转接盒发出的数据报得知转接盒的地址，也不公布服务。
    for (name, value) in [("--box", "192.0.2.1"), ("--announce", "192.0.2.2")] {
        assert_eq!(
            reason(given(&["--seconds", "20", name, value])),
            format!("无法识别的参数 {name}")
        );
    }

    // 写明亿连时仍是虚拟亿连车机；其他取值不被采用。
    let easyconn = ["car", "--protocol", "easyconn", "--box", "192.0.2.1"];
    let easyconn = parsed(&[&easyconn[..], &["--seconds", "20"]].concat());
    assert!(matches!(easyconn, Ok(Role::Car(_))));
    let unknown = parsed(&["car", "--protocol", "hicar", "--seconds", "20"]);
    assert_eq!(reason(unknown), "车机一侧的协议应当是 easyconn 或 carlife");
}
