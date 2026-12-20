//! 按条件保留访问单元中的单元：保留的字节不复制，起始码统一为 4 字节。

use box_sim::Rng;
use box_types::Segments;
use bytes::Bytes;
use video_framing::annex_b::{gather, START_CODE};
use video_framing::h264::{unit_type, DELIMITER, IDR, SUPPLEMENTAL};
use video_framing::Error;

const LONG: [u8; 4] = [0, 0, 0, 1];
const SHORT: [u8; 3] = [0, 0, 1];

/// 由各个单元拼成的数据：`wide` 指明各单元之前是 4 字节还是 3 字节的起始码。
fn joined(units: &[&[u8]], wide: &[bool]) -> Bytes {
    let mut out = Vec::new();
    for (unit, wide) in units.iter().zip(wide) {
        out.extend_from_slice(if *wide { &LONG[..] } else { &SHORT[..] });
        out.extend_from_slice(unit);
    }
    Bytes::from(out)
}

/// 直接写出的结果：保留的各个单元之前各是一个 4 字节的起始码。
fn straightforward(units: &[&[u8]], keep: impl Fn(u8) -> bool) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units.iter().filter(|unit| keep(unit[0])) {
        out.extend_from_slice(&LONG);
        out.extend_from_slice(unit);
    }
    out
}

fn flatten(segments: &Segments) -> Vec<u8> {
    segments.parts().concat()
}

/// `part` 是否位于 `whole` 所占的内存之内。
fn inside(part: &Bytes, whole: &Bytes) -> bool {
    let (part, whole) = (part.as_ptr_range(), whole.as_ptr_range());
    whole.start <= part.start && part.end <= whole.end
}

fn picture(header: u8) -> bool {
    !matches!(unit_type(header), DELIMITER | SUPPLEMENTAL)
}

#[test]
fn data_whose_units_are_all_kept_behind_long_start_codes_goes_out_as_one_piece_of_itself() {
    let data = joined(
        &[&[0x67, 1], &[0x68, 2], &[0x65, 3, 4]],
        &[true, true, true],
    );
    let mut out = Segments::new();

    assert_eq!(gather(&data, |_| true, &mut out), Ok(data.len()));
    assert_eq!(out.count(), 1);
    assert_eq!(out.parts()[0].as_ptr(), data.as_ptr());
    assert_eq!(out.parts()[0].len(), data.len());
}

#[test]
fn a_short_start_code_is_replaced_by_a_long_one() {
    let data = joined(&[&[0x67, 1], &[0x65, 3, 4]], &[false, false]);
    let mut out = Segments::new();

    let added = gather(&data, |_| true, &mut out).expect("数据合乎结构");
    assert_eq!(
        flatten(&out),
        [&LONG[..], &[0x67, 1], &LONG[..], &[0x65, 3, 4]].concat()
    );
    assert_eq!(added, out.bytes());
    assert_eq!(START_CODE, LONG);
}

#[test]
fn the_units_not_kept_are_left_out_wherever_they_are() {
    let units: [&[u8]; 5] = [
        &[0x09, 0xF0],
        &[0x67, 1],
        &[0x06, 5, 5],
        &[0x65, 3],
        &[0x09, 0xF0],
    ];
    let data = joined(&units, &[true; 5]);
    let mut out = Segments::new();

    let added = gather(&data, picture, &mut out).expect("数据合乎结构");
    assert_eq!(
        flatten(&out),
        [&LONG[..], &[0x67, 1], &LONG[..], &[0x65, 3]].concat()
    );
    assert_eq!(added, 12);
    // 被略去的单元把保留的单元隔成两段。
    assert_eq!(out.count(), 2);
}

#[test]
fn the_decision_may_depend_on_the_units_seen_before() {
    let units: [&[u8]; 5] = [
        &[0x09, 0xF0],
        &[0x67, 1],
        &[0x65, 3],
        &[0x06, 5],
        &[0x65, 4],
    ];
    let data = joined(&units, &[true; 5]);
    let mut out = Segments::new();

    // 自第一个不依赖此前各帧的片起，其后的各个单元一概保留。
    let mut begun = false;
    let from_the_first_slice = |header| {
        begun |= unit_type(header) == IDR;
        begun
    };
    gather(&data, from_the_first_slice, &mut out).expect("数据合乎结构");
    assert_eq!(
        flatten(&out),
        [
            &LONG[..],
            &[0x65, 3],
            &LONG[..],
            &[0x06, 5],
            &LONG[..],
            &[0x65, 4]
        ]
        .concat()
    );
    assert_eq!(out.count(), 1, "连续保留的单元是数据中的一段");
}

