//! 经低功耗蓝牙协商热点时的线上格式：帧、内容的变换、分片与重组。
//!
//! 其中的字节对照取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnBluetoothLinkTests.swift`。

use box_sim::Rng;
use box_types::attribute::Characteristic;
use bytes::{Bytes, BytesMut};
use proto_easyconn::ble::wire::{
    chunk, decoded, encode, transform, wiring, Coding, Event, Frame, Reassembler, Rejection,
    TooLong, Wiring, B362, B363, B364, CHUNK, HEAD, MAX_PAYLOAD, OVERHEAD,
};

fn frame(command: u8, payload: &[u8]) -> Frame {
    Frame {
        command,
        payload: Bytes::copy_from_slice(payload),
    }
}

fn wire(command: u8, payload: &[u8], coding: Coding) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(&frame(command, payload), coding, &mut out).expect("一帧可以容纳该内容");
    out.to_vec()
}

fn plain(command: u8, text: &str) -> Vec<u8> {
    wire(command, text.as_bytes(), Coding::Plain)
}

fn hex(bytes: &[u8]) -> String {
    let digits: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    digits.join(" ")
}

/// 把 `bytes` 按分块的规则切分。
fn chunks(bytes: &[u8], maximum: usize) -> Vec<Vec<u8>> {
    let mut rest = bytes;
    let mut pieces = Vec::new();
    while !rest.is_empty() {
        let size = chunk(rest, maximum);
        assert!(size > 0, "每一块至少取一个字节");
        let (piece, later) = rest.split_at(size);
        pieces.push(piece.to_vec());
        rest = later;
    }
    pieces
}

fn lengths(pieces: &[Vec<u8>]) -> Vec<usize> {
    pieces.iter().map(Vec::len).collect()
}

/// 把 `stream` 按每块 `size` 字节送入一个新的重组器。
fn reassembled(stream: &[u8], size: usize) -> (Vec<Event>, usize) {
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    for piece in stream.chunks(size) {
        reassembler.receive(piece, &mut events);
    }
    (events, reassembler.pending())
}

fn got(command: u8, text: &str) -> Event {
    Event::Frame(frame(command, text.as_bytes()))
}

#[test]
fn a_frame_is_head_command_length_payload_checksum_tail() {
    // 请求车机建网的一帧没有内容。
    assert_eq!(hex(&wire(0x50, &[], Coding::Plain)), "24 50 04 70 0a");
    // 0x24 ^ 0x30 ^ 0x06 ^ 0x7b ^ 0x7d = 0x14。
    let encoded = wire(0x30, &[0x7B, 0x7D], Coding::Plain);
    assert_eq!(hex(&encoded), "24 30 06 7b 7d 14 0a");
    assert_eq!(encoded.len(), 2 + OVERHEAD);
}

#[test]
fn the_payload_fits_up_to_251_bytes_and_no_more() {
    let longest = wire(1, &[0x41; MAX_PAYLOAD], Coding::Plain);
    assert_eq!((longest.len(), longest[2]), (256, 255));

    let mut out = BytesMut::new();
    let too_long = frame(1, &[0x41; MAX_PAYLOAD + 1]);
    assert_eq!(encode(&too_long, Coding::Plain, &mut out), Err(TooLong));
    assert!(out.is_empty());
}

#[test]
fn chunks_are_at_most_twenty_bytes_whatever_the_link_allows() {
    let bytes: Vec<u8> = (0..45).map(|index| 0x41 + index).collect();

    assert_eq!(lengths(&chunks(&bytes, 182)), [20, 20, 5]);
    assert_eq!(lengths(&chunks(&bytes, 20)), [20, 20, 5]);
    assert_eq!(lengths(&chunks(&bytes, 18)), [18, 18, 9]);
    assert_eq!(chunks(&bytes, 0).len(), 45);
    assert_eq!(chunks(&bytes, 182).concat(), bytes);
    assert_eq!(chunk(&[], 20), 0);
}

