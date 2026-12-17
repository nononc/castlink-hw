mod support;

use box_model::video::Codec;
use box_sim::Rng;
use bytes::BytesMut;
use proto_carplay::screen::{Decoder, Error, Item, Key, Writer, HEADER, MAX_BODY};
use support::{
    annex_b, avc_record, feed, frame, hevc_record, key, length_prefixed, pair, sets, IDR, PPS,
    SLICE, SPS,
};

/// 一条流的全部字节：依次封入给定的访问单元（长度前缀的写法）。
fn stream_of(writer: &mut Writer, access_units: &[&[&[u8]]]) -> BytesMut {
    let mut wire = BytesMut::new();
    for units in access_units {
        writer
            .frame(&length_prefixed(units), &mut wire)
            .expect("访问单元不超过上限");
    }
    wire
}

fn config(writer: &mut Writer, record: &[u8]) -> BytesMut {
    let mut wire = BytesMut::new();
    writer.plain(1, record, &mut wire).expect("记录不超过上限");
    wire
}

#[test]
fn length_prefixed_access_units_come_out_as_annex_b() {
    let (mut writer, mut decoder) = pair();
    let wire = stream_of(&mut writer, &[&[SPS, PPS, IDR], &[SLICE]]);

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(
        items,
        [frame(&annex_b(&[SPS, PPS, IDR])), frame(&annex_b(&[SLICE]))]
    );
}

#[test]
fn an_access_unit_that_is_already_annex_b_passes_through() {
    let (mut writer, mut decoder) = pair();
    let plain = annex_b(&[SPS, IDR]);
    let mut wire = BytesMut::new();
    writer.frame(&plain, &mut wire).expect("不超过上限");

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(items, [frame(&plain)]);
}

#[test]
fn an_annex_b_access_unit_with_an_empty_unit_is_refused() {
    let (mut writer, mut decoder) = pair();
    let mut wire = BytesMut::new();
    writer
        .frame(&[0, 0, 0, 1, 0, 0, 0, 1, 0x65], &mut wire)
        .expect("不超过上限");

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert!(items.is_empty());
    assert_eq!(error, Some(Error::Framing(video_framing::Error::EmptyUnit)));
}

#[test]
fn an_access_unit_with_a_bad_length_prefix_is_refused() {
    let (mut writer, mut decoder) = pair();
    let mut wire = BytesMut::new();
    writer
        .frame(&[0, 0, 0, 9, 0x65], &mut wire)
        .expect("不超过上限");

    let (_, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, Some(Error::Framing(video_framing::Error::Truncated)));
}

#[test]
fn an_encrypted_record_with_no_plaintext_gives_an_empty_frame() {
    let (mut writer, mut decoder) = pair();
    let mut wire = BytesMut::new();
    writer.frame(&[], &mut wire).expect("不超过上限");

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(items, [frame(&[])]);
}

#[test]
fn records_arriving_in_pieces_of_any_size_decode_the_same() {
    let (mut writer, _) = pair();
    let mut wire = config(&mut writer, &avc_record(&[SPS], &[PPS]));
    wire.unsplit(stream_of(
        &mut writer,
        &[&[IDR], &[SLICE], &[SLICE, SLICE], &[SLICE]],
    ));
    let (whole, _) = feed(&mut Decoder::new(&key()), &wire, usize::MAX);
    assert_eq!(whole.len(), 5);

    for chunk in [1, 2, 7, HEADER - 1, HEADER, HEADER + 1, 500] {
        let (items, error) = feed(&mut Decoder::new(&key()), &wire, chunk);

        assert_eq!(error, None, "每次送入 {chunk} 字节");
        assert_eq!(items, whole, "每次送入 {chunk} 字节");
    }
}

#[test]
fn a_partial_record_at_the_end_waits_for_the_rest() {
    let (mut writer, mut decoder) = pair();
    let wire = stream_of(&mut writer, &[&[IDR], &[SLICE]]);
    let cut = wire.len() - 3;

    let (first, error) = feed(&mut decoder, &wire[..cut], usize::MAX);
    assert_eq!(error, None);
    assert_eq!(first, [frame(&annex_b(&[IDR]))]);

    let (rest, error) = feed(&mut decoder, &wire[cut..], usize::MAX);
    assert_eq!(error, None);
    assert_eq!(rest, [frame(&annex_b(&[SLICE]))]);
}

#[test]
fn a_bare_configuration_record_gives_parameter_sets() {
    let (mut writer, mut decoder) = pair();
    let wire = config(&mut writer, &avc_record(&[SPS], &[PPS]));

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(items, [sets(Codec::H264, &annex_b(&[SPS, PPS]))]);
}

#[test]
fn a_configuration_record_inside_a_box_gives_parameter_sets() {
    let (mut writer, mut decoder) = pair();
    let mut boxed = vec![0, 0, 0, 0x1B];
    boxed.extend_from_slice(b"avcC");
    boxed.extend_from_slice(&avc_record(&[SPS], &[PPS]));
    let wire = config(&mut writer, &boxed);

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(items, [sets(Codec::H264, &annex_b(&[SPS, PPS]))]);
}

