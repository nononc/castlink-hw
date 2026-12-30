//! 各条加密的流共用的两项功能：由共享值派生密钥，按计数加解密。

use alloc::format;
use alloc::vec::Vec;

use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use hkdf::Hkdf;
use sha2::Sha512;
use zeroize::Zeroize;

/// 校验值的字节数。
pub(crate) const TAG: usize = 16;

/// 数据流两个方向的密钥各自的用途。
pub(crate) const FROM_PHONE: &[u8] = b"DataStream-Output-Encryption-Key";
pub(crate) const TO_PHONE: &[u8] = b"DataStream-Input-Encryption-Key";

/// 一把 32 字节的密钥，使用完毕后清零。
pub(crate) struct Key([u8; 32]);

impl Key {
    /// 由共享值、盐与用途派生：HKDF-SHA512，取 32 字节。
    pub(crate) fn derive(shared: &[u8], salt: &[u8], info: &[u8]) -> Self {
        let mut key = [0; 32];
        // 输出 32 字节，在 HKDF-SHA512 的上限（255 × 64 字节）之内，展开不会失败。
        let expanded = Hkdf::<Sha512>::new(Some(salt), shared).expand(info, &mut key);
        debug_assert!(expanded.is_ok());
        Key(key)
    }

    pub(crate) fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&self.0.into())
    }

    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 由共享值与一条数据流的连接编号派生该流一个方向上的密钥：盐是 `DataStream-Salt` 后接编号的十进制表示。
    pub(crate) fn of_stream(shared: &[u8], connection: u64, direction: &[u8]) -> Self {
        let salt = format!("DataStream-Salt{connection}");
        Key::derive(shared, salt.as_bytes(), direction)
    }

    /// 加密一段内容，校验值接在密文之后。随机数是 4 个零字节后接 `tail`，同一把密钥下每个 `tail` 只使用一次；
    /// `associated` 不加密，但计入校验值。
    pub(crate) fn seal(
        &self,
        tail: &[u8; 8],
        associated: &[u8],
        mut plain: Vec<u8>,
    ) -> Option<Vec<u8>> {
        let tag = self
            .cipher()
            .encrypt_inout_detached(
                &nonce(*tail).into(),
                associated,
                plain.as_mut_slice().into(),
            )
            .ok()?;
        plain.extend(tag);
        Some(plain)
    }

    /// 解密 [`seal`](Key::seal) 加密的内容。长度不足以容纳校验值或校验不符时解密失败。
    pub(crate) fn open(&self, tail: &[u8; 8], associated: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let (body, tag) = sealed.split_last_chunk::<TAG>()?;
        let mut plain = body.to_vec();
        self.cipher()
            .decrypt_inout_detached(
                &nonce(*tail).into(),
                associated,
                plain.as_mut_slice().into(),
                &(*tag).into(),
            )
            .ok()?;
        Some(plain)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// 一次加密或解密未能完成。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// 计数已耗尽：继续使用会导致同一把密钥下同一个随机数被使用第二次。
    Exhausted,
    /// 校验不符：密钥、计数或内容与对端不一致。
    Authentication,
}

/// 一个方向上按计数加解密：ChaCha20-Poly1305，随机数是 4 个零字节后接 8 字节小端的计数。
/// 计数从零开始，每成功一次加一。
pub(crate) struct Counted {
    cipher: ChaCha20Poly1305,
    pub(crate) counter: u64,
}

impl Counted {
    pub(crate) fn new(key: &Key) -> Self {
        Counted {
            cipher: key.cipher(),
            counter: 0,
        }
    }

    /// 原地加密 `body`，给出校验值。`associated` 不加密，但计入校验值。
    ///
    /// 该算法单次至多处理约 256 GiB，各处的记录都远小于此；超出时同样归为计数耗尽。
    pub(crate) fn seal(
        &mut self,
        associated: &[u8],
        body: &mut [u8],
    ) -> Result<[u8; TAG], Failure> {
        let next = self.counter.checked_add(1).ok_or(Failure::Exhausted)?;
        let tag = self
            .cipher
            .encrypt_inout_detached(
                &nonce(self.counter.to_le_bytes()).into(),
                associated,
                body.into(),
            )
            .map_err(|_| Failure::Exhausted)?;
        self.counter = next;
        Ok(tag.into())
    }

