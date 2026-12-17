//! 表单内容的读写：浏览器提交表单时请求的正文（`application/x-www-form-urlencoded`）。
//!
//! 内容由若干项组成，以 `&` 分隔；每一项形如「名称=取值」。名称与取值中，空格写作 `+`，
//! 字母、数字与 `-`、`.`、`_`、`~` 之外的字节写作百分号后接两位十六进制。
//!
//! 内容来自网络上的任意设备：转义不完整、还原之后不是 UTF-8 的名称或取值不予采用。

use alloc::string::String;
use alloc::vec::Vec;

/// 还原一个名称或取值。转义不完整，或还原之后不是 UTF-8 时没有。
fn unescape(escaped: &[u8]) -> Option<String> {
    let mut plain = Vec::with_capacity(escaped.len());
    let mut bytes = escaped.iter();
    while let Some(byte) = bytes.next() {
        let byte = match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(*bytes.next()?).to_digit(16)?;
                let low = char::from(*bytes.next()?).to_digit(16)?;
                u8::try_from(high * 16 + low).ok()?
            }
            other => *other,
        };
        plain.push(byte);
    }
    String::from_utf8(plain).ok()
}

/// 表单 `form` 中名为 `name` 的一项的取值；有几个同名的项时是第一个。
///
/// 没有该项，或它的取值无法还原时没有。只有名称的一项，取值为空。
pub fn field(form: &[u8], name: &str) -> Option<String> {
    let named = form.split(|byte| *byte == b'&').find_map(|item| {
        let mut parts = item.splitn(2, |byte| *byte == b'=');
        let known = unescape(parts.next()?)?;
        (known == name).then_some(parts.next().unwrap_or_default())
    })?;
    unescape(named)
}

/// 把一个名称或取值写成表单中的形式。
fn escape(plain: &str, escaped: &mut String) {
    for byte in plain.bytes() {
        match byte {
            b' ' => escaped.push('+'),
            byte if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                escaped.push(char::from(byte));
            }
            byte => {
                escaped.push('%');
                for digit in [byte >> 4, byte & 0x0F] {
                    let digit = char::from_digit(u32::from(digit), 16).unwrap_or_default();
                    escaped.push(digit.to_ascii_uppercase());
                }
            }
        }
    }
}

/// 把各项写成表单的内容。每一项是名称与取值。
pub fn encode(items: &[(&str, &str)]) -> String {
    let mut form = String::new();
    for (name, value) in items {
        if !form.is_empty() {
            form.push('&');
        }
        escape(name, &mut form);
        form.push('=');
        escape(value, &mut form);
    }
    form
}
