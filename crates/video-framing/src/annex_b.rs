//! Annex-B：NAL 单元以起始码 `00 00 01` 或 `00 00 00 01` 分隔。

use core::ops::Range;

use box_types::Segments;
use bytes::{Bytes, BytesMut};

use crate::{Error, MAX_UNIT};

/// 4 字节的起始码。
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// 一个起始码占据的位置：`begin` 是它的第一个字节，`end` 是它之后的第一个字节。
pub(crate) struct StartCode {
    pub(crate) begin: usize,
    pub(crate) end: usize,
}

/// 从 `from` 起查找下一个起始码。
///
/// 每一帧都须从头到尾扫描一次。起始码以 `00 00 01` 结尾，因此只检查可能是其中 `01` 的位置：
/// 该处的字节大于 1 时，其后两个位置也不可能是 `01`（否则该字节须为 0），一次跳过 3 个字节。
pub(crate) fn next_start_code(data: &[u8], from: usize) -> Option<StartCode> {
    let mut at = from.checked_add(2)?;
    loop {
        let byte = *data.get(at)?;
        if byte == 0 {
            at += 1;
        } else if byte == 1 && matches!(data.get(at - 2..at), Some([0, 0])) {
            // 其前另有一个不早于 `from` 的 0 时，起始码为 4 字节。
            let four_bytes = at - from >= 3 && data.get(at - 3) == Some(&0);
            let begin = if four_bytes { at - 3 } else { at - 2 };
            return Some(StartCode { begin, end: at + 1 });
        } else {
            at += 3;
        }
    }
}

enum Cursor {
    /// 尚未找到第一个起始码。
    Start,
    /// 下一个单元从此处开始。
    Unit(usize),
    Finished,
}

/// Annex-B 数据中各 NAL 单元的范围，不含起始码。
///
/// 第一个起始码之前的字节不属于任何单元；最后一个单元一直延伸到数据的末尾。
/// 非空的数据中没有起始码、两个起始码之间没有内容、单元超过 [`MAX_UNIT`] 时给出一项错误，
/// 此后不再给出任何项。
pub fn units(data: &[u8]) -> impl Iterator<Item = Result<Range<usize>, Error>> + '_ {
    let mut cursor = Cursor::Start;
    core::iter::from_fn(move || {
        let begin = match cursor {
            Cursor::Finished => return None,
            Cursor::Unit(begin) => begin,
            Cursor::Start => match next_start_code(data, 0) {
                Some(code) => code.end,
                None => {
                    cursor = Cursor::Finished;
                    return (!data.is_empty()).then_some(Err(Error::MissingStartCode));
                }
            },
        };
        if begin >= data.len() {
            cursor = Cursor::Finished;
            return None;
        }
        let next = next_start_code(data, begin);
        let end = next.as_ref().map_or(data.len(), |code| code.begin);
        cursor = next.map_or(Cursor::Finished, |code| Cursor::Unit(code.end));
        let unit = if end == begin {
            Err(Error::EmptyUnit)
        } else if end - begin > MAX_UNIT {
            Err(Error::UnitTooLarge)
        } else {
            Ok(begin..end)
        };
        if unit.is_err() {
            cursor = Cursor::Finished;
        }
        Some(unit)
    })
}

/// 位于 `offset` 的 4 字节大端长度前缀给出的长度。
fn prefixed_length(data: &[u8], offset: usize) -> Result<usize, Error> {
    let (prefix, unit) = data
        .get(offset..)
        .and_then(<[u8]>::split_first_chunk::<4>)
        .ok_or(Error::Truncated)?;
    let length = usize::try_from(u32::from_be_bytes(*prefix)).map_err(|_| Error::UnitTooLarge)?;
    if length == 0 {
        Err(Error::EmptyUnit)
    } else if length > MAX_UNIT {
        Err(Error::UnitTooLarge)
    } else if length > unit.len() {
        Err(Error::Truncated)
    } else {
        Ok(length)
    }
}

