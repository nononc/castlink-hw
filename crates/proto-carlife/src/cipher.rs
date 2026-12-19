//! 内容加密：AES-128，各块独立加密，末尾按 PKCS#7 填充。
//!
//! 车机要求加密时，密钥交换（见 [`crate::key`]）完成之后，每条通道上长度不为零的正文整体加密：
//! 包头为明文，其中的长度是密文的长度。长度为零的正文不加密。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeContentCipher.swift` 写成；加密所及的范围另参照
//! Apollo-DuerOS 中车机一侧的实现。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Block};
use bytes::{BufMut, BytesMut};

/// 一块的字节数。
pub const BLOCK: usize = 16;

/// 密钥的字节数。
pub const KEY: usize = 16;

/// 密文无法还原为明文：长度不是整块，或末尾的填充不符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corrupt;

/// 以一把密钥加密与解密正文。
#[derive(Clone)]
pub struct Cipher {
    cipher: Aes128,
}

impl Cipher {
    pub fn new(key: &[u8; KEY]) -> Self {
        Cipher {
            cipher: Aes128::new(&(*key).into()),
        }
    }

    /// `plain` 字节的明文加密之后的字节数：填充至少 1 字节，明文恰为整块时另占一块。
    pub const fn sealed_len(plain: usize) -> usize {
        (plain / BLOCK + 1) * BLOCK
    }

    /// 加密 `plain`，密文追加到 `out` 的末尾。
    pub fn seal(&self, plain: &[u8], out: &mut BytesMut) {
        out.reserve(Cipher::sealed_len(plain.len()));
        let (whole, rest) = plain.as_chunks::<BLOCK>();
        for chunk in whole {
            let mut block = Block::from(*chunk);
            self.cipher.encrypt_block(&mut block);
            out.put_slice(&block);
        }
        // 填充的每个字节的取值是填充的字节数，在 1 与一块的字节数之间。
        let padding = u8::try_from(BLOCK - rest.len()).unwrap_or(u8::MAX);
        let mut block = Block::from([padding; BLOCK]);
        for (slot, byte) in block.iter_mut().zip(rest) {
            *slot = *byte;
        }
        self.cipher.encrypt_block(&mut block);
        out.put_slice(&block);
    }

    /// 原地解密 `sealed`，并除去末尾的填充。失败时 `sealed` 的内容不再有意义。
    pub fn open(&self, sealed: &mut BytesMut) -> Result<(), Corrupt> {
        // 空的密文同样不被接受：其中没有填充。
        if !sealed.len().is_multiple_of(BLOCK) {
            return Err(Corrupt);
        }
        for chunk in sealed.as_chunks_mut::<BLOCK>().0 {
            let mut block = Block::from(*chunk);
            self.cipher.decrypt_block(&mut block);
            chunk.copy_from_slice(&block);
        }
        let padding = usize::from(sealed.last().copied().unwrap_or_default());
        if !(1..=BLOCK).contains(&padding) {
            return Err(Corrupt);
        }
        let plain = sealed.len() - padding;
        let padded = sealed.get(plain..).unwrap_or_default();
        if padded.iter().any(|byte| usize::from(*byte) != padding) {
            return Err(Corrupt);
        }
        sealed.truncate(plain);
        Ok(())
    }
}
