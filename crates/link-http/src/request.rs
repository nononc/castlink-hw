//! 请求的读取：请求行、各个头，以及按 `Content-Length` 给出长度的正文。
//!
//! 各行以回车换行结束；头的名称不区分大小写，读出时一律为小写。以分块方式传输的正文不予支持。
//! 一条连接上只读取一个请求：给出该请求之后，其后到达的字节不予处理。

use alloc::string::String;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use bytes::{Bytes, BytesMut};

/// 请求行与各个头合计的字节数上限，含结尾的空行。
pub const MOST_HEAD: usize = 8 * 1024;
/// 头的个数上限。
pub const MOST_HEADERS: usize = 64;
/// 正文的字节数上限。
pub const MOST_BODY: usize = 16 * 1024;

/// 请求行与各个头的结尾：一个空行。
const END: &[u8] = b"\r\n\r\n";

/// 请求的方法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    /// 其他方法。
    Other,
}

/// 一个请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    /// 请求的目标：以斜杠开头的路径，其后可以有查询。
    pub target: String,
    /// 各个头：名称为小写，取值两端的空白已除去。
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Request {
    /// 名为 `name`（小写）的头的取值；有几个同名的头时是第一个。
    pub fn header(&self, name: &str) -> Option<&str> {
        let named = self.headers.iter().find(|(known, _)| known == name);
        named.map(|(_, value)| value.as_str())
    }

    /// 请求是否以本机的地址打开：`Host` 恰有一个，是一个 IPv4 地址，其后可以有端口。
    ///
    /// 以域名打开的请求由此识别：别处的网页无法借一个解析到本机地址的域名读取或操作本机提供的页面。
    pub fn addressed(&self) -> bool {
        let mut hosts = self.headers.iter().filter(|(name, _)| name == "host");
        let (Some((_, host)), None) = (hosts.next(), hosts.next()) else {
            return false;
        };
        let address = match host.split_once(':') {
            Some((address, port)) if port.parse::<u16>().is_ok() => address,
            Some(_) => return false,
            None => host,
        };
        address.parse::<Ipv4Addr>().is_ok()
    }

    /// 请求是否出自本机提供的页面：没有 `Origin`，或它与 `Host` 指向同一处。
    pub fn own(&self) -> bool {
        let host = self.header("host");
        let origin = self.header("origin");
        origin.is_none_or(|origin| origin.strip_prefix("http://") == host)
    }
}

/// 请求不予采用的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 不是 HTTP/1.x 的请求，或其中某一行不符合格式。
    Malformed,
    /// 请求行与各个头、头的个数或正文超出上限。
    TooLarge,
    /// 正文以分块等方式传输。
    Unsupported,
}

/// 读取的进度。
enum Progress {
    /// 请求行与各个头尚未到齐。
    Head,
    /// 请求行与各个头已读出，正文尚未到齐：其中是正文的字节数。
    Body(Request, usize),
    /// 已给出一个请求，或已出错：不再读取。
    Done,
}

/// 请求的读取器。
pub struct Decoder {
    buffer: BytesMut,
    progress: Progress,
}

/// 可见的 ASCII 字符：不含空格与控制字符。
fn visible(byte: u8) -> bool {
    (0x21..=0x7E).contains(&byte)
}

/// 读出请求行：方法、目标、版本，以单个空格分隔。
fn request_line(line: &str) -> Option<(Method, String)> {
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let upper = |method: &str| method.bytes().all(|byte| byte.is_ascii_uppercase());
    let method = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        other if !other.is_empty() && upper(other) => Method::Other,
        _ => return None,
    };
    let minor = version.strip_prefix("HTTP/1.")?;
    let known = parts.next().is_none() && matches!(minor, "0" | "1");
    let sound = target.starts_with('/') && target.bytes().all(visible);
    (known && sound).then(|| (method, String::from(target)))
}

/// 读出一个头：名称与取值以冒号分隔。名称为若干个可见字符，取值中没有控制字符。
fn header(line: &str) -> Option<(String, String)> {
    let (name, value) = line.split_once(':')?;
    let value = value.trim_matches([' ', '\t']);
    let named = !name.is_empty() && name.bytes().all(visible);
    let plain = value
        .bytes()
        .all(|byte| byte == b'\t' || !byte.is_ascii_control());
    (named && plain).then(|| (name.to_ascii_lowercase(), String::from(value)))
}

