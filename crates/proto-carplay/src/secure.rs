//! 配对之后的加密通道。控制连接自验证通过之后、事件连接自建立之时起，其上的字节均按此方式加密。
//!
//! 一帧由 2 字节小端的长度、密文、16 字节的校验值组成；长度是密文的字节数，同时用作附加认证数据。
//! 加密算法为 ChaCha20-Poly1305，随机数是 4 个零字节后接 8 字节小端的计数。两个方向各有独立的密钥与计数，
//! 计数从零开始，每帧加一。帧只是加密的单位，不是报文的边界：各帧解密所得的字节首尾相接，构成字节流。
//!
//! 密钥由配对得到的共享值派生（HKDF-SHA512，取 32 字节）：
//!
//! | 通道 | 盐 | 手机发给配件 | 配件发给手机 |
//! | --- | --- | --- | --- |
//! | 控制 | `Control-Salt` | `Control-Write-Encryption-Key` | `Control-Read-Encryption-Key` |
//! | 事件 | `Events-Salt` | `Events-Read-Encryption-Key` | `Events-Write-Encryption-Key` |
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayCrypto/HAPSecureSession.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use box_types::Inbox;
use bytes::{Bytes, BytesMut};

use crate::crypt::{Counted, Failure, Key, TAG};

/// 发送一侧每帧容纳的字节数上限。
pub const CHUNK: usize = 16384;

const LENGTH: usize = 2;

/// 加密的通道有两条，密钥各不相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Control,
    Events,
}

impl Channel {
    /// 盐，以及手机发给配件的方向、配件发给手机的方向各自的用途。
    fn labels(self) -> (&'static [u8], &'static [u8], &'static [u8]) {
        match self {
            Channel::Control => (
                b"Control-Salt",
                b"Control-Write-Encryption-Key",
                b"Control-Read-Encryption-Key",
            ),
            Channel::Events => (
                b"Events-Salt",
                b"Events-Read-Encryption-Key",
                b"Events-Write-Encryption-Key",
            ),
        }
    }
}

/// 配件一端：向手机发送所用的一侧，以及接收手机数据所用的一侧。
pub fn accessory(shared: &[u8], channel: Channel) -> (Sealer, Opener) {
    let (salt, to_accessory, to_phone) = channel.labels();
    (
        Sealer::new(&Key::derive(shared, salt, to_phone)),
        Opener::new(&Key::derive(shared, salt, to_accessory)),
    )
}

/// 手机一端：向配件发送所用的一侧，以及接收配件数据所用的一侧。供仿真与用例使用。
pub fn phone(shared: &[u8], channel: Channel) -> (Sealer, Opener) {
    let (salt, to_accessory, to_phone) = channel.labels();
    (
        Sealer::new(&Key::derive(shared, salt, to_accessory)),
        Opener::new(&Key::derive(shared, salt, to_phone)),
    )
}

/// 通道出错的原因。出错之后该方向不再可用：计数一旦错位便无法恢复。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 校验不符：密钥、计数或内容与对端不一致。
    Authentication,
    /// 帧数超出计数的范围。
    CounterExhausted,
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Exhausted => Error::CounterExhausted,
            Failure::Authentication => Error::Authentication,
        }
    }
}

/// 发送一侧：把字节加密为帧。
pub struct Sealer {
    frames: Counted,
}

impl Sealer {
    fn new(key: &Key) -> Self {
        Sealer {
            frames: Counted::new(key),
        }
    }

    /// 把一段字节加密为帧，追加到 `out`，每 [`CHUNK`] 字节一帧。失败时 `out` 不变。
    pub fn seal(&mut self, plain: &[u8], out: &mut BytesMut) -> Result<(), Error> {
        let start = out.len();
        for chunk in plain.chunks(CHUNK) {
            let length = u16::try_from(chunk.len()).unwrap_or(u16::MAX).to_le_bytes();
            out.extend_from_slice(&length);
            let body = out.len();
            out.extend_from_slice(chunk);
            match self
                .frames
                .seal(&length, out.get_mut(body..).unwrap_or_default())
            {
                Ok(tag) => out.extend_from_slice(&tag),
                Err(failure) => {
                    out.truncate(start);
                    return Err(failure.into());
                }
            }
        }
        Ok(())
    }
}

/// 接收一侧：把收到的字节解密为原来的字节。
///
/// 每送入一段字节（[`push`](Opener::push)），就反复调用 [`poll`](Opener::poll) 直到它返回 `Ok(None)`。
pub struct Opener {
    frames: Counted,
    /// 已收到、尚不足完整一帧的字节。
    inbox: Inbox,
    failed: bool,
}

impl Opener {
    fn new(key: &Key) -> Self {
        Opener {
            frames: Counted::new(key),
            inbox: Inbox::new(),
            failed: false,
        }
    }

    /// 送入一段收到的字节。
    pub fn push(&mut self, bytes: BytesMut) {
        if !self.failed {
            self.inbox.push(bytes);
        }
    }

    /// 已送入、尚不足完整一帧的字节数。
    pub fn buffered(&self) -> usize {
        self.inbox.len()
    }

    /// 取出下一帧中的字节。已送入的字节不足完整一帧时返回 `Ok(None)`。
    ///
    /// 出错时报告一次，已送入的字节随之丢弃，此后也不再接收字节：此后不再给出任何内容。
    pub fn poll(&mut self) -> Result<Option<Bytes>, Error> {
        let plain = self.advance();
        if plain.is_err() {
            self.failed = true;
            self.inbox.clear();
        }
        plain
    }

    fn advance(&mut self) -> Result<Option<Bytes>, Error> {
        let Some(length) = self.inbox.peek::<LENGTH>() else {
            return Ok(None);
        };
        let body = usize::from(u16::from_le_bytes(length));
        let Some(mut frame) = self.inbox.take(LENGTH + body + TAG) else {
            return Ok(None);
        };
        let mut plain = frame.split_off(LENGTH);
        let tag = plain.split_off(body);
        self.frames.open(&frame, &mut plain, &tag)?;
        Ok(Some(plain.freeze()))
    }
}

#[cfg(test)]
impl Sealer {
    /// 把计数置为上限：此后无法再加密任何一帧。
    pub(crate) fn exhaust(&mut self) {
        self.frames.counter = u64::MAX;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_direction_whose_counter_has_run_out_is_refused_and_nothing_is_written() {
        let (mut sealer, _) = phone(b"shared", Channel::Control);
        sealer.frames.counter = u64::MAX - 2;
        let mut wire = BytesMut::new();
        assert_eq!(sealer.seal(b"last", &mut wire), Ok(()));
        let one_frame = wire.clone();
        let two_frames = [0; CHUNK + 1];
        assert_eq!(
            sealer.seal(&two_frames, &mut wire),
            Err(Error::CounterExhausted)
        );
        assert_eq!(wire, one_frame);

        let (_, mut opener) = accessory(b"shared", Channel::Control);
        opener.frames.counter = u64::MAX - 2;
        opener.push(wire.clone());
        assert_eq!(opener.poll(), Ok(Some(Bytes::from_static(b"last"))));

        let (_, mut exhausted) = accessory(b"shared", Channel::Control);
        exhausted.frames.counter = u64::MAX;
        exhausted.push(wire);
        assert_eq!(exhausted.poll(), Err(Error::CounterExhausted));
        assert_eq!(exhausted.poll(), Ok(None));
    }
}
