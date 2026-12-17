//! 一条码流中陆续到达的参数集，以及一个访问单元中是否有画面。

use video_framing::annex_b::START_CODE;
use video_framing::sets::{Seen, Sets, MOST_BYTES};
use video_framing::{h264, h265, Error};

/// 只带有新的参数集，没有画面。
const SETS: Seen = Seen {
    changed: true,
    picture: false,
    keyframe: false,
};
/// 一幅关键帧，参数集未变。
const KEYFRAME: Seen = Seen {
    changed: false,
    picture: true,
    keyframe: true,
};
/// 一幅不是关键帧的画面，参数集未变。
const DELTA: Seen = Seen {
    changed: false,
    picture: true,
    keyframe: false,
};

/// 若干个 NAL 单元各带 4 字节的起始码依次相接。
fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    let mut data = Vec::new();
    for unit in units {
        data.extend(START_CODE);
        data.extend(*unit);
    }
    data
}

/// 无符号指数哥伦布码，补零至整字节。
fn exp_golomb(value: u32) -> Vec<u8> {
    let coded = value + 1;
    let digits = 32 - coded.leading_zeros();
    let mut bits = vec![false; digits as usize - 1];
    bits.extend((0..digits).rev().map(|bit| coded >> bit & 1 == 1));
    bits.chunks(8)
        .map(|byte| {
            let filled = byte.iter().fold(0u8, |sum, bit| sum << 1 | u8::from(*bit));
            filled << (8 - byte.len())
        })
        .collect()
}

/// 编号为 `id` 的 H.264 序列参数集；`mark` 用于区分同一编号的两份。
fn sps(id: u32, mark: u8) -> Vec<u8> {
    [&[0x67, 0x42, 0x00, 0x1F][..], &exp_golomb(id), &[mark]].concat()
}

/// 编号为 `id` 的 H.264 图像参数集。
fn pps(id: u32, mark: u8) -> Vec<u8> {
    [&[0x68][..], &exp_golomb(id), &[mark]].concat()
}

const AVC_DELIMITER: &[u8] = &[0x09, 0xF0];
const AVC_SUPPLEMENTAL: &[u8] = &[0x06, 0x05, 0x01, 0xAA, 0x80];
const AVC_IDR: &[u8] = &[0x65, 0x88, 0x84, 0x00];
const AVC_DELTA: &[u8] = &[0x41, 0x9A, 0x24, 0x6C];

const HEVC_VPS: &[u8] = &[0x40, 0x01, 0x0C, 0x01];
const HEVC_SPS: &[u8] = &[0x42, 0x01, 0x01, 0x01];
const HEVC_PPS: &[u8] = &[0x44, 0x01, 0xC1, 0x72];

/// `unit` 记录之后是否占用 0 号的位置：先前 0 号的参数集被它替换，1 号的仍然保留。
fn lands_on_number_zero(unit: &[u8]) -> bool {
    let (zero, one) = if unit[0] == 0x67 {
        (sps(0, 1), sps(1, 1))
    } else {
        (pps(0, 1), pps(1, 1))
    };
    let mut sets = avc();
    sets.observe(&annex_b(&[&zero, &one])).expect("两份");
    sets.observe(&annex_b(&[unit])).expect("仍然记录");
    sets.annex_b() == annex_b(&[unit, &one])
}

fn avc() -> Sets {
    Sets::new(h264::SYNTAX)
}

fn hevc() -> Sets {
    Sets::new(h265::SYNTAX)
}

/// 类型为 `kind` 的 HEVC 单元。
fn hevc_unit(kind: u8) -> [u8; 4] {
    [kind << 1, 0x01, 0xAF, 0x08]
}

#[test]
fn a_group_of_sets_is_remembered_in_the_order_a_decoder_needs_them() {
    let mut sets = avc();
    let (sequence, picture) = (sps(0, 1), pps(0, 1));

    assert_eq!(
        sets.observe(&annex_b(&[&picture, &sequence])),
        Ok(SETS),
        "图像参数集先到"
    );

    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &picture]));
    assert!(sets.complete());
}

