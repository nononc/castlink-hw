use alloc::collections::VecDeque;

use bytes::BytesMut;

use crate::pool::Pool;

/// 拼接跨段数据所用的块的大小。更长的数据各使用一个与自身等长的块。
const JOIN_BLOCK: usize = 64 * 1024;

/// 一条字节流上已收到、尚未取走的字节。
///
/// 字节逐段送入（[`push`](Inbox::push)），按协议需要的长度逐段取走（[`take`](Inbox::take)），
/// 取走的每一段在内存中连续，可以原地改写。取走的一段位于送入的某一段之内，或位于
/// 内存中相连的几段之内时，不发生复制；只有它跨越内存中不相连的两段时，才把它拼接到另一块内存中。
/// 拼接之后，其后的字节仍按原样取走，不发生复制。
pub struct Inbox {
    /// 各段按先后排列，相邻的两段在内存中不相连。
    chunks: VecDeque<BytesMut>,
    len: usize,
    joins: Pool,
    joined: u64,
}

impl Inbox {
    pub fn new() -> Self {
        Inbox {
            chunks: VecDeque::new(),
            len: 0,
            joins: Pool::new(JOIN_BLOCK),
            joined: 0,
        }
    }

    /// 尚未取走的字节数。
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 因跨越不相连的两段而被复制过的字节数，自创建起累计。
    pub fn joined(&self) -> u64 {
        self.joined
    }

    /// 送入一段字节。
    pub fn push(&mut self, chunk: BytesMut) {
        if chunk.is_empty() {
            return;
        }
        self.len += chunk.len();
        match self.chunks.back_mut() {
            // 在内存中紧接上一段时，与上一段合并为一段。
            Some(last) if last.as_ptr().wrapping_add(last.len()) == chunk.as_ptr() => {
                last.unsplit(chunk);
            }
            _ => self.chunks.push_back(chunk),
        }
    }

    /// 最前面的 `N` 个字节的副本，不取走。不足 `N` 个字节时返回 `None`。
    pub fn peek<const N: usize>(&self) -> Option<[u8; N]> {
        let mut bytes = self.chunks.iter().flat_map(|chunk| chunk.iter().copied());
        let mut front = [0; N];
        for slot in &mut front {
            *slot = bytes.next()?;
        }
        Some(front)
    }

    /// 取走最前面的 `len` 个字节，作为内存中连续的一段。不足 `len` 个字节时返回 `None`，不取走任何字节。
    pub fn take(&mut self, len: usize) -> Option<BytesMut> {
        if len > self.len {
            return None;
        }
        self.len -= len;
        match self.chunks.front_mut() {
            Some(front) if front.len() > len => return Some(front.split_to(len)),
            Some(front) if front.len() == len => return self.chunks.pop_front(),
            _ => {}
        }
        let whole = self.joins.reserve(len);
        let mut missing = len;
        while missing > 0 {
            let Some(front) = self.chunks.front_mut() else {
                break;
            };
            if front.len() > missing {
                whole.extend_from_slice(&front.split_to(missing));
                missing = 0;
            } else {
                missing -= front.len();
                whole.extend_from_slice(front);
                self.chunks.pop_front();
            }
        }
        self.joined += len as u64;
        Some(whole.split())
    }

    /// 丢弃全部尚未取走的字节。
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.len = 0;
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Inbox::new()
    }
}
