//! 画面通道上一帧的正文：三种开头各自保留的单元，不复制，以及车机缓冲的上限。

use box_sim::Rng;
use box_types::Segments;
use bytes::Bytes;
use proto_carlife::video::{body, Error, Lead, MOST};

const CODE: [u8; 4] = [0, 0, 0, 1];
const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F];
const PPS: &[u8] = &[0x68, 0xEE];
const DELIMITER: &[u8] = &[0x09, 0xF0];
const SEI: &[u8] = &[0x06, 0x05, 0x01];
const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x21];
const SLICE: &[u8] = &[0x41, 0x9A, 0x02];

/// 各个单元依次排列，每个之前是 4 字节的起始码。
fn annex_b(units: &[&[u8]]) -> Bytes {
    let framed = units.iter().flat_map(|unit| [&CODE[..], unit]);
    Bytes::from(framed.collect::<Vec<_>>().concat())
}

fn flatten(out: &Segments) -> Vec<u8> {
    out.parts().concat()
}

/// 写出一帧：返回正文与函数报告的长度。
fn written(lead: Lead<'_>, access_unit: &Bytes) -> Result<(Vec<u8>, usize), Error> {
    let mut out = Segments::new();
    let length = body(lead, access_unit, &mut out)?;
    assert_eq!(out.bytes(), length, "报告的长度即追加的字节数");
    Ok((flatten(&out), length))
}

#[test]
fn a_frame_that_is_no_keyframe_goes_without_its_delimiter_and_its_supplements() {
    let frame = annex_b(&[DELIMITER, SEI, SLICE, SEI, SLICE]);
    let (bytes, length) = written(Lead::Plain, &frame).expect("合乎结构");
    assert_eq!(bytes, annex_b(&[SLICE, SLICE]));
    assert_eq!(length, 2 * (4 + SLICE.len()));

    // 没有可除去的单元时原样发送；参数集出现在这样的帧中时仍然保留。
    let frame = annex_b(&[SPS, PPS, SLICE]);
    assert_eq!(
        written(Lead::Plain, &frame),
        Ok((frame.to_vec(), frame.len()))
    );
}

#[test]
fn a_keyframe_led_by_sets_is_the_sets_and_then_the_frame_from_its_first_slice() {
    let sets = annex_b(&[SPS, PPS]);
    // 内容源的关键帧自带定界符、参数集与增强信息：发往车机的自不依赖此前各帧的片起。
    let frame = annex_b(&[DELIMITER, SPS, PPS, SEI, IDR, SEI, IDR]);
    let (bytes, length) = written(Lead::Sets(&sets), &frame).expect("合乎结构");
    assert_eq!(bytes, annex_b(&[SPS, PPS, IDR, IDR]));
    assert_eq!(length, bytes.len());

    // 参数集中的定界符之类同样保留：给出的参数集整体在前。
    let odd_sets = annex_b(&[SPS, SEI, PPS]);
    let (bytes, _) = written(Lead::Sets(&odd_sets), &annex_b(&[IDR])).expect("合乎结构");
    assert_eq!(bytes, annex_b(&[SPS, SEI, PPS, IDR]));
}

#[test]
fn a_keyframe_without_sets_begins_at_its_first_slice() {
    let frame = annex_b(&[DELIMITER, SPS, PPS, SEI, IDR, SLICE, SEI]);
    let (bytes, length) = written(Lead::Slice, &frame).expect("合乎结构");
    // 该片之后的各个单元均保留，定界符与增强信息除外。
    assert_eq!(bytes, annex_b(&[IDR, SLICE]));
    assert_eq!(length, bytes.len());
}

#[test]
fn a_keyframe_with_no_slice_of_its_own_has_nothing_to_send() {
    let sets = annex_b(&[SPS, PPS]);
    let mut out = Segments::new();
    out.push(Bytes::from_static(b"before"));
    for frame in [annex_b(&[SPS, PPS, SLICE]), annex_b(&[DELIMITER, SEI])] {
        assert_eq!(body(Lead::Sets(&sets), &frame, &mut out), Ok(0));
        assert_eq!(body(Lead::Slice, &frame, &mut out), Ok(0));
        assert_eq!(flatten(&out), b"before", "没有可发送的内容时不追加参数集");
    }
    // 除去定界符与增强信息之后没有剩余的单元时同样如此。
    assert_eq!(
        body(Lead::Plain, &annex_b(&[DELIMITER, SEI]), &mut out),
        Ok(0)
    );
    assert_eq!(flatten(&out), b"before");
}

#[test]
fn the_bytes_kept_are_those_of_the_frame_itself() {
    let sets = annex_b(&[SPS, PPS]);
    let frame = annex_b(&[DELIMITER, IDR, SLICE]);
    let mut out = Segments::new();
    body(Lead::Sets(&sets), &frame, &mut out).expect("合乎结构");

    let inside = |part: &Bytes, whole: &Bytes| {
        let (start, end) = (
            whole.as_ptr() as usize,
            whole.as_ptr() as usize + whole.len(),
        );
        let at = part.as_ptr() as usize;
        at >= start && at + part.len() <= end
    };
    // 参数集是一段，位于给出的参数集之内；片是一段，位于访问单元之内。
    let parts = out.parts();
    assert_eq!(parts.len(), 2);
    assert!(inside(&parts[0], &sets));
    assert!(inside(&parts[1], &frame));
}

