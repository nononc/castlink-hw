//! 分片的 MP4：配置记录与参照的对照值逐字节相同；初始化段与片段中各个盒的大小、次序与内容；
//! 样本中没有参数集与定界符；不可用的参数集不予采用。

use box_model::video::Size;
use browser_receiver::fmp4::{fragment, sample, Track, TIMESCALE};

fn hex(text: &str) -> Vec<u8> {
    let digit = |at: usize| u8::from_str_radix(&text[at..at + 2], 16).expect("十六进制数字");
    (0..text.len()).step_by(2).map(digit).collect()
}

/// 各个单元各以四字节的起始码开头。
fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().map(|unit| [&[0, 0, 0, 1], *unit].concat());
    framed.collect::<Vec<_>>().concat()
}

// 以下的参数集与配置记录取自 CastLink 的 `Tests/BrowserReceiverTests/H264Fixtures.swift`：
// 参数集由真实的编码器给出，配置记录是另一个封装工具对同一码流写出的结果。
/// 64×48，受限的基线档次。
const SPS_BASELINE: &str = "6742c00ad9047b0110000003001000000303c0f1226480";
const PPS_BASELINE: &str = "68cb83cb20";
const RECORD_BASELINE: &str =
    "0142c00affe100176742c00ad9047b0110000003001000000303c0f122648001000568cb83cb20";
/// 1280×720，高档次。
const SPS_HIGH: &str = "6764001facb200a00b760220000003002000000781e30649";
const PPS_HIGH: &str = "68ebc3cb22c0";
const RECORD_HIGH: &str =
    "0164001fffe100186764001facb200a00b760220000003002000000781e3064901000668ebc3cb22c0fdf8f800";
/// 320×240，高档次，色度格式为 4:2:2。
const SPS_422: &str = "677a000dbcb20283f60220000003002000000781e28549";
const RECORD_422: &str =
    "017a000dffe10017677a000dbcb20283f60220000003002000000781e2854901000668ebc3cb22c0fef8f800";

const SEI: [u8; 5] = [0x06, 0x05, 0x01, 0xAA, 0x80];
const AUD: [u8; 2] = [0x09, 0xF0];
const IDR: [u8; 5] = [0x65, 0x88, 0x84, 0x21, 0xA0];
const DELTA: [u8; 4] = [0x41, 0x9A, 0x38, 0x11];

const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

fn track(sps: &str, pps: &str) -> Track {
    Track::new(&annex_b(&[&hex(sps), &hex(pps)]), SIZE).expect("参数集可用")
}

#[test]
fn the_configuration_record_is_the_one_another_muxer_writes() {
    assert_eq!(
        track(SPS_BASELINE, PPS_BASELINE).record(),
        hex(RECORD_BASELINE)
    );
    assert_eq!(track(SPS_HIGH, PPS_HIGH).record(), hex(RECORD_HIGH));
    assert_eq!(track(SPS_422, PPS_HIGH).record(), hex(RECORD_422));
}

#[test]
fn the_codec_string_spells_profile_constraints_and_level() {
    assert_eq!(track(SPS_HIGH, PPS_HIGH).codec(), "avc1.64001F");
    assert_eq!(track(SPS_BASELINE, PPS_BASELINE).codec(), "avc1.42C00A");
}

