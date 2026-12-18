//! WebSocket（RFC 6455）：升级的握手，以及帧的读写。
//!
//! 一条 HTTP 连接经升级之后改为在两个方向上逐条传递消息。握手由客户端的一个 GET 请求与服务一侧的
//! `101` 应答组成（[`upgrade`]、[`switching`]）；此后的字节是帧（[`Decoder`]、[`header`]、[`masked`]）。
//!
//! - 不协商任何扩展与子协议：保留位须为零。
//! - 客户端发出的帧必须带掩码，服务一侧发出的帧不得带掩码；不符时按违反协议处理。
//! - 一条消息可以分为几帧到达，其间可以夹有控制帧；控制帧不得分片，正文至多 125 字节。
//! - 帧来自网络上的任意设备：一条消息的长度有上限，由读取的一方给出；超出时不予读取。
//!
//! 参照 CastLink 的 `Sources/Protocols/WebSocketCodec` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use alloc::vec::Vec;

use bytes::{BufMut, Bytes, BytesMut};
use sha1::{Digest, Sha1};

use crate::request::{Method, Request};

/// 计算应答的密钥时接在请求的密钥之后的固定文字。
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// 请求中的密钥的长度：十六个字节的 Base64。
const KEY: usize = 24;
/// 控制帧正文的字节数上限。
const MOST_CONTROL: usize = 125;
/// 一帧的头至多占用的字节数：两个字节，八个字节的长度，四个字节的掩码。
const MOST_HEADER: usize = 14;

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 标准字母表的 Base64，末尾以等号补齐。
fn base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let byte = |index: usize| u32::from(group.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for position in 0..4 {
            let sextet = (bits >> (18 - 6 * position)) & 0x3F;
            let letter = BASE64.get(sextet as usize).copied().unwrap_or(b'=');
            let present = position <= group.len();
            text.push(char::from(if present { letter } else { b'=' }));
        }
    }
    text
}

/// 应答中的 `Sec-WebSocket-Accept`：请求的密钥与一段固定文字相接之后的 SHA-1，以 Base64 写出。
pub fn accept(key: &str) -> String {
    let digest = Sha1::new().chain_update(key).chain_update(GUID);
    let digest: Vec<u8> = digest.finalize().into_iter().collect();
    base64(&digest)
}

/// 某个以逗号分隔的头中是否有该项，不区分大小写。
fn listed(request: &Request, name: &str, token: &str) -> bool {
    let named = request.headers.iter().filter(|(known, _)| known == name);
    let mut items = named.flat_map(|(_, value)| value.split(','));
    items.any(|item| item.trim().eq_ignore_ascii_case(token))
}

/// 该请求是否要求升级为 WebSocket：是则给出其中的密钥。
///
/// 须为 GET，`Upgrade` 中有 `websocket`，`Connection` 中有 `Upgrade`，版本为 13，
/// 密钥是十六个字节的 Base64。
pub fn upgrade(request: &Request) -> Option<&str> {
    let key = request.header("sec-websocket-key")?;
    let letters = key.as_bytes().split_last_chunk::<2>();
    let sound = key.len() == KEY
        && letters.is_some_and(|(head, tail)| {
            tail == b"==" && head.iter().all(|letter| BASE64.contains(letter))
        });
    let asked = request.method == Method::Get
        && listed(request, "upgrade", "websocket")
        && listed(request, "connection", "upgrade")
        && request.header("sec-websocket-version") == Some("13");
    (asked && sound).then_some(key)
}

/// 同意升级的应答。其后该连接上的字节均为帧。
pub fn switching(key: &str) -> Bytes {
    let accept = accept(key);
    let mut wire = BytesMut::new();
    wire.put_slice(
        b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
    );
    wire.put_slice(b"Sec-WebSocket-Accept: ");
    wire.put_slice(accept.as_bytes());
    wire.put_slice(b"\r\n\r\n");
    wire.freeze()
}

