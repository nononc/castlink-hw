//! 消息正文的编码：proto2 的一个子集，供正文采用该编码的各个协议共用。
//!
//! 正文是若干个字段，每个字段由编号与取值组成。此处识别两种取值：变长整数，以及带长度的一段字节
//! （文本、字节串、嵌套的消息，以及成组写出的若干个整数）。定长的 4 字节与 8 字节取值被略过；
//! 成组的字段（已废弃的写法）不被接受。未知的字段不影响已知字段的读取。
//!
//! 正文先整体核对（[`Fields::parse`]）：每个字段的编号在允许的范围之内，变长整数不超过 10 字节，
//! 每一段的长度不超出正文的末尾。核对通过之后，各项读取不再失败。同一个编号出现多次时，
//! 只有一个取值的字段以最后一次为准。嵌套的消息是一段字节，读取时另行核对。
//!
//! 数据来自对端。解析不信任其中任何长度：格式不符时返回错误，不越界，不 panic。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeProto.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

#![no_std]
#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::cast_possible_truncation
    )
)]

use bytes::{BufMut, Bytes, BytesMut};

/// 字段编号的上限。
pub const MOST_FIELD: u32 = (1 << 29) - 1;

/// 变长整数的字节数上限。
const MOST_VARINT: u32 = 10;

/// 正文不符合编码的规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// 一个字段的取值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// 最前面的一个变长整数，以及其后的字节。
fn varint(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0;
    let mut rest = bytes;
    for index in 0..MOST_VARINT {
        let (&byte, tail) = rest.split_first()?;
        rest = tail;
        // 第 10 个字节只剩最高的一位可以表示。
        if index == MOST_VARINT - 1 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, rest));
        }
    }
    None
}

/// 最前面的一个字段：编号、取值与其后的字节。被略过的定长取值为 `None`。
fn field(bytes: &[u8]) -> Option<(u32, Option<Value<'_>>, &[u8])> {
    let (key, rest) = varint(bytes)?;
    let number = u32::try_from(key >> 3).ok()?;
    if !(1..=MOST_FIELD).contains(&number) {
        return None;
    }
    match key & 7 {
        0 => {
            let (value, rest) = varint(rest)?;
            Some((number, Some(Value::Number(value)), rest))
        }
        1 => Some((number, None, rest.get(8..)?)),
        2 => {
            let (length, rest) = varint(rest)?;
            let length = usize::try_from(length).ok()?;
            let value = rest.get(..length)?;
            Some((number, Some(Value::Bytes(value)), rest.get(length..)?))
        }
        5 => Some((number, None, rest.get(4..)?)),
        _ => None,
    }
}

/// 已核对过的正文中的各个字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields<'a> {
    body: &'a [u8],
}

impl<'a> Fields<'a> {
    /// 核对正文。
    pub fn parse(body: &'a [u8]) -> Result<Self, Malformed> {
        let mut rest = body;
        while !rest.is_empty() {
            let (_, _, after) = field(rest).ok_or(Malformed)?;
            rest = after;
        }
        Ok(Fields { body })
    }

    /// 各个被识别的字段，依出现的先后。
    pub fn iter(&self) -> impl Iterator<Item = (u32, Value<'a>)> + 'a {
        let mut rest = self.body;
        core::iter::from_fn(move || loop {
            let (number, value, after) = field(rest)?;
            rest = after;
            if let Some(value) = value {
                return Some((number, value));
            }
        })
    }

    /// 编号为 `number` 的整数。
    pub fn number(&self, number: u32) -> Option<u64> {
        let numbers = self.iter().filter_map(|field| match field {
            (found, Value::Number(value)) if found == number => Some(value),
            _ => None,
        });
        numbers.last()
    }

    /// 编号为 `number` 的 32 位有符号整数：取整数的低 32 位。
    pub fn int(&self, number: u32) -> Option<i32> {
        let low = |value: u64| (value & 0xFFFF_FFFF) as u32;
        self.number(number).map(|value| low(value) as i32)
    }

    /// 编号为 `number` 的 32 位有符号整数，采用正负交替的写法（`sint32`）：0、-1、1、-2……依次写为 0、1、2、3……。
    /// 取整数的低 32 位。
    pub fn sint(&self, number: u32) -> Option<i32> {
        let low = |value: u64| (value & 0xFFFF_FFFF) as u32;
        self.number(number)
            .map(|value| ((low(value) >> 1) as i32) ^ -((low(value) & 1) as i32))
    }

    /// 编号为 `number` 的不小于零的 32 位整数。取值为负或超出范围时没有。
    pub fn count(&self, number: u32) -> Option<u32> {
        self.number(number)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| i32::try_from(*value).is_ok())
    }

    /// 编号为 `number` 的真假值。
    pub fn flag(&self, number: u32) -> Option<bool> {
        self.number(number).map(|value| value != 0)
    }

