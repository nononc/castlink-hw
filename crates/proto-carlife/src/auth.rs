//! 认证：车机给出一段挑战，手机以自身的设备信息与该挑战算出应答。
//!
//! 挑战是 `2.0;` 加一段由车机选取的字符。应答是下列各段依次相连之后的 MD5，写成 32 个小写的十六进制字符：
//! 固定的 `CARLIFE`，手机在设备信息中报告的品牌、型号与接口级别的文本，以及挑战中 `2.0;` 之后的部分。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeAuth.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;

use md5::{Digest, Md5};

/// 可以应答的挑战的开头。
const PREFIX: &str = "2.0;";

/// 挑战不是可以应答的写法：开头不符，或其后没有内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unanswerable;

/// 对 `challenge` 的应答。`brand`、`model` 与 `sdk` 须与手机在设备信息中报告的相同。
pub fn answer(
    brand: &str,
    model: &str,
    sdk: &str,
    challenge: &str,
) -> Result<String, Unanswerable> {
    let chosen = challenge.strip_prefix(PREFIX).unwrap_or_default();
    if chosen.is_empty() {
        return Err(Unanswerable);
    }
    let mut hash = Md5::new();
    for part in ["CARLIFE", brand, model, sdk, chosen] {
        hash.update(part.as_bytes());
    }
    let mut answer = String::with_capacity(32);
    for byte in hash.finalize() {
        for digit in [byte >> 4, byte & 0x0F] {
            answer.push(char::from_digit(u32::from(digit), 16).unwrap_or('0'));
        }
    }
    Ok(answer)
}