/// 帧的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opcode {
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl Opcode {
    fn number(self) -> u8 {
        match self {
            Opcode::Text => 0x1,
            Opcode::Binary => 0x2,
            Opcode::Close => 0x8,
            Opcode::Ping => 0x9,
            Opcode::Pong => 0xA,
        }
    }
}

/// 读取的一方在连接中的角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 服务一侧：到达的帧必须带掩码。
    Server,
    /// 客户端：到达的帧不得带掩码。
    Client,
}

/// 到达的一条消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Bytes),
    Ping(Bytes),
    Pong(Bytes),
    /// 对端要求关闭。
    Close,
}

/// 到达的字节不予读取的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Violation {
    /// 帧不符合协议。
    Protocol,
    /// 一条消息超出上限。
    TooLarge,
    /// 文本消息不是 UTF-8。
    NotText,
}

/// 一帧的头中与正文无关的部分。
struct Head {
    last: bool,
    opcode: u8,
    /// 头占用的字节数。
    len: usize,
    payload: usize,
    mask: Option<[u8; 4]>,
}

/// 帧的读取器：追加到达的字节，逐条取出消息。
pub struct Decoder {
    role: Role,
    /// 一条消息的字节数上限。
    limit: usize,
    buffer: BytesMut,
    /// 尚未到齐的一条分片消息：是否为文本，以及已到达的正文。
    partial: Option<(bool, BytesMut)>,
    /// 已出错或对端已要求关闭：不再读取。
    done: bool,
}

impl Decoder {
    /// `limit` 是一条消息的字节数上限。
    pub fn new(role: Role, limit: usize) -> Self {
        Decoder {
            role,
            limit,
            buffer: BytesMut::new(),
            partial: None,
            done: false,
        }
    }

    /// 追加到达的字节。出错或对端要求关闭之后到达的字节不予保留。
    pub fn push(&mut self, bytes: &[u8]) {
        if !self.done {
            self.buffer.extend_from_slice(bytes);
        }
    }

    /// 已到达而尚未归入消息的字节数。
    pub fn pending(&self) -> usize {
        let partial = self.partial.as_ref().map_or(0, |(_, body)| body.len());
        self.buffer.len() + partial
    }

    /// 读出一帧的头；尚未到齐时为 `Ok(None)`。
    fn head(&self) -> Result<Option<Head>, Violation> {
        let (Some(first), Some(second)) = (self.buffer.first(), self.buffer.get(1)) else {
            return Ok(None);
        };
        let (last, opcode) = (first & 0x80 != 0, first & 0x0F);
        let masked = second & 0x80 != 0;
        if first & 0x70 != 0 || masked != (self.role == Role::Server) {
            return Err(Violation::Protocol);
        }
        let (extra, short) = match second & 0x7F {
            126 => (2, None),
            127 => (8, None),
            short => (0, Some(usize::from(short))),
        };
        let len = 2 + extra + if masked { 4 } else { 0 };
        let Some(rest) = self.buffer.get(2..len) else {
            return Ok(None);
        };
        let (wide, mask) = rest.split_at_checked(extra).unwrap_or((rest, &[]));
        let wide = wide
            .iter()
            .fold(0u64, |sum, byte| sum << 8 | u64::from(*byte));
        // 八个字节的长度的最高位须为零。
        if wide >> 63 != 0 {
            return Err(Violation::Protocol);
        }
        // 无法表示的长度必然超出上限。
        let payload = short.map_or(usize::try_from(wide), Ok);
        let payload = payload.map_err(|_| Violation::TooLarge)?;
        // 长度须以最短的写法给出。
        let shortest = match extra {
            2 => payload >= 126,
            8 => payload > usize::from(u16::MAX),
            _ => true,
        };
        if !shortest {
            return Err(Violation::Protocol);
        }
        let mask = <[u8; 4]>::try_from(mask).ok();
        Ok(Some(Head {
            last,
            opcode,
            len,
            payload,
            mask,
        }))
    }

