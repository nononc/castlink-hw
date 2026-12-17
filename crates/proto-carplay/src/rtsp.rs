//! 控制面的报文：RTSP/1.0 的请求与应答。
//!
//! 起始行与头部是文本，行尾为回车换行，头部的名称不区分大小写，空行之后是正文，正文的长度由 `Content-Length`
//! 给出。起始行中的协议名 `RTSP/1.0` 与 `HTTP/1.1` 均接受，两种报文的格式相同；应答使用请求的协议名
//! （[`Response::replying`]）。
//!
//! 读取一侧（[`Decoder`]）：头部至多 [`MAX_HEAD`] 字节，正文至多 [`MAX_BODY`] 字节。行与行之间只接受回车换行
//! 相连的形式；一行之中单独出现的回车或换行不予接受：头部的值会被原样写入应答（`CSeq`），若保留它，
//! 对端即可向应答中插入一行自行构造的头。
//!
//! 参照 CastLink 的 `Sources/Protocols/RTSPMessage/RTSPMessage.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use core::mem;

use bytes::{BufMut, Bytes, BytesMut};

/// 头部（起始行与各条头，不含结尾的空行）的字节数上限。
pub const MAX_HEAD: usize = 64 * 1024;
/// 正文的字节数上限。
pub const MAX_BODY: usize = 4 * 1024 * 1024;

const LINE_END: &str = "\r\n";
const HEAD_END: &[u8] = b"\r\n\r\n";
const CONTENT_LENGTH: &str = "Content-Length";

/// 起始行中的协议名。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Version {
    #[default]
    Rtsp,
    Http,
}

impl Version {
    fn name(self) -> &'static str {
        match self {
            Version::Rtsp => "RTSP/1.0",
            Version::Http => "HTTP/1.1",
        }
    }

    fn named(name: &str) -> Option<Version> {
        [Version::Rtsp, Version::Http]
            .into_iter()
            .find(|version| version.name() == name)
    }
}

/// 各条头，保留顺序。按名称查找时不区分大小写。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    pub fn new() -> Self {
        Headers::default()
    }

    /// 该名称的第一条的值。
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// 追加一条。同名的头可以有多条。
    pub fn add(&mut self, name: &str, value: &str) {
        self.0.push((name.to_string(), value.to_string()));
    }

    /// 把该名称的各条替换为一条，放在最后。
    pub fn set(&mut self, name: &str, value: &str) {
        self.0
            .retain(|(known, _)| !known.eq_ignore_ascii_case(name));
        self.add(name, value);
    }

    /// 各条的名称与值，按顺序排列。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// `CSeq` 的值。
    pub fn cseq(&self) -> Option<u32> {
        self.get("CSeq")?.parse().ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub uri: String,
    pub headers: Headers,
    pub body: Bytes,
    pub version: Version,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    pub body: Bytes,
    pub version: Version,
}

impl Response {
    /// 同一条应答，起始行改用该请求的协议名。
    pub fn replying(mut self, request: &Request) -> Response {
        self.version = request.version;
        self
    }
}

/// 起始行之后的各条头、空行与正文。长度头按正文的实际长度填写：已有的保留在原位置且只保留一条，
/// 没有的追加在最后；`always` 为假时，没有正文且未给出长度头的不写长度头。
fn finish(mut head: String, headers: &Headers, body: &[u8], always: bool, out: &mut BytesMut) {
    let mut stated = false;
    for (name, value) in headers.iter() {
        if !name.eq_ignore_ascii_case(CONTENT_LENGTH) {
            let _ = write!(head, "{name}: {value}{LINE_END}");
        } else if !stated {
            stated = true;
            let _ = write!(head, "{name}: {}{LINE_END}", body.len());
        }
    }
    if !stated && (always || !body.is_empty()) {
        let _ = write!(head, "{CONTENT_LENGTH}: {}{LINE_END}", body.len());
    }
    head.push_str(LINE_END);
    out.put_slice(head.as_bytes());
    out.put_slice(body);
}

