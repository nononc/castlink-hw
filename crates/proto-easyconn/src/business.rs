//! 亿连明文封包：业务包与控制包的编解码。只负责字节，不涉及连接。
//!
//! 各字段均为小端。业务包的包头为十六字节（命令、总长、命令异或总长的校验、一个附带数），
//! 控制包的包头为八字节（命令、正文长、一个附带数，无校验）。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnFraming.swift`、`ChannelReader.swift`
//! 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// 一个包的正文的字节数上限。
pub const MAX_BODY: usize = 4 * 1024 * 1024;

const BUSINESS_HEADER: usize = 16;
const CONTROL_HEADER: usize = 8;

/// 封包的两种格式。同一条连接上只使用一种。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 业务包：包头十六字节，命令占四字节，带有命令异或总长的校验。
    Business,
    /// 控制包：包头八字节，命令占两字节，无校验。
    Control,
}

/// 一个包：命令号、正文，以及包头中的附带数。
///
/// 业务包的附带数是偏移十二处的四个字节；控制包的附带数是偏移四处的四个字节，车机在其中回写手机报告过的一个数，
/// 手机发送时写零。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub command: u32,
    pub body: Bytes,
    pub extra: u32,
}

impl Packet {
    /// 一个只有命令号的包。
    pub fn command(command: u32) -> Self {
        Packet {
            command,
            body: Bytes::new(),
            extra: 0,
        }
    }

    /// 带正文的包。
    pub fn new(command: u32, body: Bytes) -> Self {
        Packet {
            command,
            body,
            extra: 0,
        }
    }
}

/// 正文的长度超出头部长度字段可表示的范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// 向 `out` 追加一个包在线上的字节。
pub fn encode(kind: Kind, packet: &Packet, out: &mut BytesMut) -> Result<(), TooLong> {
    header(kind, packet.command, packet.body.len(), packet.extra, out)?;
    out.put_slice(&packet.body);
    Ok(())
}

/// 向 `out` 追加一个包的包头，正文共 `body` 字节，由调用方接在其后：正文已另成一段时不必再复制一次。
pub fn header(
    kind: Kind,
    command: u32,
    body: usize,
    extra: u32,
    out: &mut BytesMut,
) -> Result<(), TooLong> {
    match kind {
        Kind::Business => {
            if body > MAX_BODY {
                return Err(TooLong);
            }
            let size = u32::try_from(body + BUSINESS_HEADER).map_err(|_| TooLong)?;
            out.put_u32_le(command);
            out.put_u32_le(size);
            out.put_u32_le(command ^ size);
            out.put_u32_le(extra);
        }
        Kind::Control => {
            let size = u16::try_from(body).map_err(|_| TooLong)?;
            out.put_u16_le(low16(command));
            out.put_u16_le(size);
            out.put_u32_le(extra);
        }
    }
    Ok(())
}

fn low16(value: u32) -> u16 {
    (value & 0xFFFF) as u16
}

/// 一个包无法读取的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 业务包头的校验不符。
    Checksum,
    /// 业务包的总长超出 [`MAX_BODY`]。
    TooLarge,
}

/// 累积一条连接上到达的字节，并逐个取出包。
pub struct Decoder {
    kind: Kind,
    buffer: BytesMut,
}

impl Decoder {
    pub fn new(kind: Kind) -> Self {
        Decoder {
            kind,
            buffer: BytesMut::new(),
        }
    }

    /// 到达一段字节。
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// 尚未取走的字节数。
    pub fn pending(&self) -> usize {
        self.buffer.len()
    }

    /// 已到齐的下一个包。不足一个时为 `Ok(None)`；头部损坏时为 `Err`，已到达的字节随之丢弃：
    /// 流已经失去同步，其后的字节没有意义。此后不再给出任何包，反复取包的一方因此不会陷入空转。
    pub fn poll(&mut self) -> Result<Option<Packet>, Error> {
        let polled = match self.kind {
            Kind::Business => self.poll_business(),
            Kind::Control => self.poll_control(),
        };
        if polled.is_err() {
            self.buffer.clear();
        }
        polled
    }

