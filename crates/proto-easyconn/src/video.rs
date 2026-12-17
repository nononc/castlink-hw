//! 画面连接上的视频帧。
//!
//! 一帧是 4 字节的小端长度加帧体。帧体是一个 H.264 访问单元：各 NAL 单元依次排列，每个之前是
//! 4 字节的起始码；访问单元定界符与增强信息不在其中。车机从帧体的第 5 个字节起读取第一个单元，
//! 这两种单元排在最前时，它无法读到参数集。

use core::fmt;
use core::ops::Range;

use box_types::{Pool, Segments};
use bytes::Bytes;
use video_framing::annex_b::{units, START_CODE};
use video_framing::h264::{unit_type, DELIMITER, SUPPLEMENTAL};

/// 封帧失败的原因。失败时 `out` 保持原样。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 访问单元不是合乎结构的 Annex-B。
    Framing(video_framing::Error),
    /// 帧体的长度超出 4 字节长度字段的范围。
    TooLarge,
}

impl From<video_framing::Error> for Error {
    fn from(error: video_framing::Error) -> Self {
        Error::Framing(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Framing(error) => write!(formatter, "访问单元的结构不符：{error}"),
            Error::TooLarge => formatter.write_str("帧体超出长度字段的范围"),
        }
    }
}

impl core::error::Error for Error {}

/// 把一个 Annex-B 访问单元封成一帧，追加到 `out`，返回帧体的长度。
///
/// 帧体中保留的字节不复制：`out` 中的各段指向 `access_unit` 本身，只有长度字段取自 `headers`，
/// 被替换的 3 字节起始码由一个共用的 4 字节起始码代替。移除定界符与增强信息之后没有剩余单元时，
/// 不追加任何内容，返回零。
pub fn frame(access_unit: &Bytes, headers: &mut Pool, out: &mut Segments) -> Result<usize, Error> {
    frame_with(&Bytes::new(), access_unit, headers, out)
}

/// 同 [`frame`]，帧体以参数集 `sets` 开头，其后是访问单元：车机自关键帧的开头读取参数集。
/// `sets` 同样是 Annex-B；没有参数集时给出空的一段。访问单元没有剩余单元时，参数集也不追加。
pub fn frame_with(
    sets: &Bytes,
    access_unit: &Bytes,
    headers: &mut Pool,
    out: &mut Segments,
) -> Result<usize, Error> {
    let mark = out.count();
    let framed = body(sets, out).and_then(|sets| {
        let picture = body(access_unit, out)?;
        if picture == 0 {
            return Ok((0, 0));
        }
        let length = sets + picture;
        let field = u32::try_from(length).map_err(|_| Error::TooLarge)?;
        Ok((length, field))
    });
    match framed {
        Ok((0, _)) => {
            out.truncate(mark);
            Ok(0)
        }
        Ok((length, field)) => {
            out.insert(mark, headers.copy(&field.to_le_bytes()));
            Ok(length)
        }
        Err(error) => {
            out.truncate(mark);
            Err(error)
        }
    }
}

/// 把帧体的各段追加到 `out`，返回它们的总长。
fn body(access_unit: &Bytes, out: &mut Segments) -> Result<usize, Error> {
    let before = out.bytes();
    // 一串连续保留、彼此以 4 字节起始码相接的单元，连同各自的起始码，作为一段输出。
    let mut run: Option<Range<usize>> = None;
    for unit in units(access_unit) {
        let unit = unit?;
        let kind = access_unit.get(unit.start).copied().map(unit_type);
        if matches!(kind, Some(DELIMITER | SUPPLEMENTAL)) {
            continue;
        }
        let code = unit.start.checked_sub(START_CODE.len());
        let code = code.filter(|&at| access_unit.get(at..unit.start) == Some(&START_CODE[..]));
        match (&mut run, code) {
            (Some(current), Some(code)) if current.end == code => current.end = unit.end,
            (_, Some(code)) => {
                flush(access_unit, run.replace(code..unit.end), out);
            }
            (_, None) => {
                flush(access_unit, run.take(), out);
                out.push(Bytes::from_static(&START_CODE));
                out.push(access_unit.slice(unit));
            }
        }
    }
    flush(access_unit, run, out);
    Ok(out.bytes() - before)
}

fn flush(access_unit: &Bytes, run: Option<Range<usize>>, out: &mut Segments) {
    if let Some(run) = run {
        out.push(access_unit.slice(run));
    }
}
