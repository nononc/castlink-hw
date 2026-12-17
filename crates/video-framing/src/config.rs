//! 配置记录（ISO/IEC 14496-15 的 avcC 与 hvcC）中的参数集。

use alloc::vec::Vec;

use bytes::{Bytes, BytesMut};

use crate::annex_b::{units, START_CODE};
use crate::{h264, h265, Error};

/// avcC 记录中序列参数集的个数上限：个数占 5 位。
pub const MOST_SEQUENCE_SETS: usize = 31;
/// avcC 记录中图像参数集的个数上限：个数占一个字节。
pub const MOST_PICTURE_SETS: usize = 255;

/// 从配置记录取出的参数集。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterSets {
    /// 各参数集按记录中的先后排列，每个之前是 4 字节的起始码。
    pub annex_b: Bytes,
    /// 画面数据中 NAL 单元的长度前缀所占的字节数。
    pub length_size: u8,
    /// 视频参数集的个数。H.264 没有该种参数集。
    pub video: usize,
    /// 序列参数集的个数。
    pub sequence: usize,
    /// 图像参数集的个数。
    pub picture: usize,
}

/// 把 `data` 开头的 `count` 个参数集（各带 2 字节大端长度）追加到 `out`，返回它们占用的字节数。
fn append_sets(data: &[u8], count: usize, out: &mut BytesMut) -> Result<usize, Error> {
    let mut rest = data;
    for _ in 0..count {
        let (length, after) = rest.split_first_chunk::<2>().ok_or(Error::Truncated)?;
        let length = usize::from(u16::from_be_bytes(*length));
        if length == 0 {
            return Err(Error::EmptyUnit);
        }
        let (set, after) = after.split_at_checked(length).ok_or(Error::Truncated)?;
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(set);
        rest = after;
    }
    Ok(data.len() - rest.len())
}

/// H.264 的配置记录（avcC）中的序列参数集与图像参数集。
pub fn avc_parameter_sets(record: &[u8]) -> Result<ParameterSets, Error> {
    // 第 4 字节的低 2 位是长度前缀的字节数减一，第 5 字节的低 5 位是序列参数集的个数。
    let (header, sets) = record.split_first_chunk::<6>().ok_or(Error::Truncated)?;
    let [version, _, _, _, length_field, sequence_field] = *header;
    if version != 1 {
        return Err(Error::UnsupportedConfig);
    }
    let mut out = BytesMut::with_capacity(record.len() + 8);
    let sequence = usize::from(sequence_field & 0x1F);
    let consumed = append_sets(sets, sequence, &mut out)?;
    let (&picture, sets) = sets
        .get(consumed..)
        .and_then(<[u8]>::split_first)
        .ok_or(Error::Truncated)?;
    let picture = usize::from(picture);
    append_sets(sets, picture, &mut out)?;
    Ok(ParameterSets {
        annex_b: out.freeze(),
        length_size: (length_field & 0x3) + 1,
        video: 0,
        sequence,
        picture,
    })
}

/// 把各参数集（各带 2 字节大端长度）追加到 `out`。
fn write_sets(sets: &[&[u8]], out: &mut BytesMut) -> Result<(), Error> {
    for set in sets {
        let length = u16::try_from(set.len()).map_err(|_| Error::Unrepresentable)?;
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(set);
    }
    Ok(())
}

/// 由 Annex-B 的 H.264 参数集写出配置记录（avcC）。
///
/// 画面数据的长度前缀声明为 4 字节。序列参数集与图像参数集各按原有的先后排列，其他种类的单元不写入。
/// 记录开头的档次、兼容标志与级别取自第一个序列参数集。
///
/// 结构不符时返回错误（见 [`units`]）。没有序列参数集，或第一个序列参数集不足 4 字节时为 [`Error::Truncated`]；
/// 某一种参数集的个数或某个参数集的长度超出记录所能表示的范围时为 [`Error::Unrepresentable`]。
pub fn avc_record(annex_b: &[u8]) -> Result<Bytes, Error> {
    let (mut sequence, mut picture) = (Vec::new(), Vec::new());
    for unit in units(annex_b) {
        let unit = annex_b.get(unit?).unwrap_or_default();
        match unit.first().map(|header| h264::unit_type(*header)) {
            Some(h264::SEQUENCE_SET) => sequence.push(unit),
            Some(h264::PICTURE_SET) => picture.push(unit),
            _ => {}
        }
    }
    let first = sequence.first().and_then(|set| set.first_chunk::<4>());
    let [_, profile, compatibility, level] = *first.ok_or(Error::Truncated)?;
    let count = |sets: &[&[u8]], most: usize| {
        let count = u8::try_from(sets.len()).ok();
        count
            .filter(|count| usize::from(*count) <= most)
            .ok_or(Error::Unrepresentable)
    };
    let sequence_field = 0xE0 | count(&sequence, MOST_SEQUENCE_SETS)?;
    let mut record = BytesMut::with_capacity(annex_b.len() + 8);
    record.extend_from_slice(&[1, profile, compatibility, level, 0xFF, sequence_field]);
    write_sets(&sequence, &mut record)?;
    record.extend_from_slice(&[count(&picture, MOST_PICTURE_SETS)?]);
    write_sets(&picture, &mut record)?;
    Ok(record.freeze())
}

/// HEVC 的配置记录（hvcC）中的参数集。类型不是视频、序列、图像参数集的 NAL 单元同样输出，但不计数。
pub fn hevc_parameter_sets(record: &[u8]) -> Result<ParameterSets, Error> {
    // 固定部分 22 字节，其最后一个字节的低 2 位是长度前缀的字节数减一；随后 1 字节是数组的个数。
    let (header, mut rest) = record.split_first_chunk::<23>().ok_or(Error::Truncated)?;
    let [version, .., length_field, arrays] = *header;
    if version != 1 {
        return Err(Error::UnsupportedConfig);
    }
    let mut sets = ParameterSets {
        annex_b: Bytes::new(),
        length_size: (length_field & 0x3) + 1,
        video: 0,
        sequence: 0,
        picture: 0,
    };
    let mut out = BytesMut::with_capacity(record.len() + 8);
    for _ in 0..arrays {
        // 每个数组：1 字节的 NAL 类型（低 6 位）、2 字节的个数，然后是各个单元。
        let (array, units) = rest.split_first_chunk::<3>().ok_or(Error::Truncated)?;
        let [kind, count_high, count_low] = *array;
        let count = usize::from(u16::from_be_bytes([count_high, count_low]));
        let consumed = append_sets(units, count, &mut out)?;
        rest = units.get(consumed..).ok_or(Error::Truncated)?;
        match kind & 0x3F {
            h265::VIDEO_SET => sets.video += count,
            h265::SEQUENCE_SET => sets.sequence += count,
            h265::PICTURE_SET => sets.picture += count,
            _ => {}
        }
    }
    sets.annex_b = out.freeze();
    Ok(sets)
}