#[test]
fn a_set_with_the_same_number_replaces_the_earlier_one_and_the_others_stay() {
    let mut sets = avc();
    let (sequence, first, second) = (sps(0, 1), pps(0, 1), pps(1, 1));
    sets.observe(&annex_b(&[&sequence, &first, &second]))
        .expect("整组");
    let replaced = pps(1, 2);
    let unit = annex_b(&[&replaced, AVC_DELTA]);

    assert_eq!(
        sets.observe(&unit),
        Ok(Seen {
            changed: true,
            ..DELTA
        })
    );
    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &first, &replaced]));

    assert_eq!(
        sets.observe(&unit),
        Ok(DELTA),
        "相同的参数集再次到达不视为变化"
    );
    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &first, &replaced]));

    let newer = sps(0, 2);
    assert_eq!(
        sets.observe(&annex_b(&[&newer, &first])),
        Ok(SETS),
        "一组中有一个发生变化即视为变化"
    );
    assert_eq!(sets.annex_b(), annex_b(&[&newer, &first, &replaced]));
}

#[test]
fn every_number_a_set_may_carry_has_a_place_of_its_own() {
    let mut sets = avc();
    for id in 0..=31 {
        assert_eq!(sets.observe(&annex_b(&[&sps(id, 0)])), Ok(SETS), "{id}");
    }
    for id in 0..=255 {
        assert_eq!(sets.observe(&annex_b(&[&pps(id, 0)])), Ok(SETS), "{id}");
    }
    let remembered = sets.annex_b();
    let places = remembered.windows(4).filter(|code| *code == START_CODE);
    assert_eq!(places.count(), 32 + 256);

    // 超出范围的编号按 0 号处理。
    assert!(lands_on_number_zero(&sps(32, 0)));
    assert!(lands_on_number_zero(&pps(256, 0)));
    assert!(!lands_on_number_zero(&sps(31, 0)));
    assert!(!lands_on_number_zero(&pps(255, 0)));
}

#[test]
fn the_number_is_read_with_emulation_prevention_bytes_taken_out() {
    // 三个零字节在线上写成 `00 00 03 00`；移除其中的 `03` 之后，第 24 位起是 `010`：1 号。
    let escaped = [0x67, 0x00, 0x00, 0x03, 0x00, 0x50];
    let mut sets = avc();
    sets.observe(&annex_b(&[&escaped])).expect("可以读出");

    let same_number = sps(1, 7);
    sets.observe(&annex_b(&[&same_number])).expect("可以读出");
    assert_eq!(sets.annex_b(), annex_b(&[&same_number]), "编号相同，替换");

    let other_number = sps(0, 7);
    sets.observe(&annex_b(&[&other_number])).expect("可以读出");
    assert_eq!(sets.annex_b(), annex_b(&[&other_number, &same_number]));

    // 两个零字节不相邻，其后的 `03` 即为内容：此处它是编号的开头，6 个零之后的数超出了范围。
    let apart = [0x67, 0x00, 0x42, 0x00, 0x03, 0x40];
    assert!(lands_on_number_zero(&apart));
    assert!(!lands_on_number_zero(&escaped));
}

#[test]
fn a_set_too_short_to_carry_its_number_counts_as_number_zero() {
    let short: [&[u8]; 6] = [
        &[0x67],
        &[0x67, 0x42, 0x00, 0x1F],
        // 5 个零之后应有 6 位，窗口中只剩 3 位。
        &[0x67, 0x42, 0x00, 0x1F, 0x04],
        &[0x68],
        &[0x68, 0x00],
        // 4 个零之后应有 5 位，只剩 4 位：相差一位。
        &[0x68, 0x08],
    ];
    for unit in short {
        assert!(lands_on_number_zero(unit), "{unit:02X?}");
    }
    // 64 位的窗口全为零时同样无法读出。
    let zeros = [&[0x68][..], &[0; 16]].concat();
    assert!(lands_on_number_zero(&zeros));
    // 可以读出的不在此列：补上所差的一位，即为 15 号。
    assert!(!lands_on_number_zero(&[0x68, 0x08, 0x00]));
}