    /// 编号为 `number` 的一段字节。
    pub fn bytes(&self, number: u32) -> Option<&'a [u8]> {
        self.each(number).last()
    }

    /// 编号为 `number` 的文本。该段字节不是 UTF-8 编码的文本时没有。
    pub fn text(&self, number: u32) -> Option<&'a str> {
        self.bytes(number)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
    }

    /// 编号为 `number` 的各个整数，依出现的先后：可以重复的整数字段的各个取值。
    ///
    /// 两种写法均被识别，可以混用：逐个写出，每个取值各是一个字段；成组写出，若干个取值首尾相接，
    /// 作为一段字节写在一个字段之中。成组的一段中不完整的整数及其后的字节不予读取。
    pub fn numbers(&self, number: u32) -> impl Iterator<Item = u64> + 'a {
        let mut fields = self.iter().filter(move |(found, _)| *found == number);
        let mut packed: &[u8] = &[];
        core::iter::from_fn(move || loop {
            if let Some((value, rest)) = varint(packed) {
                packed = rest;
                return Some(value);
            }
            match fields.next()? {
                (_, Value::Number(value)) => return Some(value),
                (_, Value::Bytes(group)) => packed = group,
            }
        })
    }

    /// 编号为 `number` 的各段字节，依出现的先后：可以重复的字段的各个取值。
    pub fn each(&self, number: u32) -> impl Iterator<Item = &'a [u8]> + 'a {
        self.iter().filter_map(move |field| match field {
            (found, Value::Bytes(value)) if found == number => Some(value),
            _ => None,
        })
    }
}

/// 写出正文。各个方法依次追加一个字段；编号不在允许的范围之内的字段不被写出。
///
/// 通常写在自行分配的一段内存之中（[`Writer::new`]），写完之后取得正文（[`Writer::finish`]）。
/// 反复写出的短小正文可以写在调用方给出的缓冲之中（[`Writer::onto`]）：缓冲的容量足够时不分配内存。
#[derive(Debug, Default)]
pub struct Writer<B = BytesMut> {
    out: B,
}

impl Writer {
    pub fn new() -> Self {
        Writer::default()
    }

    /// 写出的正文。
    pub fn finish(self) -> Bytes {
        self.out.freeze()
    }
}

impl<'a> Writer<&'a mut BytesMut> {
    /// 在 `out` 已有的内容之后写出。
    pub fn onto(out: &'a mut BytesMut) -> Self {
        Writer { out }
    }
}

impl<B: BufMut> Writer<B> {
    fn varint(&mut self, mut value: u64) {
        loop {
            let low = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                self.out.put_u8(low);
                return;
            }
            self.out.put_u8(low | 0x80);
        }
    }

    /// 写出字段的编号与取值的种类。编号不在允许的范围之内时返回 `false`，不写出任何字节。
    fn key(&mut self, number: u32, kind: u64) -> bool {
        let valid = (1..=MOST_FIELD).contains(&number);
        if valid {
            self.varint(u64::from(number) << 3 | kind);
        }
        valid
    }

    /// 追加一个整数。
    pub fn number(mut self, number: u32, value: u64) -> Self {
        if self.key(number, 0) {
            self.varint(value);
        }
        self
    }

    /// 追加一个 32 位有符号整数。负数按 64 位补码写出，占 10 字节。
    pub fn int(self, number: u32, value: i32) -> Self {
        self.number(number, i64::from(value) as u64)
    }

    /// 追加一个 32 位有符号整数，采用正负交替的写法（`sint32`）：绝对值较小的负数同样只占一两个字节。
    pub fn sint(self, number: u32, value: i32) -> Self {
        let folded = ((value << 1) ^ (value >> 31)) as u32;
        self.number(number, u64::from(folded))
    }

    /// 追加一个真假值。
    pub fn flag(self, number: u32, value: bool) -> Self {
        self.number(number, u64::from(value))
    }

    /// 追加一段字节：字节串，或另行写出的嵌套消息。
    pub fn bytes(mut self, number: u32, value: &[u8]) -> Self {
        if self.key(number, 2) {
            self.varint(value.len() as u64);
            self.out.put_slice(value);
        }
        self
    }

    /// 追加一段文本。
    pub fn text(self, number: u32, value: &str) -> Self {
        self.bytes(number, value.as_bytes())
    }

    /// 追加一条嵌套的消息。
    pub fn message(self, number: u32, value: Writer) -> Self {
        self.bytes(number, &value.out)
    }

    /// 追加若干个成组写出的整数：各个取值首尾相接，作为一段字节写在一个字段之中。
    pub fn packed(self, number: u32, values: impl IntoIterator<Item = u64>) -> Self {
        let mut group = Writer::new();
        for value in values {
            group.varint(value);
        }
        self.message(number, group)
    }
}
