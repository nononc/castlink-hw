//! 一条码流至此的参数集，以及一个访问单元中是否有画面。
//!
//! 参数集可以整组到达（打开流时），也可以零散到达：片之前带有一个更换过的参数集，或单独构成一个没有画面的访问单元。
//! 零散到达的参数集须与先前的合并才足以解码，因此按位置记录：同一种、同一编号的参数集，后到的替换先前的。
//! 编号无法读出的参数集按 0 号处理：仍然记录并向后传递，能否解码由解码一方决定。

use alloc::collections::BTreeMap;

use bytes::{Bytes, BytesMut};

use crate::annex_b::{next_start_code, START_CODE};
use crate::Error;

/// 已记录的参数集的总字节数上限。
pub const MOST_BYTES: usize = 64 * 1024;

/// 一个 NAL 单元的种类，由它的第一个字节识别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 参数集。数字表示它所属的种类：解码时排在前面的种类数字较小。
    Set(u8),
    /// 画面的一片。
    Slice {
        /// 不依赖此前任何一帧即可解码。
        keyframe: bool,
    },
    /// 其他。
    Other,
}

/// 一种编码方式中 NAL 单元的识别方式。
#[derive(Clone, Copy)]
pub struct Syntax {
    /// 参数集的种类数。每一种均已具备时才足以解码。
    pub ranks: u8,
    /// 由单元的第一个字节识别它的种类。
    pub kind: fn(header: u8) -> Kind,
    /// 第 `rank` 种的一个参数集（连同它的第一个字节）的编号。无法读出的按 0 号处理。
    pub id: fn(rank: u8, unit: &[u8]) -> u8,
}

/// 从一个访问单元中得知的内容。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// 已记录的参数集因它而发生了变化。
    pub changed: bool,
    /// 其中有画面。
    pub picture: bool,
    /// 其中的画面不依赖此前任何一帧即可解码。
    pub keyframe: bool,
}

/// 一条码流的参数集。
pub struct Sets {
    syntax: Syntax,
    /// 各个位置（第几种、第几号）上最近的一份，不含起始码。
    known: BTreeMap<(u8, u8), Bytes>,
    /// 已记录的总字节数。
    bytes: usize,
}

impl Sets {
    pub fn new(syntax: Syntax) -> Self {
        Sets {
            syntax,
            known: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// 检查一个访问单元（Annex-B）：记录第一个片之前的参数集，并给出其中是否有画面。
    ///
    /// 只检查到第一个片的第一个字节为止，不扫描片的内容。出错之后该记录不再可用。
    pub fn observe(&mut self, annex_b: &[u8]) -> Result<Seen, Error> {
        let mut seen = Seen::default();
        let mut code = next_start_code(annex_b, 0);
        while let Some(unit) = code.map(|code| code.end) {
            let Some(&header) = annex_b.get(unit) else {
                break;
            };
            let kind = (self.syntax.kind)(header);
            if let Kind::Slice { keyframe } = kind {
                seen.picture = true;
                seen.keyframe = keyframe;
                break;
            }
            code = next_start_code(annex_b, unit);
            if let Kind::Set(rank) = kind {
                let end = code.as_ref().map_or(annex_b.len(), |next| next.begin);
                let set = annex_b.get(unit..end).unwrap_or_default();
                seen.changed |= self.keep(rank, set)?;
            }
        }
        Ok(seen)
    }

    /// 每一种参数集均已具备：足以解码。
    pub fn complete(&self) -> bool {
        let has = |rank| {
            self.known
                .range((rank, 0)..=(rank, u8::MAX))
                .next()
                .is_some()
        };
        (0..self.syntax.ranks).all(has)
    }

    /// 已记录的参数集，按解码时的顺序排列，每个之前是 4 字节的起始码。
    pub fn annex_b(&self) -> Bytes {
        let mut out = BytesMut::with_capacity(self.bytes + self.known.len() * START_CODE.len());
        for set in self.known.values() {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(set);
        }
        out.freeze()
    }

    /// 记录一个参数集。与该位置上原有的相同时不视为发生变化。
    fn keep(&mut self, rank: u8, set: &[u8]) -> Result<bool, Error> {
        let id = (self.syntax.id)(rank, set);
        let previous = self.known.get(&(rank, id));
        if previous.is_some_and(|known| known == set) {
            return Ok(false);
        }
        let bytes = self.bytes - previous.map_or(0, Bytes::len) + set.len();
        if bytes > MOST_BYTES {
            return Err(Error::SetsTooLarge);
        }
        self.bytes = bytes;
        self.known.insert((rank, id), Bytes::copy_from_slice(set));
        Ok(true)
    }
}
