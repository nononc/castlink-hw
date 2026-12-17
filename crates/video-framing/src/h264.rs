//! H.264 的 NAL 单元。

use crate::sets::{Kind, Syntax};

/// 不依赖此前任何一帧即可解码的片。
pub const IDR: u8 = 5;
/// 增强信息。
pub const SUPPLEMENTAL: u8 = 6;
/// 序列参数集。
pub const SEQUENCE_SET: u8 = 7;
/// 图像参数集。
pub const PICTURE_SET: u8 = 8;
/// 访问单元定界符。
pub const DELIMITER: u8 = 9;

/// NAL 单元的类型，取自它的第一个字节。
pub fn unit_type(header: u8) -> u8 {
    header & 0x1F
}

/// H.264 的 NAL 单元的识别方式。参数集有两种：序列参数集在前，图像参数集在后，各按编号记录。
pub const SYNTAX: Syntax = Syntax { ranks: 2, kind, id };

fn kind(header: u8) -> Kind {
    match unit_type(header) {
        SEQUENCE_SET => Kind::Set(0),
        PICTURE_SET => Kind::Set(1),
        slice @ 1..=IDR => Kind::Slice {
            keyframe: slice == IDR,
        },
        _ => Kind::Other,
    }
}

/// 参数集的编号是一个指数哥伦布码：序列参数集的编号位于档次、限制、级别三个字节之后，不超过 31；
/// 图像参数集的编号位于最前，不超过 255。无法读出或超出范围的按 0 号处理。
fn id(rank: u8, unit: &[u8]) -> u8 {
    let (at, most) = if rank == 0 { (24, 31) } else { (0, 255) };
    let id = Window::of(unit).exp_golomb(at);
    id.filter(|id| *id <= most)
        .and_then(|id| u8::try_from(id).ok())
        .unwrap_or(0)
}

/// 一个 NAL 单元在其第一个字节之后的前 64 位，防竞争字节（两个零字节之后的 `03`）已移除。
struct Window {
    /// 自最高位起存放。
    bits: u64,
    /// 实际的位数。
    length: u32,
}

impl Window {
    fn of(unit: &[u8]) -> Window {
        let mut window = Window { bits: 0, length: 0 };
        let mut zeros = 0;
        for &byte in unit.iter().skip(1) {
            if window.length == u64::BITS {
                break;
            }
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            window.bits |= u64::from(byte) << (u64::BITS - 8 - window.length);
            window.length += 8;
        }
        window
    }

    /// 从第 `at` 位起的一个无符号指数哥伦布码：若干个零，一个一，其后是同样多位的数。超出窗口时无法读出。
    fn exp_golomb(&self, at: u32) -> Option<u32> {
        let rest = self.bits.checked_shl(at)?;
        let zeros = rest.leading_zeros();
        if at + 2 * zeros + 1 > self.length {
            return None;
        }
        let coded = (rest << zeros) >> (u64::BITS - 1 - zeros);
        u32::try_from(coded - 1).ok()
    }
}
