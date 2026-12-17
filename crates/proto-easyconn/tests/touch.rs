//! 车机在控制端口上回传的触控与按键的编解码。
//!
//! 取值取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnTouchTests.swift`。

use box_model::input::Key;
use box_sim::Rng;
use proto_easyconn::touch::{key, Event, Phase, Touch, COMMAND, MAX_SLOT, MIN_BODY};

/// 按偏移手工构造的包体：事件种类、横坐标、纵坐标、手指编号、键码，其后是八字节时间戳。
fn body(kind: u16, x: u16, y: u16, slot: u16, code: u16) -> Vec<u8> {
    let mut body = Vec::new();
    for field in [kind, x, y, slot, code] {
        body.extend(field.to_le_bytes());
    }
    body.extend([0x78, 0x56, 0x34, 0x12, 0, 0, 0, 0]);
    body
}

fn touch(phase: Phase, x: i16, y: i16, slot: u16) -> Event {
    Event::Touch(Touch { phase, x, y, slot })
}

#[test]
fn the_command_and_the_shortest_body_are_fixed() {
    assert_eq!(COMMAND, 0x20);
    assert_eq!(MIN_BODY, 10);
    assert_eq!(MAX_SLOT, 9);
}

#[test]
fn the_three_phases_of_a_touch_are_read_by_their_number_on_the_wire() {
    // 触控包中键码字段没有定义，须忽略。
    assert_eq!(
        Event::parse(&body(1, 10, 20, 0, 0xBEEF)),
        Some(touch(Phase::Up, 10, 20, 0))
    );
    assert_eq!(
        Event::parse(&body(2, 10, 20, 0, 0xBEEF)),
        Some(touch(Phase::Down, 10, 20, 0))
    );
    assert_eq!(
        Event::parse(&body(3, 10, 20, 0, 0xBEEF)),
        Some(touch(Phase::Move, 10, 20, 0))
    );
    assert_eq!(
        Event::parse(&body(2, 1008, 378, 0, 0)),
        Some(touch(Phase::Down, 1008, 378, 0))
    );
}

#[test]
fn each_finger_carries_its_own_number() {
    assert_eq!(
        Event::parse(&body(2, 300, 200, 1, 0)),
        Some(touch(Phase::Down, 300, 200, 1))
    );
    assert_eq!(
        Event::parse(&body(3, 310, 190, 7, 0)),
        Some(touch(Phase::Move, 310, 190, 7))
    );
}

#[test]
fn the_coordinates_are_signed() {
    // 按无符号数读取时 -2 会变成 65534，落到另一侧的边缘。
    let mut wire = body(2, 0, 0, 0, 0xFFFF);
    wire[2..4].copy_from_slice(&[0xFE, 0xFF]);
    wire[4..6].copy_from_slice(&[0xFD, 0xFF]);

    assert_eq!(Event::parse(&wire), Some(touch(Phase::Down, -2, -3, 0)));
}

#[test]
fn a_system_key_carries_its_code_where_a_touch_has_none() {
    assert_eq!(
        Event::parse(&body(4, 0, 0, 0, 0x414)),
        Some(Event::Key(0x414))
    );
    // 按键包的坐标与手指编号没有意义。
    assert_eq!(
        Event::parse(&body(4, 77, 88, 99, 0x412)),
        Some(Event::Key(0x412))
    );
}

#[test]
fn the_timestamp_at_the_end_is_optional() {
    let finger = body(2, 300, 200, 3, 0xBEEF);
    let pressed = body(4, 0, 0, 0, 0xBEEF);
    assert_eq!(finger.len(), 18);

    for length in [10, 11, 17, 18, 26] {
        let mut padded = finger.clone();
        padded.extend([0u8; 8]);
        assert_eq!(
            Event::parse(&padded[..length]),
            Some(touch(Phase::Down, 300, 200, 3)),
            "{length} 字节的触控"
        );
        let mut padded = pressed.clone();
        padded.extend([0u8; 8]);
        assert_eq!(
            Event::parse(&padded[..length]),
            Some(Event::Key(0xBEEF)),
            "{length} 字节的按键"
        );
    }
}

#[test]
fn a_body_that_is_too_short_or_of_an_unknown_kind_is_not_read() {
    assert_eq!(Event::parse(&body(0, 1, 1, 0, 0)), None);
    assert_eq!(Event::parse(&body(5, 1, 1, 0, 0)), None);
    assert_eq!(Event::parse(&body(0x0102, 1, 1, 0, 0)), None);
    assert_eq!(Event::parse(&body(2, 5, 6, 1, 0)[..9]), None);
    assert_eq!(Event::parse(&[]), None);
}

#[test]
fn what_is_written_is_eighteen_bytes_and_reads_back_the_same() {
    let events = [
        touch(Phase::Down, 474, 166, 0),
        touch(Phase::Move, -2, -3, 9),
        touch(Phase::Up, i16::MAX, i16::MIN, 4),
        Event::Key(0x414),
        Event::Key(0xFFFF),
    ];

    for event in events {
        let wire = event.encode();
        assert_eq!(wire.len(), 18);
        assert_eq!(Event::parse(&wire), Some(event), "{event:?}");
    }
    assert_eq!(
        touch(Phase::Down, 474, 166, 3).encode().to_vec(),
        [2, 0, 0xDA, 0x01, 0xA6, 0x00, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        Event::Key(0x414).encode().to_vec(),
        [4, 0, 0, 0, 0, 0, 0, 0, 0x14, 0x04, 0, 0, 0, 0, 0, 0, 0, 0]
    );
}

#[test]
fn the_key_codes_cover_the_known_range_and_nothing_else() {
    let expected = [
        (0x412, Key::Home),
        (0x413, Key::Menu),
        (0x414, Key::Back),
        (0x415, Key::VolumeUp),
        (0x416, Key::VolumeDown),
        (0x417, Key::Play),
        (0x418, Key::Pause),
        (0x419, Key::Stop),
        (0x420, Key::Next),
        (0x421, Key::Previous),
        (0x422, Key::Rewind),
        (0x423, Key::FastForward),
        (0x424, Key::Mute),
        (0x426, Key::Up),
        (0x427, Key::Down),
        (0x428, Key::Left),
        (0x429, Key::Right),
    ];

    for (code, mapped) in expected {
        assert_eq!(key(code), Some(mapped), "{code:#x}");
    }
    let known = (0..=u16::MAX).filter(|code| key(*code).is_some()).count();
    assert_eq!(known, expected.len());
    // 0x41A 到 0x41F 空缺；电源键（0x425）在模型中没有对应的键。
    assert_eq!(key(0x41A), None);
    assert_eq!(key(0x425), None);
    assert_eq!(key(0x999), None);
}

#[test]
fn no_bytes_bring_the_reader_down() {
    let mut rng = Rng::new(61);
    for _ in 0..5000 {
        let len = rng.below(30) as usize;
        let _ = Event::parse(&rng.bytes(len));
    }
}