#[test]
fn each_unit_is_offered_once_by_its_first_byte_in_order() {
    let units: [&[u8]; 4] = [&[0x09], &[0x67, 1], &[0x68], &[0x65, 3]];
    let data = joined(&units, &[true, false, true, false]);
    let mut seen = Vec::new();

    let kept = gather(
        &data,
        |header| {
            seen.push(header);
            false
        },
        &mut Segments::new(),
    );
    assert_eq!(kept, Ok(0));
    assert_eq!(seen, [0x09, 0x67, 0x68, 0x65]);
}

#[test]
fn the_bytes_kept_are_not_copied() {
    let units: [&[u8]; 4] = [
        &[0x09, 0xF0],
        &[0x67, 1, 2, 3],
        &[0x68, 4],
        &[0x65, 5, 6, 7, 8],
    ];
    let data = joined(&units, &[true, false, true, true]);
    let mut out = Segments::new();

    gather(&data, picture, &mut out).expect("数据合乎结构");
    let shared: Vec<&Bytes> = out
        .parts()
        .iter()
        .filter(|part| inside(part, &data))
        .collect();
    let copied: usize = out.bytes() - shared.iter().map(|part| part.len()).sum::<usize>();

    // 只有代替 3 字节起始码的那一个 4 字节起始码不在原数据之内。
    assert_eq!(copied, LONG.len());
    assert_eq!(flatten(&out), straightforward(&units, picture));
}

#[test]
fn data_with_nothing_kept_adds_nothing() {
    let data = joined(&[&[0x09, 0xF0], &[0x06, 1]], &[true, false]);
    let mut out = Segments::new();
    out.push(Bytes::from_static(b"before"));

    assert_eq!(gather(&data, picture, &mut out), Ok(0));
    assert_eq!(flatten(&out), b"before");
    assert_eq!(gather(&Bytes::new(), |_| true, &mut out), Ok(0));
    assert_eq!(out.count(), 1);
}

#[test]
fn what_was_there_before_stays_and_the_count_is_of_what_was_added() {
    let data = joined(&[&[0x67, 1], &[0x65, 3]], &[true, true]);
    let mut out = Segments::new();
    out.push(Bytes::from_static(b"before"));

    assert_eq!(gather(&data, |_| true, &mut out), Ok(data.len()));
    assert_eq!(flatten(&out), [&b"before"[..], &data[..]].concat());
}

#[test]
fn data_that_is_not_annex_b_is_refused_and_nothing_is_added() {
    let cases: [(&[u8], Error); 3] = [
        (&[0x67, 1, 2, 3], Error::MissingStartCode),
        (
            &[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0, 0, 1, 0x65],
            Error::EmptyUnit,
        ),
        // 第一个单元已被保留之后才遇到错误。
        (
            &[0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0, 0, 0, 1],
            Error::EmptyUnit,
        ),
    ];
    for (data, error) in cases {
        let mut out = Segments::new();
        out.push(Bytes::from_static(b"before"));

        let gathered = gather(&Bytes::copy_from_slice(data), |_| true, &mut out);
        assert_eq!(gathered, Err(error), "{data:?}");
        assert_eq!(flatten(&out), b"before", "{data:?}");
        assert_eq!(out.bytes(), 6);
    }
}

#[test]
fn every_arrangement_of_units_gives_the_same_bytes_as_the_straightforward_way() {
    let mut rng = Rng::new(61);
    let kinds = [0x09, 0x06, 0x67, 0x68, 0x65, 0x41];
    for _ in 0..500 {
        let count = 1 + rng.below(7) as usize;
        let mut units = Vec::new();
        let mut wide = Vec::new();
        for _ in 0..count {
            let mut unit = vec![kinds[rng.below(kinds.len() as u64) as usize]];
            let length = rng.below(6) as usize;
            // 单元的内容中不出现零，因而不会被误认为起始码。
            unit.extend(rng.bytes(length).into_iter().map(|byte| byte | 1));
            units.push(unit);
            wide.push(rng.below(2) == 0);
        }
        let units: Vec<&[u8]> = units.iter().map(Vec::as_slice).collect();
        let data = joined(&units, &wide);
        let mut out = Segments::new();

        let added = gather(&data, picture, &mut out).expect("数据合乎结构");
        assert_eq!(flatten(&out), straightforward(&units, picture));
        assert_eq!(added, out.bytes());
    }
}
