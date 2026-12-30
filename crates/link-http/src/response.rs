//! 应答的写出：状态行、正文的种类与长度，以及正文。
//!
//! 每个应答均附带几项固定的要求（[`STANDING`]）：应答之后关闭连接；浏览器不缓存，不猜测正文的种类；
//! 页面不得被其他页面嵌入，样式与脚本只取自本机，脚本只与本机往来，表单只提交给本机。

use alloc::format;
use alloc::string::String;

use bytes::{BufMut, Bytes, BytesMut};

use crate::request::Refusal;

/// 应答的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// 要求浏览器随后以 GET 打开另一个路径。
    SeeOther,
    BadRequest,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    TooLarge,
    NotImplemented,
    /// 此刻无法办理，稍后可以再试。
    Unavailable,
}

impl Status {
    /// 状态码。
    pub fn code(self) -> u16 {
        match self {
            Status::Ok => 200,
            Status::SeeOther => 303,
            Status::BadRequest => 400,
            Status::Forbidden => 403,
            Status::NotFound => 404,
            Status::MethodNotAllowed => 405,
            Status::TooLarge => 413,
            Status::NotImplemented => 501,
            Status::Unavailable => 503,
        }
    }

    /// 状态行中的说明。
    pub fn reason(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::SeeOther => "See Other",
            Status::BadRequest => "Bad Request",
            Status::Forbidden => "Forbidden",
            Status::NotFound => "Not Found",
            Status::MethodNotAllowed => "Method Not Allowed",
            Status::TooLarge => "Content Too Large",
            Status::NotImplemented => "Not Implemented",
            Status::Unavailable => "Service Unavailable",
        }
    }
}

impl From<Refusal> for Status {
    /// 请求不予采用时应答的状态。
    fn from(refusal: Refusal) -> Status {
        match refusal {
            Refusal::Malformed => Status::BadRequest,
            Refusal::TooLarge => Status::TooLarge,
            Refusal::Unsupported => Status::NotImplemented,
        }
    }
}

/// 网页。
pub const HTML: &str = "text/html; charset=utf-8";
/// 样式表。
pub const CSS: &str = "text/css; charset=utf-8";
/// 纯文本。
pub const TEXT: &str = "text/plain; charset=utf-8";
/// 脚本。
pub const SCRIPT: &str = "text/javascript; charset=utf-8";
/// JSON 的写法的数据。
pub const JSON: &str = "application/json";

/// 每个应答均附带的几个头。
pub const STANDING: &str = "Connection: close\r\n\
     Cache-Control: no-store\r\n\
     X-Content-Type-Options: nosniff\r\n\
     X-Frame-Options: DENY\r\n\
     Content-Security-Policy: default-src 'none'; style-src 'self'; script-src 'self'; \
     connect-src 'self'; form-action 'self'; frame-ancestors 'none'\r\n";

/// 一个应答。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: Status,
    /// 正文的种类，例如 [`HTML`]。
    pub kind: &'static str,
    pub body: Bytes,
    /// 浏览器随后应当打开的路径；没有时不写出。
    pub location: Option<&'static str>,
}

impl Response {
    /// 只有状态的应答：正文是状态行中的说明。
    pub fn bare(status: Status) -> Response {
        Response {
            status,
            kind: TEXT,
            body: Bytes::from_static(status.reason().as_bytes()),
            location: None,
        }
    }

    /// 一张网页。
    pub fn page(html: String) -> Response {
        Response {
            status: Status::Ok,
            kind: HTML,
            body: Bytes::from(html),
            location: None,
        }
    }

    /// 一份样式表。
    pub fn sheet(css: &'static str) -> Response {
        Response {
            status: Status::Ok,
            kind: CSS,
            body: Bytes::from_static(css.as_bytes()),
            location: None,
        }
    }

    /// 一段脚本。
    pub fn script(script: &'static str) -> Response {
        Response {
            status: Status::Ok,
            kind: SCRIPT,
            body: Bytes::from_static(script.as_bytes()),
            location: None,
        }
    }

    /// 一份供脚本读取的数据。
    pub fn data(json: String) -> Response {
        Response {
            status: Status::Ok,
            kind: JSON,
            body: Bytes::from(json),
            location: None,
        }
    }

    /// 要求浏览器随后以 GET 打开 `path`。用于应答一次提交：浏览器回到页面，刷新时不会重复提交。
    pub fn see(path: &'static str) -> Response {
        Response {
            location: Some(path),
            ..Response::bare(Status::SeeOther)
        }
    }

    /// 线上的字节。
    pub fn encode(&self) -> Bytes {
        let location = self.location.map(|path| format!("Location: {path}\r\n"));
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{}{STANDING}\r\n",
            self.status.code(),
            self.status.reason(),
            self.kind,
            self.body.len(),
            location.unwrap_or_default()
        );
        let mut wire = BytesMut::with_capacity(head.len() + self.body.len());
        wire.put_slice(head.as_bytes());
        wire.put_slice(&self.body);
        wire.freeze()
    }
}
