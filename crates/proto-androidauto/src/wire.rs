//! Android Auto 的帧：各条消息在一条字节流上的封装。只负责字节，不涉及连接与加密。
//!
//! 一帧由帧头与正文组成。帧头 4 字节：通道号、标志、正文的长度（2 字节，高字节在前）。一条消息不超过
//! [`MOST_PAYLOAD`] 时装在一帧之中；更长的消息拆为若干帧，其中第一帧的帧头之后另有 4 字节，是整条消息的长度。
//! 各通道的帧可以交错；同一通道上，一条消息的各帧相继到达。
//!
//! 标志的低两位说明该帧在消息中的位置（[`FIRST`]、[`LAST`]，二者皆有时整条消息在该帧之中）。[`SHARED`]
//! 表示消息属于各通道共有的一类（打开通道的请求与应答），消息号按控制通道的消息号解释。[`SEALED`]
//! 表示正文经过加密：每一帧的正文各是一条记录，帧头中的长度是记录的长度，第一帧中的总长是明文的长度。
//!
//! 一条消息以 2 字节的消息号开头（高字节在前），其后是它的正文。
//!
//! 收到的各帧经 [`Assembler`] 还原为消息。整条消息在一帧之中时，消息就是该帧的正文，不复制；拆为若干帧的
//! 消息拼接到该通道的一块内存中，稳定之后不再分配内存。第一帧声明的总长只用于预留内存，不据以判断消息
//! 是否到齐：消息以带有 [`LAST`] 的一帧结束，累计的长度超出 [`MOST_MESSAGE`] 时报告错误。
//!
//! 参照 aasdk 的 `Messenger/FrameHeader.cpp`、`FrameSize.cpp`、`MessageInStream.cpp` 与 `MessageOutStream.cpp`
//! 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;
use core::ops::Range;

use box_types::{Inbox, Pool};
use bytes::{BufMut, Bytes, BytesMut};

/// 控制通道的通道号。其余通道的通道号由车机一侧分配。
pub const CONTROL: u8 = 0;

/// 标志：消息的第一帧。
pub const FIRST: u8 = 0x01;
/// 标志：消息的最后一帧。
pub const LAST: u8 = 0x02;
/// 标志：消息属于各通道共有的一类。
pub const SHARED: u8 = 0x04;
/// 标志：正文经过加密。
pub const SEALED: u8 = 0x08;

/// 帧头的长度。
pub const HEAD: usize = 4;
/// 带有整条消息的长度的帧头的长度。
pub const LONG_HEAD: usize = 8;
/// 一帧承载的明文的字节数上限。
pub const MOST_PAYLOAD: usize = 0x4000;
/// 一条消息的字节数上限，也是各通道上尚未到齐的消息合计的字节数上限。
pub const MOST_MESSAGE: usize = 8 * 1024 * 1024;
/// 通道号的个数上限：通道号不小于该值的帧不被接受。
pub const MOST_CHANNELS: u8 = 16;

/// 拼接拆为若干帧的消息所用的块的大小。更长的消息所用的内存在它到齐或被放弃之后不再保留。
const JOIN_BLOCK: usize = 256 * 1024;

/// 帧头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    pub channel: u8,
    pub flags: u8,
    /// 正文在线上的长度。
    pub length: u16,
    /// 整条消息的长度。只有第一帧带有，且该消息另有后续的帧。
    pub total: Option<u32>,
}

impl Head {
    /// 标志为 `flags` 的帧的帧头的长度。
    pub const fn size(flags: u8) -> usize {
        if flags & (FIRST | LAST) == FIRST {
            LONG_HEAD
        } else {
            HEAD
        }
    }

    /// 读取帧头。`bytes` 不足帧头的长度时没有。
    pub fn parse(bytes: &[u8]) -> Option<Head> {
        let (&[channel, flags, high, low], rest) = bytes.split_first_chunk()?;
        let total = match Head::size(flags) {
            LONG_HEAD => Some(u32::from_be_bytes(*rest.first_chunk()?)),
            _ => None,
        };
        Some(Head {
            channel,
            flags,
            length: u16::from_be_bytes([high, low]),
            total,
        })
    }

    /// 写出帧头。总长只在标志表明该帧是另有后续的第一帧时写出，没有给出时写为零。
    pub fn write(&self, out: &mut BytesMut) {
        out.put_u8(self.channel);
        out.put_u8(self.flags);
        out.put_u16(self.length);
        if Head::size(self.flags) == LONG_HEAD {
            out.put_u32(self.total.unwrap_or(0));
        }
    }

