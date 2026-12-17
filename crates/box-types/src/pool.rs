use alloc::vec::Vec;
use core::mem;

use bytes::{Bytes, BytesMut};

/// 从若干大小固定的块中依次切出缓冲区。
///
/// 切出的每一段与块共享同一块内存。一个块上切出的各段全部释放之后，该块被重新使用，
/// 因此数据到达后随即取走时，稳定之后不再分配内存。相继切出的两段在内存中相连，
/// 可以用 [`BytesMut::unsplit`] 合并为一段而不复制。
///
/// 用法是先 [`reserve`](Pool::reserve)，向返回的缓冲区末尾写入，再用 [`BytesMut::split`] 切走写入的部分。
pub struct Pool {
    block_size: usize,
    current: BytesMut,
    /// 已经用完、其上切出的段尚未全部释放的块。
    parked: Vec<BytesMut>,
    /// `current` 已对应一个块。
    started: bool,
}

impl Pool {
    /// 每个块的容量为 `block_size`。块在首次使用时才分配。
    pub fn new(block_size: usize) -> Self {
        Pool {
            block_size,
            current: BytesMut::new(),
            parked: Vec::new(),
            started: false,
        }
    }

    /// 给出一个末尾至少还能写入 `len` 字节的缓冲区。
    pub fn reserve(&mut self, len: usize) -> &mut BytesMut {
        let spare = self.current.capacity() - self.current.len();
        if spare >= len || self.current.try_reclaim(len) {
            return &mut self.current;
        }
        let wanted = len.max(self.block_size);
        if self.current.is_empty() {
            self.next_block(wanted);
        } else {
            // 已写入而尚未切走的数据必须与新写入的相连，只能连同它们一并移到新的内存中。
            self.current.reserve(wanted);
        }
        &mut self.current
    }

    /// 更换为一个容量不小于 `wanted` 的空块：优先使用已无引用的旧块，没有时才分配。
    fn next_block(&mut self, wanted: usize) {
        let free = self
            .parked
            .iter_mut()
            .position(|block| block.try_reclaim(wanted));
        let next = match free {
            Some(index) => self.parked.swap_remove(index),
            None => BytesMut::with_capacity(wanted),
        };
        let used = mem::replace(&mut self.current, next);
        if self.started {
            self.parked.push(used);
        }
        self.started = true;
    }

    /// 把 `bytes` 复制到池中，返回复制所得的一段。
    pub fn copy(&mut self, bytes: &[u8]) -> Bytes {
        let buffer = self.reserve(bytes.len());
        buffer.extend_from_slice(bytes);
        buffer.split().freeze()
    }

    /// 已经分配的块数。
    pub fn blocks(&self) -> usize {
        self.parked.len() + usize::from(self.started)
    }
}