/// 向 `out` 追加一条请求的字节。没有正文且未给出长度头时不写长度头。
pub fn encode_request(request: &Request, out: &mut BytesMut) {
    let mut head = String::new();
    let _ = write!(
        head,
        "{} {} {}{LINE_END}",
        request.method,
        request.uri,
        request.version.name()
    );
    finish(head, &request.headers, &request.body, false, out);
}

/// 向 `out` 追加一条应答的字节。应答总是带有长度头，没有正文时写 0：对端无需猜测该应答是否有正文。
pub fn encode_response(response: &Response, out: &mut BytesMut) {
    let mut head = String::new();
    let _ = write!(
        head,
        "{} {} {}{LINE_END}",
        response.version.name(),
        response.status,
        response.reason
    );
    finish(head, &response.headers, &response.body, true, out);
}

/// 一条报文无法读取。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 头部超出 [`MAX_HEAD`]。
    HeadTooLong,
    /// 长度头给出的正文长度超出 [`MAX_BODY`]。
    BodyTooLong,
    /// 起始行、某一条头或长度头格式不符。
    Malformed,
}

/// 一条报文的头部已读完、正文尚未到齐时记录的内容：起始行、各条头、正文的长度。
struct Head {
    start: String,
    headers: Headers,
    length: usize,
}

/// 起始行之外读出的部分。
struct Parsed {
    start: String,
    headers: Headers,
    body: Bytes,
}

/// 一条报文：请求或应答。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Request(Request),
    Response(Response),
}

fn request(parsed: Parsed) -> Result<Request, Error> {
    let mut parts = parsed.start.split(' ');
    let method = parts.next().filter(|method| !method.is_empty());
    let version = parts.next_back().and_then(Version::named);
    let uri = parts.collect::<Vec<_>>().join(" ");
    match (method, version) {
        (Some(method), Some(version)) if !uri.is_empty() => Ok(Request {
            method: method.to_string(),
            uri,
            headers: parsed.headers,
            body: parsed.body,
            version,
        }),
        _ => Err(Error::Malformed),
    }
}

fn response(parsed: Parsed) -> Result<Response, Error> {
    let mut parts = parsed.start.splitn(3, ' ');
    let version = parts.next().and_then(Version::named);
    let status = parts.next().and_then(|status| status.parse().ok());
    match (version, status) {
        (Some(version), Some(status)) => Ok(Response {
            status,
            reason: parts.next().unwrap_or_default().to_string(),
            headers: parsed.headers,
            body: parsed.body,
            version,
        }),
        _ => Err(Error::Malformed),
    }
}

/// 累积一条连接上到达的字节，并逐条取出报文。
///
/// 出错时报告一次，已到达的字节随之丢弃，此后也不再接收字节：此后不再给出任何报文。
#[derive(Default)]
pub struct Decoder {
    buffer: BytesMut,
    /// 缓冲中此位置之前的字节已经查找过，其中没有头部的结尾。
    searched: usize,
    /// 头部已读完并从缓冲中取出、正文尚未到齐的报文。
    head: Option<Head>,
    failed: bool,
}

impl Decoder {
    pub fn new() -> Self {
        Decoder::default()
    }

    /// 到达一段字节。
    pub fn push(&mut self, bytes: &[u8]) {
        if !self.failed {
            self.buffer.extend_from_slice(bytes);
        }
    }

    /// 已到达、尚未解析为报文的字节数。
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// 取走已到达、尚未解析为报文的字节。读到一半的报文（头部已读完、正文未到齐）作废。
    ///
    /// 连接中途改变格式（此后的字节须先解密）时，把已收到的剩余字节取出另行处理。
    pub fn take_rest(&mut self) -> BytesMut {
        self.head = None;
        self.searched = 0;
        mem::take(&mut self.buffer)
    }

