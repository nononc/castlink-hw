//! 证书中的公钥：从一张 X.509 证书中找出公钥所在的一段字节。
//!
//! 握手中对端的签名须以它出示的证书中的公钥验证。车机与手机两侧出示的证书均是第 1 版的证书，rustls 自带的
//! 证书解析不接受第 1 版；此处只按 DER 的层次找到公钥，第 1 版与第 3 版的证书均可。证书的签发链、
//! 有效期与用途不在此处核对。
//!
//! 数据来自对端：长度逐层核对，不越出证书的末尾。

/// DER 的一个元素：标签须为 `tag`。返回它的内容与其后的字节。
fn element(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&found, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = match first {
        0..=0x7F => (usize::from(first), rest),
        0x81..=0x84 => {
            let count = usize::from(first - 0x80);
            let digits = rest.get(..count)?;
            let length = digits
                .iter()
                .fold(0_usize, |length, digit| length << 8 | usize::from(*digit));
            (length, rest.get(count..)?)
        }
        _ => return None,
    };
    if found != tag {
        return None;
    }
    Some((rest.get(..length)?, rest.get(length..)?))
}

/// 略过 DER 的一个元素，不论它的种类。
fn skipped(input: &[u8]) -> Option<&[u8]> {
    element(input, *input.first()?).map(|(_, rest)| rest)
}

/// 证书中公钥的内容：「主体公钥信息」之内的比特串的各个字节，不含开头说明末尾空余位数的一个字节。
///
/// RSA 的公钥在其中是模数与指数组成的一段 DER。证书不合 DER 的层次，或比特串末尾有空余的位时没有。
pub fn subject_public_key(certificate: &[u8]) -> Option<&[u8]> {
    let (certificate, _) = element(certificate, 0x30)?;
    let (mut fields, _) = element(certificate, 0x30)?;
    // 第 3 版的证书以版本开头；第 1 版没有该项。
    if fields.first() == Some(&0xA0) {
        fields = skipped(fields)?;
    }
    // 序列号、签名算法、签发者、有效期、主体。
    for _ in 0..5 {
        fields = skipped(fields)?;
    }
    let (key, _) = element(fields, 0x30)?;
    let (bits, _) = element(skipped(key)?, 0x03)?;
    match bits.split_first()? {
        (0, key) => Some(key),
        _ => None,
    }
}
