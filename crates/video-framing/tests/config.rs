use box_sim::Rng;
use video_framing::config::{
    self, avc_parameter_sets, hevc_parameter_sets, MOST_PICTURE_SETS, MOST_SEQUENCE_SETS,
};
use video_framing::Error;

/// avcC 记录：版本 1，长度前缀 4 字节，其后是给定的各参数集。
fn avc_record(sequence: &[&[u8]], picture: &[&[u8]]) -> Vec<u8> {
    let mut record = vec![1, 0x64, 0x00, 0x1F, 0xFF, 0xE0 | sequence.len() as u8];
    for set in sequence {
        record.extend_from_slice(&(set.len() as u16).to_be_bytes());
        record.extend_from_slice(set);
    }
    record.push(picture.len() as u8);
    for set in picture {
        record.extend_from_slice(&(set.len() as u16).to_be_bytes());
        record.extend_from_slice(set);
    }
    record
}

/// hvcC 记录：版本 1，长度前缀 4 字节，其后是给定的各数组（类型与其中的单元）。
fn hevc_record(arrays: &[(u8, &[&[u8]])]) -> Vec<u8> {
    let mut record = vec![0; 23];
    record[0] = 1;
    record[21] = 0xFF;
    record[22] = arrays.len() as u8;
    for (kind, units) in arrays {
        record.push(*kind);
        record.extend_from_slice(&(units.len() as u16).to_be_bytes());
        for unit in *units {
            record.extend_from_slice(&(unit.len() as u16).to_be_bytes());
            record.extend_from_slice(unit);
        }
    }
    record
}

#[test]
fn an_avc_record_gives_its_parameter_sets_in_order() {
    let record = avc_record(&[&[0x67, 0xAA]], &[&[0x68, 0xBB]]);

    let sets = avc_parameter_sets(&record).expect("记录完整");

    assert_eq!(
        sets.annex_b[..],
        [0, 0, 0, 1, 0x67, 0xAA, 0, 0, 0, 1, 0x68, 0xBB]
    );
    assert_eq!((sets.video, sets.sequence, sets.picture), (0, 1, 1));
    assert_eq!(sets.length_size, 4);
}

#[test]
fn an_avc_record_may_carry_several_sets_of_one_kind_and_none_of_the_other() {
    let record = avc_record(&[], &[&[0x68], &[0x69]]);

    let sets = avc_parameter_sets(&record).expect("记录完整");

    assert_eq!(sets.annex_b[..], [0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x69]);
    assert_eq!((sets.sequence, sets.picture), (0, 2));
}

#[test]
fn an_avc_record_reports_the_width_of_the_length_prefix() {
    let mut record = avc_record(&[&[0x67]], &[&[0x68]]);
    record[4] = 0xFC;

    assert_eq!(
        avc_parameter_sets(&record).map(|sets| sets.length_size),
        Ok(1)
    );
}

#[test]
fn an_avc_record_that_ends_early_is_refused() {
    let whole = avc_record(&[&[0x67, 0xAA]], &[&[0x68, 0xBB]]);

    for len in 0..whole.len() {
        assert_eq!(
            avc_parameter_sets(&whole[..len]),
            Err(Error::Truncated),
            "只有前 {len} 个字节"
        );
    }
}

#[test]
fn an_avc_record_of_another_version_is_refused() {
    let mut record = avc_record(&[&[0x67]], &[&[0x68]]);
    record[0] = 2;

    assert_eq!(avc_parameter_sets(&record), Err(Error::UnsupportedConfig));
}

#[test]
fn an_empty_parameter_set_is_refused() {
    assert_eq!(
        avc_parameter_sets(&avc_record(&[&[]], &[&[0x68]])),
        Err(Error::EmptyUnit)
    );
    assert_eq!(
        hevc_parameter_sets(&hevc_record(&[(33, &[&[]])])),
        Err(Error::EmptyUnit)
    );
}

#[test]
fn an_hevc_record_gives_its_parameter_sets_in_order() {
    let record = hevc_record(&[
        (0x20, &[&[0x40, 0x01]]),
        (0x21, &[&[0x42, 0x01, 0x02]]),
        (0x22, &[&[0x44, 0x01], &[0x44, 0x02]]),
    ]);

    let sets = hevc_parameter_sets(&record).expect("记录完整");

    assert_eq!(
        sets.annex_b[..],
        [
            0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0x02, 0, 0, 0, 1, 0x44, 0x01, 0, 0, 0,
            1, 0x44, 0x02
        ]
    );
    assert_eq!((sets.video, sets.sequence, sets.picture), (1, 1, 2));
    assert_eq!(sets.length_size, 4);
}

#[test]
fn the_array_type_of_an_hevc_record_is_read_from_its_low_six_bits() {
    let record = hevc_record(&[(0x80 | 0x21, &[&[0x42]]), (39, &[&[0x4E]])]);

    let sets = hevc_parameter_sets(&record).expect("记录完整");

    assert_eq!(sets.annex_b[..], [0, 0, 0, 1, 0x42, 0, 0, 0, 1, 0x4E]);
    assert_eq!((sets.video, sets.sequence, sets.picture), (0, 1, 0));
}

#[test]
fn an_hevc_record_that_ends_early_is_refused() {
    let whole = hevc_record(&[(0x20, &[&[0x40, 0x01]]), (0x21, &[&[0x42, 0x01]])]);

    for len in 0..whole.len() {
        assert_eq!(
            hevc_parameter_sets(&whole[..len]),
            Err(Error::Truncated),
            "只有前 {len} 个字节"
        );
    }
}