#[test]
fn what_was_there_before_stays_whatever_becomes_of_the_frame() {
    let mut out = Segments::new();
    out.push(Bytes::from_static(b"before"));
    let length = body(Lead::Plain, &annex_b(&[SLICE]), &mut out).expect("合乎结构");
    assert_eq!(length, 4 + SLICE.len());
    assert_eq!(out.bytes(), 6 + length, "返回的是追加的字节数");

    // 不合结构的访问单元、不合结构的参数集：返回错误，此前的内容不受影响。
    let broken = Bytes::from_static(&[0x41, 1, 2, 3]);
    let before = flatten(&out);
    let framing = |error| matches!(error, Err(Error::Framing(_)));
    assert!(framing(body(Lead::Plain, &broken, &mut out)));
    assert!(framing(body(Lead::Slice, &broken, &mut out)));
    assert!(framing(body(
        Lead::Sets(&broken),
        &annex_b(&[IDR]),
        &mut out
    )));
    // 参数集合乎结构而访问单元不合：已追加的参数集被撤回。
    let sets = annex_b(&[SPS, PPS]);
    assert!(framing(body(Lead::Sets(&sets), &broken, &mut out)));
    assert_eq!(flatten(&out), before);
}

#[test]
fn a_frame_larger_than_the_buffer_of_the_car_is_refused() {
    assert_eq!(MOST, 3_110_400);
    let unit = |header: u8, len: usize| {
        let mut data = vec![0, 0, 0, 1, header];
        data.resize(5 + len, 0x55);
        Bytes::from(data)
    };
    let mut out = Segments::new();
    // 恰为上限的一帧可以写出，多一个字节时不可。
    assert_eq!(body(Lead::Plain, &unit(0x41, MOST - 5), &mut out), Ok(MOST));
    out.clear();
    let too_large = Err(Error::TooLarge);
    assert_eq!(
        body(Lead::Plain, &unit(0x41, MOST - 4), &mut out),
        too_large
    );
    assert!(out.is_empty(), "失败时不追加");

    // 参数集计入一帧的长度。
    let sets = annex_b(&[SPS, PPS]);
    let room = MOST - sets.len();
    let fits = unit(0x65, room - 5);
    assert_eq!(body(Lead::Sets(&sets), &fits, &mut out), Ok(MOST));
    out.clear();
    let over = unit(0x65, room - 4);
    assert_eq!(body(Lead::Sets(&sets), &over, &mut out), too_large);
    assert!(out.is_empty());
    // 同一帧不带参数集时在上限之内。
    assert_eq!(body(Lead::Slice, &over, &mut out), Ok(over.len()));
}

#[test]
fn each_error_says_what_is_wrong_with_the_frame() {
    assert_eq!(Error::TooLarge.to_string(), "一帧超出车机的缓冲");
    let mut out = Segments::new();
    let broken = Bytes::from_static(&[0x41, 1, 2, 3]);
    let error = body(Lead::Plain, &broken, &mut out).expect_err("不合结构");
    assert!(
        error.to_string().starts_with("访问单元的结构不符："),
        "{error}"
    );
    assert!(matches!(error, Error::Framing(_)));
}

#[test]
fn whatever_the_units_the_frame_is_the_kept_ones_in_order() {
    let kinds: [&[u8]; 6] = [SPS, PPS, DELIMITER, SEI, IDR, SLICE];
    let mut rng = Rng::new(23);
    let sets = annex_b(&[SPS, PPS]);
    for _ in 0..2000 {
        let count = rng.below(8) as usize;
        let units: Vec<&[u8]> = (0..count).map(|_| kinds[rng.below(6) as usize]).collect();
        let frame = annex_b(&units);
        let wanted = |unit: &&[u8]| !matches!(unit[0] & 0x1F, 6 | 9);
        let plain: Vec<&[u8]> = units.iter().copied().filter(wanted).collect();
        let first = units.iter().position(|unit| unit[0] & 0x1F == 5);
        let from_slice: Vec<&[u8]> = match first {
            Some(first) => units[first..].iter().copied().filter(wanted).collect(),
            None => Vec::new(),
        };

        let expect = |units: &[&[u8]]| (annex_b(units).to_vec(), annex_b(units).len());
        assert_eq!(written(Lead::Plain, &frame), Ok(expect(&plain)));
        assert_eq!(written(Lead::Slice, &frame), Ok(expect(&from_slice)));
        let led = match from_slice.is_empty() {
            true => Vec::new(),
            false => [&[SPS, PPS][..], &from_slice].concat(),
        };
        assert_eq!(written(Lead::Sets(&sets), &frame), Ok(expect(&led)));
    }
}