#[test]
fn an_hevc_configuration_record_gives_parameter_sets_bare_or_boxed() {
    let (vps, sps, pps): (&[u8], &[u8], &[u8]) = (&[0x40, 1], &[0x42, 1], &[0x44, 1]);
    let record = hevc_record(&[(32, &[vps]), (33, &[sps]), (34, &[pps])]);
    let mut boxed = b"\0\0\0\x20hvcC".to_vec();
    boxed.extend_from_slice(&record);

    for body in [record, boxed] {
        let (mut writer, mut decoder) = pair();
        let wire = config(&mut writer, &body);

        let (items, error) = feed(&mut decoder, &wire, usize::MAX);

        assert_eq!(error, None);
        assert_eq!(items, [sets(Codec::H265, &annex_b(&[vps, sps, pps]))]);
    }
}

#[test]
fn an_empty_configuration_record_and_records_of_other_kinds_are_skipped() {
    let (mut writer, mut decoder) = pair();
    let mut wire = config(&mut writer, &[]);
    writer
        .plain(2, &[0xAA, 0xBB], &mut wire)
        .expect("不超过上限");
    writer.plain(0xFF, &[], &mut wire).expect("不超过上限");
    wire.unsplit(stream_of(&mut writer, &[&[IDR]]));

    let (items, error) = feed(&mut decoder, &wire, usize::MAX);

    assert_eq!(error, None);
    assert_eq!(items, [frame(&annex_b(&[IDR]))]);
}

#[test]
fn an_h264_configuration_without_a_sequence_or_a_picture_set_is_refused() {
    for record in [avc_record(&[], &[PPS]), avc_record(&[SPS], &[])] {
        let mut boxed = b"avcC".to_vec();
        boxed.extend_from_slice(&record);
        for body in [record.clone(), boxed] {
            let (mut writer, mut decoder) = pair();
            let wire = config(&mut writer, &body);

            let (items, error) = feed(&mut decoder, &wire, usize::MAX);

            assert!(items.is_empty());
            assert!(
                matches!(error, Some(Error::MissingParameterSets | Error::Framing(_))),
                "{error:?}"
            );
            assert_eq!(decoder.poll(), Ok(None));
        }
    }
}

#[test]
fn an_hevc_configuration_missing_one_kind_of_parameter_set_is_refused() {
    let (vps, sps, pps): (&[u8], &[u8], &[u8]) = (&[0x40, 1], &[0x42, 1], &[0x44, 1]);
    let incomplete = [
        hevc_record(&[(33, &[sps]), (34, &[pps])]),
        hevc_record(&[(32, &[vps]), (34, &[pps])]),
        hevc_record(&[(32, &[vps]), (33, &[sps]), (34, &[])]),
    ];
    for record in incomplete {
        let (mut writer, mut decoder) = pair();
        let wire = config(&mut writer, &record);

        let (_, error) = feed(&mut decoder, &wire, usize::MAX);

        assert_eq!(error, Some(Error::MissingParameterSets));
    }
}

#[test]
fn a_configuration_whose_length_prefix_is_not_four_bytes_is_refused() {
    let mut avc = avc_record(&[SPS], &[PPS]);
    avc[4] = 0xFD;
    let (vps, sps, pps): (&[u8], &[u8], &[u8]) = (&[0x40, 1], &[0x42, 1], &[0x44, 1]);
    let mut hevc = hevc_record(&[(32, &[vps]), (33, &[sps]), (34, &[pps])]);
    hevc[21] = 0xF1;

    for record in [avc, hevc] {
        let (mut writer, mut decoder) = pair();
        let wire = config(&mut writer, &record);

        let (_, error) = feed(&mut decoder, &wire, usize::MAX);

        assert_eq!(error, Some(Error::UnsupportedLengthSize));
    }
}

#[test]
fn a_frame_altered_in_its_header_its_body_or_its_tag_fails_the_stream_for_good() {
    let (mut writer, _) = pair();
    let intact = stream_of(&mut writer, &[&[IDR], &[SLICE]]);
    let last = intact.len() - 1;

    for at in [5, HEADER - 1, HEADER, HEADER + 4, last] {
        let mut wire = intact.clone();
        wire[at] ^= 0x01;
        let mut decoder = Decoder::new(&key());

        let (_, error) = feed(&mut decoder, &wire, usize::MAX);

        assert_eq!(error, Some(Error::Authentication), "改动第 {at} 个字节");
        assert_eq!(decoder.poll(), Ok(None));
        decoder.push(intact.clone());
        assert_eq!(decoder.poll(), Ok(None));
    }
}

