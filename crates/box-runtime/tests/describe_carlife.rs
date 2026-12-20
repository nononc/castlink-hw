//! 以文字说明 CarLife 的车机报告的内容与由此得出的结论。

use box_runtime::carlife::{self, describe, Settings};
use box_runtime::facing::{Facing, Telling};
use proto_carlife::car::{Car, Features};
use proto_carlife::message::{Device, Encoder, Version};

fn settings() -> Settings {
    Settings::new([7; 32])
}

/// 一台已报告全部各项的车机。
fn reported() -> Car {
    Car {
        version: Some(Version { major: 1, minor: 0 }),
        device: Some(Device {
            os: "Android".to_string(),
            release: "9".to_string(),
            brand: "demo-brand".to_string(),
            manufacturer: "Example".to_string(),
            model: "Head Unit".to_string(),
            ..Device::default()
        }),
        screen: Some(Encoder {
            width: 1280,
            height: 720,
            frame_rate: 25,
        }),
        features: Features {
            listed: true,
            microphone: Some(0),
            sound_path: Some(0),
            media_rate: None,
            encryption: false,
        },
    }
}

#[test]
fn what_the_car_reported_and_what_follows_from_it_are_told_line_by_line() {
    assert_eq!(
        describe(&reported(), &settings()),
        [
            "车机：协议的版本 1.0",
            "车机的设备信息：系统 Android 9，品牌 demo-brand，制造商 Example，型号 Head Unit",
            "车机的功能表：麦克风 0，声音的传送方式 0，媒体声音的采样率 未给出，内容加密 不要求",
            "车机的显示区域：1280×720，要求每秒 25 帧",
            "结论：画面可选 1280×720、800×450、1920×1080、800×480，每秒至多 25 帧，\
             参数集只随第一个关键帧给出，声音经本连接播放，麦克风有，内容不加密",
        ]
    );
}

#[test]
fn what_the_car_has_not_reported_yet_is_not_told() {
    // 没有车机接入。
    assert_eq!(
        describe(&Car::default(), &settings()),
        ["车机尚未报告显示区域"]
    );

    // 只得知版本。
    let greeted = Car {
        version: Some(Version { major: 4, minor: 2 }),
        ..Car::default()
    };
    assert_eq!(
        describe(&greeted, &settings()),
        ["车机：协议的版本 4.2", "车机尚未报告显示区域"]
    );

    // 设备信息中没有给出的各项写明未报告；功能表尚未到达时没有相应的一行。
    let introduced = Car {
        device: Some(Device {
            model: "Head Unit".to_string(),
            ..Device::default()
        }),
        ..greeted
    };
    assert_eq!(
        describe(&introduced, &settings())[1],
        "车机的设备信息：系统 未报告 未报告，品牌 未报告，制造商 未报告，型号 Head Unit"
    );
    assert_eq!(describe(&introduced, &settings()).len(), 3);
}

#[test]
fn the_conclusion_follows_the_version_the_features_and_the_settings() {
    let conclusion = |car: &Car, settings: &Settings| {
        let lines = describe(car, settings);
        lines.last().expect("有结论").clone()
    };

    // 车机没有要求帧率：取转接盒自身的上限。
    let mut car = reported();
    car.screen = Some(Encoder {
        width: 800,
        height: 480,
        frame_rate: 0,
    });
    let lines = describe(&car, &settings());
    assert_eq!(lines[3], "车机的显示区域：800×480，没有要求帧率");
    assert!(lines[4].contains("每秒至多 30 帧"), "{}", lines[4]);
    // 转接盒自身的上限较低时以它为准。
    let slow = Settings {
        max_frame_rate: 20,
        ..settings()
    };
    assert!(conclusion(&reported(), &slow).contains("每秒至多 20 帧"));

    // 其余版本的车机；声音不经本连接、没有可用的麦克风、要求内容加密的车机。
    let mut other = reported();
    other.version = Some(Version { major: 4, minor: 0 });
    other.features = Features {
        listed: true,
        microphone: Some(2),
        sound_path: Some(1),
        media_rate: Some(1),
        encryption: true,
    };
    let lines = describe(&other, &settings());
    assert_eq!(
        lines[2],
        "车机的功能表：麦克风 2，声音的传送方式 1，媒体声音的采样率 1，内容加密 要求"
    );
    assert!(
        lines[4].ends_with("每个关键帧带有参数集，声音不经本连接播放，麦克风无，内容加密"),
        "{}",
        lines[4]
    );

    // 版本不受支持的车机不会报告显示区域；即便报告，结论中写明版本不受支持。
    let mut unsupported = reported();
    unsupported.version = Some(Version { major: 2, minor: 0 });
    assert!(conclusion(&unsupported, &settings()).contains("协议的版本不受支持"));
}

#[test]
fn what_the_side_facing_the_car_tells_of_a_car_follows_its_own_settings() {
    let slow = Settings {
        max_frame_rate: 20,
        ..settings()
    };
    let facing = carlife::wireless(None, slow);

    // 没有车机接入：对车机的了解是空的。说明的是调用时给出的了解，结论按该侧的设定得出。
    assert_eq!(facing.sink().known(), &Car::default());
    let told = facing.sink().told(&reported());
    assert_eq!(told.len(), 5);
    assert!(told[4].contains("每秒至多 20 帧"), "{}", told[4]);
}
