//! 控制连接：手机建立的、用于提出各种请求的连接。
//!
//! 请求与应答采用 RTSP 的格式，正文是 TLV8（配对、验证）或二进制属性列表（其余）。验证通过之后，
//! 该连接上两个方向的字节均加密（见 [`crate::secure`]）；验证最后一步的应答仍为明文。
//!
//! | 方法与路径 | 接受的时机 | 处理 |
//! | --- | --- | --- |
//! | `OPTIONS` | 任何时候 | 应答此处支持的各种方法 |
//! | `POST /pair-setup` | 加密之前 | 配对的一步 |
//! | `POST /pair-verify` | 加密之前 | 验证的一步 |
//! | `POST /auth-setup` | 任何时候 | 会话内的配件认证（见 [`crate::attest`]）：交给上层向配件身份取证书与签名；上层此刻不受理时应答 501 |
//! | `GET /info`、`POST /info` | 任何时候 | 交给上层：能力表 |
//! | `SETUP` | 加密之后 | 交给上层：建立会话或打开若干路流 |
//! | `RECORD` | 加密之后 | 交给上层：开始 |
//! | `POST /feedback` | 任何时候 | 交给上层：各路流的近况 |
//! | `POST /command` | 加密之后 | 交给上层：手机的一条命令 |
//! | `TEARDOWN` | 任何时候 | 交给上层：关闭若干路流或整个会话 |
//! | 其余 | 任何时候 | 应答 501 |
//!
//! 请求按顺序逐条处理：配对、验证交出的计算尚未返回，配件身份或上层尚未答复时，暂不处理下一条请求，
//! 其间到达的字节予以保留，至多保留 [`MOST_HELD`]。
//! 不应在当前阶段出现的请求、无法解析的报文与正文、无法解密的帧、超出保留上限的字节，均使该连接到此结束。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverControl.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::mem;

use box_entropy::Random;
use bytes::{Bytes, BytesMut};

use crate::attest::{self, Exchange};
use crate::pairing::setup::{Fresh, Paired, Setup};
use crate::pairing::verify::{Verified, Verify};
use crate::pairing::{self, Identity, Phones, Step, Work, Worked};
use crate::plist::{self, Value};
use crate::rtsp::{self, encode_response, Headers, Request, Response, Version};
use crate::secure::{self, Channel, Opener, Sealer};
use crate::srp;

const SERVER: &str = "CastLink/1.0";
const METHODS: &str = "OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN";
const PLIST: &str = "application/x-apple-binary-plist";
const TLV8: &str = "application/pairing+tlv8";
/// 没有正文，或未指明正文类型的应答所填写的内容类型。
const UNSPECIFIED: &str = "application/octet-stream";

/// 上一条请求尚未处理完毕时，手机继续发来的字节的保留上限。
pub const MOST_HELD: usize = 64 * 1024;

/// 配对与验证所需的、各条连接共用的数据。
pub struct Keys<'a> {
    /// 配件的长期身份。
    pub identity: &'a Identity,
    /// 配对口令。
    pub pin: &'a str,
    /// 已配对的手机。
    pub known: &'a Phones,
    /// 此刻是否受理会话内的配件认证。不受理时应答 501，与配件身份无法给出答复时相同，
    /// 不为该请求做任何计算，也不读取它的正文。
    pub attesting: bool,
}

/// 手机的一条请求，须由上层答复。
#[derive(Clone, Debug, PartialEq)]
pub enum Asked {
    /// 请求能力表。
    Info,
    /// 建立会话，或打开若干路流；正文是手机的要求。
    Setup(Value),
    /// 开始。
    Record,
    /// 查询各路流的近况。
    Feedback,
    /// 手机的一条命令。
    Command(Value),
    /// 关闭若干路流；没有正文、正文无法解析或连接尚未验证时表示整个会话。
    Teardown(Option<Value>),
}

/// 该连接到此结束的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 报文或正文无法解析。
    Malformed,
    /// 请求不应在当前阶段出现：验证通过之前收到了只在其后接受的请求，或加密之后又收到配对、验证。
    OutOfTurn,
    /// 加密的帧无法解密。
    Authentication,
    /// 加密帧的计数已耗尽。
    CounterExhausted,
    /// 上一条请求尚未处理完毕，继续发来的字节超过了 [`MOST_HELD`]。
    Flooded,
}

