//! 由车机的报告得出的各项结论。

use core::time::Duration;

use box_model::audio::Format;
use box_model::video::{Codec, Size};
use proto_easyconn::audio::{self, Routing};
use proto_easyconn::capture::Config;
use proto_easyconn::car::{
    Car, Medium, Picture, QUIET_LONGEST, QUIET_SHORTEST, QUIET_WIRED, QUIET_WIRELESS,
};
use proto_easyconn::client_info::{CarInfo, Declared};
use proto_easyconn::microphone;

/// 握手中声明了这些内容的车机。
fn declaring(json: &str) -> Car {
    let mut car = Car::default();
    car.declare(CarInfo::parse(json.as_bytes()).expect("是对象").declared);
    car
}

/// 给出了该视频配置的车机。
fn configured(config: Config) -> Car {
    let mut car = Car::default();
    car.configure(config);
    car
}

#[test]
fn nothing_can_be_offered_before_the_car_gives_its_video_config() {
    assert_eq!(Car::default().picture(), None);
    assert_eq!(Car::default().offer(30), None);
    assert_eq!(
        declaring(r#"{"supportScreenTouch":true,"supportMic":true}"#).offer(30),
        None
    );
}

#[test]
fn the_picture_is_the_size_the_car_asks_for_aligned_to_macroblocks() {
    for (asked, stream) in [
        ((1908, 672), (1904, 672)),
        ((1280, 720), (1280, 720)),
        // 竖屏的车机。
        ((1080, 1920), (1072, 1920)),
        // 边长超过上限时先等比缩小。
        ((7680, 2160), (3840, 1072)),
    ] {
        let car = configured(Config::h264(asked.0, asked.1));

        let size = Size {
            width: stream.0,
            height: stream.1,
        };
        assert_eq!(
            car.picture(),
            Some(Picture {
                requested: asked,
                stream: size,
            })
        );
        let video = car.offer(30).and_then(|offer| offer.video).expect("有画面");
        assert_eq!(video.sizes, [size]);
        assert_eq!(video.codecs, [Codec::H264]);
    }
}

#[test]
fn the_frame_rate_is_the_lower_of_what_the_car_asks_and_what_the_box_allows() {
    let rate = |asked: u32, most: u8| {
        configured(Config {
            fps: asked,
            ..Config::h264(1280, 720)
        })
        .frame_rate(most)
    };

    // 零表示车机不作限定。
    assert_eq!(rate(0, 30), 30);
    assert_eq!(rate(25, 30), 25);
    assert_eq!(rate(1, 30), 1);
    assert_eq!(rate(60, 30), 30);
    assert_eq!(rate(60, 60), 60);
    assert_eq!(rate(100_000, 60), 60);
    // 车机尚未给出视频配置。
    assert_eq!(Car::default().frame_rate(24), 24);
}

#[test]
fn touch_and_the_microphone_follow_what_the_car_declares_and_are_assumed_when_it_says_nothing() {
    let speech: Vec<Format> = microphone::formats();
    for (declared, touch, heard) in [
        ("{}", true, true),
        (
            r#"{"supportScreenTouch":true,"supportMic":true}"#,
            true,
            true,
        ),
        (r#"{"supportScreenTouch":false}"#, false, true),
        (r#"{"supportMic":false}"#, true, false),
        (
            r#"{"supportScreenTouch":false,"supportMic":false}"#,
            false,
            false,
        ),
    ] {
        let mut car = declaring(declared);
        car.configure(Config::h264(1280, 720));

        let offer = car.offer(30).expect("有视频配置");

        assert_eq!(car.touch(), touch, "{declared}");
        assert_eq!(offer.inputs.touch, touch, "{declared}");
        assert!(offer.inputs.keys);
        assert!(offer.inputs.rotary);
        let expected = if heard { speech.clone() } else { Vec::new() };
        assert_eq!(car.microphone(), expected, "{declared}");
        assert_eq!(offer.microphone, expected, "{declared}");
    }
    // 车机尚未声明任何内容。
    assert!(Car::default().touch());
    assert_eq!(Car::default().microphone(), speech);
}

#[test]
fn every_lane_of_sound_is_offered_in_the_formats_the_car_plays() {
    let offer = configured(Config::h264(1280, 720))
        .offer(30)
        .expect("有视频配置");

    for lane in [
        &offer.audio.media,
        &offer.audio.guidance,
        &offer.audio.voice,
        &offer.audio.call,
    ] {
        assert_eq!(*lane, audio::formats());
    }
}

#[test]
fn the_car_is_given_up_after_the_limit_it_declares_within_bounds() {
    let seconds = Duration::from_secs;
    assert_eq!((QUIET_WIRELESS, QUIET_WIRED), (seconds(9), seconds(6)));
    assert_eq!((QUIET_SHORTEST, QUIET_LONGEST), (seconds(6), seconds(60)));

    for (declared, wireless, wired) in [
        ("{}", 9, 6),
        (
            r#"{"socketTimeoutPeriodWifi":9,"socketTimeoutPeriod":null}"#,
            9,
            6,
        ),
        (r#"{"socketTimeoutPeriodWifi":20}"#, 20, 6),
        (r#"{"socketTimeoutPeriod":15}"#, 9, 15),
        (
            r#"{"socketTimeoutPeriodWifi":20,"socketTimeoutPeriod":15}"#,
            20,
            15,
        ),
        // 过短与过长的时限限定在范围之内。
        (
            r#"{"socketTimeoutPeriodWifi":0,"socketTimeoutPeriod":5}"#,
            6,
            6,
        ),
        (
            r#"{"socketTimeoutPeriodWifi":6,"socketTimeoutPeriod":60}"#,
            6,
            60,
        ),
        (
            r#"{"socketTimeoutPeriodWifi":61,"socketTimeoutPeriod":86400}"#,
            60,
            60,
        ),
        // 负数不是时限，按没有声明对待。
        (
            r#"{"socketTimeoutPeriodWifi":-1,"socketTimeoutPeriod":-20}"#,
            9,
            6,
        ),
    ] {
        let car = declaring(declared);
        assert_eq!(car.quiet(Medium::Wireless), seconds(wireless), "{declared}");
        assert_eq!(car.quiet(Medium::Wired), seconds(wired), "{declared}");
    }
    assert_eq!(Car::default().quiet(Medium::Wireless), QUIET_WIRELESS);
    assert_eq!(Car::default().quiet(Medium::Wired), QUIET_WIRED);
}

#[test]
fn a_later_report_replaces_the_earlier_one_of_its_kind() {
    let mut car = declaring(r#"{"supportMic":false,"socketTimeoutPeriodWifi":20}"#);
    car.configure(Config::h264(1280, 720));

    let earlier = Routing {
        music: Some(false),
        ..Routing::default()
    };
    let later = Routing {
        prompt: Some(true),
        ..Routing::default()
    };
    assert_eq!(car.routing(), None);
    car.route(earlier);

    car.declare(Declared::default());
    car.configure(Config::h264(800, 480));
    car.route(later);

    assert_eq!(car.routing(), Some(later));
    assert_eq!(car.microphone(), microphone::formats());
    assert_eq!(car.quiet(Medium::Wireless), QUIET_WIRELESS);
    assert_eq!(
        car.picture().map(|picture| picture.requested),
        Some((800, 480))
    );
}
