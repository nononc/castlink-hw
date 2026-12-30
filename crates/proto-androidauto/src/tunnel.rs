//! 一条连接上两个方向的消息：发出时拆为各帧，握手完成之后逐帧加密；收到的各帧解密之后还原为消息。
//!
//! 车机一侧的状态机与虚拟手机各持有一条，二者只在各自发出、各自读取哪些消息上不同。
//!
//! 握手完成之前没有密钥：发出的帧不加密，收到的加密的帧无法解密，视为违反协议；此时各通道上尚未到齐的
//! 消息合计不超过 [`MOST_UNSECURED`]。密钥交来之后
//! （[`Tunnel::secure`]），此后发出的消息逐帧加密，明确要求不加密的除外（[`Tunnel::send_plain`]：握手的最后
//! 一段字节、握手完成的通知与对方是否仍在的询问及其答复）。收到的每一帧按帧头中的标志解密或原样采用，
//! 消息是否经过加密记在消息上，由使用的一方核对。
//!
//! 加密所用的序号用尽时消息无法写出。发出消息之处不逐一处理这一情形：它记在连接上（[`Tunnel::failed`]），
//! 使用的一方据此结束连接。
//!
//! 待发出的各帧写在一个缓冲池中，加密在其中原地进行；收到的加密的帧在读入的缓冲区中原地解密。
//! 稳定之后发出与收取均不分配内存，拆为若干帧的消息的拼接见 [`crate::wire::Assembler`]。

use box_types::{Inbox, Pool, Segments};
use bytes::{BufMut, BytesMut};

use crate::secure::record::{Opening, Sealing, TAG};
use crate::secure::Keys;
use crate::wire::{self, Assembler, Broken, Head, Message, FIRST, LAST, SEALED, SHARED};

/// 写出各帧所用的块的大小。
const BLOCK: usize = 64 * 1024;

/// 握手完成之前，各通道上尚未到齐的消息合计的字节数上限。此前往来的只有版本与握手的各段字节，
/// 均远小于该值；对端的身份此时尚未经握手确认。
pub const MOST_UNSECURED: usize = 64 * 1024;

/// 连接上出现的违反协议之处。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// 收到的帧无法还原为消息。
    Frame(Broken),
    /// 握手完成之前收到加密的帧。
    Early,
    /// 加密的帧无法解密。
    Record,
}

/// 一条连接上两个方向的消息。
pub struct Tunnel {
    inbox: Inbox,
    assembler: Assembler,
    opening: Option<Opening>,
    sealing: Option<Sealing>,
    pool: Pool,
    unsent: Segments,
    /// 有消息未能加密。
    failed: bool,
}

impl Tunnel {
    pub fn new() -> Tunnel {
        Tunnel {
            inbox: Inbox::new(),
            assembler: Assembler::holding(MOST_UNSECURED),
            opening: None,
            sealing: None,
            pool: Pool::new(BLOCK),
            unsent: Segments::default(),
            failed: false,
        }
    }

    /// 握手已经完成：此后发出的消息加密，收到的加密的帧可以解密，尚未到齐的消息合计的上限放宽为
    /// [`wire::MOST_MESSAGE`]。
    pub fn secure(&mut self, keys: Keys) {
        self.assembler.hold(wire::MOST_MESSAGE);
        self.sealing = Some(keys.sealing);
        self.opening = Some(keys.opening);
    }

    /// 握手是否已经完成。
    pub fn secured(&self) -> bool {
        self.sealing.is_some()
    }

    /// 连接上到达一段字节。
    pub fn push(&mut self, bytes: BytesMut) {
        self.inbox.push(bytes);
    }

    /// 已到达、尚未构成一帧的字节数，与各通道上尚未到齐的消息的字节数之和。
    pub fn pending(&self) -> usize {
        self.inbox.len() + self.assembler.pending()
    }