#[test]
fn an_hevc_record_of_another_version_is_refused() {
    let mut record = hevc_record(&[]);
    record[0] = 2;

    assert_eq!(hevc_parameter_sets(&record), Err(Error::UnsupportedConfig));
}

#[test]
fn arbitrary_bytes_are_either_read_or_refused() {
    let mut rng = Rng::new(11);
    for _ in 0..20_000 {
        let len = rng.below(80) as usize;
        let mut data = rng.bytes(len);
        if let Some(first) = data.first_mut() {
            *first = 1;
        }

        for sets in [avc_parameter_sets(&data), hevc_parameter_sets(&data)]
            .into_iter()
            .flatten()
        {
            assert!(sets.annex_b.len() <= data.len() * 2);
            assert!((1..=4).contains(&sets.length_size));
        }
    }
}

/// 以 4 字节起始码分隔的一组 NAL 单元。
fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    }
    out
}

const SEQUENCE: &[u8] = &[0x67, 0x4D, 0x40, 0x29, 0xAC];
const PICTURE: &[u8] = &[0x68, 0xEE];

#[test]
fn parameter_sets_are_written_as_an_avc_record() {
    let sets = [
        0, 0, 0, 1, 0x67, 0x4D, 0x40, 0x29, 0xAC, 0, 0, 1, 0x68, 0xEE,
    ];

    let record = config::avc_record(&sets).expect("参数集齐全");

    assert_eq!(
        record[..],
        [
            1, 0x4D, 0x40, 0x29, 0xFF, 0xE1, 0, 5, 0x67, 0x4D, 0x40, 0x29, 0xAC, 1, 0, 2, 0x68,
            0xEE
        ]
    );
}

#[test]
fn a_written_avc_record_reads_back_as_the_same_sets() {
    let mut rng = Rng::new(20_261_216);
    for round in 0..300 {
        let mut set = |header: u8| {
            let len = 3 + rng.below(40);
            let body = (0..len).map(|_| 1 + rng.below(255) as u8);
            [header].into_iter().chain(body).collect::<Vec<u8>>()
        };
        let sequence: Vec<Vec<u8>> = (0..1 + round % 3).map(|_| set(0x67)).collect();
        let picture: Vec<Vec<u8>> = (0..round % 4).map(|_| set(0x68)).collect();
        let units: Vec<&[u8]> = sequence.iter().chain(&picture).map(Vec::as_slice).collect();
        let sets = annex_b(&units);

        let record = config::avc_record(&sets).expect("参数集齐全");
        let read = avc_parameter_sets(&record).expect("记录完整");

        assert_eq!(read.annex_b[..], sets[..], "第 {round} 组");
        assert_eq!(
            (read.sequence, read.picture, read.length_size),
            (sequence.len(), picture.len(), 4),
            "第 {round} 组"
        );
    }
}

#[test]
fn sequence_sets_come_first_in_the_record_and_other_units_are_left_out() {
    let enhancement: &[u8] = &[0x06, 0x05, 0x01];
    let second: &[u8] = &[0x68, 0xCE];
    let sets = annex_b(&[PICTURE, enhancement, SEQUENCE, second]);

    let record = config::avc_record(&sets).expect("参数集齐全");

    let header: &[u8] = &[1, 0x4D, 0x40, 0x29, 0xFF, 0xE1];
    let expected = [
        header,
        &[0, 5],
        SEQUENCE,
        &[2],
        &[0, 2],
        PICTURE,
        &[0, 2],
        second,
    ];
    assert_eq!(record[..], expected.concat()[..]);
}

#[test]
fn a_record_is_not_written_without_a_sequence_set_of_four_bytes() {
    assert_eq!(
        config::avc_record(&annex_b(&[PICTURE])),
        Err(Error::Truncated)
    );
    assert_eq!(
        config::avc_record(&annex_b(&[&SEQUENCE[..3], PICTURE])),
        Err(Error::Truncated)
    );
    assert!(config::avc_record(&annex_b(&[&SEQUENCE[..4]])).is_ok());
}

#[test]
fn a_record_holds_only_as_many_sets_as_its_counts_can_say() {
    let written = |sequence: usize, picture: usize| {
        let units: Vec<&[u8]> = [vec![SEQUENCE; sequence], vec![PICTURE; picture]].concat();
        config::avc_record(&annex_b(&units)).map(|record| record[5] & 0x1F)
    };

    assert_eq!(written(MOST_SEQUENCE_SETS, MOST_PICTURE_SETS), Ok(31));
    assert_eq!(
        written(MOST_SEQUENCE_SETS + 1, 0),
        Err(Error::Unrepresentable)
    );
    assert_eq!(
        written(1, MOST_PICTURE_SETS + 1),
        Err(Error::Unrepresentable)
    );
}

#[test]
fn a_set_longer_than_its_length_field_can_say_is_refused() {
    let written = |len: usize| {
        let mut long = vec![0x55; len];
        long[0] = 0x68;
        config::avc_record(&annex_b(&[SEQUENCE, &long])).map(|record| record.len())
    };
    let most = usize::from(u16::MAX);

    assert_eq!(written(most), Ok(6 + 2 + SEQUENCE.len() + 1 + 2 + most));
    assert_eq!(written(most + 1), Err(Error::Unrepresentable));
}

#[test]
fn sets_that_are_not_annex_b_are_refused() {
    assert_eq!(config::avc_record(SEQUENCE), Err(Error::MissingStartCode));
    assert_eq!(config::avc_record(&[]), Err(Error::Truncated));
}
