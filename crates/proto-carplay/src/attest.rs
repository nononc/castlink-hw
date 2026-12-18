//! 会话内的配件认证：手机在控制连接上要求配件证明它持有经过认证的配件身份（`POST /auth-setup`）。
//!
//! 手机给出版本与它的临时公钥。配件生成临时密钥对，与手机的公钥协商出共享值，请配件身份对两把公钥的摘要签名，
//! 然后答复它的临时公钥、证书与加密过的签名。签名以 AES-128 的计数器模式加密，密钥与初始的计数块各由共享值派生。
//! 证书与签名来自配件身份（见 `box_types::identity`），不在此处产生。
//!
//! 参照 CastLink 的 `Sources/Experimental/CarPlaySameDevice/CarPlayAuthSetupResponder.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Block};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

/// 请求正文的长度：一个字节的版本，其后是手机的临时公钥。
pub const REQUEST: usize = 1 + KEY;
/// 所支持的版本。
pub const VERSION: u8 = 1;
/// 临时公钥、临时私钥与摘要的长度。
pub const KEY: usize = 32;
/// 加密的分组长度，也是密钥的长度。
const BLOCK: usize = 16;

/// 一次认证中由双方的临时密钥得出的内容。
pub struct Exchange {
    /// 配件的临时公钥。
    public: [u8; KEY],
    /// 加密签名所用的密钥。
    key: [u8; BLOCK],
    /// 第一个分组所用的计数块。
    counter: [u8; BLOCK],
    /// 交给配件身份签名的摘要：配件的临时公钥与手机的临时公钥相接之后的 SHA-256。
    challenge: [u8; KEY],
}

/// 由请求的正文与配件本次的临时私钥得出一次认证的内容。
///
/// 正文的长度或版本不符、手机的公钥无法得出有效的共享值（全零）时没有。
pub fn exchange(request: &[u8], secret: [u8; KEY]) -> Option<Exchange> {
    let (&version, phone) = request.split_first()?;
    let phone = <[u8; KEY]>::try_from(phone).ok()?;
    let secret = StaticSecret::from(secret);
    let public = PublicKey::from(&secret).to_bytes();
    let agreed = secret.diffie_hellman(&PublicKey::from(phone));
    let usable = version == VERSION && agreed.was_contributory();
    usable.then(|| {
        let both = Sha256::new().chain_update(public).chain_update(phone);
        Exchange {
            public,
            key: derived(b"AES-KEY", agreed.as_bytes()),
            counter: derived(b"AES-IV", agreed.as_bytes()),
            challenge: both.finalize().into(),
        }
    })
}

/// 由共享值派生的十六个字节：标签与共享值相接之后的 SHA-1 的开头。
fn derived(label: &[u8], shared: &[u8; KEY]) -> [u8; BLOCK] {
    let digest = Sha1::new().chain_update(label).chain_update(shared);
    let mut head = [0; BLOCK];
    for (byte, digit) in head.iter_mut().zip(digest.finalize()) {
        *byte = digit;
    }
    head
}

impl Exchange {
    /// 交给配件身份签名的摘要。
    pub fn challenge(&self) -> [u8; KEY] {
        self.challenge
    }

    /// 应答的正文：配件的临时公钥、证书的长度与证书、密文的长度与加密过的签名。两个长度各四个字节，高位在前。
    pub fn response(&self, certificate: &[u8], signature: &[u8]) -> Vec<u8> {
        let sealed = self.sealed(signature);
        let mut body = Vec::with_capacity(KEY + 4 + certificate.len() + 4 + sealed.len());
        body.extend_from_slice(&self.public);
        for part in [certificate, &sealed] {
            // 证书与签名的长度远小于四个字节所能表示的上限。
            let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
            body.extend_from_slice(&len.to_be_bytes());
            body.extend_from_slice(part);
        }
        body
    }

    /// 以计数器模式加密：每个分组的密钥流是计数块的密文，计数块按高位在前的整数逐组加一。
    fn sealed(&self, plain: &[u8]) -> Vec<u8> {
        let cipher = Aes128::new(&self.key.into());
        let mut counter = u128::from_be_bytes(self.counter);
        let mut sealed = Vec::with_capacity(plain.len());
        for group in plain.chunks(BLOCK) {
            let mut pad = Block::from(counter.to_be_bytes());
            cipher.encrypt_block(&mut pad);
            sealed.extend(group.iter().zip(pad).map(|(byte, pad)| byte ^ pad));
            counter = counter.wrapping_add(1);
        }
        sealed
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let digit = |at: usize| u8::from_str_radix(&text[at..at + 2], 16).expect("十六进制数字");
        (0..text.len()).step_by(2).map(digit).collect()
    }

