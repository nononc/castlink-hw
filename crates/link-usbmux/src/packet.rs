//! 复用通道上的包。
//!
//! 每个包以包头开始，包头的前两个字段是协议与包的总长（含包头），均为 4 字节大端。
//! 第 1 版的包头只有这两个字段；第 2 版在其后还有 4 字节的标记 `FEEDFACE` 与两个 2 字节的序号。
//! 版本由双方交换版本包（协议 0，第 1 版的包头）商定。协议为 6 的包承载一个不带选项的 TCP 头
//! 与载荷，TCP 头中的窗口以 256 字节为单位，校验和与紧急指针为零。
//!
//! 线上格式参照 usbmuxd 的 `src/device.c` 写成，出处见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use core::fmt;
use core::ops::Range;

use box_types::Pool;
use bytes::{BufMut, Bytes};

/// 第 2 版包头中的标记。
pub const MAGIC: u32 = 0xFEED_FACE;
/// 主机接受的最大的包，含包头。
pub const MAX_PACKET: usize = 65536;
/// TCP 头的长度。
pub const TCP_HEADER: usize = 20;

pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;
pub const ACK: u8 = 0x10;

/// 包头中不带选项的 TCP 头的数据偏移字段：5 个 32 位字。
const DATA_OFFSET: u8 = 0x50;

/// 包不合乎格式的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 包的长度不足包头，或与包头给出的总长不符。
    Length,
    /// 包超过 [`MAX_PACKET`]。
    TooLarge,
    /// 第 2 版的包头中标记不符。
    Magic,
    /// 协议编号无法识别。
    Protocol(u32),
    /// TCP 头带有选项。
    TcpOptions,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Length => formatter.write_str("包的长度与包头不符"),
            Error::TooLarge => formatter.write_str("包超过长度上限"),
            Error::Magic => formatter.write_str("包头中的标记不符"),
            Error::Protocol(number) => write!(formatter, "无法识别的协议编号 {number}"),
            Error::TcpOptions => formatter.write_str("TCP 头带有选项"),
        }
    }
}

impl core::error::Error for Error {}

/// 包头的版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    One,
    Two,
}

impl Version {
    /// 该版本的包头的长度。
    pub fn header(self) -> usize {
        match self {
            Version::One => 8,
            Version::Two => 16,
        }
    }
}

/// 包承载的协议。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Version,
    Control,
    Setup,
    Tcp,
}

impl Protocol {
    fn number(self) -> u32 {
        match self {
            Protocol::Version => 0,
            Protocol::Control => 1,
            Protocol::Setup => 2,
            Protocol::Tcp => 6,
        }
    }

    fn from_number(number: u32) -> Result<Self, Error> {
        match number {
            0 => Ok(Protocol::Version),
            1 => Ok(Protocol::Control),
            2 => Ok(Protocol::Setup),
            6 => Ok(Protocol::Tcp),
            other => Err(Error::Protocol(other)),
        }
    }
}

/// 第 2 版包头中的两个序号。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sequence {
    pub sent: u16,
    pub received: u16,
}

/// 一个包的包头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub protocol: Protocol,
    /// 第 1 版的包头没有序号。
    pub sequence: Option<Sequence>,
}

impl Header {
    fn version(&self) -> Version {
        match self.sequence {
            None => Version::One,
            Some(_) => Version::Two,
        }
    }

    /// 写出包头。`body` 是包头之后的字节数。
    pub fn put(&self, body: usize, out: &mut impl BufMut) -> Result<(), Error> {
        let total = self.version().header().saturating_add(body);
        if total > MAX_PACKET {
            return Err(Error::TooLarge);
        }
        let total = u32::try_from(total).map_err(|_| Error::TooLarge)?;
        out.put_u32(self.protocol.number());
        out.put_u32(total);
        if let Some(sequence) = self.sequence {
            out.put_u32(MAGIC);
            out.put_u16(sequence.sent);
            out.put_u16(sequence.received);
        }
        Ok(())
    }

    /// 读出一个完整的包的包头，返回包头与包头之后的部分在 `packet` 中的范围。
    pub fn parse(packet: &[u8], version: Version) -> Result<(Header, Range<usize>), Error> {
        let (fixed, rest) = packet.split_first_chunk::<8>().ok_or(Error::Length)?;
        let [p0, p1, p2, p3, l0, l1, l2, l3] = *fixed;
        let total =
            usize::try_from(u32::from_be_bytes([l0, l1, l2, l3])).map_err(|_| Error::TooLarge)?;
        if total > MAX_PACKET {
            return Err(Error::TooLarge);
        }
        if total != packet.len() {
            return Err(Error::Length);
        }
        let sequence = match version {
            Version::One => None,
            Version::Two => {
                let (extension, _) = rest.split_first_chunk::<8>().ok_or(Error::Length)?;
                let [m0, m1, m2, m3, s0, s1, r0, r1] = *extension;
                if u32::from_be_bytes([m0, m1, m2, m3]) != MAGIC {
                    return Err(Error::Magic);
                }
                Some(Sequence {
                    sent: u16::from_be_bytes([s0, s1]),
                    received: u16::from_be_bytes([r0, r1]),
                })
            }
        };
        let protocol = Protocol::from_number(u32::from_be_bytes([p0, p1, p2, p3]))?;
        Ok((Header { protocol, sequence }, version.header()..total))
    }
}

