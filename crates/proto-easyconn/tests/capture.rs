//! 亿连视频能力协商的编解码。
//!
//! 字节布局与取值取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnFramingTests.swift`
//! 的视频配置用例。

use box_sim::Rng;
use proto_easyconn::capture::{view_offset, view_size, Config, Error, H264, MAX_STREAM_DIMENSION};

/// 按偏移手工构造一段 32 字节（可带尾部）的配置，独立于被测实现。
fn laid_out(config: &Config, trailing: usize) -> Vec<u8> {
    let mut body = vec![0u8; 32 + trailing];
    let mut put = |value: u32, offset: usize, count: usize| {
        for i in 0..count {
            body[offset + i] = (value >> (i * 8)) as u8;
        }
    };
    put(config.width, 0, 2);
    put(config.height, 2, 2);
    put(config.fps, 4, 4);
    put(config.encoder, 8, 4);
    put(config.supported_codecs, 12, 4);
    put(config.min_quality, 16, 2);
    put(config.max_quality, 18, 2);
    put(config.bit_rate, 20, 4);
    body[24] = config.cap_screen_mode as u8;
    body[25] = config.touch_mode as u8;
    body[26] = config.orientation as u8;
    body[27] = config.display_id as u8;
    body[28] = config.video_type as u8;
    body[29] = config.support_extended_protocol as u8;
    body
}

/// 一段普通的宽屏配置，供各用例改动其中一两项。
fn sample(width: u32, height: u32) -> Config {
    Config::h264(width, height)
}

fn plain(width: u32, height: u32) -> Vec<u8> {
    laid_out(&sample(width, height), 0)
}

fn parsed(config: &Config) -> Config {
    Config::parse(&laid_out(config, 0)).expect("可以读取")
}

#[test]
fn only_what_makes_the_session_impossible_is_rejected() {
    assert_eq!(Config::parse(&[0u8; 16]), Err(Error::TooShort));
    assert_eq!(Config::parse(&plain(8, 600)), Err(Error::Size));
    let not_h264 = Config {
        encoder: 1,
        ..sample(1280, 720)
    };
    assert_eq!(Config::parse(&laid_out(&not_h264, 0)), Err(Error::Encoder));

    // 帧率、码率、采集偏好、方向都是提示：无法识别的取值仍然读出。
    assert_eq!(
        parsed(&Config {
            fps: 240,
            ..sample(1280, 720)
        })
        .fps,
        240
    );
    assert_eq!(
        parsed(&Config {
            bit_rate: 50_000_000,
            ..sample(1280, 720)
        })
        .bit_rate,
        50_000_000
    );
    assert_eq!(
        parsed(&Config {
            cap_screen_mode: 0x10,
            ..sample(1280, 720)
        })
        .cap_screen_mode,
        0x10
    );
    assert_eq!(
        parsed(&Config {
            orientation: 9,
            ..sample(1280, 720)
        })
        .orientation,
        9
    );
}

#[test]
fn a_wide_screen_config_reads_the_bitrate_hint_not_a_frame_rate() {
    let config = Config::parse(&plain(1904, 672)).expect("可以读取");

    assert_eq!(config.width, 1904);
    assert_eq!(config.height, 672);
    assert_eq!(config.fps, 0, "0 表示按需拉帧");
    assert_eq!(config.bit_rate, 0x40_0000, "码率提示");
    assert_eq!(config.encoder, H264);
    assert_eq!(config.touch_mode, 1);
}

/// 一台车机实际发送的视频配置。
const SENT_BY_A_CAR: [u8; 32] = [
    0x74, 0x07, 0xA0, 0x02, 0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0, 0, 1, 1,
    0, 0, 0, 0, 0,
];

#[test]
fn every_item_of_a_config_a_car_sends_is_read() {
    let config = Config::parse(&SENT_BY_A_CAR).expect("可以读取");

    assert_eq!(
        config,
        Config {
            width: 1908,
            height: 672,
            fps: 0,
            encoder: H264,
            supported_codecs: H264,
            min_quality: 0,
            max_quality: 0,
            bit_rate: 4_194_304,
            cap_screen_mode: 0,
            touch_mode: 1,
            orientation: 1,
            display_id: 0,
            video_type: 0,
            support_extended_protocol: 0,
        }
    );
    // 虚拟车机与用例所用的普通配置，与车机实际发送的逐字节相同。
    assert_eq!(Config::h264(1908, 672).encode()[..], SENT_BY_A_CAR);
}

#[test]
fn a_config_round_trips_through_its_bytes() {
    let config = Config {
        fps: 25,
        supported_codecs: 6,
        min_quality: 0x1234,
        max_quality: 0x5678,
        cap_screen_mode: 2,
        orientation: 3,
        display_id: 4,
        video_type: 5,
        ..sample(1904, 672)
    };

    assert_eq!(config.encode().to_vec(), laid_out(&config, 0));
    assert_eq!(Config::parse(&config.encode()), Ok(config));
}

#[test]
fn a_config_with_a_trailing_identifier_reads_only_the_first_thirty_two_bytes() {
    let config = Config::parse(&laid_out(&sample(1280, 720), 8)).expect("可以读取");
    assert_eq!(config, sample(1280, 720));
}