/// 由各个头得出正文的字节数。
fn body_length(headers: &[(String, String)]) -> Result<usize, Refusal> {
    if headers.iter().any(|(name, _)| name == "transfer-encoding") {
        return Err(Refusal::Unsupported);
    }
    let mut lengths = headers.iter().filter(|(name, _)| name == "content-length");
    let Some((_, first)) = lengths.next() else {
        return Ok(0);
    };
    // 给出了几个长度时须彼此相同。
    if lengths.any(|(_, other)| other != first) {
        return Err(Refusal::Malformed);
    }
    let digits = !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_digit());
    if !digits {
        return Err(Refusal::Malformed);
    }
    // 位数过多而无法表示的长度必然超出上限。
    let length = first.parse::<usize>().map_err(|_| Refusal::TooLarge)?;
    if length > MOST_BODY {
        return Err(Refusal::TooLarge);
    }
    Ok(length)
}

/// 读出请求行与各个头（不含结尾的空行），给出请求（正文尚未填入）与正文的字节数。
fn head(bytes: &[u8]) -> Result<(Request, usize), Refusal> {
    let text = core::str::from_utf8(bytes).map_err(|_| Refusal::Malformed)?;
    let mut lines = text.split("\r\n");
    let first = lines.next().and_then(request_line);
    let (method, target) = first.ok_or(Refusal::Malformed)?;
    let mut headers = Vec::new();
    for line in lines {
        if headers.len() == MOST_HEADERS {
            return Err(Refusal::TooLarge);
        }
        headers.push(header(line).ok_or(Refusal::Malformed)?);
    }
    let length = body_length(&headers)?;
    let request = Request {
        method,
        target,
        headers,
        body: Bytes::new(),
    };
    Ok((request, length))
}

impl Decoder {
    pub fn new() -> Self {
        Decoder {
            buffer: BytesMut::new(),
            progress: Progress::Head,
        }
    }

    /// 尚未到达任何字节。
    pub fn idle(&self) -> bool {
        matches!(self.progress, Progress::Head) && self.buffer.is_empty()
    }

    /// 已到达而尚未归入请求的字节数。给出请求或不予采用之后，到达的字节不再保留，该数为零。
    pub fn pending(&self) -> usize {
        self.buffer.len()
    }

    /// 追加到达的字节。请求已到齐时给出它；尚未到齐时为 `Ok(None)`。
    ///
    /// 请求不予采用时返回原因，此后不再读取：再次调用为 `Ok(None)`。
    pub fn push(&mut self, bytes: &[u8]) -> Result<Option<Request>, Refusal> {
        if matches!(self.progress, Progress::Done) {
            return Ok(None);
        }
        self.buffer.extend_from_slice(bytes);
        let advanced = self.advance();
        if !matches!(advanced, Ok(None)) {
            self.progress = Progress::Done;
            self.buffer.clear();
        }
        advanced
    }

    fn advance(&mut self) -> Result<Option<Request>, Refusal> {
        if matches!(self.progress, Progress::Head) {
            let end = self
                .buffer
                .windows(END.len())
                .position(|window| window == END);
            let Some(end) = end.filter(|end| end + END.len() <= MOST_HEAD) else {
                // 尚未到齐、但已到达的字节已达到上限，或到齐时超出上限。
                let over = end.is_some() || self.buffer.len() >= MOST_HEAD;
                return if over {
                    Err(Refusal::TooLarge)
                } else {
                    Ok(None)
                };
            };
            let lines = self.buffer.split_to(end);
            let _ = self.buffer.split_to(END.len());
            let (request, length) = head(&lines)?;
            self.progress = Progress::Body(request, length);
        }
        let Progress::Body(request, length) = &mut self.progress else {
            return Ok(None);
        };
        if self.buffer.len() < *length {
            return Ok(None);
        }
        request.body = self.buffer.split_to(*length).freeze();
        Ok(Some(request.clone()))
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::new()
    }
}
