//! 设备的公钥：主机在配对时索取它，据以签发设备的证书。
//!
//! 公钥以 PEM 的文本给出，正文是 PKCS#1 的 `RSAPublicKey`（模数与指数两个整数组成的序列）的 DER 编码。
//! 设备一侧不建立加密的会话，从不使用与之对应的私钥：模数直接取自随机字节，与之对应的私钥并不存在。

use alloc::vec::Vec;

use crate::base64;

/// 模数的字节数。
pub const MODULUS: usize = 256;
/// 公钥的指数。
pub const EXPONENT: u32 = 65_537;

const BEGIN: &[u8] = b"-----BEGIN RSA PUBLIC KEY-----\n";
const END: &[u8] = b"-----END RSA PUBLIC KEY-----\n";
/// PEM 的正文每行的字符数。
const LINE: usize = 64;

const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;

/// 设备的公钥，已写成 PEM 的文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pem: Vec<u8>,
}

/// 追加一个 DER 元素的头部：类型与内容的长度。长度不超过 65535。
fn header(kind: u8, length: u16, out: &mut Vec<u8>) {
    out.push(kind);
    match length.to_be_bytes() {
        [0, low] if low < 0x80 => out.push(low),
        [0, low] => out.extend_from_slice(&[0x81, low]),
        [high, low] => out.extend_from_slice(&[0x82, high, low]),
    }
}

/// 追加一个非负整数。`magnitude` 是它的大端字节，最高字节不为零。
fn integer(magnitude: &[u8], out: &mut Vec<u8>) {
    // 最高位为 1 时前面补一个零字节，否则会被读作负数。
    let padded = magnitude.first().is_some_and(|first| first & 0x80 != 0);
    let length = magnitude.len() + usize::from(padded);
    header(INTEGER, u16::try_from(length).unwrap_or(u16::MAX), out);
    if padded {
        out.push(0);
    }
    out.extend_from_slice(magnitude);
}

impl PublicKey {
    /// 以 `material` 为模数生成公钥：最高位与最低位置为 1，模数因此恰为 2048 位的奇数。
    pub fn from_bytes(mut material: [u8; MODULUS]) -> Self {
        if let Some(first) = material.first_mut() {
            *first |= 0x80;
        }
        if let Some(last) = material.last_mut() {
            *last |= 1;
        }
        let exponent = EXPONENT.to_be_bytes();
        let exponent = exponent.strip_prefix(&[0]).unwrap_or(&exponent);
        let mut numbers = Vec::with_capacity(MODULUS + 16);
        integer(&material, &mut numbers);
        integer(exponent, &mut numbers);
        let mut der = Vec::with_capacity(numbers.len() + 4);
        header(
            SEQUENCE,
            u16::try_from(numbers.len()).unwrap_or(u16::MAX),
            &mut der,
        );
        der.extend_from_slice(&numbers);
        let mut pem = Vec::from(BEGIN);
        base64::encode(&der, Some(LINE), &mut pem);
        pem.extend_from_slice(END);
        PublicKey { pem }
    }

    /// PEM 的文本。
    pub fn pem(&self) -> &[u8] {
        &self.pem
    }
}

/// 自 `der` 的开头读出一个类型为 `kind` 的元素：给出它的内容与其后的字节。
fn element(kind: u8, der: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&found, rest) = der.split_first()?;
    if found != kind {
        return None;
    }
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = match first {
        0..=0x7F => (usize::from(first), rest),
        0x81 => {
            let (&low, rest) = rest.split_first()?;
            (usize::from(low), rest)
        }
        0x82 => {
            let (&[high, low], rest) = rest.split_first_chunk()?;
            (usize::from(u16::from_be_bytes([high, low])), rest)
        }
        _ => return None,
    };
    rest.split_at_checked(length)
}

/// 一个整数元素的内容所表示的非负整数的大端字节，不含前导的零。内容为空或表示负数时返回 `None`。
fn magnitude(content: &[u8]) -> Option<&[u8]> {
    let (&first, rest) = content.split_first()?;
    match first {
        0 => Some(rest),
        0x80.. => None,
        _ => Some(content),
    }
}

/// 读取 PEM 文本中的公钥，给出它的模数（大端，不含前导的零）。
///
/// 文本的首尾不是公钥的标记、正文不是两个正整数组成的序列、模数或指数不是奇数时返回 `None`。
pub fn modulus(pem: &[u8]) -> Option<Vec<u8>> {
    let body = pem.strip_prefix(BEGIN)?;
    let body = body.strip_suffix(END)?;
    let der = base64::decode(body)?;
    let (numbers, []) = element(SEQUENCE, &der)? else {
        return None;
    };
    let (modulus, rest) = element(INTEGER, numbers)?;
    let (exponent, []) = element(INTEGER, rest)? else {
        return None;
    };
    let (modulus, exponent) = (magnitude(modulus)?, magnitude(exponent)?);
    let odd = |number: &[u8]| number.last().is_some_and(|last| last & 1 == 1);
    (odd(modulus) && odd(exponent)).then(|| modulus.to_vec())
}
