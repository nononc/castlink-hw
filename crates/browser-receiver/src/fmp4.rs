//! 把 H.264 的画面封装为分片的 MP4（ISO/IEC 14496-12、14496-15），供浏览器的 Media Source 播放。
//!
//! 浏览器只在安全的上下文（HTTPS 或本机）中提供逐帧解码的接口；以转接盒的地址经 HTTP 打开页面时，
//! 画面须以该封装交给 `<video>` 播放。
//!
//! - 初始化段（[`Track::init`]）：`ftyp` 与 `moov`，其中的配置记录带有参数集。浏览器先追加它。
//! - 片段（[`fragment`]）：每帧一个 `moof` 与 `mdat`。样本中各 NAL 单元带四字节的长度，参数集与
//!   访问单元定界符不在其中（[`sample`]）。
//!
//! 参照 CastLink 的 `Sources/Sinks/BrowserReceiver/Fmp4Muxer.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use box_model::video::Size;
use bytes::{BufMut, Bytes, BytesMut};
use video_framing::{annex_b, h264};

/// 媒体时间线上每秒的刻度数。
pub const TIMESCALE: u32 = 90_000;
/// 配置记录中参数集的个数上限：序列参数集的个数占五位。
const MOST_SEQUENCE_SETS: usize = 31;
/// 图像参数集的个数占一个字节。
const MOST_PICTURE_SETS: usize = 255;
/// 档次不带色度格式与位深的三种：基线、主要、扩展。
const PLAIN_PROFILES: [u8; 3] = [66, 77, 88];
/// 序列参数集中写有色度格式与位深的各个档次。
const DETAILED_PROFILES: [u8; 13] = [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135];

/// 一个盒：四字节的长度、四个字符的类型，其后是内容。
fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(8 + payload.len()).unwrap_or(u32::MAX);
    let mut wire = Vec::with_capacity(8 + payload.len());
    wire.extend_from_slice(&len.to_be_bytes());
    wire.extend_from_slice(kind);
    wire.extend_from_slice(payload);
    wire
}

/// 带版本与标志的盒。
fn full(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(4 + payload.len());
    inner.push(version);
    inner.extend_from_slice(flags.to_be_bytes().get(1..).unwrap_or(&[]));
    inner.extend_from_slice(payload);
    boxed(kind, &inner)
}

/// 若干段字节相接。
fn joined(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// 单位变换矩阵。
fn matrix() -> Vec<u8> {
    let cells: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    cells.iter().flat_map(|cell| cell.to_be_bytes()).collect()
}

/// 逐位读取序列参数集：两个零字节之后的 `0x03` 是防止与起始码混淆而插入的，读取时跳过。
struct Bits<'a> {
    bytes: core::slice::Iter<'a, u8>,
    zeros: u8,
    current: u8,
    left: u8,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            let mut byte = *self.bytes.next()?;
            if self.zeros >= 2 && byte == 3 {
                self.zeros = 0;
                byte = *self.bytes.next()?;
            }
            self.zeros = if byte == 0 {
                self.zeros.saturating_add(1)
            } else {
                0
            };
            self.current = byte;
            self.left = 8;
        }
        self.left -= 1;
        Some(u32::from(self.current >> self.left) & 1)
    }

    /// 指数哥伦布编码的无符号数。位数过多、无法表示的不予读取。
    fn exp_golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut value = 1u32;
        for _ in 0..zeros {
            value = value << 1 | self.bit()?;
        }
        Some(value - 1)
    }
}

/// 配置记录末尾的四个字节：色度格式、亮度与色度的位深、序列参数集扩展的个数。
///
/// 档次不带这些内容时没有；序列参数集无法读出时同样没有。
fn detail(sps: &[u8]) -> Option<[u8; 4]> {
    let profile = *sps.get(1)?;
    if PLAIN_PROFILES.contains(&profile) {
        return None;
    }
    let (mut chroma, mut luma_depth, mut chroma_depth) = (1, 0, 0);
    if DETAILED_PROFILES.contains(&profile) {
        let mut bits = Bits {
            bytes: sps.get(4..)?.iter(),
            zeros: 0,
            current: 0,
            left: 0,
        };
        let _id = bits.exp_golomb()?;
        chroma = bits.exp_golomb()?;
        if chroma == 3 {
            let _separate = bits.bit()?;
        }
        luma_depth = bits.exp_golomb()?;
        chroma_depth = bits.exp_golomb()?;
    }
    let low = |value: u32, mask: u32| u8::try_from(value & mask).unwrap_or(0);
    Some([
        0xFC | low(chroma, 0x3),
        0xF8 | low(luma_depth, 0x7),
        0xF8 | low(chroma_depth, 0x7),
        0,
    ])
}

/// 一路画面的初始化段所依据的内容：参数集与画面的大小。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    sequence_sets: Vec<Bytes>,
    picture_sets: Vec<Bytes>,
    size: Size,
}

