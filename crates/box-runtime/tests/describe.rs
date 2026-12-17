//! 以文字说明车机报告的内容与由此得出的结论。

use box_runtime::easyconn::describe;
use proto_easyconn::audio::Routing;
use proto_easyconn::capture::Config;
use proto_easyconn::car::{Car, Medium};
use proto_easyconn::client_info::CarInfo;
use proto_easyconn::sink::Settings;

const REPORT: &str = r#"{"HUID":"HU-0001","btAddress":"AA:BB:CC:DD:EE:FF","btPin":"4826",
    "carBrand":"demo-brand","carModel":"demo-model","channel":"70000","flavor":1,
    "package_name":"org.example.headunit","sdkVersion":"1.2.3","version_code":"0",
    "version_name":"9.9.9","transportType":6,"supportConnect":768,"supportFunction":1073750144,
    "supportScreenTouch":true,"supportMic":false,"carMicSupportFeature":0,
    "socketTimeoutPeriodWifi":20,"screenType":1,"dpi":0,"enableDPI":false,"productType":0,
    "supportHologram":true}"#;

fn reported() -> CarInfo {
    CarInfo::parse(REPORT.as_bytes()).expect("是对象")
}

#[test]
fn what_the_car_reported_and_what_follows_from_it_are_told_line_by_line() {
    let info = reported();
    let mut known = Car::default();
    known.declare(info.declared.clone());
    known.configure(Config {
        fps: 25,
        ..Config::h264(1908, 672)
    });
    known.route(Routing {
        prompt: Some(false),
        music: Some(true),
        ..Routing::default()
    });

    assert_eq!(
        describe(Some(&info), &known, &Settings::default()),
        [
            "车机：品牌 demo-brand，型号 demo-model，配置 未报告",
            "投屏应用：org.example.headunit，版本 9.9.9（0），库 1.2.3，渠道 70000，类别 1",
            "标识（不写出取值）：编号已报告，蓝牙地址已报告，配对码已报告",
            "接入方式：本次的编号 6；开放的有 IphoneWifi、AndroidWifi",
            "附加功能：WifiQrConnect、BleConnect、没有名称的位 0x40000000",
            "声明：可触控 true，提供麦克风 false（特性 无），无线连接的时限 20，有线连接的时限 未声明",
            "屏幕：方向的编号 1，密度 0（可用于计算 false），产品形态 0",
            "未被识别的键：supportHologram",
            "车机对各条音轨的要求：播报经蓝牙，识别未说明，对讲未说明，音乐经本连接",
            "车机请求的屏区：1908×672",
            "结论：码流 1904×672，每秒至多 25 帧，触控有，麦克风无，20 秒没有数据时判定掉线",
        ]
    );
}

#[test]
fn the_identifiers_of_the_car_are_never_written_out() {
    let info = reported();
    let mut known = Car::default();
    known.declare(info.declared.clone());
    known.configure(Config::h264(1280, 720));

    let text = describe(Some(&info), &known, &Settings::default()).join("\n");

    for secret in ["HU-0001", "AA:BB:CC:DD:EE:FF", "4826"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[test]
fn before_the_car_has_said_anything_only_that_is_told() {
    assert_eq!(
        describe(None, &Car::default(), &Settings::default()),
        ["车机尚未给出视频配置"]
    );

    // 握手中的报告已到、视频配置未到；车机没有声明任何内容时各项写为未声明。
    let empty = CarInfo::default();
    let lines = describe(Some(&empty), &Car::default(), &Settings::default());
    assert_eq!(lines.len(), 8);
    assert_eq!(lines[3], "接入方式：本次的编号 未声明；开放的有 未声明");
    assert_eq!(lines[4], "附加功能：未声明");
    assert_eq!(lines[7], "车机尚未给出视频配置");
}

#[test]
fn what_the_car_asks_about_its_tracks_is_told_even_before_its_video_config() {
    let mut known = Car::default();
    known.route(Routing {
        recognition: Some(true),
        talkie: Some(false),
        ..Routing::default()
    });

    assert_eq!(
        describe(None, &known, &Settings::default()),
        [
            "车机对各条音轨的要求：播报未说明，识别经本连接，对讲经蓝牙，音乐未说明",
            "车机尚未给出视频配置",
        ]
    );
}

#[test]
fn a_car_with_a_video_config_but_no_demands_on_its_tracks_gets_no_line_about_them() {
    let mut known = Car::default();
    known.configure(Config::h264(800, 480));

    assert_eq!(
        describe(None, &known, &Settings::default()),
        [
            "车机请求的屏区：800×480",
            "结论：码流 800×480，每秒至多 30 帧，触控有，麦克风有，9 秒没有数据时判定掉线",
        ]
    );
}

#[test]
fn the_conclusions_are_those_of_the_settings_actually_in_use() {
    let mut known = Car::default();
    known.configure(Config::h264(800, 480));
    // 经 USB 线缆接入、转接盒自身的帧率上限较低时：时限按有线计，帧率取较低的上限。
    let wired = Settings {
        medium: Medium::Wired,
        max_frame_rate: 20,
        ..Settings::default()
    };

    let lines = describe(None, &known, &wired);

    assert_eq!(
        lines.last().map(String::as_str),
        Some("结论：码流 800×480，每秒至多 20 帧，触控有，麦克风有，6 秒没有数据时判定掉线")
    );
}
