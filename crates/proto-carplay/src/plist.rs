//! 二进制属性列表（`bplist00`）的读写。CarPlay 控制面上请求与应答的正文采用该格式。
//!
//! 文件结构：8 字节的标识，各个对象，一张记录各对象起点的偏移表，以及末尾 32 字节的尾部
//! （偏移的宽度、对象编号的宽度、对象个数、顶层对象的编号、偏移表的起点）。数组与字典中存放的是其他对象的编号。
//!
//! 读取一侧不信任其中任何长度、编号与偏移：越界的、内容伸入偏移表的、嵌套过深的（[`MAX_DEPTH`]）、
//! 展开之后节点过多的（[`MAX_NODES`]）、展开之后文字与数据的字节过多的（[`MAX_BYTES`]）一律拒绝。
//! 同一个对象可以被引用多次，几十个字节即可构造出展开之后上亿个节点的文件，一段数据被引用多少次就被复制
//! 多少次，因此计数的对象是展开之后的节点与字节。
//!
//! 参照 CastLink 的 `Sources/Protocols/BinaryPlist/BinaryPlist.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use bytes::{BufMut, Bytes, BytesMut};

/// 对象嵌套的层数上限。
pub const MAX_DEPTH: usize = 64;
/// 一份属性列表展开之后的节点数上限。
pub const MAX_NODES: usize = 65_536;
/// 一份属性列表展开之后，各段文字与数据在文件中所占字节数之和的上限。被引用多次的对象每次都计入。
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

const MAGIC: &[u8; 8] = b"bplist00";
const TRAILER: usize = 32;

/// 属性列表中的一个值。
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// 可用有符号 64 位表示的整数。
    Integer(i64),
    /// 无法用有符号 64 位表示的无符号数（不小于 2^63）。该格式中 8 字节的整数是有符号的，这类数写成
    /// 16 字节、高 8 字节全零。读到这种写法时得到本变体，写出时同样写成 16 字节；相同的 64 位以 8 字节负数
    /// 写入时得到 [`Value::Integer`]，写出时仍为 8 字节。读入的值因此可以原样写出。
    ///
    /// 自行构造无符号数时使用 [`Value::uint64`]；只需要 64 位的位型、不关心写法时使用 [`Value::bits64`]。
    Unsigned(u64),
    Real(f64),
    String(String),
    Data(Bytes),
    /// 自 2001 年 1 月 1 日零时（协调世界时）起的秒数。
    Date(f64),
    Uid(u64),
    Array(Vec<Value>),
    Dict(BTreeMap<String, Value>),
}

impl Value {
    /// 由若干键值构造一个字典。
    pub fn dict<const N: usize>(fields: [(&str, Value); N]) -> Value {
        Value::Dict(
            fields
                .into_iter()
                .map(|(key, value)| (String::from(key), value))
                .collect(),
        )
    }

    /// 构造一段文字。
    pub fn string(text: &str) -> Value {
        Value::String(String::from(text))
    }

    /// 构造一个可用有符号 64 位表示的整数。
    pub fn integer(value: impl Into<i64>) -> Value {
        Value::Integer(value.into())
    }

    /// 字典中该键的值。不是字典或没有该键时为 `None`。
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(fields) => fields.get(key),
            _ => None,
        }
    }

    /// 是文字时给出该文字。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    /// 是可用有符号 64 位表示的整数时给出该整数。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Integer(value) => Some(*value),
            _ => None,
        }
    }

    /// 是数组时给出各项。
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// 构造一个无符号 64 位数：可用有符号 64 位表示时为 [`Value::Integer`]，否则为 [`Value::Unsigned`]。
    pub fn uint64(value: u64) -> Value {
        match i64::try_from(value) {
            Ok(signed) => Value::Integer(signed),
            Err(_) => Value::Unsigned(value),
        }
    }

    /// 整数的 64 位位型：[`Value::Integer`] 给出其位型，[`Value::Unsigned`] 给出原值；不是整数时为 `None`。
    ///
    /// 同一个随机的 64 位编号，对端可能写成 8 字节的负数，也可能写成 16 字节的正数。
    pub fn bits64(&self) -> Option<u64> {
        match self {
            Value::Integer(signed) => Some(u64::from_be_bytes(signed.to_be_bytes())),
            Value::Unsigned(value) => Some(*value),
            _ => None,
        }
    }
}