impl Track {
    /// 由参数集（各以起始码开头）与画面的大小得出。重复的参数集只保留一份。
    ///
    /// 缺少序列参数集或图像参数集、序列参数集短于四个字节、参数集的个数或长度超出配置记录
    /// 所能表示的范围、数据不是以起始码分隔的单元时没有。
    pub fn new(parameter_sets: &[u8], size: Size) -> Option<Track> {
        let (mut sequence_sets, mut picture_sets) = (Vec::new(), Vec::new());
        for unit in annex_b::units(parameter_sets) {
            let unit = parameter_sets.get(unit.ok()?)?;
            let kept = match h264::unit_type(*unit.first()?) {
                h264::SEQUENCE_SET => &mut sequence_sets,
                h264::PICTURE_SET => &mut picture_sets,
                _ => continue,
            };
            if !kept.iter().any(|known: &Bytes| known == unit) {
                kept.push(Bytes::copy_from_slice(unit));
            }
        }
        let first = sequence_sets.first()?;
        let sets = sequence_sets.iter().chain(&picture_sets);
        let sound = first.len() >= 4
            && !picture_sets.is_empty()
            && sequence_sets.len() <= MOST_SEQUENCE_SETS
            && picture_sets.len() <= MOST_PICTURE_SETS
            && sets.clone().all(|set| u16::try_from(set.len()).is_ok());
        sound.then_some(Track {
            sequence_sets,
            picture_sets,
            size,
        })
    }

    /// 第一个序列参数集中的档次、约束与级别。
    fn levels(&self) -> [u8; 3] {
        let first = self.sequence_sets.first();
        let levels = first.and_then(|set| set.get(1..4));
        levels
            .and_then(|levels| levels.try_into().ok())
            .unwrap_or([0; 3])
    }

    /// 浏览器据以选择解码器的编码串，例如 `avc1.64001F`：档次、约束、级别各以两位十六进制写出。
    pub fn codec(&self) -> String {
        let [profile, constraints, level] = self.levels();
        format!("avc1.{profile:02X}{constraints:02X}{level:02X}")
    }

    /// 配置记录（`avcC` 的内容）：版本、档次、约束、级别、长度前缀的字节数，其后是各个参数集。
    pub fn record(&self) -> Vec<u8> {
        let [profile, constraints, level] = self.levels();
        let count = |sets: &[Bytes]| u8::try_from(sets.len()).unwrap_or(u8::MAX);
        let mut record = Vec::from([1, profile, constraints, level, 0xFF]);
        record.push(0xE0 | count(&self.sequence_sets));
        let listed = |record: &mut Vec<u8>, sets: &[Bytes]| {
            for set in sets {
                let len = u16::try_from(set.len()).unwrap_or(u16::MAX);
                record.extend_from_slice(&len.to_be_bytes());
                record.extend_from_slice(set);
            }
        };
        listed(&mut record, &self.sequence_sets);
        record.push(count(&self.picture_sets));
        listed(&mut record, &self.picture_sets);
        let first = self.sequence_sets.first();
        if let Some(detail) = first.and_then(|set| detail(set)) {
            record.extend_from_slice(&detail);
        }
        record
    }