#[test]
fn a_number_that_just_fits_at_the_end_of_the_set_is_read() {
    // 31 号：5 个零、一个一、5 位，恰好到该字节之后第 3 位为止。
    let last = [0x67, 0x42, 0x00, 0x1F, 0x04, 0x00];
    let mut sets = avc();
    sets.observe(&annex_b(&[&last, &sps(31, 9)]))
        .expect("可以读出");

    assert_eq!(sets.annex_b(), annex_b(&[&sps(31, 9)]));
}

#[test]
fn the_sets_are_complete_once_there_is_one_of_every_kind() {
    let mut sets = avc();
    assert!(!sets.complete());
    sets.observe(&annex_b(&[&pps(3, 0)])).expect("图像参数集");
    assert!(!sets.complete());
    sets.observe(&annex_b(&[&sps(5, 0)])).expect("序列参数集");
    assert!(sets.complete());

    let mut only_sequence = avc();
    only_sequence
        .observe(&annex_b(&[&sps(0, 0)]))
        .expect("序列参数集");
    assert!(!only_sequence.complete());

    let mut sets = hevc();
    for (set, complete) in [(HEVC_VPS, false), (HEVC_SPS, false), (HEVC_PPS, true)] {
        sets.observe(&annex_b(&[set])).expect("参数集");
        assert_eq!(sets.complete(), complete);
    }
}

#[test]
fn only_what_precedes_the_first_slice_is_looked_at() {
    let (sequence, picture) = (sps(0, 1), pps(0, 1));
    // 片的内容中有一段形似起始码加参数集的字节。
    let slice = [AVC_IDR, &START_CODE, &sps(4, 4)].concat();
    let unit = annex_b(&[AVC_DELIMITER, AVC_SUPPLEMENTAL, &sequence, &picture, &slice]);
    let mut sets = avc();

    assert_eq!(
        sets.observe(&unit),
        Ok(Seen {
            changed: true,
            ..KEYFRAME
        })
    );
    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &picture]));

    assert_eq!(
        sets.observe(&annex_b(&[AVC_DELTA, &pps(9, 9)])),
        Ok(DELTA),
        "片之后的内容不检查"
    );
    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &picture]));
}

#[test]
fn start_codes_of_three_bytes_delimit_sets_just_as_well() {
    let (sequence, picture) = (sps(0, 1), pps(0, 1));
    let unit = [
        &[0, 0, 1][..],
        &sequence,
        &[0, 0, 1],
        &picture,
        &[0, 0, 1],
        AVC_IDR,
    ]
    .concat();
    let mut sets = avc();

    assert_eq!(
        sets.observe(&unit),
        Ok(Seen {
            changed: true,
            ..KEYFRAME
        })
    );
    assert_eq!(sets.annex_b(), annex_b(&[&sequence, &picture]));
}

#[test]
fn an_h264_picture_is_a_keyframe_when_its_first_slice_is_an_idr_slice() {
    let mut sets = avc();
    for header in [0x65, 0x25, 0x45, 0x05] {
        assert_eq!(sets.observe(&annex_b(&[&[header, 0x88]])), Ok(KEYFRAME));
    }
    for header in [0x41, 0x61, 0x01, 0x02, 0x03, 0x04] {
        assert_eq!(sets.observe(&annex_b(&[&[header, 0x9A]])), Ok(DELTA));
    }
    // 第一个片不是 IDR 片：其后即使有 IDR 片也不计入。
    assert_eq!(sets.observe(&annex_b(&[AVC_DELTA, AVC_IDR])), Ok(DELTA));
    assert_eq!(
        sets.observe(&annex_b(&[AVC_DELIMITER, AVC_SUPPLEMENTAL, AVC_IDR])),
        Ok(KEYFRAME)
    );
    // 没有片时：没有画面。
    for header in [0x00, 0x06, 0x09, 0x0A, 0x0C, 0x1F] {
        assert_eq!(
            sets.observe(&annex_b(&[&[header, 0x80]])),
            Ok(Seen::default()),
            "{header:#04X}"
        );
    }
    assert_eq!(h264::IDR, 5);
}

