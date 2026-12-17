//! 域名：由若干段组成，线上每一段是一个字节的长度加该段的字节，以长度为零的一段结束。
//!
//! 报文中此前出现过的名称或其后缀可以用一个指针代替（两个字节，最高两位为 1，其余 14 位是此前出现的
//! 位置）。读取时沿指针前往；指针只允许指向更靠前的位置，因此不会循环。比较时不区分 ASCII 字母的大小写。

use alloc::string::String;
use alloc::vec::Vec;

/// 一段的字节数上限。
pub const MAX_LABEL: usize = 63;
/// 一个名称在线上的字节数上限，含各段的长度字节与结尾的零。
pub const MAX_NAME: usize = 255;

/// 指针的标志：长度字节的最高两位均为 1。
const POINTER: u8 = 0xC0;
/// 可以被指针指向的位置的上限：指针中的位置只有 14 位。
const REACHABLE: usize = 0x4000;

/// 一个域名。各段保留原有的大小写，比较时不区分。
#[derive(Clone, Debug, Default)]
pub struct Name {
    labels: Vec<Vec<u8>>,
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.labels.len() == other.labels.len()
            && self
                .labels
                .iter()
                .zip(&other.labels)
                .all(|(one, another)| one.eq_ignore_ascii_case(another))
    }
}

impl Eq for Name {}

impl Name {
    /// 由各段组成名称。任一段为空或超出 [`MAX_LABEL`]，或整个名称超出 [`MAX_NAME`] 时没有。
    pub fn of<'a>(labels: impl IntoIterator<Item = &'a [u8]>) -> Option<Name> {
        let labels: Vec<Vec<u8>> = labels.into_iter().map(<[u8]>::to_vec).collect();
        let fits = |label: &Vec<u8>| !label.is_empty() && label.len() <= MAX_LABEL;
        let name = Name { labels };
        (name.labels.iter().all(fits) && name.wire_len() <= MAX_NAME).then_some(name)
    }

    /// 由以点分隔的文字得出名称，例如 `_airplay._tcp.local`。各段中不能有点。
    pub fn parse(text: &str) -> Option<Name> {
        Name::of(text.split('.').map(str::as_bytes))
    }

    /// 在该名称之前加一段。该段可以含有点与空格：服务实例的名称即是如此。
    pub fn under(&self, label: &[u8]) -> Option<Name> {
        let labels = self.labels.iter().map(Vec::as_slice);
        Name::of(core::iter::once(label).chain(labels))
    }

    /// 各段，自最前的一段起。
    pub fn labels(&self) -> impl Iterator<Item = &[u8]> {
        self.labels.iter().map(Vec::as_slice)
    }

    /// 在线上不压缩时所占的字节数。
    fn wire_len(&self) -> usize {
        self.labels
            .iter()
            .map(|label| label.len() + 1)
            .sum::<usize>()
            + 1
    }

    /// 自报文 `message` 的 `at` 处读出一个名称，返回该名称与它在该处所占字节之后的位置。
    ///
    /// 格式不符、越出报文、指针不指向更靠前的位置，或名称超出 [`MAX_NAME`] 时没有。
    pub fn read(message: &[u8], at: usize) -> Option<(Name, usize)> {
        let mut labels = Vec::new();
        let mut length = 1;
        let mut cursor = at;
        // 沿指针前往之前，名称在原处所占字节之后的位置。
        let mut after = None;
        loop {
            let &first = message.get(cursor)?;
            if first & POINTER == POINTER {
                let &second = message.get(cursor + 1)?;
                let target = usize::from(first & !POINTER) << 8 | usize::from(second);
                after.get_or_insert(cursor + 2);
                // 只允许指向更靠前的位置：每沿一个指针前往，位置严格减小，因此必然终止。
                if target >= cursor {
                    return None;
                }
                cursor = target;
            } else if first & POINTER != 0 {
                return None;
            } else if first == 0 {
                let after = after.unwrap_or(cursor + 1);
                return Some((Name { labels }, after));
            } else {
                let start = cursor + 1;
                let label = message.get(start..start + usize::from(first))?;
                length += label.len() + 1;
                if length > MAX_NAME {
                    return None;
                }
                labels.push(label.to_vec());
                cursor = start + label.len();
            }
        }
    }

    /// 把名称写在 `out` 的末尾。`written` 记录此前写入的各个名称及其后缀所在的位置：
    /// 该名称或它的某个后缀此前写入过时，以指针代替。
    pub(crate) fn write(&self, out: &mut Vec<u8>, written: &mut Vec<(Name, usize)>) {
        for index in 0..self.labels.len() {
            let suffix = Name {
                labels: self.labels.get(index..).unwrap_or_default().to_vec(),
            };
            if let Some((_, at)) = written.iter().find(|(known, _)| *known == suffix) {
                let pointer = u16::try_from(*at).unwrap_or(0) | u16::from(POINTER) << 8;
                out.extend_from_slice(&pointer.to_be_bytes());
                return;
            }
            if out.len() < REACHABLE {
                written.push((suffix, out.len()));
            }
            if let Some(label) = self.labels.get(index) {
                out.push(u8::try_from(label.len()).unwrap_or(0));
                out.extend_from_slice(label);
            }
        }
        out.push(0);
    }

    /// 以点分隔的文字，用于显示。各段中不是 UTF-8 的字节以替代字符显示。
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (index, label) in self.labels.iter().enumerate() {
            if index > 0 {
                text.push('.');
            }
            text.push_str(&String::from_utf8_lossy(label));
        }
        text
    }
}