#[test]
fn no_chunk_after_the_first_starts_with_the_head_byte_when_that_can_be_avoided() {
    // 下标 20 的字节恰为帧头字节：上一块少取一个。
    let one = plain(0x52, r#"{"pwd":"012345678$abc","ssid":"x"}"#);
    assert_eq!(one[20], HEAD);
    let pieces = chunks(&one, 20);
    assert_eq!(lengths(&pieces), [19, 20]);
    assert_eq!(pieces.concat(), one);

    // 连续两个位于块首：少取两个。
    let two = plain(0x52, r#"{"pwd":"01234567$$abc","ssid":"x"}"#);
    assert_eq!([two[19], two[20]], [HEAD, HEAD]);
    assert_eq!(lengths(&chunks(&two, 20)), [18, 20, 1]);

    // 一整块均为该字节：无法避开，按原样取。
    let mut run = vec![0x41];
    run.extend([HEAD; 60]);
    let pieces = chunks(&run, 20);
    assert_eq!(pieces.concat(), run);
    assert!(pieces.iter().all(|piece| (1..=20).contains(&piece.len())));
}

#[test]
fn any_bytes_are_cut_without_loss_and_the_rule_is_broken_only_when_it_must_be() {
    let mut rng = Rng::new(5);
    for _ in 0..500 {
        let len = rng.below(257) as usize;
        let bytes: Vec<u8> = (0..len)
            .map(|_| match rng.below(2) {
                0 => HEAD,
                _ => rng.below(256) as u8,
            })
            .collect();
        let size = 1 + rng.below(30) as usize;
        let limit = size.min(CHUNK);

        let pieces = chunks(&bytes, size);

        assert_eq!(pieces.concat(), bytes);
        assert!(pieces
            .iter()
            .all(|piece| (1..=limit).contains(&piece.len())));
        let mut offset = 0;
        for piece in &pieces {
            if offset > 0 && piece[0] == HEAD {
                // 不符合规则的块：它之前的一块除第一个字节之外全是帧头字节，无法回退。
                assert!(offset >= limit);
                assert!(bytes[offset - limit + 1..offset]
                    .iter()
                    .all(|byte| *byte == HEAD));
            }
            offset += piece.len();
        }
    }
}

#[test]
fn frames_come_back_however_the_chunks_are_cut() {
    let mut stream = plain(0x30, r#"{"uuid":"HU-1","supportFunction":3}"#);
    stream.extend(plain(0x50, r#"{"status":1}"#));
    let expected = vec![
        got(0x30, r#"{"uuid":"HU-1","supportFunction":3}"#),
        got(0x50, r#"{"status":1}"#),
    ];

    for size in [1, 2, 7, 20, 64, 512] {
        assert_eq!(
            reassembled(&stream, size),
            (expected.clone(), 0),
            "每块 {size} 字节"
        );
    }
}

#[test]
fn a_head_byte_at_the_start_of_a_chunk_inside_a_frame_does_not_restart_it() {
    let text = r#"{"pwd":"ab$cd","uuid":"x"}"#;
    let stream = plain(0x30, text);
    let cut = 1 + stream[1..]
        .iter()
        .position(|byte| *byte == HEAD)
        .expect("内容中有该字节");
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();

    reassembler.receive(&stream[..cut], &mut events);
    assert_eq!(events, []);
    reassembler.receive(&stream[cut..], &mut events);

    assert_eq!(events, [got(0x30, text)]);
}

#[test]
fn a_frame_abandoned_halfway_gives_way_to_the_next_one_starting_a_chunk() {
    let abandoned = plain(0x30, r#"{"uuid":"this one is never finished"}"#);
    let next = plain(0x50, r#"{"status":2}"#);
    let expected = [
        Event::Rejected(Rejection::Abandoned),
        got(0x50, r#"{"status":2}"#),
    ];

    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    reassembler.receive(&abandoned[..20], &mut events);
    assert_eq!(events, []);
    reassembler.receive(&next, &mut events);
    assert_eq!(events, expected);
    assert_eq!(reassembler.pending(), 0);

    // 新的一帧自身也分为若干块：收齐的一块到达时才被识别。
    let mut slow = Reassembler::new();
    let mut events = Vec::new();
    slow.receive(&abandoned[..20], &mut events);
    slow.receive(&next[..10], &mut events);
    assert_eq!(events, []);
    slow.receive(&next[10..], &mut events);
    assert_eq!(events, expected);
}

#[test]
fn broken_frames_are_dropped_and_the_next_good_one_is_still_read() {
    let good = plain(0x50, r#"{"status":0}"#);
    let good_event = got(0x50, r#"{"status":0}"#);
    let followed = |mut broken: Vec<u8>| {
        broken.extend(&good);
        reassembled(&broken, 512).0
    };

    let mut bad_checksum = plain(0x30, "{}");
    let at = bad_checksum.len() - 2;
    bad_checksum[at] ^= 0x01;
    assert_eq!(
        followed(bad_checksum),
        [Event::Rejected(Rejection::Checksum), good_event.clone()]
    );

    let mut bad_tail = plain(0x30, "{}");
    let at = bad_tail.len() - 1;
    bad_tail[at] = 0x0D;
    assert_eq!(
        followed(bad_tail),
        [Event::Rejected(Rejection::Tail), good_event.clone()]
    );

    assert_eq!(
        followed(vec![HEAD, 0x30, 0x03]),
        [Event::Rejected(Rejection::Length), good_event.clone()]
    );

    // 帧之前的杂散字节不构成一段，直接跳过。
    assert_eq!(followed(vec![0x00, 0xFF, 0x0A]), [good_event]);
}

#[test]
fn bytes_that_never_make_a_frame_are_not_kept_forever() {
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    reassembler.receive(&[HEAD, 0x30, 0xFF], &mut events);
    for _ in 0..40 {
        reassembler.receive(&[0x41; 20], &mut events);
        assert!(reassembler.pending() < 256);
    }
    // 假帧头在收到它声明的长度之后即被判定，没有无限等待；其后不含帧头的字节不保留。
    assert_eq!(events, [Event::Rejected(Rejection::Checksum)]);
    assert_eq!(reassembler.pending(), 0);

    // 全是帧头字节的一大块：逐个判定，剩余的不足一帧。
    reassembler.receive(&[HEAD; 2000], &mut events);
    assert!(reassembler.pending() < 256);
    let mut tail = vec![0x0A];
    tail.extend(plain(0x50, "{}"));
    reassembler.receive(&tail, &mut events);
    assert_eq!(events.last(), Some(&got(0x50, "{}")));
}

#[test]
fn good_frames_survive_noise_and_random_bytes_never_bring_the_reassembler_down() {
    let mut rng = Rng::new(9);
    for round in 0..300 {
        let mut stream = Vec::new();
        let mut sent = Vec::new();
        for _ in 0..1 + rng.below(6) {
            // 杂散字节中不放入帧头字节：否则它可能与其后的字节构成一个未收完的帧，使有效的帧被并入其中等待。
            let len = rng.below(13) as usize;
            let noise = rng.bytes(len);
            stream.extend(noise.into_iter().filter(|byte| *byte != HEAD));
            let len = rng.below(61) as usize;
            let payload = rng.bytes(len);
            let command = rng.below(256) as u8;
            stream.extend(wire(command, &payload, Coding::Plain));
            sent.push(Event::Frame(frame(command, &payload)));
        }
        let mut reassembler = Reassembler::new();
        let mut events = Vec::new();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let size = (1 + rng.below(40) as usize).min(rest.len());
            reassembler.receive(&rest[..size], &mut events);
            rest = &rest[size..];
        }
        events.retain(|event| matches!(event, Event::Frame(_)));
        assert_eq!(events, sent, "第 {round} 轮");
    }
    for _ in 0..200 {
        let mut reassembler = Reassembler::new();
        for _ in 0..20 {
            let len = rng.below(65) as usize;
            let piece = rng.bytes(len);
            reassembler.receive(&piece, &mut Vec::new());
            assert!(reassembler.pending() < 256);
        }
    }
}

/// 内容的变换的固定对照：变换之前的文字与线上的文字。
const DOCUMENTED: [(&str, &str); 7] = [
    ("A", "pEWW"),
    ("{}", "uU4W"),
    ("abc", "LMpi"),
    (
        r#"{"phoneType":1,"phoneID":"test-id"}"#,
        "uKpE6Yx8mva+0YZGU6JFauL9V/+n74wGUVp4meD4KMnBau4W",
    ),
    (
        r#"{"uuid":"HU-01","supportFunction":3,"blesdk":2}"#,
        "uKpvJMnBa69G7nZC5iJGKGpdJeLEVUp4Au58LUacV/OGU6gFa=pFmeDB6KAs5u4W",
    ),
    // 等号是表中的字符，不是补位。
    (r#"{"status":-1}"#, "uKpdJY04JegGUV43=EWW"),
    (
        r#"{"status":1,"carNetDeviceInfo":{"ssid":"Car-AP","pwd":"12345678"}}"#,
        "uKpdJY04JegGU6JFa=Do0J+nJBanJ=nim4n8m=TGUuFG0UDcmGAsaJDo0VvLDGAFauLemGAsa6Jk5lwvZ6fOauvx",
    ),
];

#[test]
fn the_documented_examples_transform_both_ways() {
    for (plain, wire) in DOCUMENTED {
        let mut out = BytesMut::new();
        transform::encode(plain.as_bytes(), &mut out);
        assert_eq!(&out[..], wire.as_bytes());
        assert_eq!(
            transform::decode(wire.as_bytes()),
            Some(plain.as_bytes().to_vec())
        );
    }
    let mut out = BytesMut::new();
    transform::encode(&[], &mut out);
    assert!(out.is_empty());
    assert_eq!(transform::decode(&[]), Some(Vec::new()));
}

#[test]
fn whole_frames_with_transformed_content_are_the_documented_bytes() {
    let transformed = |command, text: &str| wire(command, text.as_bytes(), Coding::Transformed);

    assert_eq!(hex(&transformed(0x30, "A")), "24 30 08 70 45 57 57 29 0a");
    assert_eq!(hex(&transformed(0x30, "{}")), "24 30 08 75 55 34 57 5f 0a");
    assert_eq!(hex(&transformed(0x30, "abc")), "24 30 08 4c 4d 70 69 04 0a");
    let ask = transformed(0x30, r#"{"phoneType":1,"phoneID":"test-id"}"#);
    assert_eq!(ask.len(), 53);
    assert_eq!(hex(&ask[..6]), "24 30 34 75 4b 70");
    assert_eq!(hex(&ask[48..]), "75 34 57 42 0a");
    let answer = transformed(0x30, r#"{"uuid":"HU-01","supportFunction":3,"blesdk":2}"#);
    assert_eq!(answer.len(), 69);
    assert_eq!(hex(&answer[63..]), "35 75 34 57 1b 0a");
    // 空内容不变换。
    assert_eq!(hex(&transformed(0x50, "")), "24 50 04 70 0a");
    assert_eq!(
        hex(&transformed(0x50, r#"{"status":-1}"#)),
        "24 50 18 75 4b 70 64 4a 59 30 34 4a 65 67 47 55 56 34 33 3d 45 57 57 22 0a"
    );
    let network = transformed(
        0x50,
        r#"{"status":1,"carNetDeviceInfo":{"ssid":"Car-AP","pwd":"12345678"}}"#,
    );
    assert_eq!(network.len(), 93);
    assert_eq!(hex(&network[..6]), "24 50 5c 75 4b 70");
    assert_eq!(hex(&network[88..]), "75 76 78 71 0a");
}

#[test]
fn a_frame_off_the_wire_is_turned_back_into_its_content() {
    let text = r#"{"uuid":"HU-01","supportFunction":3,"blesdk":2}"#;
    let stream = wire(0x30, text.as_bytes(), Coding::Transformed);
    let (events, _) = reassembled(&stream, 20);
    let [Event::Frame(off_the_wire)] = events.as_slice() else {
        panic!("应当重组出一帧：{events:?}");
    };

    assert_ne!(off_the_wire, &frame(0x30, text.as_bytes()));
    assert_eq!(
        decoded(off_the_wire.clone(), Coding::Transformed),
        Some(frame(0x30, text.as_bytes()))
    );
    assert_eq!(
        decoded(frame(0x30, b"abc"), Coding::Plain),
        Some(frame(0x30, b"abc"))
    );
    assert_eq!(
        decoded(frame(0x50, b""), Coding::Transformed),
        Some(frame(0x50, b""))
    );
    // 帧完整，内容却不是经过变换的形式。
    assert_eq!(decoded(frame(0x30, b"abc"), Coding::Transformed), None);
}

#[test]
fn what_cannot_be_turned_back_is_refused() {
    for bad in [
        "pEW", "pEWWp", "pE!W", "WWWW", "pWWW", "pEWp", "pEWWpEWW", "pE W", "====W",
    ] {
        assert_eq!(transform::decode(bad.as_bytes()), None, "{bad}");
    }
}

#[test]
fn any_bytes_survive_the_round_trip_and_the_wire_is_four_thirds_as_long() {
    let mut rng = Rng::new(3);
    for len in 0..200 {
        let plain = rng.bytes(len);
        let mut out = BytesMut::new();
        transform::encode(&plain, &mut out);

        assert_eq!(out.len(), len.div_ceil(3) * 4);
        assert_eq!(transform::decode(&out), Some(plain));
    }
}

#[test]
fn the_longest_content_that_still_fits_once_transformed() {
    assert_eq!(transform::MAX_PLAIN, 186);
    let fits = wire(0x30, &[0x41; transform::MAX_PLAIN], Coding::Transformed);
    assert_eq!(fits.len(), 248 + OVERHEAD);

    let mut out = BytesMut::new();
    let one_more = frame(0x30, &[0x41; transform::MAX_PLAIN + 3]);
    assert_eq!(
        encode(&one_more, Coding::Transformed, &mut out),
        Err(TooLong)
    );
}

#[test]
fn the_characteristics_to_write_and_listen_on_are_chosen_in_a_fixed_order() {
    let found = |uuid, notifies, writes| Characteristic {
        uuid,
        notifies,
        writes,
    };
    let all = [
        found(B362, true, true),
        found(B363, false, true),
        found(B364, true, true),
    ];

    assert_eq!(
        wiring(&all),
        Some(Wiring::Transformed {
            characteristic: B364
        })
    );
    assert_eq!(
        wiring(&[all[0], all[1], found(B364, true, false)]),
        Some(Wiring::Plain {
            write: B363,
            notify: B364
        })
    );
    assert_eq!(
        wiring(&[all[0], found(B363, false, false), found(B364, true, false)]),
        Some(Wiring::Plain {
            write: B362,
            notify: B362
        })
    );
    assert_eq!(
        wiring(&[all[0], found(B364, false, true)]),
        Some(Wiring::Plain {
            write: B362,
            notify: B362
        })
    );
    assert_eq!(wiring(&[found(B362, true, false)]), None);
    assert_eq!(wiring(&[found(B362, false, true), all[1]]), None);
    assert_eq!(wiring(&[]), None);
    assert_eq!(
        Wiring::Transformed {
            characteristic: B364
        }
        .coding(),
        Coding::Transformed
    );
    assert_eq!(
        Wiring::Plain {
            write: B362,
            notify: B362
        }
        .coding(),
        Coding::Plain
    );
}