impl From<rtsp::Error> for Failure {
    fn from(_: rtsp::Error) -> Self {
        Failure::Malformed
    }
}

impl From<plist::Error> for Failure {
    fn from(_: plist::Error) -> Self {
        Failure::Malformed
    }
}

impl From<secure::Error> for Failure {
    fn from(error: secure::Error) -> Self {
        match error {
            secure::Error::Authentication => Failure::Authentication,
            secure::Error::CounterExhausted => Failure::CounterExhausted,
        }
    }
}

/// 该连接要求上层执行的一件事。
pub enum Event {
    /// 把这些字节发送给手机。
    Send(Bytes),
    /// 执行该计算，结果交给 [`Control::worked`]。
    Work(Box<Work>),
    /// 一部手机完成了配对。
    Paired(Paired),
    /// 验证通过：该连接此后加密，各条流的密钥由此处的共享值派生。
    Verified(Verified),
    /// 手机要求会话内的配件认证：向配件身份取证书与对这份摘要的签名，结果交给 [`Control::attested`]。
    Attest([u8; attest::KEY]),
    /// 手机的一条请求，答复交给 [`Control::answer`]。
    Asked(Asked),
    /// 该连接到此结束，应予关闭。只报告一次，此后不再有其他事件。
    Failed(Failure),
}

/// 为一条请求生成应答所需的信息。
pub(crate) struct Reply {
    version: Version,
    cseq: Option<String>,
    options: bool,
}

impl Reply {
    pub(crate) fn to(request: &Request) -> Self {
        Reply {
            version: request.version,
            cseq: request.headers.get("CSeq").map(ToString::to_string),
            options: request.method == "OPTIONS",
        }
    }

    /// 应答的字节。`body` 是正文的内容类型与正文。头部各项及其顺序固定：`Server`、`Content-Length`、
    /// `Content-Type`；请求带有 `CSeq` 时原样返回；对 `OPTIONS` 另列出支持的方法。
    pub(crate) fn written(
        &self,
        status: u16,
        reason: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> BytesMut {
        let (kind, body) = body.unwrap_or((UNSPECIFIED, Vec::new()));
        let mut headers = Headers::new();
        headers.add("Server", SERVER);
        headers.add("Content-Length", &body.len().to_string());
        headers.add("Content-Type", kind);
        if let Some(cseq) = &self.cseq {
            headers.add("CSeq", cseq);
        }
        if self.options {
            headers.add("Public", METHODS);
        }
        let response = Response {
            status,
            reason: reason.to_string(),
            headers,
            body: Bytes::from(body),
            version: self.version,
        };
        let mut wire = BytesMut::new();
        encode_response(&response, &mut wire);
        wire
    }
}

/// 正在等待的事项；等到之前不处理下一条请求。
enum Waiting {
    Nothing,
    /// 配对的一次计算。
    Setup(Reply),
    /// 验证的一次计算。
    Verify(Reply),
    /// 配件身份给出的证书与签名。
    Attest(Reply, Exchange),
    /// 上层对一条请求的答复。
    Answer(Reply),
}

/// 一条控制连接。
///
/// 收到的字节交给 [`push`](Control::push)，然后反复调用 [`poll`](Control::poll) 直到它返回 `None`，
/// 并逐项执行它给出的事件。
pub struct Control {
    requests: rtsp::Decoder,
    /// 验证通过之后才有：发送一侧与接收一侧。
    sealed: Option<(Sealer, Opener)>,
    setup: Setup,
    verify: Verify,
    waiting: Waiting,
    events: VecDeque<Event>,
    failed: bool,
}

impl Default for Control {
    fn default() -> Self {
        Control::new()
    }
}

impl Control {
    pub fn new() -> Self {
        Control {
            requests: rtsp::Decoder::new(),
            sealed: None,
            setup: Setup::new(),
            verify: Verify::new(),
            waiting: Waiting::Nothing,
            events: VecDeque::new(),
            failed: false,
        }
    }