#[test]
fn the_reply_carries_the_encoder_and_the_stream_size_and_an_extra_zero_only_with_the_extension() {
    let config = Config::parse(&plain(1280, 720)).unwrap();
    let reply = config.reply(1280, 720);
    assert_eq!(reply.len(), 8);
    // encoder(4 LE) + width(2 LE) + height(2 LE)
    assert_eq!(&reply[..], &[2, 0, 0, 0, 0x00, 0x05, 0xD0, 0x02]);

    let extended = Config {
        support_extended_protocol: 1,
        ..sample(1280, 720)
    };
    let config = Config::parse(&laid_out(&extended, 0)).unwrap();
    let reply = config.reply(1920, 720);
    assert_eq!(reply.len(), 9, "有扩展位时应答追加一个 0");
    assert_eq!(reply.last(), Some(&0));
}

#[test]
fn the_stream_size_is_floored_to_a_multiple_of_sixteen_and_scaled_under_the_cap() {
    let stream = |w, h| {
        Config::parse(&plain(w, h))
            .unwrap()
            .stream_size(MAX_STREAM_DIMENSION)
    };

    // 未超过上限：向下取为 16 的倍数。
    assert_eq!(stream(1908, 672), (1904, 672));
    assert_eq!(stream(1280, 720), (1280, 720));
    // 超过上限：先等比缩小到长边恰为 3840，再向下取整。
    assert_eq!(stream(4032, 756), (3840, 720));
    // 每边不小于 16，缩小之后不足 16 的取 16。
    assert_eq!(stream(16, 16), (16, 16));
    assert_eq!(stream(16, 4000), (16, 3840));
}

#[test]
fn no_bytes_bring_the_parser_down() {
    let mut rng = Rng::new(23);
    for _ in 0..3000 {
        let len = rng.below(48) as usize;
        let _ = Config::parse(&rng.bytes(len));
    }
}

/// 宽与高。
type Extent = (u32, u32);

/// 屏区、码流，以及按单精度、向零取整独立计算得到的视图与留边。
const VIEWS: [(Extent, Extent, Extent, Extent); 15] = [
    ((1908, 672), (1904, 672), (1904, 672), (2, 0)),
    ((2016, 756), (2016, 752), (2016, 752), (0, 2)),
    ((1920, 720), (1920, 720), (1920, 720), (0, 0)),
    ((1000, 500), (992, 496), (1000, 500), (0, 0)),
    ((1004, 500), (992, 496), (1000, 500), (2, 0)),
    ((2348, 816), (2336, 816), (2336, 816), (6, 0)),
    ((720, 1280), (720, 1280), (720, 1280), (0, 0)),
    ((1908, 672), (1280, 720), (1194, 672), (357, 0)),
    ((1908, 672), (384, 672), (384, 672), (762, 0)),
    ((1907, 672), (1904, 672), (1904, 672), (1, 0)),
    ((4032, 756), (3840, 720), (4031, 756), (0, 0)),
    ((720, 1284), (720, 1280), (720, 1280), (0, 2)),
    ((1024, 600), (1024, 592), (1024, 592), (0, 4)),
    ((801, 481), (800, 480), (801, 480), (0, 0)),
    ((3000, 1000), (2992, 992), (3000, 994), (0, 3)),
];

#[test]
fn the_view_is_the_stream_scaled_into_the_area_in_single_precision() {
    for (area, stream, view, _) in VIEWS {
        assert_eq!(
            view_size(area, stream),
            view,
            "屏区 {area:?}，码流 {stream:?}"
        );
    }
    // 其中一项是单精度运算特有的结果：乘积略小于 4032，向零取整为 4031。
    assert_eq!(view_size((4032, 756), (3840, 720)).0, 4031);
}

#[test]
fn the_margin_is_half_of_what_the_view_leaves_and_only_on_one_side() {
    for (area, stream, _, margin) in VIEWS {
        assert_eq!(
            view_offset(area, stream),
            margin,
            "屏区 {area:?}，码流 {stream:?}"
        );
        assert!(margin.0 == 0 || margin.1 == 0, "只有一个方向留边");
    }
}

#[test]
fn a_stream_without_a_size_leaves_the_view_as_the_area() {
    assert_eq!(view_size((800, 480), (0, 0)), (800, 480));
    assert_eq!(view_size((800, 480), (0, 480)), (800, 480));
    assert_eq!(view_size((800, 480), (800, 0)), (800, 480));
    assert_eq!(view_offset((800, 480), (0, 0)), (0, 0));
}

#[test]
fn the_view_never_exceeds_the_area_whatever_the_sizes() {
    let mut rng = Rng::new(29);
    for _ in 0..20_000 {
        let area = (1 + rng.below(5000) as u32, 1 + rng.below(5000) as u32);
        let stream = (rng.below(5000) as u32, rng.below(5000) as u32);
        let view = view_size(area, stream);
        assert!(
            view.0 <= area.0 && view.1 <= area.1,
            "屏区 {area:?}，码流 {stream:?}，视图 {view:?}"
        );
        // 至少有一个方向恰好铺满屏区。
        assert!(view.0 == area.0 || view.1 == area.1);
        let margin = view_offset(area, stream);
        assert_eq!(margin, ((area.0 - view.0) / 2, (area.1 - view.1) / 2));
    }
}

#[test]
fn the_view_matches_the_stream_the_reply_would_carry() {
    // 协商得出的码流还原到原来的屏幕区域：至多留下不足 16 像素的边，或（超过上限时）被等比放大。
    for (width, height) in [
        (1908, 672),
        (2016, 756),
        (1280, 720),
        (800, 480),
        (1024, 600),
    ] {
        let config = Config::parse(&plain(width, height)).unwrap();
        let stream = config.stream_size(MAX_STREAM_DIMENSION);
        let view = view_size((width, height), stream);
        let margin = view_offset((width, height), stream);
        assert!(
            margin.0 < 8 && margin.1 < 8,
            "{width}×{height}：{view:?} {margin:?}"
        );
    }
}