    /// 取出下一条已到齐的消息；没有时为 `Ok(None)`。
    ///
    /// 到达的字节不予读取时返回原因，此后不再读取：已到达的字节被丢弃，其后到达的不予保留，
    /// 再次调用为 `Ok(None)`。对端要求关闭之后同样如此。
    pub fn take(&mut self) -> Result<Option<Message>, Violation> {
        let read = self.read();
        if matches!(read, Err(_) | Ok(Some(Message::Close))) {
            self.done = true;
            self.buffer.clear();
            self.partial = None;
        }
        read
    }

    fn read(&mut self) -> Result<Option<Message>, Violation> {
        loop {
            let Some(head) = self.head()? else {
                return Ok(None);
            };
            let control = head.opcode >= 0x8;
            if control && (!head.last || head.payload > MOST_CONTROL) {
                return Err(Violation::Protocol);
            }
            let held = self.partial.as_ref().map_or(0, |(_, body)| body.len());
            if !control && held.saturating_add(head.payload) > self.limit {
                return Err(Violation::TooLarge);
            }
            if self.buffer.len() < head.len.saturating_add(head.payload) {
                return Ok(None);
            }
            let _ = self.buffer.split_to(head.len);
            let mut payload = self.buffer.split_to(head.payload);
            if let Some(mask) = head.mask {
                for (byte, key) in payload.iter_mut().zip(mask.iter().cycle()) {
                    *byte ^= key;
                }
            }
            let message = match (head.opcode, self.partial.take()) {
                (0x8, partial) => {
                    self.partial = partial;
                    Message::Close
                }
                (0x9, partial) => {
                    self.partial = partial;
                    Message::Ping(payload.freeze())
                }
                (0xA, partial) => {
                    self.partial = partial;
                    Message::Pong(payload.freeze())
                }
                (0x1 | 0x2, None) if head.last => whole(head.opcode == 0x1, payload)?,
                (0x1 | 0x2, None) => {
                    self.partial = Some((head.opcode == 0x1, payload));
                    continue;
                }
                (0x0, Some((text, mut body))) => {
                    body.unsplit(payload);
                    if !head.last {
                        self.partial = Some((text, body));
                        continue;
                    }
                    whole(text, body)?
                }
                // 未知的种类；分片尚未结束时开始了另一条消息；没有分片在进行时到达了后续的一片。
                _ => return Err(Violation::Protocol),
            };
            return Ok(Some(message));
        }
    }
}

/// 一条到齐的数据消息。
fn whole(text: bool, body: BytesMut) -> Result<Message, Violation> {
    if !text {
        return Ok(Message::Binary(body.freeze()));
    }
    let text = String::from_utf8(body.to_vec()).map_err(|_| Violation::NotText)?;
    Ok(Message::Text(text))
}

/// 头的前两个字节之后的长度。
fn length(wire: &mut BytesMut, len: usize, mask: u8) {
    match (u8::try_from(len), u16::try_from(len)) {
        (Ok(short), _) if short < 126 => wire.put_u8(mask | short),
        (_, Ok(medium)) => {
            wire.put_u8(mask | 126);
            wire.put_u16(medium);
        }
        _ => {
            wire.put_u8(mask | 127);
            wire.put_u64(len as u64);
        }
    }
}

/// 服务一侧发出的一帧的头：一条不分片的消息，其后是 `len` 个字节的正文，不带掩码。
///
/// 正文由调用方另行给出，因而不必复制。
pub fn header(opcode: Opcode, len: usize) -> Bytes {
    let mut wire = BytesMut::with_capacity(MOST_HEADER);
    wire.put_u8(0x80 | opcode.number());
    length(&mut wire, len, 0);
    wire.freeze()
}

/// 客户端发出的一帧：一条不分片的消息，正文以 `key` 为掩码。
pub fn masked(opcode: Opcode, payload: &[u8], key: [u8; 4]) -> Bytes {
    let mut wire = BytesMut::with_capacity(MOST_HEADER + payload.len());
    wire.put_u8(0x80 | opcode.number());
    length(&mut wire, payload.len(), 0x80);
    wire.put_slice(&key);
    let hidden = payload.iter().zip(key.iter().cycle());
    wire.extend(hidden.map(|(byte, key)| byte ^ key));
    wire.freeze()
}
