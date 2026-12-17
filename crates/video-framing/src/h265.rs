//! HEVC 的 NAL 单元。

use crate::sets::{Kind, Syntax};

/// 视频参数集。
pub const VIDEO_SET: u8 = 32;
/// 序列参数集。
pub const SEQUENCE_SET: u8 = 33;
/// 图像参数集。
pub const PICTURE_SET: u8 = 34;

/// NAL 单元的类型，取自它的第一个字节。
pub fn unit_type(header: u8) -> u8 {
    (header >> 1) & 0x3F
}

/// HEVC 的 NAL 单元的识别方式。参数集有三种：视频、序列、图像，依次在前。
///
/// 不读取编号（序列参数集的编号位于一段长度不定的档次描述之后）：每一种只记录最近的一份。
pub const SYNTAX: Syntax = Syntax {
    ranks: 3,
    kind,
    id: unnumbered,
};

fn kind(header: u8) -> Kind {
    match unit_type(header) {
        set @ VIDEO_SET..=PICTURE_SET => Kind::Set(set - VIDEO_SET),
        // 类型在 16 到 23 之间的片不依赖此前任何一帧即可解码。
        slice @ 0..VIDEO_SET => Kind::Slice {
            keyframe: (16..=23).contains(&slice),
        },
        _ => Kind::Other,
    }
}

fn unnumbered(_rank: u8, _unit: &[u8]) -> u8 {
    0
}