#[test]
fn an_hevc_picture_is_a_keyframe_when_its_first_slice_is_a_random_access_one() {
    let mut sets = hevc();
    for kind in 0..32 {
        let expected = if (16..=23).contains(&kind) {
            KEYFRAME
        } else {
            DELTA
        };
        assert_eq!(
            sets.observe(&annex_b(&[&hevc_unit(kind)])),
            Ok(expected),
            "{kind}"
        );
    }
    for kind in 35..64 {
        assert_eq!(
            sets.observe(&annex_b(&[&hevc_unit(kind)])),
            Ok(Seen::default()),
            "{kind}"
        );
    }
    // 定界符（35）、增强信息（39）之后是随机接入的片（19）。
    let unit = annex_b(&[&hevc_unit(35), &hevc_unit(39), &hevc_unit(19)]);
    assert_eq!(sets.observe(&unit), Ok(KEYFRAME));
    assert_eq!(h265::unit_type(0x26), 19);
    assert_eq!(h265::unit_type(0xFF), 63);
}

#[test]
fn hevc_sets_are_kept_one_of_each_kind() {
    let mut sets = hevc();
    let group = annex_b(&[HEVC_PPS, HEVC_SPS, HEVC_VPS, &hevc_unit(19)]);
    assert_eq!(
        sets.observe(&group),
        Ok(Seen {
            changed: true,
            ..KEYFRAME
        })
    );
    assert_eq!(sets.annex_b(), annex_b(&[HEVC_VPS, HEVC_SPS, HEVC_PPS]));

    let newer: &[u8] = &[0x44, 0x01, 0xC0, 0xF3];
    assert_eq!(sets.observe(&annex_b(&[newer])), Ok(SETS));
    assert_eq!(sets.annex_b(), annex_b(&[HEVC_VPS, HEVC_SPS, newer]));
}

#[test]
fn the_sets_remembered_are_bounded() {
    let sequence = sps(0, 0);
    let filling = |length: usize| [&pps(0, 0)[..], &vec![0x55; length - 3]].concat();
    let room = MOST_BYTES - sequence.len();

    let mut sets = avc();
    sets.observe(&annex_b(&[&sequence])).expect("序列参数集");
    assert_eq!(sets.observe(&annex_b(&[&filling(room)])), Ok(SETS));
    // 更换为同样大小的另一份：先前的一份占用的字节不再计入。
    let mut other = filling(room);
    other[2] = 1;
    assert_eq!(sets.observe(&annex_b(&[&other])), Ok(SETS));
    assert_eq!(
        sets.observe(&annex_b(&[&pps(1, 0)])),
        Err(Error::SetsTooLarge)
    );

    let mut sets = avc();
    sets.observe(&annex_b(&[&sequence])).expect("序列参数集");
    assert_eq!(
        sets.observe(&annex_b(&[&filling(room + 1)])),
        Err(Error::SetsTooLarge)
    );
}

#[test]
fn data_without_a_unit_shows_nothing() {
    let mut sets = avc();
    for data in [&[][..], &[0x65, 0x88], &START_CODE, &[0, 0, 1]] {
        assert_eq!(sets.observe(data), Ok(Seen::default()), "{data:02X?}");
    }
    // 参数集之后跟有一个没有内容的起始码：参数集仍然记录。
    let trailing = [&annex_b(&[&sps(0, 1)])[..], &START_CODE].concat();
    assert_eq!(sets.observe(&trailing), Ok(SETS));
    assert_eq!(sets.annex_b(), annex_b(&[&sps(0, 1)]));
}
