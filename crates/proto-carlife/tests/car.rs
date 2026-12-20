//! 对车机的了解，以及由此得出的能力：每一项结论对照车机的报告。

use box_model::audio::{Format, Lane};
use box_model::video::{Codec, Size};
use box_sim::Rng;
use proto_carlife::car::{
    sized, sizes, Basis, Car, Features, Profile, LEAST_SIDE, MICROPHONE, MOST_SIDE,
};
use proto_carlife::message::{Encoder, Feature, Version};

fn size(width: u16, height: u16) -> Size {
    Size { width, height }
}

fn screen(width: u32, height: u32, frame_rate: u32) -> Encoder {
    Encoder {
        width,
        height,
        frame_rate,
    }
}

fn format(sample_rate: u32, channels: u8) -> Format {
    Format {
        sample_rate,
        channels,
    }
}

/// 显示区域为 1280×720、没有其他要求的车机的各项依据。
fn basis() -> Basis {
    Basis {
        screen: size(1280, 720),
        frame_rate: 0,
        microphone: true,
        sound: true,
        media_fixed: false,
    }
}

fn noted(features: &[(&str, i32)]) -> Features {
    let mut noted = Features::default();
    for (name, value) in features {
        noted.note(Feature {
            name,
            value: *value,
        });
    }
    noted
}

#[test]
fn the_major_version_tells_how_the_car_takes_its_picture() {
    assert_eq!(Profile::of(1), Some(Profile::Kept));
    assert_eq!(Profile::of(3), Some(Profile::Repeated));
    assert_eq!(Profile::of(4), Some(Profile::Repeated));
    for major in [0, 2, 5, 40, u32::MAX] {
        assert_eq!(Profile::of(major), None, "{major}");
    }

    let mut car = Car::default();
    assert_eq!(car.profile(), None, "版本尚未得知");
    car.version = Some(Version { major: 4, minor: 2 });
    assert_eq!(car.profile(), Some(Profile::Repeated));
    car.version = Some(Version { major: 2, minor: 0 });
    assert_eq!(car.profile(), None);
}

#[test]
fn each_feature_the_car_lists_is_noted_under_its_own_name() {
    assert_eq!(
        Features::default(),
        Features {
            listed: false,
            microphone: None,
            sound_path: None,
            media_rate: None,
            encryption: false,
        }
    );

    let all = noted(&[
        ("VOICE_MIC", 2),
        ("AUDIO_TRANSMISSION_MODE", 1),
        ("MEDIA_SAMPLE_RATE", 1),
        ("CONTENT_ENCRYPTION", 1),
        ("FOCUS_UI", 1),
    ]);
    assert_eq!(all.microphone, Some(2));
    assert_eq!(all.sound_path, Some(1));
    assert_eq!(all.media_rate, Some(1));
    assert!(all.encryption);
    assert!(!all.listed, "是否已给出功能表由收到它的一方记下");

    // 各项各有名称：只给出一项时其余不变。
    assert_eq!(
        noted(&[("VOICE_MIC", 0)]),
        Features {
            microphone: Some(0),
            ..Features::default()
        }
    );
    assert_eq!(noted(&[("AUDIO_TRANSMISSION_MODE", 0)]).sound_path, Some(0));
    assert_eq!(noted(&[("MEDIA_SAMPLE_RATE", 0)]).media_rate, Some(0));
    // 未知的项不改变任何内容；内容加密只在取值为 1 时要求。
    assert_eq!(noted(&[("FOCUS_UI", 1), ("", 1)]), Features::default());
    for value in [0, 2, -1] {
        assert!(!noted(&[("CONTENT_ENCRYPTION", value)]).encryption);
    }
    // 同一项给出两次时取后一次。
    assert_eq!(
        noted(&[("VOICE_MIC", 1), ("VOICE_MIC", 0)]).microphone,
        Some(0)
    );
    assert!(!noted(&[("CONTENT_ENCRYPTION", 1), ("CONTENT_ENCRYPTION", 0)]).encryption);
}

#[test]
fn nothing_can_be_offered_before_the_screen_is_known() {
    let mut car = Car::default();
    assert_eq!(car.basis(), None);
    car.features = noted(&[("VOICE_MIC", 0)]);
    car.version = Some(Version { major: 1, minor: 0 });
    assert_eq!(car.basis(), None, "功能与版本不能代替显示区域");

    // 超出画面的大小所能表示的范围的显示区域同样无从报告。
    car.screen = Some(screen(70_000, 720, 0));
    assert_eq!(car.basis(), None);
    car.screen = Some(screen(1280, 70_000, 0));
    assert_eq!(car.basis(), None);
    car.screen = Some(screen(1280, 720, 0));
    assert_eq!(car.basis(), Some(basis()));
}