    /// 已到齐的下一条请求。不足一条时为 `Ok(None)`。
    pub fn poll_request(&mut self) -> Result<Option<Request>, Error> {
        self.poll(request)
    }

    /// 已到齐的下一条应答。不足一条时为 `Ok(None)`。
    pub fn poll_response(&mut self) -> Result<Option<Response>, Error> {
        self.poll(response)
    }

    /// 已到齐的下一条报文，是请求还是应答由起始行决定：以协议名开头的是应答。不足一条时为 `Ok(None)`。
    ///
    /// 一条连接上双方都发送请求时，对端的请求与它对本端请求的应答混合到达。
    pub fn poll_message(&mut self) -> Result<Option<Message>, Error> {
        self.poll(|parsed| {
            let first = parsed.start.split(' ').next().unwrap_or_default();
            if Version::named(first).is_some() {
                response(parsed).map(Message::Response)
            } else {
                request(parsed).map(Message::Request)
            }
        })
    }

    fn poll<T>(
        &mut self,
        finish: impl FnOnce(Parsed) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let polled = self.cut().and_then(|parsed| parsed.map(finish).transpose());
        if polled.is_err() {
            self.failed = true;
            self.buffer.clear();
            self.head = None;
        }
        polled
    }

    /// 从缓冲中切出一条完整的报文：先是头部，头部读完之后等待正文到齐。
    fn cut(&mut self) -> Result<Option<Parsed>, Error> {
        if self.head.is_none() {
            self.head = self.cut_head()?;
        }
        let Some(head) = self.head.take_if(|head| self.buffer.len() >= head.length) else {
            return Ok(None);
        };
        Ok(Some(Parsed {
            start: head.start,
            headers: head.headers,
            body: self.buffer.split_to(head.length).freeze(),
        }))
    }

    /// 缓冲中有完整的头部时读出，并从缓冲中取走。
    ///
    /// 查找头部的结尾时，上一次查找过的部分不再查找（结尾可能跨越两次到达的字节，因此回退几个字节）：
    /// 头部逐字节到达时，同样只扫描一次。
    fn cut_head(&mut self) -> Result<Option<Head>, Error> {
        let from = self.searched.saturating_sub(HEAD_END.len() - 1);
        let found = self
            .buffer
            .get(from..)
            .and_then(|rest| rest.windows(HEAD_END.len()).position(|w| w == HEAD_END));
        let Some(head_len) = found.map(|at| from + at) else {
            self.searched = self.buffer.len();
            // 头部恰好达到上限、结尾还差几个字节未到达时，不视为超出上限。
            return if self.buffer.len() >= MAX_HEAD + HEAD_END.len() {
                Err(Error::HeadTooLong)
            } else {
                Ok(None)
            };
        };
        if head_len > MAX_HEAD {
            return Err(Error::HeadTooLong);
        }
        let mut head = self.buffer.split_to(head_len + HEAD_END.len());
        head.truncate(head_len);
        self.searched = 0;
        let head = core::str::from_utf8(&head).map_err(|_| Error::Malformed)?;
        if head.split(LINE_END).any(|line| line.contains(['\r', '\n'])) {
            return Err(Error::Malformed);
        }
        let mut lines = head.split(LINE_END);
        let start = lines.next().unwrap_or_default().to_string();
        let mut headers = Headers::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(Error::Malformed)?;
            let name = name.trim_matches([' ', '\t']);
            if name.is_empty() {
                return Err(Error::Malformed);
            }
            headers.add(name, value.trim_matches([' ', '\t']));
        }
        let length = match headers.get(CONTENT_LENGTH) {
            Some(length) => length.parse().map_err(|_| Error::Malformed)?,
            None => 0,
        };
        if length > MAX_BODY {
            return Err(Error::BodyTooLong);
        }
        Ok(Some(Head {
            start,
            headers,
            length,
        }))
    }
}