    fn poll_business(&mut self) -> Result<Option<Packet>, Error> {
        let Some(&[c0, c1, c2, c3, s0, s1, s2, s3, k0, k1, k2, k3, e0, e1, e2, e3]) =
            self.buffer.first_chunk::<BUSINESS_HEADER>()
        else {
            return Ok(None);
        };
        let command = u32::from_le_bytes([c0, c1, c2, c3]);
        let size = u32::from_le_bytes([s0, s1, s2, s3]);
        let checksum = u32::from_le_bytes([k0, k1, k2, k3]);
        let extra = u32::from_le_bytes([e0, e1, e2, e3]);
        let header = u32::try_from(BUSINESS_HEADER).unwrap_or(u32::MAX);
        let ceiling = u32::try_from(MAX_BODY)
            .unwrap_or(u32::MAX)
            .saturating_add(header);
        if size < header || size > ceiling {
            return Err(Error::TooLarge);
        }
        if checksum != command ^ size {
            return Err(Error::Checksum);
        }
        let total = usize::try_from(size).unwrap_or(usize::MAX);
        if self.buffer.len() < total {
            return Ok(None);
        }
        let mut packet = self.buffer.split_to(total);
        packet.advance(BUSINESS_HEADER);
        Ok(Some(Packet {
            command,
            body: packet.freeze(),
            extra,
        }))
    }

    fn poll_control(&mut self) -> Result<Option<Packet>, Error> {
        let Some(&[c0, c1, s0, s1, e0, e1, e2, e3]) = self.buffer.first_chunk::<CONTROL_HEADER>()
        else {
            return Ok(None);
        };
        let command = u32::from(u16::from_le_bytes([c0, c1]));
        let size = usize::from(u16::from_le_bytes([s0, s1]));
        let extra = u32::from_le_bytes([e0, e1, e2, e3]);
        let total = CONTROL_HEADER + size;
        if self.buffer.len() < total {
            return Ok(None);
        }
        let mut packet = self.buffer.split_to(total);
        packet.advance(CONTROL_HEADER);
        Ok(Some(Packet {
            command,
            body: packet.freeze(),
            extra,
        }))
    }
}

/// 视频拉帧的应答在线上的格式：四字节小端长度，其后是相应长度的帧体。长度为零表示本次没有帧。
pub mod pull {
    use super::{Buf, BufMut, Bytes, BytesMut, MAX_BODY};

    /// 向 `out` 追加一帧的字节。
    pub fn encode(frame: &[u8], out: &mut BytesMut) {
        out.put_u32_le(u32::try_from(frame.len()).unwrap_or(u32::MAX));
        out.put_slice(frame);
    }

    /// 帧长超出 [`MAX_BODY`]。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TooLarge;

    /// 累积一条连接上到达的字节，并逐帧取出。
    #[derive(Default)]
    pub struct Decoder {
        buffer: BytesMut,
    }

    impl Decoder {
        pub fn new() -> Self {
            Decoder::default()
        }

        pub fn push(&mut self, bytes: &[u8]) {
            self.buffer.extend_from_slice(bytes);
        }

        pub fn pending(&self) -> usize {
            self.buffer.len()
        }

        /// 已到齐的下一帧（可能为空）。不足一帧时为 `Ok(None)`；长度超限时为 `Err`，
        /// 已到达的字节随之丢弃，此后不再给出任何帧。
        pub fn poll(&mut self) -> Result<Option<Bytes>, TooLarge> {
            let Some(&[l0, l1, l2, l3]) = self.buffer.first_chunk::<4>() else {
                return Ok(None);
            };
            let length =
                usize::try_from(u32::from_le_bytes([l0, l1, l2, l3])).unwrap_or(usize::MAX);
            if length > MAX_BODY {
                self.buffer.clear();
                return Err(TooLarge);
            }
            let total = 4 + length;
            if self.buffer.len() < total {
                return Ok(None);
            }
            let mut frame = self.buffer.split_to(total);
            frame.advance(4);
            Ok(Some(frame.freeze()))
        }
    }
}
