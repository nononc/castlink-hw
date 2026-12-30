//! XML 属性列表的读写，限于配对服务的消息所需的部分。
//!
//! 读取一侧不建立文档的树：[`entries`] 逐项给出顶层字典中的键与值，值是输入中的一段，不复制。
//! 嵌套的字典与数组整个略过：只核对其中各个元素的开始与结束相符，内容不被查看。
//! 读取所做的工作与输入的长度成正比，不递归，不分配内存。
//! 不支持 `CDATA` 与带有内部子集的文档类型声明：含有它们的输入被拒绝。
//!
//! 写出一侧（[`Writer`]）生成一份顶层是字典的文档。

use alloc::string::String;
use alloc::vec::Vec;

use crate::base64;

/// 嵌套的字典与数组的层数上限，顶层的字典不计在内。
pub const MAX_DEPTH: usize = 32;

/// 输入不是可以读出的属性列表。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// 字典中的一个值。文字、数据与数的内容是输入中的原文：文字中的实体尚未还原（见 [`text`]），
/// 数据尚未解码（见 [`data`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    String(&'a [u8]),
    Data(&'a [u8]),
    Integer(&'a [u8]),
    Real(&'a [u8]),
    Date(&'a [u8]),
    Bool(bool),
    /// 嵌套的字典或数组，内容已略过。
    Nested,
}

enum Token<'a> {
    Open(&'a [u8]),
    Close(&'a [u8]),
    /// 没有内容的元素，例如 `<true/>`。
    Empty(&'a [u8]),
    Text(&'a [u8]),
}

/// `needle` 在 `haystack` 中第一次出现的位置。
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 元素的名称：标签中第一个空白之前的部分，其后的属性不被查看。
fn name(tag: &[u8]) -> &[u8] {
    let end = tag.iter().position(u8::is_ascii_whitespace);
    end.and_then(|end| tag.get(..end)).unwrap_or(tag)
}

/// 把输入切分为标签与标签之间的文字。处理指令、注释与文档类型声明被略过。
struct Scanner<'a> {
    rest: &'a [u8],
}

impl<'a> Scanner<'a> {
    /// 略过以 `end` 结束的一段，`from` 是从何处开始查找 `end`。
    fn skip(&mut self, from: usize, end: &[u8]) -> Result<(), Malformed> {
        let after = self.rest.get(from..).ok_or(Malformed)?;
        let at = find(after, end).ok_or(Malformed)?;
        self.rest = after.get(at + end.len()..).ok_or(Malformed)?;
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Token<'a>>, Malformed> {
        loop {
            let Some(&first) = self.rest.first() else {
                return Ok(None);
            };
            if first != b'<' {
                let end = find(self.rest, b"<").unwrap_or(self.rest.len());
                let (text, rest) = self.rest.split_at_checked(end).ok_or(Malformed)?;
                self.rest = rest;
                return Ok(Some(Token::Text(text)));
            }
            if self.rest.starts_with(b"<?") {
                self.skip(2, b"?>")?;
            } else if self.rest.starts_with(b"<!--") {
                self.skip(4, b"-->")?;
            } else if self.rest.starts_with(b"<!") {
                let end = find(self.rest, b">").ok_or(Malformed)?;
                let declaration = self.rest.get(..end).ok_or(Malformed)?;
                if declaration.contains(&b'[') {
                    return Err(Malformed);
                }
                self.skip(end, b">")?;
            } else {
                let end = find(self.rest, b">").ok_or(Malformed)?;
                let tag = self.rest.get(1..end).ok_or(Malformed)?;
                self.rest = self.rest.get(end + 1..).ok_or(Malformed)?;
                let token = if let Some(closed) = tag.strip_prefix(b"/") {
                    Token::Close(name(closed))
                } else if let Some(empty) = tag.strip_suffix(b"/") {
                    Token::Empty(name(empty))
                } else {
                    Token::Open(name(tag))
                };
                return Ok(Some(token));
            }
        }
    }

    /// 下一个不是空白文字的记号。输入到此结束时报错。
    fn significant(&mut self) -> Result<Token<'a>, Malformed> {
        loop {
            match self.next()?.ok_or(Malformed)? {
                Token::Text(text) if text.iter().all(u8::is_ascii_whitespace) => {}
                token => return Ok(token),
            }
        }
    }

    /// 名为 `element` 的元素已经开始：给出它的文字，并读过它的结束标签。其中不得另有元素。
    fn leaf(&mut self, element: &[u8]) -> Result<&'a [u8], Malformed> {
        let (text, closing) = match self.next()?.ok_or(Malformed)? {
            Token::Text(text) => (text, self.next()?.ok_or(Malformed)?),
            closing => (&[][..], closing),
        };
        match closing {
            Token::Close(closed) if closed == element => Ok(text),
            _ => Err(Malformed),
        }
    }

    /// 名为 `element` 的字典或数组已经开始：读过它的全部内容与结束标签。
    /// 其中每个元素的结束标签须与开始标签同名，嵌套不得超过 [`MAX_DEPTH`] 层。
    fn skip_nested(&mut self, element: &'a [u8]) -> Result<(), Malformed> {
        let mut open = [element; MAX_DEPTH];
        let mut depth = 1_usize;
        while depth > 0 {
            match self.next()?.ok_or(Malformed)? {
                Token::Open(opened) => {
                    *open.get_mut(depth).ok_or(Malformed)? = opened;
                    depth += 1;
                }
                Token::Close(closed) => {
                    depth -= 1;
                    if open.get(depth) != Some(&closed) {
                        return Err(Malformed);
                    }
                }
                Token::Empty(_) | Token::Text(_) => {}
            }
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Value<'a>, Malformed> {
        let value = match self.significant()? {
            Token::Open(element) => match element {
                b"string" => Value::String(self.leaf(element)?),
                b"data" => Value::Data(self.leaf(element)?),
                b"integer" => Value::Integer(self.leaf(element)?),
                b"real" => Value::Real(self.leaf(element)?),
                b"date" => Value::Date(self.leaf(element)?),
                b"dict" | b"array" => {
                    self.skip_nested(element)?;
                    Value::Nested
                }
                _ => return Err(Malformed),
            },
            Token::Empty(element) => match element {
                b"true" => Value::Bool(true),
                b"false" => Value::Bool(false),
                b"string" => Value::String(&[]),
                b"data" => Value::Data(&[]),
                b"dict" | b"array" => Value::Nested,
                _ => return Err(Malformed),
            },
            Token::Close(_) | Token::Text(_) => return Err(Malformed),
        };
        Ok(value)
    }
}

/// 顶层字典中的各项，按输入中的先后。读到无法读出之处时给出一次错误，此后不再给出任何项。
pub struct Entries<'a> {
    scanner: Scanner<'a>,
    finished: bool,
}

impl<'a> Entries<'a> {
    fn entry(&mut self) -> Result<Option<(&'a [u8], Value<'a>)>, Malformed> {
        match self.scanner.significant()? {
            Token::Close(b"dict") => Ok(None),
            Token::Open(b"key") => {
                let key = self.scanner.leaf(b"key")?;
                Ok(Some((key, self.scanner.value()?)))
            }
            _ => Err(Malformed),
        }
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Result<(&'a [u8], Value<'a>), Malformed>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let entry = self.entry();
        self.finished = !matches!(entry, Ok(Some(_)));
        entry.transpose()
    }
}

/// 读取一份顶层是字典的属性列表：给出该字典中的各项。字典结束之后的内容不被查看。
pub fn entries(document: &[u8]) -> Result<Entries<'_>, Malformed> {
    let mut scanner = Scanner { rest: document };
    let mut finished = false;
    match scanner.significant()? {
        Token::Open(b"plist") => match scanner.significant()? {
            Token::Open(b"dict") => {}
            Token::Empty(b"dict") => finished = true,
            _ => return Err(Malformed),
        },
        _ => return Err(Malformed),
    }
    Ok(Entries { scanner, finished })
}

/// 一个实体（`&` 与 `;` 之间的部分）所表示的字符。
fn entity(body: &str) -> Option<char> {
    let number = |digits: &str, radix| u32::from_str_radix(digits, radix).ok();
    match body {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let reference = body.strip_prefix('#')?;
            let code = match reference.strip_prefix('x') {
                Some(digits) => number(digits, 16)?,
                None => number(reference, 10)?,
            };
            char::from_u32(code)
        }
    }
}

/// 还原一段文字：其中的实体换为它表示的字符。不是 UTF-8、实体无法识别时返回 `None`。
pub fn text(raw: &[u8]) -> Option<String> {
    let mut rest = core::str::from_utf8(raw).ok()?;
    let mut plain = String::with_capacity(rest.len());
    while let Some((before, after)) = rest.split_once('&') {
        plain.push_str(before);
        let (body, after) = after.split_once(';')?;
        plain.push(entity(body)?);
        rest = after;
    }
    plain.push_str(rest);
    Some(plain)
}

/// 解码一段数据。编码不成立时返回 `None`。
pub fn data(raw: &[u8]) -> Option<Vec<u8>> {
    base64::decode(raw)
}

const PROLOG: &[u8] = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n";

/// 写出一份顶层是字典的属性列表。各项按加入的先后写出。
pub struct Writer {
    out: Vec<u8>,
    /// 已开始而尚未结束的嵌套字典的层数。
    open: usize,
}

impl Writer {
    pub fn new() -> Self {
        Writer {
            out: Vec::from(PROLOG),
            open: 0,
        }
    }

    /// 追加一段文字，其中在 XML 中有特殊含义的字符写为实体。
    fn escaped(&mut self, plain: &str) {
        for byte in plain.bytes() {
            match byte {
                b'&' => self.out.extend_from_slice(b"&amp;"),
                b'<' => self.out.extend_from_slice(b"&lt;"),
                b'>' => self.out.extend_from_slice(b"&gt;"),
                _ => self.out.push(byte),
            }
        }
    }

    fn key(&mut self, key: &str) {
        self.out.extend_from_slice(b"<key>");
        self.escaped(key);
        self.out.extend_from_slice(b"</key>\n");
    }

    pub fn string(&mut self, key: &str, value: &str) -> &mut Self {
        self.key(key);
        self.out.extend_from_slice(b"<string>");
        self.escaped(value);
        self.out.extend_from_slice(b"</string>\n");
        self
    }

    pub fn data(&mut self, key: &str, value: &[u8]) -> &mut Self {
        self.key(key);
        self.out.extend_from_slice(b"<data>\n");
        base64::encode(value, Some(68), &mut self.out);
        self.out.extend_from_slice(b"</data>\n");
        self
    }

    pub fn boolean(&mut self, key: &str, value: bool) -> &mut Self {
        self.key(key);
        let element: &[u8] = if value { b"<true/>\n" } else { b"<false/>\n" };
        self.out.extend_from_slice(element);
        self
    }

    /// 开始一个嵌套的字典：此后加入的各项属于它，直到 [`end`](Writer::end)。
    pub fn begin(&mut self, key: &str) -> &mut Self {
        self.key(key);
        self.out.extend_from_slice(b"<dict>\n");
        self.open += 1;
        self
    }

    /// 结束最近开始的嵌套字典。没有这样的字典时不做任何事。
    pub fn end(&mut self) -> &mut Self {
        if self.open > 0 {
            self.open -= 1;
            self.out.extend_from_slice(b"</dict>\n");
        }
        self
    }

    /// 结束尚未结束的各个字典，给出整份文档。
    pub fn finish(mut self) -> Vec<u8> {
        while self.open > 0 {
            self.end();
        }
        self.out.extend_from_slice(b"</dict>\n</plist>\n");
        self.out
    }
}

impl Default for Writer {
    fn default() -> Self {
        Writer::new()
    }
}
