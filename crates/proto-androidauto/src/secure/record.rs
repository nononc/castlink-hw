//! 握手完成之后的记录：每一帧的正文各是一条记录，在调用方的内存中原地加密、原地解密。
//!
//! 一条记录由 5 字节的记录头、密文与 16 字节的标签组成；采用 AES-GCM 时，密文之前另有 8 字节，是随机数中
//! 逐条写明的部分。记录头是内容的种类（1 字节）、版本（2 字节）与其后的长度（2 字节，高字节在前）。
//! 每个方向各有一个自零起逐条递增的序号，不在线上传送：它与记录头中的种类、版本以及明文的长度一同参与认证。
//!
//! 握手完成之后密钥不再更换，两个方向的密钥、随机数的底数与下一条记录的序号取自握手（见 [`Keys`]）。
//! 加密与解密均不分配内存，不复制明文。
//!
//! 只有承载内容的记录：握手完成之后对端送来其他种类的记录时，予以拒绝。

use core::ops::Range;

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use chacha20poly1305::ChaCha20Poly1305;
use rustls::{ConnectionTrafficSecrets, ExtractedSecrets};

use super::Suite;

/// 记录头的长度。
pub const HEAD: usize = 5;
/// 标签的长度。
pub const TAG: usize = 16;
/// AES-GCM 的随机数中在每条记录之内写明的部分的长度。
const EXPLICIT: usize = 8;
/// 一条记录比它的明文至多长出的字节数。
pub const MOST_OVERHEAD: usize = HEAD + EXPLICIT + TAG;

/// 记录的种类：承载内容。
const CONTENT: u8 = 23;
/// 记录头中的版本：TLS 1.2。
const VERSION: [u8; 2] = [3, 3];

/// 握手商定的加密方式及其密钥。
enum Cipher {
    Aes128(Aes128Gcm),
    Aes256(Aes256Gcm),
    ChaCha(ChaCha20Poly1305),
}

/// 一个方向上的密钥、随机数的底数与下一条记录的序号。
struct Direction {
    cipher: Cipher,
    iv: [u8; 12],
    sequence: u64,
}

impl Direction {
    fn new((sequence, secrets): (u64, ConnectionTrafficSecrets)) -> Option<Direction> {
        let (cipher, iv) = match secrets {
            ConnectionTrafficSecrets::Aes128Gcm { key, iv } => (
                Cipher::Aes128(Aes128Gcm::new_from_slice(key.as_ref()).ok()?),
                iv,
            ),
            ConnectionTrafficSecrets::Aes256Gcm { key, iv } => (
                Cipher::Aes256(Aes256Gcm::new_from_slice(key.as_ref()).ok()?),
                iv,
            ),
            ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv } => (
                Cipher::ChaCha(ChaCha20Poly1305::new_from_slice(key.as_ref()).ok()?),
                iv,
            ),
            _ => return None,
        };
        Some(Direction {
            cipher,
            iv: iv.as_ref().try_into().ok()?,
            sequence,
        })
    }

    fn suite(&self) -> Suite {
        match self.cipher {
            Cipher::Aes128(_) => Suite::Aes128Gcm,
            Cipher::Aes256(_) => Suite::Aes256Gcm,
            Cipher::ChaCha(_) => Suite::ChaCha20Poly1305,
        }
    }

    /// 随机数中在每条记录之内写明的部分的长度。
    fn explicit(&self) -> usize {
        match self.cipher {
            Cipher::Aes128(_) | Cipher::Aes256(_) => EXPLICIT,
            Cipher::ChaCha(_) => 0,
        }
    }

    /// 随机数的底数的后 8 字节与序号逐位异或所得的随机数。
    fn mixed(&self) -> [u8; 12] {
        let mut nonce = self.iv;
        let [.., a, b, c, d, e, f, g, h] = &mut nonce;
        for (byte, part) in [a, b, c, d, e, f, g, h]
            .into_iter()
            .zip(self.sequence.to_be_bytes())
        {
            *byte ^= part;
        }
        nonce
    }

    /// 参与认证的数据：序号、种类、版本与明文的长度。
    fn associated(&self, length: u16) -> [u8; 13] {
        let [a, b, c, d, e, f, g, h] = self.sequence.to_be_bytes();
        let [high, low] = length.to_be_bytes();
        let [major, minor] = VERSION;
        [a, b, c, d, e, f, g, h, CONTENT, major, minor, high, low]
    }

    fn seal(&self, nonce: &[u8; 12], associated: &[u8], body: &mut [u8]) -> Option<[u8; TAG]> {
        let tag = match &self.cipher {
            Cipher::Aes128(cipher) => {
                cipher.encrypt_inout_detached(&(*nonce).into(), associated, body.into())
            }
            Cipher::Aes256(cipher) => {
                cipher.encrypt_inout_detached(&(*nonce).into(), associated, body.into())
            }
            Cipher::ChaCha(cipher) => {
                cipher.encrypt_inout_detached(&(*nonce).into(), associated, body.into())
            }
        };
        tag.ok().map(Into::into)
    }

    fn open(&self, nonce: &[u8; 12], associated: &[u8], body: &mut [u8], tag: [u8; TAG]) -> bool {
        let opened = match &self.cipher {
            Cipher::Aes128(cipher) => cipher.decrypt_inout_detached(
                &(*nonce).into(),
                associated,
                body.into(),
                &tag.into(),
            ),
            Cipher::Aes256(cipher) => cipher.decrypt_inout_detached(
                &(*nonce).into(),
                associated,
                body.into(),
                &tag.into(),
            ),
            Cipher::ChaCha(cipher) => cipher.decrypt_inout_detached(
                &(*nonce).into(),
                associated,
                body.into(),
                &tag.into(),
            ),
        };
        opened.is_ok()
    }
}