#[test]
fn a_detailed_profile_whose_set_cannot_be_read_gets_no_detail() {
    // 高档次，级别之后即截断：色度格式与位深无从读出。
    let stub = [0x67, 0x64, 0x00, 0x1F];
    let track = Track::new(&annex_b(&[&stub, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");

    let record = track.record();

    assert_eq!(record.len(), 6 + 2 + stub.len() + 1 + 2 + 6);
    assert_eq!(track.codec(), "avc1.64001F");
}

#[test]
fn a_profile_that_is_neither_plain_nor_detailed_gets_the_usual_detail() {
    // 档次 144 不在写有色度格式的各个档次之列：按 4:2:0、八位写出。
    let other = [0x67, 0x90, 0x00, 0x1F, 0xFF];
    let track = Track::new(&annex_b(&[&other, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");

    assert_eq!(
        track.record()[track.record().len() - 4..],
        [0xFD, 0xF8, 0xF8, 0x00]
    );
}

#[test]
fn the_detail_is_read_past_bytes_inserted_against_start_codes_and_for_separate_planes() {
    // 档次 244，色度格式为 3（其后多一位），亮度位深加 2，色度位深加 1。
    // 位：1（编号 0）00100（色度格式 3）0（不分平面）011（亮度 2）010（色度 1）。
    let direct = [0x67, 0xF4, 0x00, 0x1F, 0b1001_0000, 0b1101_0000];
    let track = Track::new(&annex_b(&[&direct, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");
    assert_eq!(
        track.record()[track.record().len() - 4..],
        [0xFF, 0xFA, 0xF9, 0x00]
    );

    // 编号是一个很长的数：其中出现两个零字节，随后的 0x03 是插入的，不属于内容。
    // 位：十六个零、一个 1、十六位的数（全零），随后 010（色度格式 1）1（亮度 0）1（色度 0）。
    let escaped = [
        0x67,
        0x64,
        0x00,
        0x1F,
        0x00,
        0x00,
        0x03,
        0x80,
        0x00,
        0b0010_1100,
    ];
    let track = Track::new(&annex_b(&[&escaped, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");
    assert_eq!(
        track.record()[track.record().len() - 4..],
        [0xFD, 0xF8, 0xF8, 0x00]
    );

    // 插入的字节之后重新计数：其后的一个零字节与 0x03 均属于内容；单独一个零字节之后的 0x03 同样属于内容。
    // 位：三十个零、一个 1、三十位的数（其中有 5A 00 03 三个字节），随后 010（色度格式 1）011（亮度 2）
    // 00100（色度 3）。
    let counted = [
        0x67, 0x64, 0x00, 0x1F, 0x00, 0x00, 0x03, 0x00, 0x03, 0x5A, 0x00, 0x03, 0xAA, 0x64, 0x80,
    ];
    let track = Track::new(&annex_b(&[&counted, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");
    assert_eq!(
        track.record()[track.record().len() - 4..],
        [0xFD, 0xFA, 0xFB, 0x00]
    );

    // 前导的零多于三十一个：无法表示，不予读取。
    let endless = [
        0x67, 0x64, 0x00, 0x1F, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x80,
    ];
    let track = Track::new(&annex_b(&[&endless, &hex(PPS_HIGH)]), SIZE).expect("参数集可用");
    assert_eq!(track.record().len(), 6 + 2 + endless.len() + 1 + 2 + 6);
}

#[test]
fn parameter_sets_that_cannot_make_a_record_are_refused() {
    let (sps, pps) = (hex(SPS_HIGH), hex(PPS_HIGH));
    assert_eq!(Track::new(&annex_b(&[&sps]), SIZE), None, "没有图像参数集");
    assert_eq!(Track::new(&annex_b(&[&pps]), SIZE), None, "没有序列参数集");
    assert_eq!(Track::new(&annex_b(&[&IDR]), SIZE), None, "没有参数集");
    assert_eq!(Track::new(&[], SIZE), None);
    assert_eq!(Track::new(&[9, 9, 9], SIZE), None, "没有起始码");
    let short = [0x67, 0x64, 0x00];
    assert_eq!(
        Track::new(&annex_b(&[&short, &pps]), SIZE),
        None,
        "序列参数集过短"
    );
    let long = [&[0x67][..], &vec![1; 70_000]].concat();
    assert_eq!(
        Track::new(&annex_b(&[&long, &pps]), SIZE),
        None,
        "长度无法写入记录"
    );

    // 个数超出记录所能表示的范围。
    let many = |kind: u8, count: usize| -> Vec<Vec<u8>> {
        let numbered = |index: usize| {
            let (tens, ones) = (0x10 + (index / 100) as u8, 0x10 + (index % 100) as u8);
            vec![kind, 0x64, 0x00, 0x1F, tens, ones]
        };
        (0..count).map(numbered).collect()
    };
    let with = |sets: &[Vec<u8>], other: &[u8]| {
        let mut units: Vec<&[u8]> = sets.iter().map(Vec::as_slice).collect();
        units.push(other);
        Track::new(&annex_b(&units), SIZE)
    };
    assert!(with(&many(0x67, 31), &pps).is_some());
    assert_eq!(with(&many(0x67, 32), &pps), None, "序列参数集多于 31 个");
    assert!(with(&many(0x68, 255), &sps).is_some());
    assert_eq!(with(&many(0x68, 256), &sps), None, "图像参数集多于 255 个");
}

#[test]
fn a_repeated_parameter_set_is_written_once() {
    let (sps, pps) = (hex(SPS_HIGH), hex(PPS_HIGH));
    let repeated = Track::new(&annex_b(&[&sps, &pps, &sps, &pps, &SEI]), SIZE);

    assert_eq!(repeated.expect("参数集可用").record(), hex(RECORD_HIGH));
}

#[test]
fn each_kind_of_parameter_set_is_counted_on_its_own() {
    let (sps, pps) = (hex(SPS_HIGH), hex(PPS_HIGH));
    let other = [0x68, 0xEE, 0x3C, 0x80];
    let track = Track::new(&annex_b(&[&sps, &pps, &other]), SIZE).expect("参数集可用");

    let record = track.record();

    // 一个序列参数集，两个图像参数集。
    assert_eq!(record[5], 0xE0 | 1);
    let after = 6 + 2 + sps.len();
    assert_eq!(record[after], 2);
    let listed = [&[0, 6][..], &pps, &[0, 4], &other].concat();
    assert_eq!(record[after + 1..after + 1 + listed.len()], listed);
}

/// 一个盒：类型、内容，以及它在所属数据中的起点。
struct Boxed<'a> {
    kind: &'a str,
    payload: &'a [u8],
    at: usize,
}

/// 把一段数据读作首尾相接的若干个盒；长度不自洽时 panic。
fn boxes(data: &[u8]) -> Vec<Boxed<'_>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let len = u32::from_be_bytes(data[at..at + 4].try_into().expect("四个字节")) as usize;
        assert!(len >= 8 && at + len <= data.len(), "盒的长度不自洽");
        let kind = std::str::from_utf8(&data[at + 4..at + 8]).expect("类型是文字");
        found.push(Boxed {
            kind,
            payload: &data[at + 8..at + len],
            at,
        });
        at += len;
    }
    found
}

fn kinds(found: &[Boxed<'_>]) -> Vec<String> {
    found.iter().map(|one| one.kind.to_string()).collect()
}

/// 沿 `path` 逐层取出盒的内容。带版本与标志的容器（`stsd`、`dref`）的子盒位于若干字节之后，由 `skip` 给出。
fn within<'a>(data: &'a [u8], path: &[(&str, usize)]) -> &'a [u8] {
    let mut data = data;
    for (kind, skip) in path {
        let found = boxes(data);
        let one = found.iter().find(|one| one.kind == *kind);
        data = &one.unwrap_or_else(|| panic!("没有 {kind}")).payload[*skip..];
    }
    data
}

fn uint(data: &[u8], at: usize, len: usize) -> u64 {
    data[at..at + len]
        .iter()
        .fold(0, |sum, byte| sum << 8 | u64::from(*byte))
}

#[test]
fn the_init_segment_holds_the_boxes_a_browser_expects() {
    let track = track(SPS_HIGH, PPS_HIGH);
    let init = track.init();

    let top = boxes(&init);
    assert_eq!(kinds(&top), ["ftyp", "moov"]);
    assert_eq!(top[0].payload, b"isom\x00\x00\x02\x00isomiso6avc1mp41");
    let moov = top[1].payload;
    assert_eq!(kinds(&boxes(moov)), ["mvhd", "trak", "mvex"]);

    // 定长的各个盒的大小与另一个封装工具写出的一致（版本 0 的布局）。
    let size = |path: &[(&str, usize)]| within(moov, path).len() + 8;
    assert_eq!(size(&[("mvhd", 0)]), 108);
    assert_eq!(size(&[("trak", 0), ("tkhd", 0)]), 92);
    assert_eq!(size(&[("trak", 0), ("mdia", 0), ("mdhd", 0)]), 32);
    assert_eq!(
        size(&[("trak", 0), ("mdia", 0), ("minf", 0), ("vmhd", 0)]),
        20
    );
    assert_eq!(size(&[("mvex", 0), ("trex", 0)]), 32);
    let vmhd = within(moov, &[("trak", 0), ("mdia", 0), ("minf", 0), ("vmhd", 0)]);
    assert_eq!(vmhd, [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0], "标志须为 1");

    // 时间刻度；时长为零；下一个轨道的编号。
    let mvhd = within(moov, &[("mvhd", 0)]);
    assert_eq!(uint(mvhd, 12, 4), u64::from(TIMESCALE));
    assert_eq!(uint(mvhd, 16, 4), 0);
    assert_eq!(uint(mvhd, 20, 4), 0x0001_0000, "速率");
    assert_eq!(uint(mvhd, 24, 2), 0x0100, "音量");
    assert_eq!(uint(mvhd, mvhd.len() - 4, 4), 2);
    let mdhd = within(moov, &[("trak", 0), ("mdia", 0), ("mdhd", 0)]);
    assert_eq!(uint(mdhd, 12, 4), u64::from(TIMESCALE));
    assert_eq!(uint(mdhd, 20, 2), 0x55C4, "语言未定");

    // 轨道：已启用、在影片与预览中；编号为 1；宽与高以 16.16 的定点数写出。
    let tkhd = within(moov, &[("trak", 0), ("tkhd", 0)]);
    assert_eq!(uint(tkhd, 0, 4), 0x7);
    assert_eq!(uint(tkhd, 12, 4), 1);
    assert_eq!(uint(tkhd, tkhd.len() - 8, 4), 1280 << 16);
    assert_eq!(uint(tkhd, tkhd.len() - 4, 4), 720 << 16);
    assert_eq!(uint(tkhd, 40, 4), 0x0001_0000, "矩阵的第一项");
    assert_eq!(uint(tkhd, 72, 4), 0x4000_0000, "矩阵的最后一项");

    let hdlr = within(moov, &[("trak", 0), ("mdia", 0), ("hdlr", 0)]);
    assert_eq!(&hdlr[8..12], b"vide");
    assert_eq!(&hdlr[24..], b"VideoHandler\0");

    let minf: &[(&str, usize)] = &[("trak", 0), ("mdia", 0), ("minf", 0)];
    let stbl = within(moov, &[minf, &[("stbl", 0)]].concat());
    assert_eq!(
        kinds(&boxes(stbl)),
        ["stsd", "stts", "stsc", "stsz", "stco"]
    );
    let dref = within(moov, &[minf, &[("dinf", 0), ("dref", 0)]].concat());
    assert_eq!(uint(dref, 4, 4), 1);
    assert_eq!(kinds(&boxes(&dref[8..])), ["url "]);
    assert_eq!(
        within(&dref[8..], &[("url ", 0)]),
        [0, 0, 0, 1],
        "数据在同一文件中"
    );

    // 采样项：数据引用的编号、宽、高、分辨率、帧数、色深，其后是配置记录。
    let entry = within(stbl, &[("stsd", 8), ("avc1", 0)]);
    assert_eq!(uint(within(stbl, &[("stsd", 0)]), 4, 4), 1);
    assert_eq!(uint(entry, 6, 2), 1);
    assert_eq!((uint(entry, 24, 2), uint(entry, 26, 2)), (1280, 720));
    assert_eq!(
        (uint(entry, 28, 4), uint(entry, 32, 4)),
        (0x0048_0000, 0x0048_0000)
    );
    assert_eq!(uint(entry, 40, 2), 1);
    assert_eq!((uint(entry, 74, 2), uint(entry, 76, 2)), (0x18, 0xFFFF));
    assert_eq!(within(&entry[78..], &[("avcC", 0)]), hex(RECORD_HIGH));

    // 每个片段默认属于编号为 1 的轨道、使用第一种采样项。
    let trex = within(moov, &[("mvex", 0), ("trex", 0)]);
    assert_eq!((uint(trex, 4, 4), uint(trex, 8, 4)), (1, 1));
}

#[test]
fn a_sample_carries_slices_and_supplements_but_no_sets_or_delimiters() {
    let frame = annex_b(&[&AUD, &hex(SPS_BASELINE), &hex(PPS_BASELINE), &SEI, &IDR]);

    let framed = sample(&frame).expect("其中有切片");

    let expected = [&[0, 0, 0, 5][..], &SEI, &[0, 0, 0, 5], &IDR].concat();
    assert_eq!(framed, expected);
    let delta = sample(&annex_b(&[&DELTA])).expect("其中有切片");
    assert_eq!(delta, [&[0, 0, 0, 4][..], &DELTA].concat());

    // 切片之后另有增强信息。
    let trailed = sample(&annex_b(&[&DELTA, &SEI])).expect("其中有切片");
    let expected = [&[0, 0, 0, 4][..], &DELTA, &[0, 0, 0, 5], &SEI].concat();
    assert_eq!(trailed, expected);
}

#[test]
fn what_holds_no_slice_is_not_a_sample() {
    let sets = annex_b(&[&hex(SPS_BASELINE), &hex(PPS_BASELINE)]);
    assert_eq!(sample(&sets), None, "只有参数集");
    assert_eq!(sample(&annex_b(&[&SEI])), None, "只有增强信息");
    assert_eq!(sample(&[9, 9]), None, "没有起始码");
    assert_eq!(sample(&[]), None);
}

#[test]
fn a_fragment_places_its_sample_right_after_the_header() {
    let head = fragment(7, 0x1_0000_0003, 1500, true, 9);

    let top_len = uint(&head, 0, 4) as usize;
    let moof = &head[..top_len];
    assert_eq!(
        &head[top_len..],
        [&17u32.to_be_bytes()[..], b"mdat"].concat()
    );
    let inner = within(moof, &[("moof", 0)]);
    assert_eq!(kinds(&boxes(inner)), ["mfhd", "traf"]);
    assert_eq!(uint(within(inner, &[("mfhd", 0)]), 4, 4), 7, "片段的序号");
    let traf = within(inner, &[("traf", 0)]);
    assert_eq!(kinds(&boxes(traf)), ["tfhd", "tfdt", "trun"]);
    let tfhd = within(traf, &[("tfhd", 0)]);
    assert_eq!((uint(tfhd, 0, 4), uint(tfhd, 4, 4)), (0x02_0000, 1));
    let tfdt = within(traf, &[("tfdt", 0)]);
    assert_eq!((uint(tfdt, 0, 1), uint(tfdt, 4, 8)), (1, 0x1_0000_0003));
    let trun = within(traf, &[("trun", 0)]);
    assert_eq!((uint(trun, 0, 4), uint(trun, 4, 4)), (0x701, 1));
    // 样本的位置相对于 `moof` 的起点：恰在头之后。
    assert_eq!(uint(trun, 8, 4) as usize, head.len());
    assert_eq!(uint(trun, 12, 4), 1500, "时长");
    assert_eq!(uint(trun, 16, 4), 9, "样本的长度");
    assert_eq!(
        uint(trun, 20, 4),
        0x0200_0000,
        "关键帧：不依赖其他帧，是同步点"
    );
    assert_eq!(boxes(&head[..top_len])[0].at, 0);
}

#[test]
fn a_fragment_that_is_not_a_keyframe_says_so() {
    let head = fragment(2, 1500, 3000, false, 4);

    let moof = within(&head[..uint(&head, 0, 4) as usize], &[("moof", 0)]);
    let trun = within(moof, &[("traf", 0), ("trun", 0)]);
    assert_eq!(uint(trun, 12, 4), 3000);
    assert_eq!(uint(trun, 20, 4), 0x0101_0000, "依赖其他帧，不是同步点");
}