#[test]
fn frames_arriving_out_of_order_do_not_decode() {
    let (mut writer, mut decoder) = pair();
    let first = stream_of(&mut writer, &[&[IDR]]);
    let second = stream_of(&mut writer, &[&[SLICE]]);
    let mut swapped = second;
    swapped.unsplit(first);

    let (items, error) = feed(&mut decoder, &swapped, usize::MAX);

    assert!(items.is_empty());
    assert_eq!(error, Some(Error::Authentication));
}

#[test]
fn an_encrypted_record_too_short_to_hold_its_tag_is_refused() {
    for length in [0, 1, 15] {
        let (mut writer, mut decoder) = pair();
        let mut wire = BytesMut::new();
        writer
            .plain(0, &vec![0; length], &mut wire)
            .expect("不超过上限");

        let (_, error) = feed(&mut decoder, &wire, usize::MAX);

        assert_eq!(error, Some(Error::ShortRecord), "正文 {length} 字节");
    }
}

#[test]
fn a_record_may_be_as_large_as_the_limit_and_no_larger() {
    let mut header = vec![0; HEADER];
    header[4] = 2;

    header[..4].copy_from_slice(&(MAX_BODY as u32).to_le_bytes());
    let mut decoder = Decoder::new(&key());
    assert_eq!(feed(&mut decoder, &header, usize::MAX), (Vec::new(), None));

    header[..4].copy_from_slice(&(MAX_BODY as u32 + 1).to_le_bytes());
    let mut decoder = Decoder::new(&key());
    assert_eq!(
        feed(&mut decoder, &header, usize::MAX),
        (Vec::new(), Some(Error::RecordTooLarge))
    );
}

#[test]
fn the_writer_refuses_what_the_decoder_would_refuse() {
    let mut writer = Writer::new(&key());
    let mut wire = BytesMut::new();

    assert_eq!(
        writer.plain(1, &vec![0; MAX_BODY + 1], &mut wire),
        Err(Error::RecordTooLarge)
    );
    assert_eq!(
        writer.frame(&vec![0; MAX_BODY - 15], &mut wire),
        Err(Error::RecordTooLarge)
    );
    assert!(wire.is_empty());
}

#[test]
fn streams_under_different_keys_do_not_decode_each_other() {
    let mut writer = Writer::new(&Key::derive(b"one secret", 1));
    let wire = stream_of(&mut writer, &[&[IDR]]);

    for other in [Key::derive(b"one secret", 2), Key::derive(b"another", 1)] {
        let (_, error) = feed(&mut Decoder::new(&other), &wire, usize::MAX);

        assert_eq!(error, Some(Error::Authentication));
    }
    let (items, error) = feed(
        &mut Decoder::new(&Key::derive(b"one secret", 1)),
        &wire,
        usize::MAX,
    );
    assert_eq!((items.len(), error), (1, None));
}

#[test]
fn arbitrary_bytes_and_altered_streams_are_either_decoded_or_refused() {
    let mut rng = Rng::new(20_261_215);
    let (mut writer, _) = pair();
    let mut valid = config(&mut writer, &avc_record(&[SPS], &[PPS]));
    valid.unsplit(stream_of(&mut writer, &[&[IDR], &[SLICE], &[SLICE]]));

    for round in 0..3_000 {
        let mut wire = if round % 2 == 0 {
            let len = rng.below(400) as usize;
            rng.bytes(len)
        } else {
            valid.to_vec()
        };
        // 使记录头中的长度多数情况下是较小的数，解析才能到达头之后的部分。
        for _ in 0..1 + rng.below(4) {
            if wire.is_empty() {
                break;
            }
            let at = rng.below(wire.len() as u64) as usize;
            wire[at] = rng.below(256) as u8;
        }
        if wire.len() >= 8 && round % 4 == 0 {
            wire[1..4].fill(0);
            wire[4] = rng.below(3) as u8;
        }
        let chunk = 1 + rng.below(200) as usize;
        let mut decoder = Decoder::new(&key());

        let (items, error) = feed(&mut decoder, &wire, chunk);

        for item in &items {
            if let Item::Frame(bytes) = item {
                assert!(bytes.len() <= wire.len());
            }
        }
        if error.is_some() {
            assert_eq!(decoder.poll(), Ok(None));
        }
    }
}

#[test]
fn each_error_says_what_is_wrong_with_the_stream() {
    let said: Vec<String> = [
        Error::RecordTooLarge,
        Error::ShortRecord,
        Error::Authentication,
        Error::CounterExhausted,
        Error::Framing(video_framing::Error::Truncated),
        Error::UnsupportedLengthSize,
        Error::MissingParameterSets,
    ]
    .iter()
    .map(Error::to_string)
    .collect();

    assert_eq!(
        said,
        [
            "画面流的记录超过长度上限",
            "加密记录的长度不足以容纳校验值",
            "画面流的校验不符",
            "加密记录的条数超出计数的范围",
            "画面流的内容结构不符：数据不完整",
            "配置记录的长度前缀不是 4 字节",
            "配置记录缺少必需的参数集",
        ]
    );
}