    pub const fn first(&self) -> bool {
        self.flags & FIRST != 0
    }

    pub const fn last(&self) -> bool {
        self.flags & LAST != 0
    }

    pub const fn shared(&self) -> bool {
        self.flags & SHARED != 0
    }

    pub const fn sealed(&self) -> bool {
        self.flags & SEALED != 0
    }
}

/// 取走最前面的一帧：帧头与正文。尚未到齐时没有，不取走任何字节。
pub fn take(inbox: &mut Inbox) -> Option<(Head, BytesMut)> {
    let [_, flags, high, low] = inbox.peek::<HEAD>()?;
    let size = Head::size(flags);
    let length = usize::from(u16::from_be_bytes([high, low]));
    let mut frame = inbox.take(size + length)?;
    let payload = frame.split_off(size);
    Head::parse(&frame).map(|head| (head, payload))
}

/// 把一条长为 `length` 的消息拆为各帧：依次给出每一帧的位置标志与它承载的明文在消息中的范围。
///
/// 不超过 [`MOST_PAYLOAD`] 的消息只有一帧；更长的消息除最后一帧以外各承载 [`MOST_PAYLOAD`] 字节。
pub fn pieces(length: usize) -> impl Iterator<Item = (u8, Range<usize>)> {
    let count = length.div_ceil(MOST_PAYLOAD).max(1);
    (0..count).map(move |index| {
        let start = index * MOST_PAYLOAD;
        let end = length.min(start + MOST_PAYLOAD);
        let first = if index == 0 { FIRST } else { 0 };
        let last = if index + 1 == count { LAST } else { 0 };
        (first | last, start..end)
    })
}

/// 一条还原所得的消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub channel: u8,
    /// 消息属于各通道共有的一类。
    pub shared: bool,
    /// 消息的各帧经过加密：以第一帧为准。
    pub sealed: bool,
    /// 消息号。
    pub id: u16,
    /// 消息号之后的正文。
    pub body: Bytes,
}

impl Message {
    fn new(channel: u8, flags: u8, whole: Bytes) -> Result<Message, Broken> {
        let (&[high, low], _) = whole.split_first_chunk().ok_or(Broken::Short)?;
        Ok(Message {
            channel,
            shared: flags & SHARED != 0,
            sealed: flags & SEALED != 0,
            id: u16::from_be_bytes([high, low]),
            body: whole.slice(2..),
        })
    }
}

/// 收到的帧无法还原为消息的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// 通道号不小于 [`MOST_CHANNELS`]。
    Channel,
    /// 后续的一帧到达时，该通道上没有尚未到齐的消息。
    Orphan,
    /// 消息的长度超出 [`MOST_MESSAGE`]，或各通道上尚未到齐的消息合计超出上限。
    TooLong,
    /// 消息不足以容纳消息号。
    Short,
}

/// 一条通道上尚未到齐的消息。
struct Join {
    channel: u8,
    /// 消息的各帧拼接于此；块在该通道上第一次出现拆为若干帧的消息时才分配。
    pool: Pool,
    arriving: Option<Arriving>,
}

/// 尚未到齐的消息。
#[derive(Clone, Copy)]
struct Arriving {
    /// 第一帧的标志。
    flags: u8,
    /// 已拼接的字节数。
    length: usize,
    /// 按第一帧声明的总长备齐的字节数。
    ahead: usize,
}

/// 把收到的各帧还原为消息。
///
/// 各通道上尚未到齐的消息已拼接的字节合计不超过一个上限，按各条消息的第一帧声明的总长备齐的内存合计
/// 也不超过该上限：对端在许多条通道上各发来一条消息的开头而不发完时，占用的内存不随通道数增长。
/// 声明的总长只用于备齐内存；上限之内，一条消息所用的内存在第一帧到达时一次备齐。
pub struct Assembler {
    /// 出现过拆为若干帧的消息的各条通道。
    joins: Vec<Join>,
    /// 各通道上尚未到齐的消息合计的字节数上限。
    most: usize,
}

impl Default for Assembler {
    fn default() -> Self {
        Assembler::new()
    }
}

impl Assembler {
    /// 各通道上尚未到齐的消息合计至多 [`MOST_MESSAGE`] 字节。
    pub fn new() -> Self {
        Assembler::holding(MOST_MESSAGE)
    }

