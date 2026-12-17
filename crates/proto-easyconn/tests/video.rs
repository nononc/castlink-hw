use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::{Pool, Segments};
use bytes::Bytes;
use proto_easyconn::video::{frame, Error};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

const DELIMITER: &[u8] = &[0x09, 0xF0];
const SUPPLEMENTAL: &[u8] = &[0x06, 0x05, 0xFF, 0xEE];
const SEQUENCE_SET: &[u8] = &[0x67, 0x64, 0x00, 0x1F];
const PICTURE_SET: &[u8] = &[0x68, 0xEE, 0x3C];
const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x21];
const SLICE: &[u8] = &[0x41, 0x9A, 0x02];

/// 一个访问单元：`wide` 的各项决定对应的单元用 4 字节还是 3 字节的起始码。
fn access_unit(units: &[&[u8]], wide: &[bool]) -> Bytes {
    let mut bytes = Vec::new();
    for (unit, wide) in units.iter().zip(wide.iter().cycle()) {
        bytes.extend_from_slice(if *wide { &[0, 0, 0, 1] } else { &[0, 0, 1] });
        bytes.extend_from_slice(unit);
    }
    bytes.into()
}

/// 直接的做法：选出需要保留的单元，各加一个 4 字节起始码后依次拼接，最前面写入长度。
fn straightforward(units: &[&[u8]]) -> Vec<u8> {
    let mut body = Vec::new();
    for unit in units {
        if !matches!(unit[0] & 0x1F, 6 | 9) {
            body.extend_from_slice(&[0, 0, 0, 1]);
            body.extend_from_slice(unit);
        }
    }
    if body.is_empty() {
        return body;
    }
    let mut framed = (body.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(&body);
    framed
}

fn framed(access_unit: &Bytes) -> (Result<usize, Error>, Segments) {
    let mut headers = Pool::new(4096);
    let mut out = Segments::new();
    let length = frame(access_unit, &mut headers, &mut out);
    (length, out)
}

fn flatten(segments: &Segments) -> Vec<u8> {
    segments
        .parts()
        .iter()
        .flat_map(|part| part.iter().copied())
        .collect()
}

/// 该段是否位于 `whole` 的内存之内。
fn inside(part: &Bytes, whole: &Bytes) -> bool {
    let start = whole.as_ptr() as usize;
    let at = part.as_ptr() as usize;
    at >= start && at + part.len() <= start + whole.len()
}

#[test]
fn a_frame_is_its_length_in_little_endian_followed_by_the_access_unit() {
    let unit = access_unit(&[SEQUENCE_SET, PICTURE_SET, IDR], &[true]);

    let (length, out) = framed(&unit);

    assert_eq!(length, Ok(unit.len()));
    assert_eq!(flatten(&out)[..4], (unit.len() as u32).to_le_bytes());
    assert_eq!(flatten(&out)[4..], unit[..]);
}

#[test]
fn an_access_unit_already_in_wire_shape_goes_out_as_one_piece_of_itself() {
    let unit = access_unit(&[SEQUENCE_SET, PICTURE_SET, IDR], &[true]);

    let (_, out) = framed(&unit);

    assert_eq!(out.count(), 2);
    assert_eq!(out.parts()[1].as_ptr(), unit.as_ptr());
    assert_eq!(out.parts()[1].len(), unit.len());
}

#[test]
fn delimiters_and_supplemental_units_are_left_out_wherever_they_are() {
    let units = [
        DELIMITER,
        SUPPLEMENTAL,
        SEQUENCE_SET,
        PICTURE_SET,
        SUPPLEMENTAL,
        IDR,
        DELIMITER,
    ];
    let unit = access_unit(&units, &[true]);

    let (length, out) = framed(&unit);

    assert_eq!(flatten(&out), straightforward(&units));
    assert_eq!(
        length,
        Ok(4 + SEQUENCE_SET.len() + 4 + PICTURE_SET.len() + 4 + IDR.len())
    );
    // 参数集与图像参数集相接，构成一段；关键帧在增强信息之后，另成一段。
    assert_eq!(out.count(), 3);
}

#[test]
fn three_byte_start_codes_are_replaced_by_four_byte_ones() {
    let units = [SEQUENCE_SET, PICTURE_SET, IDR];
    let unit = access_unit(&units, &[false, true, false]);

    let (length, out) = framed(&unit);

    assert_eq!(flatten(&out), straightforward(&units));
    assert_eq!(length, Ok(unit.len() + 2));
}

#[test]
fn the_bytes_kept_are_not_copied() {
    let units = [DELIMITER, SEQUENCE_SET, PICTURE_SET, SUPPLEMENTAL, IDR];
    let unit = access_unit(&units, &[true, false, true, true, false]);

    let (_, out) = framed(&unit);

    let copied: usize = out
        .parts()
        .iter()
        .filter(|part| !inside(part, &unit))
        .map(Bytes::len)
        .sum();
    // 不在访问单元之内的只有长度字段与两个代替 3 字节起始码的起始码。
    assert_eq!(copied, 4 + 2 * 4);
}

#[test]
fn an_access_unit_with_nothing_left_adds_nothing() {
    for units in [&[][..], &[DELIMITER][..], &[DELIMITER, SUPPLEMENTAL][..]] {
        let unit = access_unit(units, &[true]);
        let mut headers = Pool::new(4096);
        let mut out = Segments::new();
        out.push(Bytes::from_static(b"earlier"));

        assert_eq!(frame(&unit, &mut headers, &mut out), Ok(0));
        assert_eq!(flatten(&out), b"earlier");
    }
}

#[test]
fn data_that_is_not_annex_b_is_refused_and_nothing_is_added() {
    // 后两组在出错之前已经有合乎结构的单元，一组以 4 字节起始码开头，一组以 3 字节起始码开头。
    let malformed: [(&[u8], video_framing::Error); 3] = [
        (&[0x67, 0x64, 0x00], video_framing::Error::MissingStartCode),
        (
            &[0, 0, 0, 1, 0x67, 0, 0, 1, 0, 0, 1, 0x65],
            video_framing::Error::EmptyUnit,
        ),
        (
            &[0, 0, 1, 0x67, 0, 0, 1, 0, 0, 1, 0x65],
            video_framing::Error::EmptyUnit,
        ),
    ];
    for (bytes, error) in malformed {
        let unit = Bytes::copy_from_slice(bytes);
        let mut headers = Pool::new(4096);
        let mut out = Segments::new();
        out.push(Bytes::from_static(b"earlier"));

        assert_eq!(
            frame(&unit, &mut headers, &mut out),
            Err(Error::Framing(error))
        );
        assert_eq!(flatten(&out), b"earlier");
    }
}

#[test]
fn every_arrangement_of_units_gives_the_same_bytes_as_the_straightforward_way() {
    let kinds = [
        DELIMITER,
        SUPPLEMENTAL,
        SEQUENCE_SET,
        PICTURE_SET,
        IDR,
        SLICE,
    ];
    let mut rng = Rng::new(20_261_215);
    for round in 0..2_000 {
        let count = rng.below(7) as usize;
        let units: Vec<&[u8]> = (0..count)
            .map(|_| kinds[rng.below(kinds.len() as u64) as usize])
            .collect();
        let wide: Vec<bool> = (0..count.max(1)).map(|_| rng.below(2) == 0).collect();
        let unit = access_unit(&units, &wide);

        let (length, out) = framed(&unit);

        let expected = straightforward(&units);
        assert_eq!(flatten(&out), expected, "第 {round} 组");
        assert_eq!(
            length,
            Ok(expected.len().saturating_sub(4)),
            "第 {round} 组"
        );
    }
}

#[test]
fn framing_takes_no_allocations_once_under_way() {
    let wire_shaped = access_unit(&[SLICE, &[0x5A; 6_000]], &[true]);
    let needs_work = access_unit(&[DELIMITER, SEQUENCE_SET, PICTURE_SET, IDR], &[false]);
    let mut headers = Pool::new(4096);
    let mut out = Segments::new();
    let mut pass = |count: usize| {
        let mut bytes = 0;
        for index in 0..count {
            let unit = if index % 30 == 0 {
                &needs_work
            } else {
                &wire_shaped
            };
            bytes += frame(unit, &mut headers, &mut out).expect("合乎结构");
            out.clear();
        }
        bytes
    };
    pass(100);

    let (bytes, usage) = measure(|| pass(5_000));

    assert!(bytes > 5_000 * 5_000);
    assert_eq!(usage.allocations, 0);
}

#[test]
fn arbitrary_bytes_are_either_framed_or_refused() {
    let mut rng = Rng::new(3);
    let mut headers = Pool::new(4096);
    for _ in 0..20_000 {
        let len = rng.below(80) as usize;
        let mut bytes = rng.bytes(len);
        for byte in &mut bytes {
            if rng.below(3) == 0 {
                *byte = rng.below(2) as u8;
            }
        }
        let unit = Bytes::from(bytes);
        let mut out = Segments::new();

        match frame(&unit, &mut headers, &mut out) {
            Ok(0) => assert!(out.is_empty()),
            Ok(length) => assert_eq!(out.bytes(), 4 + length),
            Err(_) => assert!(out.is_empty()),
        }
    }
}

#[test]
fn each_error_says_what_is_wrong_with_the_frame() {
    assert_eq!(
        Error::Framing(video_framing::Error::EmptyUnit).to_string(),
        "访问单元的结构不符：NAL 单元没有内容"
    );
    assert_eq!(Error::TooLarge.to_string(), "帧体超出长度字段的范围");
}