/// 握手商定的两个方向的密钥。
pub struct Keys {
    pub sealing: Sealing,
    pub opening: Opening,
}

impl Keys {
    /// 取自握手的密钥。加密方式不是此处实现的几种之一时没有。
    pub(crate) fn new(secrets: ExtractedSecrets) -> Option<Keys> {
        Some(Keys {
            sealing: Sealing(Direction::new(secrets.tx)?),
            opening: Opening(Direction::new(secrets.rx)?),
        })
    }

    /// 握手商定的加密方式。
    pub fn suite(&self) -> Suite {
        self.sealing.0.suite()
    }
}

/// 记录无法加密：明文过长，或序号已用尽。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsealed;

/// 记录无法解密：不是一条承载内容的记录，长度与记录头不符，或认证没有通过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejected;

/// 发出的方向：加密。
pub struct Sealing(Direction);

impl Sealing {
    /// 一条记录中明文之前的字节数：调用方在明文之前留出该数目的字节，在其后留出 [`TAG`] 字节。
    pub fn before(&self) -> usize {
        HEAD + self.0.explicit()
    }

    /// 原地加密一条记录。`record` 是整条记录所占的内存：明文已位于 [`before`](Sealing::before) 处，
    /// 其后恰有 [`TAG`] 字节。其余各处由此填写。失败时 `record` 的内容不定。
    pub fn seal(&mut self, record: &mut [u8]) -> Result<(), Unsealed> {
        let before = self.before();
        let length = record.len().checked_sub(before + TAG).ok_or(Unsealed)?;
        let plain = u16::try_from(length).map_err(|_| Unsealed)?;
        let after = u16::try_from(record.len() - HEAD).map_err(|_| Unsealed)?;
        let next = self.0.sequence.checked_add(1).ok_or(Unsealed)?;
        let nonce = self.0.mixed();
        let associated = self.0.associated(plain);
        let (head, rest) = record.split_at_mut(HEAD);
        let (explicit, rest) = rest.split_at_mut(before - HEAD);
        let (body, tag) = rest.split_at_mut(length);
        let [high, low] = after.to_be_bytes();
        let [major, minor] = VERSION;
        head.copy_from_slice(&[CONTENT, major, minor, high, low]);
        let [_, _, _, _, written @ ..] = nonce;
        for (slot, byte) in explicit.iter_mut().zip(written) {
            *slot = byte;
        }
        let computed = self.0.seal(&nonce, &associated, body).ok_or(Unsealed)?;
        tag.copy_from_slice(&computed);
        self.0.sequence = next;
        Ok(())
    }
}