    /// 取出下一条到齐的消息。没有时为 `None`。
    pub fn receive(&mut self) -> Result<Option<Message>, Fault> {
        while let Some((head, mut payload)) = wire::take(&mut self.inbox) {
            let plain = if head.sealed() {
                let opening = self.opening.as_mut().ok_or(Fault::Early)?;
                let range = opening.open(&mut payload).map_err(|_| Fault::Record)?;
                payload.truncate(range.end);
                payload.split_off(range.start)
            } else {
                payload
            };
            if let Some(message) = self.assembler.accept(&head, plain).map_err(Fault::Frame)? {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    /// 发出一条消息：握手完成之后加密。`parts` 依次相接即消息号之后的正文。
    ///
    /// 消息无法加密时不发出，并记在连接上（见 [`Tunnel::failed`]）。
    pub fn send(&mut self, channel: u8, shared: bool, id: u16, parts: &[&[u8]]) {
        let sealed = self.sealing.is_some();
        self.frame(channel, shared, sealed, id, parts);
    }

    /// 发出一条不加密的消息。
    pub fn send_plain(&mut self, channel: u8, id: u16, parts: &[&[u8]]) {
        self.frame(channel, false, false, id, parts);
    }

    /// 是否有消息未能加密：此后该连接不应继续使用。
    pub fn failed(&self) -> bool {
        self.failed
    }

    fn frame(&mut self, channel: u8, shared: bool, sealed: bool, id: u16, parts: &[&[u8]]) {
        let id = id.to_be_bytes();
        let length = id.len() + parts.iter().map(|part| part.len()).sum::<usize>();
        let shared = if shared { SHARED } else { 0 };
        let sealing = if sealed { self.sealing.as_mut() } else { None };
        let (before, after) = match &sealing {
            Some(sealing) => (sealing.before(), TAG),
            None => (0, 0),
        };
        let mut sealing = sealing;
        // 消息的各段字节，依次取用。
        let mut slices = core::iter::once(&id[..]).chain(parts.iter().copied());
        let mut current: &[u8] = &[];
        for (position, range) in wire::pieces(length) {
            let flags = position | shared | if sealing.is_some() { SEALED } else { 0 };
            let payload = before + range.len() + after;
            let head = Head {
                channel,
                flags,
                // 一帧承载的明文不超过 [`wire::MOST_PAYLOAD`]，连同加密所增的字节不超出两个字节可以表示的范围。
                length: u16::try_from(payload).unwrap_or(u16::MAX),
                total: (position & (FIRST | LAST) == FIRST)
                    .then(|| u32::try_from(length).unwrap_or(u32::MAX)),
            };
            let buffer = self.pool.reserve(wire::LONG_HEAD + payload);
            head.write(buffer);
            let start = buffer.len();
            buffer.put_bytes(0, before);
            let mut wanted = range.len();
            while wanted > 0 {
                if current.is_empty() {
                    match slices.next() {
                        Some(slice) => current = slice,
                        None => break,
                    }
                }
                let (taken, rest) = current.split_at(wanted.min(current.len()));
                buffer.extend_from_slice(taken);
                current = rest;
                wanted -= taken.len();
            }
            buffer.put_bytes(0, after);
            if let Some(sealing) = sealing.as_mut() {
                let record = buffer.get_mut(start..).unwrap_or_default();
                if sealing.seal(record).is_err() {
                    buffer.clear();
                    self.failed = true;
                    return;
                }
            }
            self.unsent.push(buffer.split().freeze());
        }
    }

    /// 尚未被下层取走的字节数。
    pub fn unsent(&self) -> usize {
        self.unsent.bytes()
    }

    /// 下层取走待发送的字节，至多 `budget` 字节。
    pub fn transmit(&mut self, budget: usize, out: &mut Segments) {
        self.unsent.transfer(budget, out);
    }
}

impl Default for Tunnel {
    fn default() -> Self {
        Tunnel::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure::record::tests::at;

    #[test]
    fn a_message_that_cannot_be_sealed_is_not_sent_and_is_remembered() {
        let mut tunnel = Tunnel::new();
        tunnel.secure(at(u64::MAX - 1));
        tunnel.send(1, false, 2, &[b"last"]);
        assert!(!tunnel.failed());
        let sent = tunnel.unsent();
        assert!(sent > 0);
        // 序号已用尽：消息不发出，连接记下此事，此后始终如此。
        tunnel.send(1, false, 2, &[b"one too many"]);
        assert!(tunnel.failed());
        assert_eq!(tunnel.unsent(), sent);
        // 不加密的消息不需要序号。
        tunnel.send_plain(0, 11, &[]);
        assert!(tunnel.failed() && tunnel.unsent() > sent);
    }
}