    /// 初始化段：`ftyp` 与 `moov`。时长写为零且不带 `mehd`，表示时长未知的直播。
    pub fn init(&self) -> Bytes {
        let (width, height) = (self.size.width, self.size.height);
        let ftyp = boxed(b"ftyp", b"isom\x00\x00\x02\x00isomiso6avc1mp41");

        // 采样项：保留的六个字节、数据引用的编号、预留的十六个字节，其后是宽、高、分辨率等。
        let mut entry = Vec::from([0u8; 6]);
        entry.extend_from_slice(&1u16.to_be_bytes());
        entry.extend_from_slice(&[0; 16]);
        entry.extend_from_slice(&width.to_be_bytes());
        entry.extend_from_slice(&height.to_be_bytes());
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        entry.extend_from_slice(&0u32.to_be_bytes());
        entry.extend_from_slice(&1u16.to_be_bytes());
        entry.extend_from_slice(&[0; 32]);
        entry.extend_from_slice(&0x18u16.to_be_bytes());
        entry.extend_from_slice(&0xFFFFu16.to_be_bytes());
        entry.extend_from_slice(&boxed(b"avcC", &self.record()));

        let one = 1u32.to_be_bytes();
        let none = 0u32.to_be_bytes();
        let stsd = full(b"stsd", 0, 0, &joined(&[&one, &boxed(b"avc1", &entry)]));
        let stbl = boxed(
            b"stbl",
            &joined(&[
                &stsd,
                &full(b"stts", 0, 0, &none),
                &full(b"stsc", 0, 0, &none),
                &full(b"stsz", 0, 0, &[0; 8]),
                &full(b"stco", 0, 0, &none),
            ]),
        );
        let dref = full(b"dref", 0, 0, &joined(&[&one, &full(b"url ", 0, 1, &[])]));
        let minf = boxed(
            b"minf",
            &joined(&[&full(b"vmhd", 0, 1, &[0; 8]), &boxed(b"dinf", &dref), &stbl]),
        );
        let scale = TIMESCALE.to_be_bytes();
        let mdhd = full(
            b"mdhd",
            0,
            0,
            &joined(&[&[0; 8], &scale, &none, &0x55C4u16.to_be_bytes(), &[0; 2]]),
        );
        let hdlr = full(
            b"hdlr",
            0,
            0,
            &joined(&[&none, b"vide", &[0; 12], b"VideoHandler\0"]),
        );
        let mdia = boxed(b"mdia", &joined(&[&mdhd, &hdlr, &minf]));

        let wide = (u32::from(width) << 16).to_be_bytes();
        let tall = (u32::from(height) << 16).to_be_bytes();
        let tkhd = full(
            b"tkhd",
            0,
            0x7,
            &joined(&[&[0; 8], &one, &[0; 24], &matrix(), &wide, &tall]),
        );
        let trak = boxed(b"trak", &joined(&[&tkhd, &mdia]));

        let mvhd = full(
            b"mvhd",
            0,
            0,
            &joined(&[
                &[0; 8],
                &scale,
                &none,
                &0x0001_0000u32.to_be_bytes(),
                &0x0100u16.to_be_bytes(),
                &[0; 10],
                &matrix(),
                &[0; 24],
                &2u32.to_be_bytes(),
            ]),
        );
        let trex = full(b"trex", 0, 0, &joined(&[&one, &one, &[0; 12]]));
        let moov = boxed(b"moov", &joined(&[&mvhd, &trak, &boxed(b"mvex", &trex)]));
        Bytes::from(joined(&[&ftyp, &moov]))
    }
}

/// 一帧的样本：各 NAL 单元带四字节的长度，参数集与访问单元定界符不在其中。
///
/// 数据不是以起始码分隔的单元、其中没有切片时没有。
pub fn sample(annex_b: &[u8]) -> Option<BytesMut> {
    let mut sample = BytesMut::with_capacity(annex_b.len());
    let mut sliced = false;
    for unit in annex_b::units(annex_b) {
        let unit = annex_b.get(unit.ok()?)?;
        let kind = h264::unit_type(*unit.first()?);
        if matches!(
            kind,
            h264::SEQUENCE_SET | h264::PICTURE_SET | h264::DELIMITER
        ) {
            continue;
        }
        sliced |= (1..=h264::IDR).contains(&kind);
        sample.put_u32(u32::try_from(unit.len()).ok()?);
        sample.put_slice(unit);
    }
    sliced.then_some(sample)
}

/// 一帧的片段中样本之前的部分：`moof`，以及 `mdat` 的头。其后是 `sample_len` 个字节的样本。
///
/// `sequence` 是片段的序号，`decode_time` 是该帧在媒体时间线上的时刻，`duration` 是它占用的时长，
/// 后两者以 [`TIMESCALE`] 计。
pub fn fragment(
    sequence: u32,
    decode_time: u64,
    duration: u32,
    keyframe: bool,
    sample_len: u32,
) -> Bytes {
    let mfhd = full(b"mfhd", 0, 0, &sequence.to_be_bytes());
    // 基准位置是 `moof` 的起点；轨道的编号。
    let tfhd = full(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
    let tfdt = full(b"tfdt", 1, 0, &decode_time.to_be_bytes());
    // 关键帧不依赖其他帧，是同步点；其余的帧依赖其他帧，不是同步点。
    let flags: u32 = if keyframe { 0x0200_0000 } else { 0x0101_0000 };
    // `moof` 的长度：自身的头、`mfhd`、`traf` 的头、`tfhd`、`tfdt`，以及下面的 `trun`（头十二个字节，内容二十个字节）。
    let moof_len = 8 + mfhd.len() + 8 + tfhd.len() + tfdt.len() + 32;
    // 样本的位置相对于 `moof` 的起点：紧接在 `mdat` 的头之后。
    let offset = u32::try_from(moof_len + 8).unwrap_or(u32::MAX);
    let trun = full(
        b"trun",
        0,
        0x701,
        &joined(&[
            &1u32.to_be_bytes(),
            &offset.to_be_bytes(),
            &duration.to_be_bytes(),
            &sample_len.to_be_bytes(),
            &flags.to_be_bytes(),
        ]),
    );
    let traf = boxed(b"traf", &joined(&[&tfhd, &tfdt, &trun]));
    let moof = boxed(b"moof", &joined(&[&mfhd, &traf]));
    let mdat = sample_len.saturating_add(8).to_be_bytes();
    Bytes::from(joined(&[&moof, &mdat, b"mdat"]))
}