    /// 原地解密 `body` 并核对校验值。校验值不是 [`TAG`] 字节时同样视为校验不符。
    pub(crate) fn open(
        &mut self,
        associated: &[u8],
        body: &mut [u8],
        tag: &[u8],
    ) -> Result<(), Failure> {
        let next = self.counter.checked_add(1).ok_or(Failure::Exhausted)?;
        let tag = <[u8; TAG]>::try_from(tag).map_err(|_| Failure::Authentication)?;
        self.cipher
            .decrypt_inout_detached(
                &nonce(self.counter.to_le_bytes()).into(),
                associated,
                body.into(),
                &tag.into(),
            )
            .map_err(|_| Failure::Authentication)?;
        self.counter = next;
        Ok(())
    }
}

/// 随机数：4 个零字节后接这 8 个字节。
pub(crate) fn nonce(tail: [u8; 8]) -> [u8; 12] {
    let [t0, t1, t2, t3, t4, t5, t6, t7] = tail;
    [0, 0, 0, 0, t0, t1, t2, t3, t4, t5, t6, t7]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nonce_is_four_zero_bytes_followed_by_the_counter_in_little_endian() {
        assert_eq!(nonce(0u64.to_le_bytes()), [0; 12]);
        assert_eq!(
            nonce(0x0102_0304_0506_0708u64.to_le_bytes()),
            [0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1]
        );
    }

    #[test]
    fn a_labelled_box_opens_only_under_its_own_key_and_label_and_unaltered() {
        let key = Key::derive(b"shared", b"salt", b"info");
        let sealed = key
            .seal(b"PV-Msg02", b"with", b"inside".to_vec())
            .expect("加密");
        assert_eq!(sealed.len(), 6 + TAG);

        assert_eq!(
            key.open(b"PV-Msg02", b"with", &sealed),
            Some(b"inside".to_vec())
        );
        assert_eq!(key.open(b"PV-Msg03", b"with", &sealed), None);
        assert_eq!(key.open(b"PV-Msg02", b"", &sealed), None);
        let other = Key::derive(b"shared", b"salt", b"other");
        assert_eq!(other.open(b"PV-Msg02", b"with", &sealed), None);
        for at in [0, 5, 6, sealed.len() - 1] {
            let mut altered = sealed.clone();
            altered[at] ^= 1;
            assert_eq!(
                key.open(b"PV-Msg02", b"with", &altered),
                None,
                "第 {at} 个字节"
            );
        }
        assert_eq!(key.open(b"PV-Msg02", b"with", &sealed[..TAG - 1]), None);

        let empty = key.seal(b"PV-Msg02", b"", Vec::new()).expect("加密");
        assert_eq!(empty.len(), TAG);
        assert_eq!(key.open(b"PV-Msg02", b"", &empty), Some(Vec::new()));
    }

    #[test]
    fn a_counter_that_has_run_out_is_not_used_again_in_either_direction() {
        let key = Key::derive(b"shared", b"salt", b"info");
        let mut sealing = Counted::new(&key);
        sealing.counter = u64::MAX - 1;
        let mut body = *b"last";
        let tag = sealing.seal(b"", &mut body).expect("最后一个计数");
        assert_eq!(sealing.seal(b"", &mut [0]), Err(Failure::Exhausted));

        let mut opening = Counted::new(&key);
        opening.counter = u64::MAX - 1;
        assert_eq!(opening.open(b"", &mut body, &tag), Ok(()));
        assert_eq!(&body, b"last");
        assert_eq!(opening.open(b"", &mut [0], &tag), Err(Failure::Exhausted));
    }

    #[test]
    fn a_failed_opening_does_not_use_up_a_count() {
        let key = Key::derive(b"shared", b"salt", b"info");
        let mut sealing = Counted::new(&key);
        let mut body = *b"first";
        let tag = sealing.seal(b"", &mut body).expect("加密");

        let mut opening = Counted::new(&key);
        let mut damaged = body;
        damaged[0] ^= 1;
        assert_eq!(
            opening.open(b"", &mut damaged, &tag),
            Err(Failure::Authentication)
        );
        for wrong_length in [&tag[..TAG - 1], &[tag.as_slice(), &[0]].concat()] {
            assert_eq!(
                opening.open(b"", &mut body.clone(), wrong_length),
                Err(Failure::Authentication)
            );
        }
        assert_eq!(opening.open(b"", &mut body, &tag), Ok(()));
        assert_eq!(&body, b"first");
    }
}