#[test]
fn the_basis_follows_what_the_car_reported() {
    let with = |features: &[(&str, i32)]| {
        let car = Car {
            screen: Some(screen(800, 480, 25)),
            features: noted(features),
            ..Car::default()
        };
        car.basis().expect("显示区域已知")
    };
    let plain = with(&[]);
    assert_eq!(plain.screen, size(800, 480));
    assert_eq!(plain.frame_rate, 25);
    assert!(plain.microphone && plain.sound && !plain.media_fixed);

    // 麦克风：0 表示可以使用车机的麦克风，其余的取值均不可使用。
    assert!(with(&[("VOICE_MIC", 0)]).microphone);
    for value in [1, 2, 7, -1] {
        assert!(!with(&[("VOICE_MIC", value)]).microphone, "{value}");
    }
    // 声音的传送方式：0 表示经本协议的声音通道。
    assert!(with(&[("AUDIO_TRANSMISSION_MODE", 0)]).sound);
    for value in [1, 2] {
        assert!(!with(&[("AUDIO_TRANSMISSION_MODE", value)]).sound);
    }
    // 媒体声音的采样率：只有 1 表示固定。
    assert!(with(&[("MEDIA_SAMPLE_RATE", 1)]).media_fixed);
    for value in [0, 2] {
        assert!(!with(&[("MEDIA_SAMPLE_RATE", value)]).media_fixed);
    }
    // 内容是否加密不改变车机可接收的内容。
    assert_eq!(with(&[("CONTENT_ENCRYPTION", 1)]), plain);

    let mut car = Car::default();
    assert!(car.microphone(), "车机没有声明时按可以使用对待");
    car.features.microphone = Some(1);
    assert!(!car.microphone());
}

#[test]
fn what_the_car_can_take_is_offered_in_full() {
    let offer = basis().offer(30);

    let video = offer.video.expect("车机有屏幕");
    assert_eq!(video.codecs, [Codec::H264]);
    assert_eq!(video.max_frame_rate, 30);
    assert_eq!(
        video.sizes,
        [
            size(1280, 720),
            size(800, 450),
            size(1920, 1080),
            size(800, 480)
        ]
    );

    // 媒体的声音先是双声道，其余各路先是单声道；采样率自高至低。
    let rates = [48_000, 44_100, 32_000, 24_000, 16_000, 8_000];
    let stereo_first: Vec<Format> = rates
        .iter()
        .flat_map(|rate| [format(*rate, 2), format(*rate, 1)])
        .collect();
    let mono_first: Vec<Format> = rates
        .iter()
        .flat_map(|rate| [format(*rate, 1), format(*rate, 2)])
        .collect();
    assert_eq!(offer.audio.media, stereo_first);
    for lane in [Lane::Guidance, Lane::Voice, Lane::Call] {
        assert_eq!(*offer.audio.get(lane), mono_first, "{lane:?}");
    }

    assert_eq!(offer.microphone, [MICROPHONE]);
    assert_eq!(MICROPHONE, format(16_000, 1));
    assert!(offer.inputs.touch && offer.inputs.keys && offer.inputs.rotary);
}

#[test]
fn the_frame_rate_the_car_wishes_is_part_of_what_is_offered() {
    let offered = |wished: u32, most: u8| {
        let basis = Basis {
            frame_rate: wished,
            ..basis()
        };
        basis.offer(most).video.map(|video| video.max_frame_rate)
    };
    assert_eq!(offered(0, 30), Some(30), "车机没有要求时取转接盒的上限");
    assert_eq!(offered(25, 30), Some(25));
    assert_eq!(offered(30, 30), Some(30));
    assert_eq!(offered(60, 30), Some(30), "不超过转接盒的上限");
    assert_eq!(offered(300, 30), Some(30));
    assert_eq!(offered(25, 20), Some(20));
    assert_eq!(offered(1, 30), Some(1));
    assert_eq!(offered(0, 60), Some(60));
}

#[test]
fn a_car_without_a_usable_microphone_or_with_sound_elsewhere_offers_less() {
    let without_microphone = Basis {
        microphone: false,
        ..basis()
    };
    let offer = without_microphone.offer(30);
    assert!(offer.microphone.is_empty());
    assert!(!offer.audio.media.is_empty(), "声音不受麦克风的影响");

    let sound_elsewhere = Basis {
        sound: false,
        ..basis()
    };
    let offer = sound_elsewhere.offer(30);
    for lane in Lane::ALL {
        assert!(offer.audio.get(lane).is_empty(), "{lane:?}");
    }
    assert_eq!(offer.microphone, [MICROPHONE], "麦克风不受声音的影响");
    assert!(offer.video.is_some());

    // 媒体的声音只接受一种采样率时，只有媒体一路受限。
    let fixed = Basis {
        media_fixed: true,
        ..basis()
    };
    let offer = fixed.offer(30);
    assert_eq!(offer.audio.media, [format(48_000, 2), format(48_000, 1)]);
    assert_eq!(offer.audio.guidance, basis().offer(30).audio.guidance);
    // 声音经其他途径传送时，固定的采样率无关紧要。
    let neither = Basis {
        sound: false,
        media_fixed: true,
        ..basis()
    };
    assert!(neither.offer(30).audio.media.is_empty());
}