/// 把以 4 字节大端长度前缀分隔的 NAL 单元就地改写为 Annex-B：每个长度前缀替换为 [`START_CODE`]。
///
/// 长度前缀与起始码等长，画面数据不移动。结构不符时返回错误，`data` 保持原样。
pub fn length_prefixed_to_annex_b(data: &mut [u8]) -> Result<(), Error> {
    let mut offset = 0;
    while offset < data.len() {
        offset += 4 + prefixed_length(data, offset)?;
    }
    let mut offset = 0;
    while offset < data.len() {
        let length = prefixed_length(data, offset)?;
        if let Some(prefix) = data.get_mut(offset..offset + 4) {
            prefix.copy_from_slice(&START_CODE);
        }
        offset += 4 + length;
    }
    Ok(())
}

/// 把 Annex-B 数据改写为以 4 字节大端长度前缀分隔的 NAL 单元。结构不符时返回错误（见 [`units`]）。
pub fn annex_b_to_length_prefixed(data: &[u8]) -> Result<BytesMut, Error> {
    let mut out = BytesMut::with_capacity(data.len());
    for unit in units(data) {
        let unit = data.get(unit?).unwrap_or_default();
        let length = u32::try_from(unit.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(unit);
    }
    Ok(out)
}

/// 把 Annex-B 数据中被保留的各个 NAL 单元依次追加到 `out`，每个单元之前是 4 字节的起始码；返回追加的字节数。
///
/// `keep` 依次得到各个单元的第一个字节，返回该单元是否保留。被保留的字节不复制：`out` 中的各段指向 `data` 本身。
/// 一串连续保留、彼此以 4 字节起始码相接的单元，连同各自的起始码，作为一段；单元之前是 3 字节的起始码时，
/// 代之以一个共用的 4 字节起始码。
///
/// 结构不符时返回错误（见 [`units`]），`out` 保持原样。
pub fn gather(
    data: &Bytes,
    mut keep: impl FnMut(u8) -> bool,
    out: &mut Segments,
) -> Result<usize, Error> {
    let (mark, before) = (out.count(), out.bytes());
    let mut run: Option<Range<usize>> = None;
    for unit in units(data) {
        let unit = match unit {
            Ok(unit) => unit,
            Err(error) => {
                out.truncate(mark);
                return Err(error);
            }
        };
        // 单元不为空：它的第一个字节必然存在。
        if !data.get(unit.start).is_some_and(|header| keep(*header)) {
            continue;
        }
        let code = unit.start.checked_sub(START_CODE.len());
        let code = code.filter(|&at| data.get(at..unit.start) == Some(&START_CODE[..]));
        match (&mut run, code) {
            (Some(current), Some(code)) if current.end == code => current.end = unit.end,
            (_, Some(code)) => flush(data, run.replace(code..unit.end), out),
            (_, None) => {
                flush(data, run.take(), out);
                out.push(Bytes::from_static(&START_CODE));
                out.push(data.slice(unit));
            }
        }
    }
    flush(data, run, out);
    Ok(out.bytes() - before)
}

/// 把一串连续保留的单元作为一段追加到 `out`。
fn flush(data: &Bytes, run: Option<Range<usize>>, out: &mut Segments) {
    if let Some(run) = run {
        out.push(data.slice(run));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(data: &[u8], from: usize) -> Option<(usize, usize)> {
        next_start_code(data, from).map(|code| (code.begin, code.end))
    }

    #[test]
    fn a_start_code_does_not_reach_back_before_the_place_the_search_began() {
        let data = [0, 0, 0, 1, 0x67];

        assert_eq!(found(&data, 0), Some((0, 4)));
        assert_eq!(found(&data, 1), Some((1, 4)));
    }

    #[test]
    fn a_search_that_begins_too_close_to_the_end_finds_nothing() {
        let data = [0, 0, 1];

        assert_eq!(found(&data, 0), Some((0, 3)));
        assert_eq!(found(&data, 1), None);
        assert_eq!(found(&data, 3), None);
        assert_eq!(found(&data, usize::MAX), None);
    }
}