    /// 各通道上尚未到齐的消息合计至多 `most` 字节。
    pub fn holding(most: usize) -> Self {
        Assembler {
            joins: Vec::new(),
            most,
        }
    }

    /// 此后各通道上尚未到齐的消息合计至多 `most` 字节。已拼接的部分不受影响。
    pub fn hold(&mut self, most: usize) {
        self.most = most;
    }

    /// 各通道上尚未到齐的消息已拼接的字节数之和。
    pub fn pending(&self) -> usize {
        let arriving = self.joins.iter().filter_map(|join| join.arriving);
        arriving.map(|arriving| arriving.length).sum()
    }

    /// 放弃各通道上尚未到齐的消息。
    pub fn clear(&mut self) {
        for join in &mut self.joins {
            join.discard();
        }
    }

    /// 交付一帧：帧头与明文。消息随该帧到齐时返回消息。
    ///
    /// 一条通道上有消息尚未到齐时又收到一条消息的第一帧，先前的消息被放弃。
    pub fn accept(&mut self, head: &Head, plain: BytesMut) -> Result<Option<Message>, Broken> {
        if head.channel >= MOST_CHANNELS {
            return Err(Broken::Channel);
        }
        let found = self
            .joins
            .iter()
            .position(|join| join.channel == head.channel);
        if head.first() && head.last() {
            if let Some(join) = found.and_then(|index| self.joins.get_mut(index)) {
                join.discard();
            }
            return Message::new(head.channel, head.flags, plain.freeze()).map(Some);
        }
        let index = match found {
            Some(index) => index,
            None if head.first() => {
                self.joins.push(Join::new(head.channel));
                self.joins.len() - 1
            }
            None => return Err(Broken::Orphan),
        };
        // 其他各通道上尚未到齐的消息：已拼接的字节合计，以及已占用的内存（备齐的与已拼接的取大者）合计。
        let others = self.joins.iter().enumerate();
        let others = others.filter(|(other, _)| *other != index);
        let (elsewhere, taken) = others
            .filter_map(|(_, join)| join.arriving)
            .fold((0_usize, 0_usize), |(joined, taken), other| {
                (joined + other.length, taken + other.length.max(other.ahead))
            });
        let join = self.joins.get_mut(index).ok_or(Broken::Orphan)?;
        if head.first() {
            join.discard();
            // 声明的总长只用于一次备齐内存：其后各帧拼接时不必再移动已拼接的部分。备齐的字节数不超出
            // 上限中其他各通道尚未占用的部分，各通道备齐的内存合计因此不超过上限。
            let declared = usize::try_from(head.total.unwrap_or(0)).unwrap_or(MOST_MESSAGE);
            let room = self.most.saturating_sub(taken);
            let ahead = declared.min(MOST_MESSAGE).min(room).max(plain.len());
            join.pool.reserve(ahead);
            join.arriving = Some(Arriving {
                flags: head.flags,
                length: 0,
                ahead,
            });
        }
        let arriving = join.arriving.as_mut().ok_or(Broken::Orphan)?;
        arriving.length += plain.len();
        let Arriving { flags, length, .. } = *arriving;
        if length > MOST_MESSAGE || elsewhere + length > self.most {
            join.discard();
            return Err(Broken::TooLong);
        }
        let buffer = join.pool.reserve(plain.len());
        buffer.extend_from_slice(&plain);
        if !head.last() {
            return Ok(None);
        }
        let whole = buffer.split().freeze();
        join.settle();
        Message::new(head.channel, flags, whole).map(Some)
    }
}

impl Join {
    fn new(channel: u8) -> Join {
        Join {
            channel,
            pool: Pool::new(JOIN_BLOCK),
            arriving: None,
        }
    }

    /// 放弃尚未到齐的消息：已拼接的部分不再保留。没有这样的消息时没有已拼接的部分。
    fn discard(&mut self) {
        self.pool.reserve(0).clear();
        self.settle();
    }

    /// 尚未到齐的消息已到齐或被放弃。它本身或为它备齐的内存长于一个块时，这些内存不留在缓冲池中：
    /// 缓冲池换为新的，此后仍按块分配。
    fn settle(&mut self) {
        let Some(arriving) = self.arriving.take() else {
            return;
        };
        if arriving.length.max(arriving.ahead) > JOIN_BLOCK {
            self.pool = Pool::new(JOIN_BLOCK);
        }
    }
}
