use std::ops::Range;

use box_sim::Rng;
use video_framing::annex_b::{
    annex_b_to_length_prefixed, length_prefixed_to_annex_b, units, START_CODE,
};
use video_framing::{Error, MAX_UNIT};

fn ranges(data: &[u8]) -> Result<Vec<Range<usize>>, Error> {
    units(data).collect()
}

/// 各单元的起点与终点。
fn spans(data: &[u8]) -> Result<Vec<(usize, usize)>, Error> {
    Ok(ranges(data)?
        .into_iter()
        .map(|range| (range.start, range.end))
        .collect())
}

/// 各单元的内容。
fn contents(data: &[u8]) -> Result<Vec<&[u8]>, Error> {
    Ok(ranges(data)?
        .into_iter()
        .map(|range| &data[range])
        .collect())
}

/// 不跳过字节的参照实现：逐个位置检查是否为起始码。
fn reference_ranges(data: &[u8]) -> Result<Vec<Range<usize>>, Error> {
    let code_at = |from: usize| {
        (from..data.len().saturating_sub(2))
            .find(|&at| data[at..at + 3] == [0, 0, 1])
            .map(|at| {
                let four_bytes = at > from && data[at - 1] == 0;
                (if four_bytes { at - 1 } else { at }, at + 3)
            })
    };
    let Some((_, mut begin)) = code_at(0) else {
        return if data.is_empty() {
            Ok(Vec::new())
        } else {
            Err(Error::MissingStartCode)
        };
    };
    let mut found = Vec::new();
    while begin < data.len() {
        let next = code_at(begin);
        let end = next.map_or(data.len(), |(code, _)| code);
        if end == begin {
            return Err(Error::EmptyUnit);
        }
        found.push(begin..end);
        match next {
            Some((_, after)) => begin = after,
            None => break,
        }
    }
    Ok(found)
}

#[test]
fn units_are_split_at_four_byte_start_codes() {
    let data = [0, 0, 0, 1, 0x67, 0xAA, 0, 0, 0, 1, 0x68, 0xBB, 0xCC];

    assert_eq!(
        contents(&data),
        Ok(vec![&[0x67, 0xAA][..], &[0x68, 0xBB, 0xCC][..]])
    );
}

#[test]
fn units_are_split_at_three_byte_start_codes() {
    let data = [0, 0, 1, 0x67, 0x11, 0, 0, 1, 0x68, 0x22];

    assert_eq!(
        contents(&data),
        Ok(vec![&[0x67, 0x11][..], &[0x68, 0x22][..]])
    );
}

#[test]
fn both_kinds_of_start_code_may_appear_in_one_stream() {
    let data = [
        0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0xBB, 0, 0, 0, 1, 0x65,
    ];

    assert_eq!(spans(&data), Ok(vec![(4, 6), (9, 11), (15, 16)]));
}

#[test]
fn empty_data_has_no_units() {
    assert_eq!(spans(&[]), Ok(Vec::new()));
}

#[test]
fn data_without_a_start_code_is_refused() {
    assert_eq!(spans(&[0x67, 0x68, 0x69]), Err(Error::MissingStartCode));
    assert_eq!(spans(&[0, 0]), Err(Error::MissingStartCode));
}

#[test]
fn bytes_before_the_first_start_code_belong_to_no_unit() {
    assert_eq!(spans(&[9, 9, 0, 0, 1, 0x67]), Ok(vec![(5, 6)]));
}

#[test]
fn the_last_unit_runs_to_the_end_of_the_data() {
    assert_eq!(spans(&[0, 0, 1, 0x67, 0, 0]), Ok(vec![(3, 6)]));
}

#[test]
fn a_start_code_at_the_very_end_adds_no_unit() {
    assert_eq!(spans(&[0, 0, 1]), Ok(Vec::new()));
    assert_eq!(spans(&[0, 0, 1, 0x67, 0, 0, 1]), Ok(vec![(3, 4)]));
}

#[test]
fn two_start_codes_with_nothing_between_them_are_refused() {
    assert_eq!(spans(&[0, 0, 1, 0, 0, 1, 0x67]), Err(Error::EmptyUnit));
}

#[test]
fn nothing_follows_an_error() {
    let data = [0, 0, 1, 0x67, 0, 0, 1, 0, 0, 1, 0x68];
    let mut found = units(&data);

    assert_eq!(found.next(), Some(Ok(3..4)));
    assert_eq!(found.next(), Some(Err(Error::EmptyUnit)));
    assert_eq!(found.next(), None);
    assert_eq!(found.next(), None);
}

#[test]
fn a_unit_may_be_as_large_as_the_limit_and_no_larger() {
    let mut data = vec![0x41; 3 + MAX_UNIT + 1];
    data[..3].copy_from_slice(&[0, 0, 1]);

    assert_eq!(spans(&data[..3 + MAX_UNIT]), Ok(vec![(3, 3 + MAX_UNIT)]));
    assert_eq!(spans(&data), Err(Error::UnitTooLarge));
}

#[test]
fn the_skipping_scan_agrees_with_a_byte_by_byte_scan() {
    let mut rng = Rng::new(20_261_215);
    for round in 0..4_000 {
        // 字节只取 0、1、2，起始码因此大量出现，各种相邻的情形均会出现。
        let len = rng.below(48) as usize;
        let data: Vec<u8> = (0..len).map(|_| rng.below(3) as u8).collect();

        assert_eq!(
            ranges(&data),
            reference_ranges(&data),
            "第 {round} 组：{data:?}"
        );
    }
}