/// 一份属性列表无法读取或无法写出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 结构不符：标识不符，或某个长度、编号、偏移越界，或某种对象的写法无法识别。
    Malformed,
    /// 嵌套深度超过 [`MAX_DEPTH`]。
    TooDeep,
    /// 展开之后的节点数超过 [`MAX_NODES`]，或文字与数据的字节数超过 [`MAX_BYTES`]。
    TooLarge,
}

/// 读取一份属性列表的顶层对象。
pub fn parse(data: &[u8]) -> Result<Value, Error> {
    if !data.starts_with(MAGIC) {
        return Err(Error::Malformed);
    }
    let trailer = data.last_chunk::<TRAILER>().ok_or(Error::Malformed)?;
    let [_, _, _, _, _, _, offset_size, ref_size, ..] = *trailer;
    let (offset_size, ref_size) = (usize::from(offset_size), usize::from(ref_size));
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
        return Err(Error::Malformed);
    }
    let field = |at: usize| uint(trailer, at, 8).ok_or(Error::Malformed);
    let (count, top, table) = (field(8)?, field(16)?, field(24)?);
    // 偏移表中每个对象占一项，整张表位于尾部之前。表之前是标识与各个对象。
    let table_end = count
        .checked_mul(offset_size as u64)
        .and_then(|bytes| table.checked_add(bytes))
        .and_then(|end| usize::try_from(end).ok())
        .filter(|end| *end <= data.len() - TRAILER)
        .ok_or(Error::Malformed)?;
    let table = usize::try_from(table).map_err(|_| Error::Malformed)?;
    let offsets = data.get(table..table_end).ok_or(Error::Malformed)?;
    let objects = data.get(..table).ok_or(Error::Malformed)?;
    let mut reader = Reader {
        objects,
        offsets,
        offset_size,
        ref_size,
        visited: 0,
        copied: 0,
    };
    reader.object(top, 0)
}

/// `data` 中从 `at` 起 `width` 个字节的大端无符号数。越界时为 `None`。
fn uint(data: &[u8], at: usize, width: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(width)?)?;
    Some(
        bytes
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte)),
    )
}

struct Reader<'a> {
    /// 偏移表之前的部分：标识与各个对象。对象的内容不超出该部分。
    objects: &'a [u8],
    /// 偏移表：每个对象占一项。编号不在表中的对象不存在。
    offsets: &'a [u8],
    offset_size: usize,
    ref_size: usize,
    /// 已展开的节点数。
    visited: usize,
    /// 已展开的文字与数据的字节数。
    copied: usize,
}

impl<'a> Reader<'a> {
    fn uint(&self, at: usize, width: usize) -> Result<u64, Error> {
        uint(self.objects, at, width).ok_or(Error::Malformed)
    }

    /// `at` 处的 `N` 个字节。
    fn array<const N: usize>(&self, at: usize) -> Result<[u8; N], Error> {
        self.objects
            .get(at..)
            .and_then(|rest| rest.first_chunk::<N>())
            .copied()
            .ok_or(Error::Malformed)
    }