    /// 配件的临时私钥：0x40 起的三十二个字节。
    fn secret() -> [u8; KEY] {
        core::array::from_fn(|index| 0x40 + u8::try_from(index).expect("不超过一个字节"))
    }

    /// 手机的请求：版本 1 与它的临时公钥。
    const ASKED: &str = "01605a725d2a4adfeeb1a29e17edd621c1b7593ee8cdbc44ac6c4ab6e2f805d23c";

    // 期望的字节取自 CastLink 的 `Tests/CarPlaySameDeviceTests/AuthSetupReferenceBytesTests.swift`：
    // 该处的期望值由独立的脚本按参考实现的写法算出。密钥、证书与签名均为虚构的取值。
    #[test]
    fn the_response_is_the_reference_bytes() {
        let exchange = exchange(&hex(ASKED), secret()).expect("请求合乎格式");
        assert_eq!(
            exchange.challenge().to_vec(),
            hex("6e2b03eda4695650cc08a77c7f1b31a0220b1459f6372dcaef1dc6ddac206ad6")
        );
        let chain = hex("308201020366616b652d636861696e");
        let signature: Vec<u8> = (0..64).collect();
        assert_eq!(
            exchange.response(&chain, &signature),
            hex(concat!(
                "79a631eede1bf9c98f12032cdeadd0e7a079398fc786b88cc846ec89af85a51a",
                "0000000f308201020366616b652d636861696e",
                "00000040",
                "b503e0ab6f37f5f88cdc063c3a78fbcaf80fc3d6e17617a6a52cd05c7ae958aa",
                "2cab93e210bf6b24f9396d2d88d071d63394b4b642c13c373d6b8f9c82c6a2f5",
            ))
        );
    }

    #[test]
    fn a_request_of_another_length_or_version_gives_nothing() {
        let asked = hex(ASKED);
        assert!(exchange(&asked, secret()).is_some());
        assert!(exchange(&asked[..REQUEST - 1], secret()).is_none());
        assert!(exchange(&[asked.clone(), vec![0]].concat(), secret()).is_none());
        assert!(exchange(&[], secret()).is_none());
        for version in [0, 2, 0xFF] {
            let mut other = asked.clone();
            other[0] = version;
            assert!(exchange(&other, secret()).is_none(), "版本 {version}");
        }
    }

    #[test]
    fn a_public_key_that_yields_no_shared_value_gives_nothing() {
        // 全零的公钥与任何私钥协商出的共享值都是全零。
        let mut asked = vec![VERSION];
        asked.extend_from_slice(&[0; KEY]);
        assert!(exchange(&asked, secret()).is_none());
    }

    // 期望的密文由 OpenSSL 的 aes-128-ctr 算出：密钥 00 至 0f，明文 00 至 27。
    #[test]
    fn the_counter_block_is_incremented_as_one_big_endian_number() {
        let plain: Vec<u8> = (0..40).collect();
        let with = |counter: [u8; BLOCK]| Exchange {
            public: [0; KEY],
            key: core::array::from_fn(|index| u8::try_from(index).expect("不超过一个字节")),
            counter,
            challenge: [0; KEY],
        };
        // 最低的一个字节进位到上一个字节。
        let mut carrying = [0; BLOCK];
        carrying[BLOCK - 1] = 0xFF;
        assert_eq!(
            with(carrying).sealed(&plain),
            hex(concat!(
                "39badbeefc2c003a56777a25b2a904370326c72258f6c81ef7a9875fb8552eea",
                "371eb9916cb70828",
            ))
        );
        // 全部为一的计数块加一之后回到全零。
        assert_eq!(
            with([0xFF; BLOCK]).sealed(&plain),
            hex(concat!(
                "3c451d31ca0284246cdea892025db51cd6b02924939a4d9577569b79bdd5c666",
                "536731b6b1e59239",
            ))
        );
        assert_eq!(with(carrying).sealed(&[]), Vec::<u8>::new());
    }

    #[test]
    fn the_response_gives_each_length_before_its_part() {
        let exchange = exchange(&hex(ASKED), secret()).expect("请求合乎格式");
        let body = exchange.response(&[], &[]);
        assert_eq!(body.len(), KEY + 4 + 4);
        assert_eq!(body[KEY..], [0; 8]);

        let certificate = vec![0xAB; 0x0123];
        let body = exchange.response(&certificate, &[7]);
        assert_eq!(body[KEY..KEY + 4], [0, 0, 1, 0x23]);
        assert_eq!(body[KEY + 4..KEY + 4 + 0x0123], certificate[..]);
        assert_eq!(body[KEY + 4 + 0x0123..][..4], [0, 0, 0, 1]);
        assert_eq!(body.len(), KEY + 4 + 0x0123 + 4 + 1);
    }
}
