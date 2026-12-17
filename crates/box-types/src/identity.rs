//! 配件身份：证明转接盒是一件经过认证的配件所需的证书与签名。
//!
//! 证书与私钥不在状态机之内。需要它们的状态机经该边界提出要求，由其下的一层（认证芯片、远程签名服务）答复。
//! 答复可能很慢，也可能失败。

use core::convert::Infallible;

use bytes::Bytes;

use crate::machine::Boundary;

/// 配件身份的边界。没有可拉取的通道。
///
/// 报告按要求提出的先后给出，一项要求恰好对应一项报告。
pub enum Identity {}

impl Boundary for Identity {
    type Request = Request;
    type Notice = Notice;
    type Lane = Infallible;
}

/// 向提供身份的一层提出的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// 请求配件的证书。
    Certificate,
    /// 请求对 `challenge` 的签名。
    Sign { challenge: Bytes },
}

/// 提供身份的一层给出的报告。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// [`Request::Certificate`] 的结果。
    Certificate(Bytes),
    /// [`Request::Sign`] 的结果。
    Signature(Bytes),
    /// 最早的一项尚未答复的要求无法完成。
    Unavailable,
}