    fn bytes(&self, at: usize, len: usize) -> Result<&'a [u8], Error> {
        at.checked_add(len)
            .and_then(|end| self.objects.get(at..end))
            .ok_or(Error::Malformed)
    }

    /// 第 `index` 个对象的起点。
    fn offset(&self, index: u64) -> Result<usize, Error> {
        let slot = usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_mul(self.offset_size))
            .ok_or(Error::Malformed)?;
        let offset = uint(self.offsets, slot, self.offset_size).ok_or(Error::Malformed)?;
        usize::try_from(offset)
            .ok()
            .filter(|offset| (MAGIC.len()..self.objects.len()).contains(offset))
            .ok_or(Error::Malformed)
    }

    /// 一段文字或数据的内容：`at` 处的 `len` 个字节，计入展开之后的字节数。
    fn content(&mut self, at: usize, len: usize) -> Result<&'a [u8], Error> {
        let content = self.bytes(at, len)?;
        self.copied += content.len();
        if self.copied > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        Ok(content)
    }

    /// `at` 处连续的 `count` 个对象编号。
    fn references(&self, at: usize, count: usize) -> Result<&'a [u8], Error> {
        let width = count.checked_mul(self.ref_size).ok_or(Error::Malformed)?;
        self.bytes(at, width)
    }

    /// 一个对象编号。
    fn index(&self, reference: &[u8]) -> Result<u64, Error> {
        uint(reference, 0, self.ref_size).ok_or(Error::Malformed)
    }

    /// 标记字节低四位给出的个数，以及其后内容的起点。低四位全为一时，个数写在紧随其后的一个整数对象中。
    fn sized(&self, start: usize, info: u8) -> Result<(usize, usize), Error> {
        if info != 0x0F {
            return Ok((usize::from(info), start + 1));
        }
        let [marker] = self.array(start + 1)?;
        if marker & 0xF0 != 0x10 || marker & 0x0F > 3 {
            return Err(Error::Malformed);
        }
        let width = 1usize << (marker & 0x0F);
        let count = self.uint(start + 2, width)?;
        let count = usize::try_from(count).map_err(|_| Error::Malformed)?;
        Ok((count, start + 2 + width))
    }

    fn object(&mut self, index: u64, depth: usize) -> Result<Value, Error> {
        if depth >= MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        self.visited += 1;
        if self.visited > MAX_NODES {
            return Err(Error::TooLarge);
        }
        let start = self.offset(index)?;
        let [marker] = self.array(start)?;
        let info = marker & 0x0F;
        match marker & 0xF0 {
            0x00 => match info {
                0x00 => Ok(Value::Null),
                0x08 => Ok(Value::Bool(false)),
                0x09 => Ok(Value::Bool(true)),
                _ => Err(Error::Malformed),
            },
            0x10 => self.integer(start, info),
            0x20 => match info {
                2 => {
                    let single = f32::from_be_bytes(self.array(start + 1)?);
                    Ok(Value::Real(f64::from(single)))
                }
                3 => Ok(Value::Real(f64::from_be_bytes(self.array(start + 1)?))),
                _ => Err(Error::Malformed),
            },
            0x30 => Ok(Value::Date(f64::from_be_bytes(self.array(start + 1)?))),
            0x40 => {
                let (count, at) = self.sized(start, info)?;
                Ok(Value::Data(Bytes::copy_from_slice(
                    self.content(at, count)?,
                )))
            }
            0x50 => {
                let (count, at) = self.sized(start, info)?;
                let text = self.content(at, count)?;
                if !text.is_ascii() {
                    return Err(Error::Malformed);
                }
                Ok(Value::String(
                    text.iter().copied().map(char::from).collect(),
                ))
            }
            0x60 => {
                let (count, at) = self.sized(start, info)?;
                let text = self.content(at, count.checked_mul(2).ok_or(Error::Malformed)?)?;
                let units = text
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|unit| u16::from_be_bytes(*unit));
                char::decode_utf16(units)
                    .collect::<Result<String, _>>()
                    .map(Value::String)
                    .map_err(|_| Error::Malformed)
            }
            0x80 => {
                let width = usize::from(info) + 1;
                if width > 8 {
                    return Err(Error::Malformed);
                }
                Ok(Value::Uid(self.uint(start + 1, width)?))
            }
            // 数组与集合：一串对象编号。
            0xA0 | 0xC0 => {
                let (count, at) = self.sized(start, info)?;
                let mut items = Vec::new();
                for reference in self.references(at, count)?.chunks_exact(self.ref_size) {
                    let index = self.index(reference)?;
                    items.push(self.object(index, depth + 1)?);
                }
                Ok(Value::Array(items))
            }
            // 字典：先是各个键的编号，再是各个值的编号。键只接受字符串。
            0xD0 => {
                let (count, at) = self.sized(start, info)?;
                let references =
                    self.references(at, count.checked_mul(2).ok_or(Error::Malformed)?)?;
                let (keys, values) = references.split_at(references.len() / 2);
                let mut entries = BTreeMap::new();
                for (key, value) in keys
                    .chunks_exact(self.ref_size)
                    .zip(values.chunks_exact(self.ref_size))
                {
                    let (key, value) = (self.index(key)?, self.index(value)?);
                    let Value::String(key) = self.object(key, depth + 1)? else {
                        return Err(Error::Malformed);
                    };
                    entries.insert(key, self.object(value, depth + 1)?);
                }
                Ok(Value::Dict(entries))
            }
            _ => Err(Error::Malformed),
        }
    }

    /// 整数。1、2、4 字节的是无符号的，8 字节的是有符号的；16 字节的只接受可用 64 位表示的两种写法。
    fn integer(&self, start: usize, info: u8) -> Result<Value, Error> {
        match info {
            0..=2 => {
                let raw = self.uint(start + 1, 1 << info)?;
                i64::try_from(raw)
                    .map(Value::Integer)
                    .map_err(|_| Error::Malformed)
            }
            3 => Ok(Value::Integer(i64::from_be_bytes(self.array(start + 1)?))),
            4 => {
                let high = u64::from_be_bytes(self.array(start + 1)?);
                let low: [u8; 8] = self.array(start + 9)?;
                let signed = i64::from_be_bytes(low);
                match high {
                    0 if signed < 0 => Ok(Value::Unsigned(u64::from_be_bytes(low))),
                    0 => Ok(Value::Integer(signed)),
                    u64::MAX if signed < 0 => Ok(Value::Integer(signed)),
                    _ => Err(Error::Malformed),
                }
            }
            _ => Err(Error::Malformed),
        }
    }
}