/// 尚未读完的包的总长，取自它的前 8 个字节。用于从字节流中切出各个完整的包。
pub fn total_length(front: [u8; 8]) -> Result<usize, Error> {
    let [_, _, _, _, l0, l1, l2, l3] = front;
    let total =
        usize::try_from(u32::from_be_bytes([l0, l1, l2, l3])).map_err(|_| Error::TooLarge)?;
    if total > MAX_PACKET {
        Err(Error::TooLarge)
    } else if total < front.len() {
        Err(Error::Length)
    } else {
        Ok(total)
    }
}

/// 版本包的正文：主版本号与次版本号，其后是 4 个字节的填充。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionBody {
    pub major: u32,
    pub minor: u32,
}

impl VersionBody {
    pub const LENGTH: usize = 12;

    pub fn put(&self, out: &mut impl BufMut) {
        out.put_u32(self.major);
        out.put_u32(self.minor);
        out.put_u32(0);
    }

    pub fn parse(body: &[u8]) -> Result<Self, Error> {
        let fields = body
            .first_chunk::<{ VersionBody::LENGTH }>()
            .ok_or(Error::Length)?;
        let [a0, a1, a2, a3, b0, b1, b2, b3, ..] = *fields;
        Ok(VersionBody {
            major: u32::from_be_bytes([a0, a1, a2, a3]),
            minor: u32::from_be_bytes([b0, b1, b2, b3]),
        })
    }
}

/// 复用通道中的 TCP 头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tcp {
    pub source: u16,
    pub destination: u16,
    pub sequence: u32,
    pub acknowledgement: u32,
    /// [`SYN`]、[`RST`]、[`ACK`] 的组合。
    pub flags: u8,
    /// 接收窗口的字节数。线上以 256 字节为单位，低 8 位不传送，超出 16 位所能表示的按最大值传送。
    pub window: u32,
}

impl Tcp {
    pub fn put(&self, out: &mut impl BufMut) {
        out.put_u16(self.source);
        out.put_u16(self.destination);
        out.put_u32(self.sequence);
        out.put_u32(self.acknowledgement);
        out.put_u8(DATA_OFFSET);
        out.put_u8(self.flags);
        out.put_u16(u16::try_from(self.window >> 8).unwrap_or(u16::MAX));
        out.put_u32(0);
    }

    /// 读出 TCP 头，返回它与载荷在 `body` 中的起点。
    pub fn parse(body: &[u8]) -> Result<(Tcp, usize), Error> {
        let header = body.first_chunk::<TCP_HEADER>().ok_or(Error::Length)?;
        let [s0, s1, d0, d1, q0, q1, q2, q3, a0, a1, a2, a3, offset, flags, w0, w1, ..] = *header;
        if offset != DATA_OFFSET {
            return Err(Error::TcpOptions);
        }
        let tcp = Tcp {
            source: u16::from_be_bytes([s0, s1]),
            destination: u16::from_be_bytes([d0, d1]),
            sequence: u32::from_be_bytes([q0, q1, q2, q3]),
            acknowledgement: u32::from_be_bytes([a0, a1, a2, a3]),
            flags,
            window: u32::from(u16::from_be_bytes([w0, w1])) << 8,
        };
        Ok((tcp, TCP_HEADER))
    }
}

/// 一个 TCP 包在载荷之前的全部字节：复用通道的包头与 TCP 头。载荷共 `payload` 字节，由调用方接在其后发出。
///
/// 这些字节取自 `headers`，载荷本身不经过此处，因此不被复制。
pub fn tcp_headers(
    sequence: Option<Sequence>,
    tcp: &Tcp,
    payload: usize,
    headers: &mut Pool,
) -> Result<Bytes, Error> {
    let header = Header {
        protocol: Protocol::Tcp,
        sequence,
    };
    let length = header.version().header() + TCP_HEADER;
    let buffer = headers.reserve(length);
    header.put(TCP_HEADER.saturating_add(payload), buffer)?;
    tcp.put(buffer);
    Ok(buffer.split().freeze())
}