/// 一组以 4 字节长度前缀分隔的单元，以及它转换为 Annex-B 之后应有的内容。
fn length_prefixed(rng: &mut Rng) -> (Vec<u8>, Vec<u8>) {
    let mut prefixed = Vec::new();
    let mut annex_b = Vec::new();
    for _ in 0..1 + rng.below(6) {
        let len = 1 + rng.below(300) as usize;
        let unit = rng.bytes(len);
        prefixed.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        prefixed.extend_from_slice(&unit);
        annex_b.extend_from_slice(&START_CODE);
        annex_b.extend_from_slice(&unit);
    }
    (prefixed, annex_b)
}

#[test]
fn length_prefixes_become_start_codes_and_nothing_else_changes() {
    let mut rng = Rng::new(20_261_206);
    for round in 0..500 {
        let (mut data, expected) = length_prefixed(&mut rng);

        assert_eq!(
            length_prefixed_to_annex_b(&mut data),
            Ok(()),
            "第 {round} 组"
        );
        assert_eq!(data, expected, "第 {round} 组");
    }
}

#[test]
fn empty_data_converts_to_empty_data() {
    assert_eq!(length_prefixed_to_annex_b(&mut []), Ok(()));
}

#[test]
fn malformed_length_prefixes_are_refused_and_the_data_is_left_alone() {
    let good = [0, 0, 0, 2, 0x65, 0x88];
    let cases: [(&[u8], Error); 6] = [
        (&[0, 0, 0], Error::Truncated),
        (&[0, 0, 0, 9, 0x67], Error::Truncated),
        (&[0, 0, 0, 0], Error::EmptyUnit),
        (&[0, 0], Error::Truncated),
        (&[0, 0, 0, 5, 1, 2], Error::Truncated),
        (&[0xFF, 0xFF, 0xFF, 0xFF, 1], Error::UnitTooLarge),
    ];
    for (tail, error) in cases {
        for prefix in [&[][..], &good[..]] {
            let original = [prefix, tail].concat();
            let mut data = original.clone();

            assert_eq!(
                length_prefixed_to_annex_b(&mut data),
                Err(error),
                "{original:?}"
            );
            assert_eq!(data, original, "出错时数据不变：{original:?}");
        }
    }
}

#[test]
fn a_length_prefixed_unit_may_be_as_large_as_the_limit_and_no_larger() {
    for (length, accepted) in [(MAX_UNIT, true), (MAX_UNIT + 1, false)] {
        let mut data = vec![0x65; 4 + length];
        data[..4].copy_from_slice(&(length as u32).to_be_bytes());
        let original_prefix = data[..5].to_vec();

        let result = length_prefixed_to_annex_b(&mut data);

        if accepted {
            assert_eq!(result, Ok(()));
            assert_eq!(data[..5], [0, 0, 0, 1, 0x65]);
        } else {
            assert_eq!(result, Err(Error::UnitTooLarge));
            assert_eq!(data[..5], original_prefix[..]);
        }
    }
}

#[test]
fn arbitrary_bytes_are_either_split_or_refused() {
    let mut rng = Rng::new(7);
    for _ in 0..20_000 {
        let len = rng.below(65) as usize;
        let mut data = rng.bytes(len);
        // 零字节较多时，才容易出现起始码与较短的长度前缀。
        for byte in &mut data {
            if rng.below(3) == 0 {
                *byte = rng.below(2) as u8;
            }
        }

        if let Ok(found) = ranges(&data) {
            assert!(found
                .iter()
                .all(|unit| unit.start < unit.end && unit.end <= data.len()));
        }
        let original = data.clone();
        if length_prefixed_to_annex_b(&mut data).is_ok() {
            assert_eq!(data.len(), original.len());
            assert!(data.is_empty() || data.starts_with(&START_CODE));
        } else {
            assert_eq!(data, original);
        }
    }
}

#[test]
fn start_codes_of_either_length_become_length_prefixes() {
    let data = [
        0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1, 2,
    ];

    let prefixed = annex_b_to_length_prefixed(&data).expect("结构相符");

    assert_eq!(
        prefixed[..],
        [0, 0, 0, 2, 0x67, 0xAA, 0, 0, 0, 1, 0x68, 0, 0, 0, 3, 0x65, 1, 2]
    );
}

#[test]
fn written_length_prefixes_convert_back_to_the_same_units() {
    let mut rng = Rng::new(20_261_216);
    for round in 0..500 {
        let mut annex_b = Vec::new();
        for _ in 0..1 + rng.below(6) {
            annex_b.extend_from_slice(&START_CODE);
            // 单元中没有零字节，其中便不会出现起始码。
            let len = 1 + rng.below(300);
            annex_b.extend((0..len).map(|_| 1 + rng.below(255) as u8));
        }

        let mut prefixed = annex_b_to_length_prefixed(&annex_b).expect("结构相符");

        assert_eq!(prefixed.len(), annex_b.len(), "第 {round} 组");
        assert_eq!(length_prefixed_to_annex_b(&mut prefixed), Ok(()));
        assert_eq!(prefixed[..], annex_b[..], "第 {round} 组");
    }
}

#[test]
fn data_that_is_not_annex_b_gets_no_length_prefixes() {
    assert_eq!(
        annex_b_to_length_prefixed(&[]).map(|out| out.len()),
        Ok(0),
        "空的数据转换为空的数据"
    );
    assert_eq!(
        annex_b_to_length_prefixed(&[0x65, 0x88]),
        Err(Error::MissingStartCode)
    );
    assert_eq!(
        annex_b_to_length_prefixed(&[0, 0, 1, 0x67, 0, 0, 1, 0, 0, 1, 0x68]),
        Err(Error::EmptyUnit)
    );
}