    /// 送入一段收到的字节。
    pub fn push(&mut self, bytes: BytesMut) {
        match &mut self.sealed {
            Some((_, opener)) => opener.push(bytes),
            None => self.requests.push(&bytes),
        }
        let held = self.requests.buffered()
            + (self.sealed.as_ref()).map_or(0, |(_, opener)| opener.buffered());
        if !matches!(self.waiting, Waiting::Nothing) && held > MOST_HELD {
            self.settle(Err(Failure::Flooded));
        }
    }

    /// 下一件需要处理的事。没有时为 `None`：正在等待字节、计算的结果或上层的答复。
    pub fn poll(&mut self, keys: &Keys<'_>, random: &mut dyn Random) -> Option<Event> {
        if self.events.is_empty() && !self.failed && matches!(self.waiting, Waiting::Nothing) {
            let served = self.next_request().and_then(|request| {
                request.map_or(Ok(()), |request| self.serve(request, keys, random))
            });
            self.settle(served);
        }
        self.events.pop_front()
    }

    /// 交出的计算已完成。不是正在等待的结果时不处理。
    pub fn worked(&mut self, worked: Worked) {
        let done = match mem::replace(&mut self.waiting, Waiting::Nothing) {
            Waiting::Setup(reply) => match self.setup.worked(worked) {
                Some((body, paired)) => self.respond(&reply, Some((TLV8, body))).map(|()| {
                    self.events.extend(paired.map(Event::Paired));
                }),
                None => {
                    self.waiting = Waiting::Setup(reply);
                    Ok(())
                }
            },
            Waiting::Verify(reply) => match self.verify.worked(worked) {
                Some((body, verified)) => self.respond(&reply, Some((TLV8, body))).map(|()| {
                    if let Some(verified) = verified {
                        self.seal(verified);
                    }
                }),
                None => {
                    self.waiting = Waiting::Verify(reply);
                    Ok(())
                }
            },
            other => {
                self.waiting = other;
                Ok(())
            }
        };
        self.settle(done);
    }

    /// 配件身份对 [`Event::Attest`] 的答复：证书与签名。配件身份无法给出时为 `None`，应答 501，
    /// 与不支持该请求时相同。不在等待该答复时不处理。
    pub fn attested(&mut self, proof: Option<(&[u8], &[u8])>) {
        let (reply, exchange) = match mem::replace(&mut self.waiting, Waiting::Nothing) {
            Waiting::Attest(reply, exchange) => (reply, exchange),
            other => {
                self.waiting = other;
                return;
            }
        };
        let sent = match proof {
            Some((certificate, signature)) => {
                let body = exchange.response(certificate, signature);
                self.respond(&reply, Some((UNSPECIFIED, body)))
            }
            None => self.send(&reply, 501, "Not Implemented", None),
        };
        self.settle(sent);
    }

    /// 上层对 [`Event::Asked`] 的答复：有内容时编码为属性列表，没有时回复一个空的应答。不在等待答复时不处理。
    pub fn answer(&mut self, answer: Option<Value>) {
        let reply = match mem::replace(&mut self.waiting, Waiting::Nothing) {
            Waiting::Answer(reply) => reply,
            other => {
                self.waiting = other;
                return;
            }
        };
        let answered = answer
            .map(|value| plist::serialize(&value).map(|body| (PLIST, body.to_vec())))
            .transpose()
            .map_err(Failure::from)
            .and_then(|body| self.respond(&reply, body));
        self.settle(answered);
    }

    /// 验证通过：此后两个方向均加密。已收到但尚未解析为请求的字节是密文，交给接收一侧。
    fn seal(&mut self, verified: Verified) {
        let (sealer, mut opener) = secure::accessory(verified.shared.as_bytes(), Channel::Control);
        opener.push(self.requests.take_rest());
        self.sealed = Some((sealer, opener));
        self.events.push_back(Event::Verified(verified));
    }

    fn settle(&mut self, outcome: Result<(), Failure>) {
        if let Err(failure) = outcome {
            self.failed = true;
            self.waiting = Waiting::Nothing;
            self.events.push_back(Event::Failed(failure));
        }
    }

    fn next_request(&mut self) -> Result<Option<Request>, Failure> {
        if let Some((_, opener)) = &mut self.sealed {
            while let Some(plain) = opener.poll()? {
                self.requests.push(&plain);
            }
        }
        Ok(self.requests.poll_request()?)
    }

