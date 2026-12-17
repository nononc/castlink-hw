//! 链路上的包。
//!
//! ```text
//! FF 5A | 总长 2 字节大端 | 控制位 | 序号 | 确认号 | 会话号 | 包头校验 | 载荷 … | 载荷校验
//! ```
//!
//! 没有载荷的包只有 9 字节的包头；有载荷的包在载荷之后多一个校验字节。两个校验均使所覆盖的字节之和为零（模 256）。
//! 链路建立之前，双方先互相发送一段固定的 6 字节（[`PRESENCE`]），表示自身在线。

use core::fmt;

use box_types::Inbox;
use bytes::{BufMut, BytesMut};

/// 表示本端在线的固定字节。
pub const PRESENCE: [u8; 6] = [0xFF, 0x55, 0x02, 0x00, 0xEE, 0x10];
/// 包头的长度。
pub const HEADER: usize = 9;
/// 一个包的总长的上限：总长占两个字节。
pub const MAX_PACKET: usize = 65_535;
/// 一个包的载荷的上限。
pub const MAX_PAYLOAD: usize = MAX_PACKET - HEADER - 1;
/// 解码器存放的尚未成包的字节数上限。
pub const MAX_PENDING: usize = 128 * 1024;

/// 控制位。
pub const SYN: u8 = 0x80;
pub const ACK: u8 = 0x40;
pub const EAK: u8 = 0x20;
pub const RST: u8 = 0x10;

const MARKER: [u8; 2] = [0xFF, 0x5A];
const PRESENCE_START: [u8; 2] = [0xFF, 0x55];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 开头两个字节既不是包的标记，也不是在线标记。
    Marker,
    /// 以在线标记开头，其后的字节却不是规定的固定内容。
    Presence,
    /// 包头中的总长不成立：小于包头，或恰好只多出一个校验字节。
    Length(u16),
    HeaderChecksum,
    PayloadChecksum,
    /// 载荷超过 [`MAX_PAYLOAD`]。
    TooLarge,
    /// 尚未成包的字节超过 [`MAX_PENDING`]。
    Overflow,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Marker => formatter.write_str("开头不是包的标记"),
            Error::Presence => formatter.write_str("在线标记之后的内容不符"),
            Error::Length(total) => write!(formatter, "包头给出的总长 {total} 不成立"),
            Error::HeaderChecksum => formatter.write_str("包头的校验不符"),
            Error::PayloadChecksum => formatter.write_str("载荷的校验不符"),
            Error::TooLarge => formatter.write_str("载荷超出一个包所能容纳的长度"),
            Error::Overflow => formatter.write_str("尚未成包的字节超出上限"),
        }
    }
}

impl core::error::Error for Error {}

/// 包头中除标记、总长与校验之外的四项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// 控制位：[`SYN`]、[`ACK`]、[`EAK`]、[`RST`] 的组合。
    pub control: u8,
    pub sequence: u8,
    pub acknowledgement: u8,
    pub session: u8,
}

/// 使 `bytes` 连同返回值之和为零（模 256）的字节。
pub fn checksum(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0, |sum, byte| sum.wrapping_add(*byte)))
}

/// 向 `out` 追加一个包。`payload` 为空时只有包头。
pub fn encode(header: Header, payload: &[u8], out: &mut BytesMut) -> Result<(), Error> {
    let trailer = usize::from(!payload.is_empty());
    let total = u16::try_from(HEADER + payload.len() + trailer).map_err(|_| Error::TooLarge)?;
    let start = out.len();
    out.reserve(usize::from(total));
    out.put_slice(&MARKER);
    out.put_u16(total);
    out.put_slice(&[
        header.control,
        header.sequence,
        header.acknowledgement,
        header.session,
    ]);
    let sum = checksum(out.get(start..).unwrap_or_default());
    out.put_u8(sum);
    if !payload.is_empty() {
        out.put_slice(payload);
        out.put_u8(checksum(payload));
    }
    Ok(())
}

/// 从字节流中解出的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 对端表示自身在线。
    Presence,
    Packet {
        header: Header,
        /// 没有载荷的包为空。
        payload: BytesMut,
    },
}

/// 把陆续到达的字节解析为各个包。存放的字节有上限；格式不符之后不再解出任何内容。
#[derive(Default)]
pub struct Decoder {
    inbox: Inbox,
    failed: Option<Error>,
}

impl Decoder {
    pub fn new() -> Self {
        Decoder::default()
    }

    /// 送入一段字节。
    pub fn push(&mut self, bytes: BytesMut) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.inbox.len() + bytes.len() > MAX_PENDING {
            return Err(self.fail(Error::Overflow));
        }
        self.inbox.push(bytes);
        Ok(())
    }

    /// 取出下一项。已到达的字节不足一项时返回 `Ok(None)`。
    ///
    /// 字节不符合协议时报告一次错误，已到达的字节随之丢弃，此后也不再接收字节：此后不再给出任何包，
    /// 反复取包的一方因此不会陷入空转。
    pub fn poll(&mut self) -> Result<Option<Event>, Error> {
        self.next().map_err(|error| self.fail(error))
    }

    fn fail(&mut self, error: Error) -> Error {
        self.inbox.clear();
        self.failed = Some(error);
        error
    }

    fn next(&mut self) -> Result<Option<Event>, Error> {
        let Some(start) = self.inbox.peek::<2>() else {
            return Ok(None);
        };
        if start == PRESENCE_START {
            return match self.inbox.take(PRESENCE.len()) {
                None => Ok(None),
                Some(bytes) if *bytes == PRESENCE => Ok(Some(Event::Presence)),
                Some(_) => Err(Error::Presence),
            };
        }
        if start != MARKER {
            return Err(Error::Marker);
        }
        let Some(fixed) = self.inbox.peek::<HEADER>() else {
            return Ok(None);
        };
        let [_, _, high, low, control, sequence, acknowledgement, session, _] = fixed;
        let total = u16::from_be_bytes([high, low]);
        if usize::from(total) < HEADER || usize::from(total) == HEADER + 1 {
            return Err(Error::Length(total));
        }
        if checksum(&fixed) != 0 {
            return Err(Error::HeaderChecksum);
        }
        let Some(mut packet) = self.inbox.take(usize::from(total)) else {
            return Ok(None);
        };
        let mut payload = packet.split_off(HEADER);
        let body = match payload.split_last() {
            None => 0,
            Some((sum, body)) if checksum(body) == *sum => body.len(),
            Some(_) => return Err(Error::PayloadChecksum),
        };
        payload.truncate(body);
        Ok(Some(Event::Packet {
            header: Header {
                control,
                sequence,
                acknowledgement,
                session,
            },
            payload,
        }))
    }
}
