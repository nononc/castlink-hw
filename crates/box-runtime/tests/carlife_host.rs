//! CarLife 接入时朝手机的一侧：对手机的了解逐行说明，向手机报告的设备信息与可向它要求的画面。

use box_model::video::Size;
use box_runtime::carlife_host::{describe, settings, Phone, Picture, LARGEST};
use proto_carlife::message::Device;

#[test]
fn what_is_known_of_the_phone_is_told_line_by_line() {
    assert_eq!(describe(&Phone::default()), [] as [&str; 0]);

    // 设备信息：没有报告的项如实说明。
    let device = Device {
        os: "Android".to_string(),
        release: "14".to_string(),
        brand: "Example".to_string(),
        model: "Phone 5".to_string(),
        ..Device::default()
    };
    let introduced = Phone {
        device: Some(device),
        ..Phone::default()
    };
    let about =
        "手机的设备信息：系统 Android 14，品牌 Example，制造商 未报告，型号 Phone 5，投屏应用的版本 未报告";
    assert_eq!(describe(&introduced), [about]);

    // 内容加密生效、手机按要求的大小输出画面。
    let size = Size {
        width: 1904,
        height: 672,
    };
    let showing = Phone {
        sealed: true,
        picture: Some(Picture {
            asked: size,
            answered: size,
        }),
        ..introduced.clone()
    };
    assert_eq!(
        describe(&showing),
        [
            about,
            "与手机之间的内容加密已生效",
            "手机输出的画面：1904×672"
        ]
    );

    // 手机答复的大小与要求的不同：说明二者。
    let differing = Phone {
        picture: Some(Picture {
            asked: size,
            answered: Size {
                width: 1920,
                height: 1080,
            },
        }),
        ..Phone::default()
    };
    assert_eq!(
        describe(&differing),
        ["手机输出的画面 1920×1080 与要求的 1904×672 不同：本次投屏无法进行"]
    );
}

#[test]
fn the_phone_is_told_of_a_car_named_after_the_box_and_asked_for_no_more_than_full_hd() {
    let settings = settings("前排的屏");
    assert_eq!(settings.device.model, "前排的屏");
    assert_eq!(settings.largest, LARGEST);
    assert_eq!(
        LARGEST,
        Size {
            width: 1920,
            height: 1080
        }
    );
    // 其余各项取通常的设定：要求内容加密。
    assert!(settings.encrypts);
}
