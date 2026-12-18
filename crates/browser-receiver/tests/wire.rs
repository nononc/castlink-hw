//! 页面与转接盒之间的消息：媒体之前的各个字节；写出的控制消息的内容；页面发来的各种消息被读出，
//! 不可用的内容按约定处置，任意的文字不会使读取 panic。

use box_model::audio::{Format, Lane};
use box_model::video::Size;
use box_sim::{sweep, Rng};
use browser_receiver::wire::{
    end, format, hello, inbound, pong, sound, stream, timed, whole, Decoder, End, Inbound, Point,
    View, AUDIO, FRAGMENT_DELTA, FRAGMENT_KEY, INIT, MOST_POINTS, MOST_SIDE, VIDEO_DELTA,
    VIDEO_KEY,
};
use serde_json::{json, Value};

#[test]
fn media_starts_with_its_kind_and_a_big_endian_time() {
    assert_eq!(
        timed(VIDEO_KEY, 0x0102_0304_0506_0708),
        [1, 1, 2, 3, 4, 5, 6, 7, 8]
    );
    assert_eq!(timed(FRAGMENT_DELTA, 1), [6, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(
        [
            VIDEO_KEY,
            VIDEO_DELTA,
            AUDIO,
            INIT,
            FRAGMENT_KEY,
            FRAGMENT_DELTA
        ],
        [1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn sound_says_its_time_rate_channels_and_lane() {
    let stereo = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    assert_eq!(
        sound(0x0A0B, stereo, Lane::Guidance),
        [3, 0, 0, 0, 0, 0, 0, 0x0A, 0x0B, 0x00, 0x00, 0xBB, 0x80, 2, 1]
    );
    // 各路的编号互不相同；编号 2 留给页面另行处置的一种声音，不使用。
    assert_eq!(Lane::ALL.map(stream), [0, 1, 3, 4]);
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("写出的是 JSON")
}

#[test]
fn the_messages_to_the_page_say_what_the_page_reads() {
    assert_eq!(
        parsed(&hello("1a2b3c4d", true)),
        json!({"type": "hello", "page": "1a2b3c4d", "showTouches": true, "audio": true, "securePort": 0})
    );
    assert_eq!(parsed(&hello("x", false))["audio"], json!(false));

    let size = Size {
        width: 1904,
        height: 672,
    };
    assert_eq!(
        parsed(&format(
            Decoder::Segments,
            "avc1.640020",
            size,
            30,
            "前排的屏"
        )),
        json!({
            "type": "format", "decoder": "mse", "codec": "avc1.640020", "description": "",
            "width": 1904, "height": 672, "fps": 30, "name": "前排的屏",
        })
    );
    assert_eq!(
        parsed(&format(Decoder::Frames, "avc1", size, 60, ""))["decoder"],
        json!("webcodecs")
    );
    assert_eq!(
        parsed(&pong(1234.5, 99)),
        json!({"type": "pong", "t0": 1234.5, "s": 99})
    );
    assert_eq!(
        parsed(&end(End::Stopped)),
        json!({"type": "end", "code": "stopped"})
    );
    assert_eq!(parsed(&end(End::NotStarted))["code"], json!("not-started"));
}

#[test]
fn the_page_says_it_is_ready_with_its_decoder_and_window() {
    let ready = r#"{"type":"ready","decoder":"webcodecs","viewer":"a","h265":false,"viewW":640,"viewH":360.4,"dpr":2}"#;
    assert_eq!(
        inbound(ready),
        Some(Inbound::Ready {
            decoder: Decoder::Frames,
            view: Some(View {
                width: 1280,
                height: 721
            })
        })
    );
    // 途径没有给出、或不是逐帧解码时，按分片的 MP4 处置；窗口没有给出时没有。
    for text in [
        r#"{"type":"ready"}"#,
        r#"{"type":"ready","decoder":"mse"}"#,
        r#"{"type":"ready","decoder":7,"viewW":0,"viewH":360}"#,
        r#"{"type":"ready","decoder":"other","viewW":640}"#,
        r#"{"type":"ready","viewW":"640","viewH":"360"}"#,
    ] {
        let expected = Inbound::Ready {
            decoder: Decoder::Segments,
            view: None,
        };
        assert_eq!(inbound(text), Some(expected), "{text}");
    }
}

fn window(text: &str) -> View {
    match inbound(text) {
        Some(Inbound::Ready {
            view: Some(view), ..
        }) => view,
        other => panic!("应当给出窗口：{other:?}"),
    }
}

#[test]
fn the_window_is_counted_in_screen_pixels_within_bounds() {
    let sized = |ratio: &str| {
        window(&format!(
            r#"{{"type":"ready","viewW":100,"viewH":50,"dpr":{ratio}}}"#
        ))
    };
    assert_eq!((sized("1.5").width, sized("1.5").height), (150, 75));
    assert_eq!(sized("0.25").width, 25);
    assert_eq!(sized("8").width, 800);
    // 不在 0.25 与 8 之间、不是数的比例按 1 计。
    for odd in ["0.2", "8.5", "-1", "\"2\"", "null"] {
        assert_eq!(sized(odd).width, 100, "{odd}");
    }
    // 一条边至多 16384 个像素，至少一个。
    let huge = window(r#"{"type":"ready","viewW":99999,"viewH":1,"dpr":0.25}"#);
    assert_eq!((huge.width, huge.height), (MOST_SIDE, 1));
    assert_eq!(MOST_SIDE, 16_384);
}

#[test]
fn the_whole_part_of_a_number_is_taken_without_overflow() {
    assert_eq!(whole(0.0, 10), 0);
    assert_eq!(whole(0.99, 10), 0);
    assert_eq!(whole(-5.0, 10), 0);
    assert_eq!(whole(f64::NAN, 10), 0);
    assert_eq!(whole(1.0, 10), 1);
    assert_eq!(whole(1.99, 10), 1);
    assert_eq!(whole(9.999, 10), 9);
    assert_eq!(whole(10.0, 10), 10);
    assert_eq!(whole(1e300, 10), 10);
    assert_eq!(whole(f64::INFINITY, 10), 10);
    assert_eq!(whole(65_535.5, 65_535), 65_535);
    assert_eq!(whole(4_294_967_294.7, u32::MAX), 4_294_967_294);
    assert_eq!(whole(123_456.789, u32::MAX), 123_456);
    sweep(1..40, |seed| {
        let value = Rng::new(seed).below(1 << 31);
        let number = value as f64 + 0.25;
        assert_eq!(u64::from(whole(number, u32::MAX)), value.max(1));
    });
}

#[test]
fn a_ping_carries_the_time_the_page_asked_at() {
    assert_eq!(
        inbound(r#"{"type":"ping","t0":123456.5}"#),
        Some(Inbound::Ping { asked: 123_456.5 })
    );
    assert_eq!(inbound(r#"{"type":"ping"}"#), None, "没有时刻");
    assert_eq!(inbound(r#"{"type":"ping","t0":"1"}"#), None);
    assert_eq!(
        inbound(r#"{"type":"ping","t0":1e999}"#),
        None,
        "超出可表示的范围"
    );
}

#[test]
fn touches_list_the_points_pressed_now() {
    let text = r#"{"type":"touches","points":[{"id":3,"x":0.25,"y":0.75},{"id":-1,"x":1,"y":0}]}"#;
    assert_eq!(
        inbound(text),
        Some(Inbound::Touches(vec![
            Point {
                id: 3,
                x: 0.25,
                y: 0.75
            },
            Point {
                id: -1,
                x: 1.0,
                y: 0.0
            },
        ]))
    );
    // 没有触点、没有给出列表：全部抬起。
    assert_eq!(
        inbound(r#"{"type":"touches","points":[]}"#),
        Some(Inbound::Touches(vec![]))
    );
    assert_eq!(
        inbound(r#"{"type":"touches"}"#),
        Some(Inbound::Touches(vec![]))
    );
    // 位置不是有限的数的触点不予采用；编号不是整数时按零计。
    let odd = r#"{"type":"touches","points":[{"id":1,"x":"a","y":0},{"id":1.5,"x":0.5,"y":0.5},{"x":0.1,"y":0.2},7]}"#;
    assert_eq!(
        inbound(odd),
        Some(Inbound::Touches(vec![
            Point {
                id: 0,
                x: 0.5,
                y: 0.5
            },
            Point {
                id: 0,
                x: 0.1,
                y: 0.2
            },
        ]))
    );
}

#[test]
fn only_so_many_points_are_taken_from_one_message() {
    let points: Vec<Value> = (0..MOST_POINTS + 5)
        .map(|id| json!({"id": id, "x": 0.5, "y": 0.5}))
        .collect();
    let text = json!({"type": "touches", "points": points}).to_string();

    let Some(Inbound::Touches(taken)) = inbound(&text) else {
        panic!("应当读出触点");
    };

    assert_eq!(taken.len(), MOST_POINTS);
    assert_eq!(MOST_POINTS, 10);

    // 只看前十项：其中无法读出的一项不以其后的补足。
    let mut points = points;
    points[0] = json!(7);
    let text = json!({"type": "touches", "points": points}).to_string();
    let Some(Inbound::Touches(taken)) = inbound(&text) else {
        panic!("应当读出触点");
    };
    let ids: Vec<i64> = taken.iter().map(|point| point.id).collect();
    assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7, 8, 9]);
}

#[test]
fn the_other_kinds_are_read_and_unknown_ones_are_not() {
    assert_eq!(inbound(r#"{"type":"keyframe"}"#), Some(Inbound::Keyframe));
    assert_eq!(
        inbound(r#"{"type":"report","framesIn":10,"status":"x"}"#),
        Some(Inbound::Report)
    );
    for text in [
        "",
        "not json",
        "[]",
        "7",
        "{}",
        r#"{"type":7}"#,
        r#"{"type":"other"}"#,
        r#"{"type":"READY"}"#,
    ] {
        assert_eq!(inbound(text), None, "{text}");
    }
}

#[test]
fn arbitrary_text_never_panics() {
    sweep(300..360, |seed| {
        let mut rng = Rng::new(seed);
        let pieces = [
            "{",
            "}",
            "[",
            "]",
            "\"type\"",
            ":",
            "\"ready\"",
            "\"touches\"",
            "\"points\"",
            ",",
            "1e308",
            "-0",
            "null",
            "\"viewW\"",
            "\"x\"",
            "\"y\"",
            "\"id\"",
            "9999999999999999999",
        ];
        let count = rng.below(24) as usize;
        let text: String = (0..count)
            .map(|_| pieces[rng.below(pieces.len() as u64) as usize])
            .collect();
        let _ = inbound(&text);
    });
}
