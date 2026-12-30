//! 消息在连接上的划分：每条消息是 4 字节的长度（大端）加该长度的正文。

use box_types::Inbox;
use bytes::{BufMut, Bytes, BytesMut};

/// 配对服务在设备上的端口。
pub const PORT: u16 = 62078;
/// 长度占用的字节数。
pub const HEADER: usize = 4;

/// 对端声明的正文长度超出上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// 从一条连接上到达的字节中切出各条消息的正文。
pub struct Decoder {
    inbox: Inbox,
    limit: usize,
    refused: bool,
}

impl Decoder {
    /// `limit` 是一条消息的正文的长度上限。
    pub fn new(limit: usize) -> Self {
        Decoder {
            inbox: Inbox::new(),
            limit,
            refused: false,
        }
    }

    /// 送入到达的一段字节。报过错之后送入的字节被丢弃。
    pub fn push(&mut self, bytes: BytesMut) {
        if !self.refused {
            self.inbox.push(bytes);
        }
    }

    /// 已到达而尚未作为消息取走的字节数。
    pub fn pending(&self) -> usize {
        self.inbox.len()
    }

    /// 切出下一条完整的消息的正文。
    ///
    /// 声明的长度超出上限时报错，已到达的字节随之丢弃，此后不再给出任何消息。
    pub fn cut(&mut self) -> Result<Option<BytesMut>, TooLong> {
        let Some(header) = self.inbox.peek::<HEADER>() else {
            return Ok(None);
        };
        let length = usize::try_from(u32::from_be_bytes(header)).unwrap_or(usize::MAX);
        if length > self.limit {
            self.inbox.clear();
            self.refused = true;
            return Err(TooLong);
        }
        let Some(mut message) = self.inbox.take(HEADER + length) else {
            return Ok(None);
        };
        Ok(Some(message.split_off(HEADER)))
    }
}

/// 一条完整的消息：长度加正文，作为内存中相连的一段。正文的长度无法以 4 字节表示时返回 `None`。
pub fn frame(body: &[u8]) -> Option<Bytes> {
    let length = u32::try_from(body.len()).ok()?;
    let mut message = BytesMut::with_capacity(HEADER + body.len());
    message.put_u32(length);
    message.put_slice(body);
    Some(message.freeze())
}