/// 写出时的一个对象：一个值，或字典的一个键。
enum Item<'a> {
    Value(&'a Value),
    Key(&'a str),
}

/// 写出时的一个对象，连同它引用的各个对象的编号（数组的各项；字典先是各个键，再是各个值）。
struct Node<'a> {
    item: Item<'a>,
    refs: Vec<usize>,
}

/// 为 `value` 及其下属的各个对象依次编号，返回 `value` 的编号。相同的值不合并为一个对象。
fn number<'a>(value: &'a Value, nodes: &mut Vec<Node<'a>>, depth: usize) -> Result<usize, Error> {
    if depth >= MAX_DEPTH {
        return Err(Error::TooDeep);
    }
    let index = nodes.len();
    nodes.push(Node {
        item: Item::Value(value),
        refs: Vec::new(),
    });
    let mut refs = Vec::new();
    match value {
        Value::Array(items) => {
            for item in items {
                refs.push(number(item, nodes, depth + 1)?);
            }
        }
        Value::Dict(entries) => {
            for key in entries.keys() {
                refs.push(nodes.len());
                nodes.push(Node {
                    item: Item::Key(key),
                    refs: Vec::new(),
                });
            }
            for entry in entries.values() {
                refs.push(number(entry, nodes, depth + 1)?);
            }
        }
        _ => {}
    }
    if let Some(node) = nodes.get_mut(index) {
        node.refs = refs;
    }
    Ok(index)
}

/// 可容纳 `value` 的宽度是 2 的几次方个字节：0 到 3，即 1、2、4 或 8 个字节。
fn power(value: u64) -> u8 {
    match value {
        0..=0xFF => 0,
        0x100..=0xFFFF => 1,
        0x1_0000..=0xFFFF_FFFF => 2,
        _ => 3,
    }
}

/// `value` 的低 `1 << power` 个字节，大端。
fn put_uint(out: &mut BytesMut, value: u64, power: u8) {
    let width = 1usize << power;
    out.put_slice(value.to_be_bytes().get(8 - width..).unwrap_or_default());
}