/// 收到的方向：解密。
pub struct Opening(Direction);

impl Opening {
    /// 原地解密一条记录，返回明文在 `record` 中的范围。失败时序号不变，`record` 的内容不定。
    pub fn open(&mut self, record: &mut [u8]) -> Result<Range<usize>, Rejected> {
        let before = HEAD + self.0.explicit();
        let length = record.len().checked_sub(before + TAG).ok_or(Rejected)?;
        let plain = u16::try_from(length).map_err(|_| Rejected)?;
        let (head, rest) = record.split_at_mut(HEAD);
        let (explicit, rest) = rest.split_at_mut(before - HEAD);
        let (body, tag) = rest.split_at_mut(length);
        let [kind, _, _, high, low] = *head.first_chunk().ok_or(Rejected)?;
        let after = usize::from(u16::from_be_bytes([high, low]));
        if kind != CONTENT || after != before - HEAD + length + TAG {
            return Err(Rejected);
        }
        // 采用 AES-GCM 时，随机数的后 8 字节取自记录；否则由序号得出。
        let mut nonce = self.0.mixed();
        if let Ok(written) = <[u8; EXPLICIT]>::try_from(&*explicit) {
            let [.., a, b, c, d, e, f, g, h] = &mut nonce;
            for (slot, byte) in [a, b, c, d, e, f, g, h].into_iter().zip(written) {
                *slot = byte;
            }
        }
        let associated = self.0.associated(plain);
        let tag = <[u8; TAG]>::try_from(&*tag).map_err(|_| Rejected)?;
        if !self.0.open(&nonce, &associated, body, tag) {
            return Err(Rejected);
        }
        self.0.sequence = self.0.sequence.checked_add(1).ok_or(Rejected)?;
        Ok(before..before + length)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use rustls::crypto::cipher::{AeadKey, Iv};

    use super::*;

    /// 两个方向均自序号 `sequence` 起的密钥：它加密的记录，同样得出的另一份可以解开。
    pub(crate) fn at(sequence: u64) -> Keys {
        let secrets = || {
            let (key, iv) = (AeadKey::from([7; 32]), Iv::from([9; 12]));
            (
                sequence,
                ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv },
            )
        };
        let (tx, rx) = (secrets(), secrets());
        Keys::new(ExtractedSecrets { tx, rx }).expect("是此处实现的加密方式之一")
    }

    fn room(keys: &Keys, plain: &[u8]) -> Vec<u8> {
        let mut record = vec![0; keys.sealing.before()];
        record.extend_from_slice(plain);
        record.extend_from_slice(&[0; TAG]);
        record
    }

    #[test]
    fn the_sequence_numbers_run_out_rather_than_repeat() {
        let (mut car, mut phone) = (at(u64::MAX - 1), at(u64::MAX - 1));
        // 倒数第二个序号仍可使用。
        let mut record = room(&car, b"last");
        assert_eq!(car.sealing.seal(&mut record), Ok(()));
        let range = phone.opening.open(&mut record).expect("可以解开");
        assert_eq!(record.get(range), Some(&b"last"[..]));
        // 此后无法加密，再试同样如此。
        for _ in 0..2 {
            assert_eq!(car.sealing.seal(&mut room(&car, b"more")), Err(Unsealed));
        }

        // 带有最后一个序号的记录由各个部分逐一写出：认证可以通过，记录却不被接受，序号无从再递增。
        let last = at(u64::MAX);
        let mut body = b"over".to_vec();
        let (nonce, associated) = (last.sealing.0.mixed(), last.sealing.0.associated(4));
        let tag = last.sealing.0.seal(&nonce, &associated, &mut body);
        let tag = tag.expect("可以加密");
        let [major, minor] = VERSION;
        let mut record = vec![CONTENT, major, minor, 0, 4 + 16];
        record.extend_from_slice(&body);
        record.extend_from_slice(&tag);
        assert!(last.opening.0.open(&nonce, &associated, &mut body, tag));
        assert_eq!(body, b"over");
        assert_eq!(phone.opening.open(&mut record), Err(Rejected));
    }
}
