//! TLV8：配对的请求与应答的正文采用该格式。
//!
//! 正文由若干项依次组成：类型一字节，长度一字节，其后是值。一项至多容纳 255 字节，更长的值拆成相邻的若干项，
//! 类型相同，除最后一项外均填满。读取时，填满的一项之后紧跟同类型的一项，即为同一个值的下一段；
//! 因此两个同类型的值不能相邻，中间须隔一项其他类型。
//!
//! 读取一侧不把正文展开为列表：[`parse`] 只核对每一项是否完整，需要某个值时才拼接该值。占用的内存因此与
//! 对端写入的项数无关。
//!
//! 参照 CastLink 的 `Sources/Protocols/TLV8/TLV8.swift` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

/// 一项容纳的字节数上限。
const FULL: u8 = u8::MAX;

/// 正文在某一项的中间截断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Truncated;

/// 写出正文：各个值按给定的顺序排列，空值占一项，一项无法容纳的值拆分为多项。
pub fn serialize(values: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(kind, value) in values {
        if value.is_empty() {
            out.extend([kind, 0]);
        }
        for piece in value.chunks(usize::from(FULL)) {
            out.extend([kind, u8::try_from(piece.len()).unwrap_or(FULL)]);
            out.extend(piece);
        }
    }
    out
}

/// 核对正文中的每一项是否完整。
pub fn parse(body: &[u8]) -> Result<Values<'_>, Truncated> {
    let mut rest = body;
    while !rest.is_empty() {
        (_, _, rest) = cut(rest).ok_or(Truncated)?;
    }
    Ok(Values(body))
}

/// 一份已核对的正文中的各个值，按正文中的顺序排列；拆分写入的值已拼接完整。
#[derive(Clone, Copy, Debug)]
pub struct Values<'a>(&'a [u8]);

impl Values<'_> {
    /// 第一个该类型的值。
    pub fn first(mut self, kind: u8) -> Option<Vec<u8>> {
        self.find(|(found, _)| *found == kind)
            .map(|(_, value)| value)
    }
}

impl Iterator for Values<'_> {
    type Item = (u8, Vec<u8>);

    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        let (kind, mut piece, mut rest) = cut(self.0)?;
        let mut value = piece.to_vec();
        while piece.len() == usize::from(FULL) {
            match cut(rest) {
                Some((next, more, after)) if next == kind => {
                    value.extend(more);
                    (piece, rest) = (more, after);
                }
                _ => break,
            }
        }
        self.0 = rest;
        Some((kind, value))
    }
}

/// 最前面的一项：类型、值，以及其后的剩余部分。
fn cut(body: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&kind, rest) = body.split_first()?;
    let (&length, rest) = rest.split_first()?;
    let (value, rest) = rest.split_at_checked(usize::from(length))?;
    Some((kind, value, rest))
}