/// 带个数的对象的开头：个数小于 15 时写在标记字节中，否则标记字节低四位全为一、个数另写成一个整数。
fn put_sized(out: &mut BytesMut, kind: u8, count: usize) {
    match u8::try_from(count) {
        Ok(small) if small < 0x0F => out.put_u8(kind | small),
        _ => {
            out.put_u8(kind | 0x0F);
            put_integer(out, count as u64);
        }
    }
}

/// 非负整数：标记字节之后是 1、2、4 或 8 个字节。
fn put_integer(out: &mut BytesMut, value: u64) {
    let power = power(value);
    out.put_u8(0x10 | power);
    put_uint(out, value, power);
}

fn put_text(out: &mut BytesMut, text: &str) {
    if text.is_ascii() {
        put_sized(out, 0x50, text.len());
        out.put_slice(text.as_bytes());
    } else {
        put_sized(out, 0x60, text.encode_utf16().count());
        for unit in text.encode_utf16() {
            out.put_u16(unit);
        }
    }
}

fn put_node(out: &mut BytesMut, node: &Node<'_>, ref_power: u8) {
    let value = match node.item {
        Item::Key(key) => return put_text(out, key),
        Item::Value(value) => value,
    };
    match value {
        Value::Null => out.put_u8(0x00),
        Value::Bool(false) => out.put_u8(0x08),
        Value::Bool(true) => out.put_u8(0x09),
        Value::Integer(signed) => match u64::try_from(*signed) {
            Ok(value) => put_integer(out, value),
            // 负数一律 8 字节。
            Err(_) => {
                out.put_u8(0x13);
                out.put_i64(*signed);
            }
        },
        Value::Unsigned(value) => {
            if i64::try_from(*value).is_ok() {
                put_integer(out, *value);
            } else {
                out.put_u8(0x14);
                out.put_u64(0);
                out.put_u64(*value);
            }
        }
        Value::Real(real) => {
            out.put_u8(0x23);
            out.put_u64(real.to_bits());
        }
        Value::Date(seconds) => {
            out.put_u8(0x33);
            out.put_u64(seconds.to_bits());
        }
        Value::Uid(value) => {
            let power = power(*value);
            out.put_u8(0x80 | ((1 << power) - 1));
            put_uint(out, *value, power);
        }
        Value::String(text) => put_text(out, text),
        Value::Data(data) => {
            put_sized(out, 0x40, data.len());
            out.put_slice(data);
        }
        Value::Array(items) => put_sized(out, 0xA0, items.len()),
        Value::Dict(entries) => put_sized(out, 0xD0, entries.len()),
    }
    for index in &node.refs {
        put_uint(out, *index as u64, ref_power);
    }
}

/// 把一个值写成一份属性列表。字典的键按字典序写出；相同的值不合并。嵌套深度超过 [`MAX_DEPTH`] 时无法写出。
pub fn serialize(value: &Value) -> Result<Bytes, Error> {
    let mut nodes = Vec::new();
    number(value, &mut nodes, 0)?;
    // 编号的宽度按对象的个数选取，而不是按最大的编号选取：恰好 256 个对象时编号使用两个字节。
    // 手机一侧的读取方式先核对「该宽度可表示的数多于对象的个数」，不满足时拒绝整份文件。
    let ref_power = power(nodes.len() as u64);
    let mut out = BytesMut::new();
    out.put_slice(MAGIC);
    let mut offsets = Vec::with_capacity(nodes.len());
    for node in &nodes {
        offsets.push(out.len());
        put_node(&mut out, node, ref_power);
    }
    let table = out.len();
    let offset_power = power(table as u64);
    for offset in offsets {
        put_uint(&mut out, offset as u64, offset_power);
    }
    out.put_bytes(0, 6);
    out.put_u8(1 << offset_power);
    out.put_u8(1 << ref_power);
    out.put_u64(nodes.len() as u64);
    out.put_u64(0);
    out.put_u64(table as u64);
    Ok(out.freeze())
}