#[test]
fn a_screen_is_usable_between_the_limits_on_each_side() {
    assert_eq!((LEAST_SIDE, MOST_SIDE), (16, 16_384));
    assert!(sized(&screen(16, 16, 0)));
    assert!(sized(&screen(16_384, 16_384, 0)));
    assert!(sized(&screen(1280, 720, 0)));
    assert!(!sized(&screen(15, 720, 0)));
    assert!(!sized(&screen(1280, 15, 0)));
    assert!(!sized(&screen(16_385, 720, 0)));
    assert!(!sized(&screen(1280, 16_385, 0)));
    assert!(!sized(&screen(0, 0, 0)));
}

#[test]
fn a_screen_larger_than_a_common_size_is_also_offered_fitted_into_it() {
    // 1920×1080 本身是常见的大小：缩小到其余两种之内，宽高比不变。
    assert_eq!(
        sizes(size(1920, 1080)),
        [
            size(1920, 1080),
            size(1280, 720),
            size(800, 450),
            size(800, 480)
        ]
    );
    // 不大于任何一种常见大小的显示区域不必缩小。
    assert_eq!(
        sizes(size(800, 480)),
        [size(800, 480), size(1920, 1080), size(1280, 720)]
    );
    assert_eq!(
        sizes(size(640, 360)),
        [
            size(640, 360),
            size(1920, 1080),
            size(1280, 720),
            size(800, 480)
        ]
    );
    // 竖屏按高缩小。
    assert_eq!(
        sizes(size(1080, 1920)),
        [
            size(1080, 1920),
            size(606, 1080),
            size(404, 720),
            size(270, 480),
            size(1920, 1080),
            size(1280, 720),
            size(800, 480)
        ]
    );
    // 超宽的屏幕按宽缩小。
    assert_eq!(
        sizes(size(2560, 720)),
        [
            size(2560, 720),
            size(1920, 540),
            size(1280, 360),
            size(800, 224),
            size(1920, 1080),
            size(1280, 720),
            size(800, 480)
        ]
    );
}

#[test]
fn an_odd_side_is_offered_as_it_is_and_then_one_pixel_less() {
    assert_eq!(
        sizes(size(1919, 719)),
        [
            size(1919, 719),
            size(1918, 718),
            size(1280, 478),
            size(800, 298),
            size(1920, 1080),
            size(1280, 720),
            size(800, 480)
        ]
    );
    // 缩小的各种大小取自各边减一之后的显示区域：各边只比常见的大小多一个像素时，得到的正是常见的大小。
    assert_eq!(
        sizes(size(1921, 1081)),
        [
            size(1921, 1081),
            size(1920, 1080),
            size(1280, 720),
            size(800, 450),
            size(800, 480)
        ]
    );
    // 只有一边是奇数时，另一边不变。
    assert_eq!(sizes(size(801, 480))[..2], [size(801, 480), size(800, 480)]);
    assert_eq!(sizes(size(800, 481))[..2], [size(800, 481), size(800, 480)]);
}

#[test]
fn a_size_too_small_after_fitting_is_left_out() {
    // 极宽或极高的显示区域缩小之后，较短的一边不足下限：不列出。
    let common = [size(1920, 1080), size(1280, 720), size(800, 480)];
    assert_eq!(
        sizes(size(16_384, 16)),
        [&[size(16_384, 16)][..], &common].concat()
    );
    assert_eq!(
        sizes(size(16, 16_384)),
        [&[size(16, 16_384)][..], &common].concat()
    );
    // 恰好不小于下限的一边仍然列出。
    assert_eq!(sizes(size(1920 * 4, 64))[1], size(1920, 16));
    assert_eq!(
        sizes(size(1920 * 4, 60))[1],
        size(1920, 1080),
        "15 行不足下限"
    );
}

#[test]
fn every_size_offered_is_distinct_and_keeps_the_shape_of_the_screen() {
    let mut rng = Rng::new(17);
    let common = [size(1920, 1080), size(1280, 720), size(800, 480)];
    for _ in 0..2000 {
        let width = 16 + rng.below(4000) as u16;
        let height = 16 + rng.below(4000) as u16;
        let offered = sizes(size(width, height));
        assert_eq!(offered[0], size(width, height), "显示区域本身在最前");
        for each in common {
            assert!(offered.contains(&each), "常见的大小均在其中：{offered:?}");
        }
        for (index, each) in offered.iter().enumerate() {
            assert!(!offered[..index].contains(each), "{offered:?}");
            assert!(each.width >= 16 && each.height >= 16, "{offered:?}");
            if index == 0 || common.contains(each) {
                continue;
            }
            // 其余的各边均为偶数、不大于显示区域，宽高比与显示区域至多相差几个像素。
            assert_eq!((each.width % 2, each.height % 2), (0, 0), "{offered:?}");
            assert!(each.width <= width && each.height <= height);
            let across = i64::from(each.width) * i64::from(height);
            let along = i64::from(each.height) * i64::from(width);
            let slack = 4 * i64::from(width.max(height));
            assert!(
                (across - along).abs() <= slack,
                "{width}×{height}：{each:?}"
            );
        }
    }
}
