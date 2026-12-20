//! 画面通道上的一帧。
//!
//! 一帧的正文是一个 H.264 访问单元：各 NAL 单元依次排列，每个之前是 4 字节的起始码，访问单元定界符与
//! 增强信息不在其中。车机查找参数集的边界时只识别 4 字节的起始码。
//!
//! 保存参数集的车机（见 [`crate::car::Profile::Kept`]）要求一次连接的第一帧以参数集开头，其后紧接不依赖此前
//! 各帧的片；它保存其中的参数集，此后需要从关键帧恢复时，只接受以这样的片开头的帧，并自行在其前补上保存的
//! 参数集。发往车机的关键帧因此自第一个这样的片起，其前的各个单元均略去；参数集在该片之前另行给出，
//! 或不给出。
//!
//! 车机对一帧的要求参照 Apollo-DuerOS 中车机一侧的实现写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use core::fmt;

use box_types::Segments;
use bytes::Bytes;
use video_framing::annex_b::gather;
use video_framing::h264::{unit_type, DELIMITER, IDR, SUPPLEMENTAL};

/// 一帧的正文的字节数上限：车机为一帧准备的缓冲的大小。
pub const MOST: usize = 1920 * 1080 * 3 / 2;

/// 一帧的开头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lead<'a> {
    /// 关键帧，以参数集开头：其后自第一个不依赖此前各帧的片起。
    Sets(&'a Bytes),
    /// 关键帧，不带参数集：自第一个不依赖此前各帧的片起。
    Slice,
    /// 不是关键帧：定界符与增强信息之外的各个单元。
    Plain,
}

/// 无法写出一帧的原因。失败时 `out` 保持原样。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 访问单元或参数集不是合乎结构的 Annex-B。
    Framing(video_framing::Error),
    /// 正文超出 [`MOST`]。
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
            Error::TooLarge => formatter.write_str("一帧超出车机的缓冲"),
        }
    }
}

impl core::error::Error for Error {}

/// 把一帧的正文追加到 `out`，返回正文的长度。保留的字节不复制：`out` 中的各段指向 `access_unit` 与参数集本身。
///
/// 没有可发送的内容时不追加任何内容，返回零：关键帧中没有不依赖此前各帧的片，或移除定界符与增强信息之后
/// 没有剩余的单元。
pub fn body(lead: Lead<'_>, access_unit: &Bytes, out: &mut Segments) -> Result<usize, Error> {
    let mark = out.count();
    let written = write(lead, access_unit, out);
    if !matches!(written, Ok(length) if length > 0) {
        out.truncate(mark);
    }
    written
}

fn write(lead: Lead<'_>, access_unit: &Bytes, out: &mut Segments) -> Result<usize, Error> {
    let sets = match lead {
        Lead::Sets(sets) => gather(sets, |_| true, out)?,
        Lead::Slice | Lead::Plain => 0,
    };
    let picture = if lead == Lead::Plain {
        let kept = |header| !matches!(unit_type(header), DELIMITER | SUPPLEMENTAL);
        gather(access_unit, kept, out)?
    } else {
        let mut begun = false;
        let from_the_slice = |header| {
            begun |= unit_type(header) == IDR;
            begun && !matches!(unit_type(header), DELIMITER | SUPPLEMENTAL)
        };
        gather(access_unit, from_the_slice, out)?
    };
    match picture {
        0 => Ok(0),
        picture if sets + picture > MOST => Err(Error::TooLarge),
        picture => Ok(sets + picture),
    }
}
