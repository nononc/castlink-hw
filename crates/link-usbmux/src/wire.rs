//! 设备一侧与主机一侧共用的部分：从字节流中切出包、为发出的包编号，以及一条连接上的收发计数。

use box_types::{Inbox, Pool};
use bytes::{Bytes, BytesMut};

use crate::packet::{
    tcp_headers, total_length, Error, Header, Protocol, Sequence, Tcp, Version, ACK, TCP_HEADER,
};

/// 一条管道上的包：切分、解析包头、为发出的包编号。
pub(crate) struct Framer {
    inbox: Inbox,
    /// 当前采用的包头版本。版本包按第 1 版收发，商定第 2 版之后改用第 2 版。
    pub(crate) version: Version,
    /// 下一个发出的包在第 2 版包头中的序号。
    sent: u16,
    /// 最近收到的对方的包的序号。
    received: u16,
    headers: Pool,
}

impl Framer {
    pub(crate) fn new() -> Self {
        Framer {
            inbox: Inbox::new(),
            version: Version::One,
            sent: 0,
            received: u16::MAX,
            headers: Pool::new(4096),
        }
    }

    pub(crate) fn push(&mut self, bytes: BytesMut) {
        self.inbox.push(bytes);
    }

    /// 已到达而尚不足一个包的字节数。
    pub(crate) fn pending(&self) -> usize {
        self.inbox.len()
    }

    /// 丢弃已到达而尚不足一个包的字节。
    pub(crate) fn discard(&mut self) {
        self.inbox.clear();
    }

    /// 切出下一个完整的包：包头，以及包头之后的部分。
    ///
    /// 无法切分（长度不成立、包头不符合协议）时报错，已到达的字节随之丢弃，此后不再给出任何包，
    /// 反复切分的一方因此不会陷入空转。
    pub(crate) fn next(&mut self) -> Result<Option<(Header, BytesMut)>, Error> {
        let cut = self.cut();
        if cut.is_err() {
            self.inbox.clear();
        }
        cut
    }

    fn cut(&mut self) -> Result<Option<(Header, BytesMut)>, Error> {
        let Some(front) = self.inbox.peek::<8>() else {
            return Ok(None);
        };
        let total = total_length(front)?;
        let Some(mut packet) = self.inbox.take(total) else {
            return Ok(None);
        };
        let (header, body) = Header::parse(&packet, self.version)?;
        if let Some(sequence) = header.sequence {
            self.received = sequence.sent;
        }
        Ok(Some((header, packet.split_off(body.start))))
    }

    fn sequence(&mut self) -> Option<Sequence> {
        match self.version {
            Version::One => None,
            Version::Two => {
                let sequence = Sequence {
                    sent: self.sent,
                    received: self.received,
                };
                self.sent = self.sent.wrapping_add(1);
                Some(sequence)
            }
        }
    }

    /// 包头加上 TCP 头的长度。
    pub(crate) fn overhead(&self) -> usize {
        self.version.header() + TCP_HEADER
    }

    /// 一个不是 TCP 的整包。
    pub(crate) fn packet(&mut self, protocol: Protocol, body: &[u8]) -> Result<Bytes, Error> {
        let header = Header {
            protocol,
            sequence: self.sequence(),
        };
        let buffer = self.headers.reserve(self.version.header() + body.len());
        header.put(body.len(), buffer)?;
        buffer.extend_from_slice(body);
        Ok(buffer.split().freeze())
    }

    /// 一个 TCP 包在载荷之前的全部字节。载荷共 `payload` 字节，由调用方接在其后。
    pub(crate) fn segment(&mut self, tcp: &Tcp, payload: usize) -> Result<Bytes, Error> {
        let sequence = self.sequence();
        tcp_headers(sequence, tcp, payload, &mut self.headers)
    }
}

/// 一条连接上的收发计数。序号按字节计，建立连接的一步占用一个。
pub(crate) struct Flow {
    /// 本方下一个待发送的字节的序号。
    pub(crate) sequence: u32,
    /// 对方下一个字节应有的序号。
    pub(crate) expected: u32,
    /// 对方确认到的序号。
    pub(crate) acknowledged: u32,
    /// 对方的接收窗口。
    pub(crate) window: u32,
    /// 收到了数据而尚未确认。
    pub(crate) owes_ack: bool,
}

impl Flow {
    /// 本次至多可发送的载荷字节数：对方窗口中尚未占用的部分。
    pub(crate) fn sendable(&self) -> usize {
        let in_flight = self.sequence.wrapping_sub(self.acknowledged);
        usize::try_from(self.window.saturating_sub(in_flight)).unwrap_or(usize::MAX)
    }

    /// 记录对方一个包中的确认号与窗口。
    ///
    /// 确认号须落在对方此前确认到的序号与本方已发送到的序号之间；否则返回 `false`，计数不变。
    /// 采用范围之外的确认号会使 [`Flow::sendable`] 此后一直为零。
    pub(crate) fn heard(&mut self, tcp: &Tcp) -> bool {
        let in_flight = self.sequence.wrapping_sub(self.acknowledged);
        let newly = tcp.acknowledgement.wrapping_sub(self.acknowledged);
        if newly > in_flight {
            return false;
        }
        self.acknowledged = tcp.acknowledgement;
        self.window = tcp.window;
        true
    }

    /// 对方发来 `len` 字节的载荷，序号为 `sequence`。序号不符时返回 `false`。
    pub(crate) fn accept(&mut self, sequence: u32, len: usize) -> bool {
        let Ok(len) = u32::try_from(len) else {
            return false;
        };
        if sequence != self.expected {
            return false;
        }
        if len > 0 {
            self.expected = self.expected.wrapping_add(len);
            self.owes_ack = true;
        }
        true
    }

    /// 发出 `len` 字节的载荷之后更新计数。
    pub(crate) fn sent(&mut self, len: usize) {
        let len = u32::try_from(len).unwrap_or(u32::MAX);
        self.sequence = self.sequence.wrapping_add(len);
        self.owes_ack = false;
    }

    /// 该连接上本方此刻应发送的 TCP 头。
    pub(crate) fn header(&self, source: u16, destination: u16, window: u32) -> Tcp {
        Tcp {
            source,
            destination,
            sequence: self.sequence,
            acknowledgement: self.expected,
            flags: ACK,
            window,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_that_cannot_be_cut_is_refused_once_and_what_follows_is_dropped() {
        let following = Framer::new()
            .packet(Protocol::Setup, b"ok")
            .expect("包不超长");
        let shorter_than_its_own_front = [0, 0, 0, 2, 0, 0, 0, 4];
        let of_no_known_protocol = [0, 0, 0, 99, 0, 0, 0, 8];
        for refused in [shorter_than_its_own_front, of_no_known_protocol] {
            let mut framer = Framer::new();
            framer.push(BytesMut::from(&refused[..]));
            framer.push(BytesMut::from(&following[..]));

            assert!(framer.next().is_err(), "{refused:?}");
            assert_eq!(framer.pending(), 0, "{refused:?}");
            assert!(matches!(framer.next(), Ok(None)), "{refused:?}");
        }
    }
}
