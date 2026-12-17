use box_types::stream::{ConnId, Request};
use box_types::{Inbox, Segments};
use bytes::{BufMut, BytesMut};

/// 虚构协议共用的一条连接：消息的收发与连接的关闭。
///
/// 线上的每条消息是 1 字节的种类、2 字节大端的正文长度，然后是正文。
pub(crate) struct Channel {
    conn: Option<ConnId>,
    inbox: Inbox,
    outbox: Segments,
    /// 待发送的消息发送完毕之后关闭连接。
    closing: bool,
}

impl Channel {
    pub(crate) fn new() -> Self {
        Channel {
            conn: None,
            inbox: Inbox::new(),
            outbox: Segments::new(),
            closing: false,
        }
    }

    pub(crate) fn conn(&self) -> Option<ConnId> {
        self.conn
    }

    pub(crate) fn is(&self, conn: ConnId) -> bool {
        self.conn == Some(conn)
    }

    /// 开始使用一条新建立的连接。
    pub(crate) fn attach(&mut self, conn: ConnId) {
        *self = Channel::new();
        self.conn = Some(conn);
    }

    /// 连接已不存在。
    pub(crate) fn detach(&mut self) {
        *self = Channel::new();
    }

    /// 收到一段字节。
    pub(crate) fn received(&mut self, bytes: BytesMut) {
        self.inbox.push(bytes);
    }

    /// 取出下一条完整的消息：种类与正文。
    pub(crate) fn next(&mut self) -> Option<(u8, BytesMut)> {
        let [kind, high, low] = self.inbox.peek()?;
        let length = usize::from(u16::from_be_bytes([high, low]));
        let mut message = self.inbox.take(3 + length)?;
        Some((kind, message.split_off(3)))
    }

    /// 把一条待发送的消息加入队列。正文可以分为几段给出。正在关闭的连接不再接受新的消息。
    pub(crate) fn send(&mut self, kind: u8, body: &[&[u8]]) {
        if self.conn.is_none() || self.closing {
            return;
        }
        let length: usize = body.iter().map(|part| part.len()).sum();
        let mut message = BytesMut::with_capacity(3 + length);
        message.put_u8(kind);
        message.put_u16(u16::try_from(length).expect("虚构协议的消息不超过 65535 字节"));
        for part in body {
            message.put_slice(part);
        }
        self.outbox.push(message.freeze());
    }

    /// 待发送的消息发送完毕之后关闭连接。
    pub(crate) fn close_when_sent(&mut self) {
        self.closing = self.conn.is_some();
    }

    /// 应答一次拉取。待发送的消息已发送完毕且连接正在关闭时，返回关闭连接的要求，由调用方作为动作交出。
    pub(crate) fn transmit(
        &mut self,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
    ) -> Option<Request> {
        if !self.is(lane) {
            return None;
        }
        self.outbox.transfer(budget, out);
        if !self.outbox.is_empty() {
            return None;
        }
        if self.closing {
            self.detach();
            return Some(Request::Close { conn: lane });
        }
        None
    }
}
