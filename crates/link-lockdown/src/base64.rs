//! Base64 的读写：属性列表中的数据与 PEM 的正文均采用该编码。

use alloc::vec::Vec;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 一个 6 位的取值对应的字符。
fn letter(sextet: u32) -> u8 {
    let index = usize::try_from(sextet & 0x3F).unwrap_or(0);
    ALPHABET.get(index).copied().unwrap_or(b'A')
}

/// 把 `bytes` 的编码追加到 `out`。给出 `line` 时，每满 `line` 个字符之后、以及末尾不足一行的部分之后各加一个换行。
pub(crate) fn encode(bytes: &[u8], line: Option<usize>, out: &mut Vec<u8>) {
    let mut column = 0;
    for chunk in bytes.chunks(3) {
        let mut group = 0_u32;
        for index in 0..3 {
            group = (group << 8) | u32::from(chunk.get(index).copied().unwrap_or(0));
        }
        let letters = [
            letter(group >> 18),
            letter(group >> 12),
            if chunk.len() > 1 {
                letter(group >> 6)
            } else {
                b'='
            },
            if chunk.len() > 2 { letter(group) } else { b'=' },
        ];
        out.extend_from_slice(&letters);
        column += letters.len();
        if line.is_some_and(|line| column >= line) {
            out.push(b'\n');
            column = 0;
        }
    }
    if line.is_some() && column > 0 {
        out.push(b'\n');
    }
}

/// 一个字符对应的 6 位取值。
fn sextet(letter: u8) -> Option<u32> {
    let value = match letter {
        b'A'..=b'Z' => letter - b'A',
        b'a'..=b'z' => letter - b'a' + 26,
        b'0'..=b'9' => letter - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

/// 还原 `text` 编码的字节。其中的空白略过；有其他字符、长度不成立或填充不在末尾时返回 `None`。
pub(crate) fn decode(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut group = 0_u32;
    let mut letters = 0;
    // 出现过填充之后不再清零：其后的任何字符都使解码失败。
    let mut padding = 0_usize;
    for &letter in text.iter().filter(|letter| !letter.is_ascii_whitespace()) {
        let value = match letter {
            b'=' => {
                padding += 1;
                0
            }
            _ if padding > 0 => return None,
            _ => sextet(letter)?,
        };
        group = (group << 6) | value;
        letters += 1;
        if letters == 4 {
            let [_, first, second, third] = group.to_be_bytes();
            let kept = match padding {
                0 => 3,
                1 => 2,
                2 => 1,
                _ => return None,
            };
            bytes.extend([first, second, third].into_iter().take(kept));
            (group, letters) = (0, 0);
        }
    }
    (letters == 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn encoded(bytes: &[u8], line: Option<usize>) -> Vec<u8> {
        let mut out = Vec::new();
        encode(bytes, line, &mut out);
        out
    }

    #[test]
    fn the_standard_examples_are_written_and_read_back() {
        let examples: [(&[u8], &[u8]); 7] = [
            (b"", b""),
            (b"f", b"Zg=="),
            (b"fo", b"Zm8="),
            (b"foo", b"Zm9v"),
            (b"foob", b"Zm9vYg=="),
            (b"fooba", b"Zm9vYmE="),
            (b"foobar", b"Zm9vYmFy"),
        ];
        for (bytes, text) in examples {
            assert_eq!(encoded(bytes, None), text);
            assert_eq!(decode(text).as_deref(), Some(bytes));
        }
        assert_eq!(encoded(&[0xFB, 0xFF, 0xFE], None), b"+//+");
        assert_eq!(decode(b"+//+"), Some(Vec::from([0xFB, 0xFF, 0xFE])));
    }

    #[test]
    fn lines_are_broken_at_the_given_width_and_the_last_line_ends_with_a_break() {
        assert_eq!(encoded(b"foobar", Some(4)), b"Zm9v\nYmFy\n");
        assert_eq!(encoded(b"foobarf", Some(8)), b"Zm9vYmFy\nZg==\n");
        assert_eq!(encoded(b"", Some(8)), b"");
    }

    #[test]
    fn white_space_between_the_letters_is_skipped() {
        assert_eq!(decode(b" Zm9v\n\tYmE=\r\n").as_deref(), Some(&b"fooba"[..]));
    }

    #[test]
    fn text_that_is_not_a_whole_encoding_is_refused() {
        for text in [
            &b"Z"[..],
            b"Zg",
            b"Zg=",
            b"Z===",
            b"====",
            b"Zg==Zg==",
            b"Zg=a",
            b"Zm9v=",
            b"Zm9*",
            b"Zm9v\0",
        ] {
            assert_eq!(decode(text), None, "{text:?}");
        }
    }
}