    fn serve(
        &mut self,
        request: Request,
        keys: &Keys<'_>,
        random: &mut dyn Random,
    ) -> Result<(), Failure> {
        let reply = Reply::to(&request);
        let path = request.uri.split('?').next().unwrap_or_default();
        let sealed = self.sealed.is_some();
        let asked = match (request.method.as_str(), path) {
            ("OPTIONS", _) => return self.respond(&reply, None),
            ("POST", "/pair-setup") if !sealed => {
                let mut fresh = Fresh {
                    salt: [0; srp::SALT],
                    secret: [0; srp::SECRET],
                };
                random.fill(&mut fresh.salt);
                random.fill(&mut fresh.secret);
                let step = self
                    .setup
                    .request(&request.body, keys.pin, keys.identity, fresh);
                return self.paired(step, reply, Waiting::Setup);
            }
            ("POST", "/pair-verify") if !sealed => {
                let mut fresh = [0; pairing::KEY];
                random.fill(&mut fresh);
                let step = self
                    .verify
                    .request(&request.body, keys.identity, keys.known, fresh);
                return self.paired(step, reply, Waiting::Verify);
            }
            ("POST", "/auth-setup") if !keys.attesting => {
                return self.send(&reply, 501, "Not Implemented", None);
            }
            ("POST", "/auth-setup") => {
                let mut secret = [0; attest::KEY];
                random.fill(&mut secret);
                let exchange = attest::exchange(&request.body, secret).ok_or(Failure::Malformed)?;
                self.events.push_back(Event::Attest(exchange.challenge()));
                self.waiting = Waiting::Attest(reply, exchange);
                return Ok(());
            }
            ("GET" | "POST", "/info") => Asked::Info,
            ("SETUP", _) if sealed => Asked::Setup(plist::parse(&request.body)?),
            ("RECORD", _) if sealed => Asked::Record,
            ("POST", "/feedback") => Asked::Feedback,
            ("POST", "/command") if sealed => Asked::Command(plist::parse(&request.body)?),
            // 验证之前的连接不属于任何呼叫，其结束请求的正文不读取。
            ("TEARDOWN", _) if !sealed => Asked::Teardown(None),
            ("TEARDOWN", _) => Asked::Teardown(plist::parse(&request.body).ok()),
            ("SETUP" | "RECORD", _) | ("POST", "/pair-setup" | "/pair-verify" | "/command") => {
                return Err(Failure::OutOfTurn)
            }
            _ => return self.send(&reply, 501, "Not Implemented", None),
        };
        self.waiting = Waiting::Answer(reply);
        self.events.push_back(Event::Asked(asked));
        Ok(())
    }

    /// 配对或验证的一步：可以立即应答时发送应答，需要计算时交出计算并等待结果。
    fn paired(
        &mut self,
        step: Step,
        reply: Reply,
        waiting: fn(Reply) -> Waiting,
    ) -> Result<(), Failure> {
        match step {
            Step::Reply(body) => self.respond(&reply, Some((TLV8, body))),
            Step::Work(work) => {
                self.waiting = waiting(reply);
                self.events.push_back(Event::Work(work));
                Ok(())
            }
        }
    }

    /// 回复 200。`body` 是正文的内容类型与正文。
    fn respond(&mut self, reply: &Reply, body: Option<(&str, Vec<u8>)>) -> Result<(), Failure> {
        self.send(reply, 200, "OK", body)
    }

    fn send(
        &mut self,
        reply: &Reply,
        status: u16,
        reason: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<(), Failure> {
        let mut wire = reply.written(status, reason, body);
        if let Some((sealer, _)) = &mut self.sealed {
            let mut frames = BytesMut::new();
            sealer.seal(&wire, &mut frames)?;
            wire = frames;
        }
        self.events.push_back(Event::Send(wire.freeze()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_way_a_sealed_frame_goes_wrong_has_its_own_reason() {
        assert_eq!(
            Failure::from(secure::Error::Authentication),
            Failure::Authentication
        );
        assert_eq!(
            Failure::from(secure::Error::CounterExhausted),
            Failure::CounterExhausted
        );
    }
}
