//! 自行签发的身份：由一粒种子生成一把 RSA 私钥与一张自签的证书，供虚拟对端与用例使用。
//!
//! 证书是第 1 版的 X.509，没有扩展，以 SHA-256 与 RSA 签名：车机与手机两侧实际出示的证书即是这种样式。
//! 相同的种子得出相同的私钥与证书。转接盒对真实的手机出示的证书由配置给出，不在此处生成。
//!
//! 二者可以写成 PEM 的文本（[`Forged::pem`]），联调时由此得到一个可供配置指向的目录。

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use box_entropy::Entropy;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
use rsa::signature::{SignatureEncoding, Signer};
use sha2::Sha256;

use super::drawn::Rng;
use super::{Identity, Unusable};

/// DER 的一个元素：标签、长度与内容。
fn element(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = content.len();
    let mut out = vec![tag];
    match u8::try_from(length) {
        Ok(short) if short < 0x80 => out.push(short),
        _ => {
            let digits = length.to_be_bytes();
            let zeros = digits.iter().take_while(|digit| **digit == 0).count();
            let digits = digits.get(zeros..).unwrap_or_default();
            // 长度的字节数至多为指针的宽度。
            out.push(0x80 | u8::try_from(digits.len()).unwrap_or(0));
            out.extend(digits);
        }
    }
    out.extend(content);
    out
}

/// 若干个元素组成的序列。
fn sequence(parts: &[&[u8]]) -> Vec<u8> {
    element(0x30, &parts.concat())
}

/// 以 SHA-256 与 RSA 签名：算法的标识及其空的参数。
const SIGNATURE: [u8; 15] = [
    0x30, 0x0D, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B, 0x05, 0x00,
];
/// 「组织」一项的标识。
const ORGANIZATION: [u8; 5] = [0x06, 0x03, 0x55, 0x04, 0x0A];
/// 有效期的起止：2014 年 7 月 4 日至 2045 年 4 月 29 日。
const VALIDITY: [&[u8]; 2] = [b"140704000000Z", b"450429000000Z"];

/// 只有「组织」一项的名称。
fn name(organization: &str) -> Vec<u8> {
    let value = element(0x0C, organization.as_bytes());
    let attribute = sequence(&[&ORGANIZATION, &value]);
    sequence(&[&element(0x31, &attribute)])
}

/// 把一种内容的 DER 编码写成 PEM 的文本：首尾各一行说明内容的种类 `label`，其间是 Base64，每行 64 个字符。
fn pem(label: &str, der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::from("-----BEGIN ");
    text.push_str(label);
    text.push_str("-----");
    let mut written = 0_usize;
    for chunk in der.chunks(3) {
        // 三个字节是四组六位；不足三个字节时以零补足，多出的各组写成等号。
        let filled = chunk.iter().chain(&[0, 0]).take(3);
        let bits = filled.fold(0_u32, |bits, byte| bits << 8 | u32::from(*byte));
        for group in 0..4_u32 {
            if written.is_multiple_of(64) {
                text.push('\n');
            }
            written += 1;
            let six = usize::try_from((bits >> (18 - 6 * group)) & 63).unwrap_or(0);
            let letter = ALPHABET.get(six).copied().map_or('=', char::from);
            let present = usize::try_from(group).is_ok_and(|group| group <= chunk.len());
            text.push(if present { letter } else { '=' });
        }
    }
    text.push_str("\n-----END ");
    text.push_str(label);
    text.push_str("-----\n");
    text
}

/// 一份自行签发的身份：证书与私钥，均为 DER 编码。
#[derive(Clone)]
pub struct Forged {
    /// 自签的证书。
    pub certificate: Vec<u8>,
    /// PKCS#8 写法的私钥。
    pub key: Vec<u8>,
}

impl Forged {
    /// 由 `seed` 生成一把 `bits` 位的 RSA 私钥与一张自签的证书，证书的签发者与主体均是 `organization`。
    ///
    /// `bits` 过小、密钥无法生成时没有。
    pub fn new(seed: [u8; 32], bits: usize, organization: &str) -> Option<Forged> {
        let key = rsa::PrivateKey::new(&mut Rng(Entropy::new(seed)), bits).ok()?;
        let public = key.to_public_key().to_public_key_der().ok()?;
        let name = name(organization);
        let [from, until] = VALIDITY.map(|time| element(0x17, time));
        let validity = sequence(&[&from, &until]);
        let serial = element(0x02, &[0x1B]);
        let body = sequence(&[
            &serial,
            &SIGNATURE,
            &name,
            &validity,
            &name,
            public.as_bytes(),
        ]);
        let signature = SigningKey::<Sha256>::new(key.clone())
            .try_sign(&body)
            .ok()?
            .to_vec();
        // 比特串的第一个字节是末尾空余的位数。
        let signature = element(0x03, &[&[0][..], &signature].concat());
        Some(Forged {
            certificate: sequence(&[&body, &SIGNATURE, &signature]),
            key: key.to_pkcs8_der().ok()?.as_bytes().to_vec(),
        })
    }

    /// 握手时出示的身份。
    pub fn identity(&self) -> Result<Identity, Unusable> {
        Identity::new(vec![self.certificate.clone()], &self.key)
    }

    /// 证书与私钥各自的 PEM 写法，证书在前。
    pub fn pem(&self) -> (String, String) {
        let certificate = pem("CERTIFICATE", &self.certificate);
        (certificate, pem("PRIVATE KEY", &self.key))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;

    use super::*;

    #[test]
    fn the_length_of_an_element_takes_one_byte_up_to_127_and_more_beyond() {
        assert_eq!(element(0x04, &[]), [0x04, 0]);
        assert_eq!(element(0x04, &[9; 127])[..3], [0x04, 0x7F, 9]);
        assert_eq!(element(0x04, &[9; 128])[..4], [0x04, 0x81, 0x80, 9]);
        assert_eq!(element(0x04, &[9; 255])[..4], [0x04, 0x81, 0xFF, 9]);
        assert_eq!(element(0x04, &[9; 256])[..5], [0x04, 0x82, 0x01, 0x00, 9]);
        assert_eq!(element(0x04, &[9; 65_536])[..6], [0x04, 0x83, 1, 0, 0, 9]);
        assert_eq!(element(0x04, &[9; 300]).len(), 4 + 300);
        // 序列即是各个部分相接之后加上标签与长度。
        assert_eq!(sequence(&[&[1, 2], &[], &[3]]), [0x30, 3, 1, 2, 3]);
    }

    #[test]
    fn the_text_between_the_two_lines_is_base64_in_lines_of_sixty_four() {
        // RFC 4648 中的例子：不足三个字节的末尾以等号补足。
        let examples = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in examples {
            let body = if encoded.is_empty() {
                String::new()
            } else {
                format!("\n{encoded}")
            };
            let expected = format!("-----BEGIN X-----{body}\n-----END X-----\n");
            assert_eq!(pem("X", plain.as_bytes()), expected, "{plain}");
        }
        // 每行 64 个字符，最后一行可以较短。
        let long = pem("KEY", &[0xFB; 100]);
        let lines: Vec<&str> = long.lines().collect();
        assert_eq!(lines.first(), Some(&"-----BEGIN KEY-----"));
        assert_eq!(lines.last(), Some(&"-----END KEY-----"));
        let lengths: Vec<usize> = lines[1..lines.len() - 1]
            .iter()
            .map(|line| line.len())
            .collect();
        assert_eq!(lengths, [64, 64, 8]);
        assert!(lines[1].starts_with("+/v7"), "{}", lines[1]);
        assert!(lines[3].ends_with("+w=="), "{}", lines[3]);
    }
}
