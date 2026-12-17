//! 控制会话中的消息。
//!
//! ```text
//! 消息：40 40 | 总长 2 字节大端 | 消息号 2 字节大端 | 参数 …
//! 参数：总长 2 字节大端 | 参数号 2 字节大端 | 值 …
//! ```
//!
//! 参数的值本身可以是一串参数（一组）。

use alloc::vec::Vec;
use core::fmt;

use bytes::{BufMut, Bytes, BytesMut};

/// 消息开头的两个字节。
const START: [u8; 2] = [0x40, 0x40];
const MESSAGE_HEADER: usize = 6;
const PARAM_HEADER: usize = 4;
/// 一条消息的总长的上限：总长占两个字节。
pub const MAX_MESSAGE: usize = 65_535;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 长度不足消息头，或开头不是消息的标记。
    Start,
    /// 消息头给出的总长与实际不符。
    Length,
    /// 某个参数给出的长度小于参数头，或超出剩余的字节。
    Param,
    /// 编码得到的消息或参数超过两个字节所能表示的长度。
    TooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Error::Start => "开头不是控制消息的标记",
            Error::Length => "消息头给出的总长与实际不符",
            Error::Param => "参数的长度不符",
            Error::TooLarge => "消息或参数超出可表示的长度",
        })
    }
}

impl core::error::Error for Error {}

/// 一个参数：参数号与值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub id: u16,
    pub value: Bytes,
}

impl Param {
    pub fn new(id: u16, value: &[u8]) -> Self {
        Param {
            id,
            value: Bytes::copy_from_slice(value),
        }
    }

    /// 值为一段文字加结尾的零。
    pub fn text(id: u16, text: &str) -> Self {
        let mut value = BytesMut::with_capacity(text.len() + 1);
        value.put_slice(text.as_bytes());
        value.put_u8(0);
        Param {
            id,
            value: value.freeze(),
        }
    }

    /// 值为一组参数。
    pub fn group(id: u16, children: &[Param]) -> Result<Self, Error> {
        let mut value = BytesMut::new();
        for child in children {
            child.encode(&mut value)?;
        }
        Ok(Param {
            id,
            value: value.freeze(),
        })
    }

    /// 把值解析为一组参数。
    pub fn children(&self) -> Result<Vec<Param>, Error> {
        params(self.value.clone())
    }

    fn encode(&self, out: &mut BytesMut) -> Result<(), Error> {
        let total = u16::try_from(PARAM_HEADER + self.value.len()).map_err(|_| Error::TooLarge)?;
        out.put_u16(total);
        out.put_u16(self.id);
        out.put_slice(&self.value);
        Ok(())
    }
}

/// 把一段字节解析为一串参数。各参数的值指向原来的字节段，不复制。
pub fn params(mut bytes: Bytes) -> Result<Vec<Param>, Error> {
    let mut params = Vec::new();
    while !bytes.is_empty() {
        let (total, id) = match bytes.first_chunk::<PARAM_HEADER>() {
            Some([t0, t1, i0, i1]) => (
                usize::from(u16::from_be_bytes([*t0, *t1])),
                u16::from_be_bytes([*i0, *i1]),
            ),
            None => return Err(Error::Param),
        };
        if total < PARAM_HEADER || total > bytes.len() {
            return Err(Error::Param);
        }
        let mut param = bytes.split_to(total);
        let value = param.split_off(PARAM_HEADER);
        params.push(Param { id, value });
    }
    Ok(params)
}

/// 一条控制消息：消息号与参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub params: Vec<Param>,
}

impl Message {
    pub fn new(id: u16, params: Vec<Param>) -> Self {
        Message { id, params }
    }

    /// 向 `out` 追加该消息。
    pub fn encode(&self, out: &mut BytesMut) -> Result<(), Error> {
        let body: usize = self
            .params
            .iter()
            .map(|param| PARAM_HEADER + param.value.len())
            .sum();
        let total = u16::try_from(MESSAGE_HEADER + body).map_err(|_| Error::TooLarge)?;
        out.reserve(usize::from(total));
        out.put_slice(&START);
        out.put_u16(total);
        out.put_u16(self.id);
        for param in &self.params {
            param.encode(out)?;
        }
        Ok(())
    }

    /// 解析一条消息。`bytes` 须恰为一条消息。
    pub fn decode(mut bytes: Bytes) -> Result<Message, Error> {
        let (total, id) = match bytes.first_chunk::<MESSAGE_HEADER>() {
            Some([s0, s1, t0, t1, i0, i1]) if [*s0, *s1] == START => (
                usize::from(u16::from_be_bytes([*t0, *t1])),
                u16::from_be_bytes([*i0, *i1]),
            ),
            _ => return Err(Error::Start),
        };
        if total != bytes.len() {
            return Err(Error::Length);
        }
        let body = bytes.split_off(MESSAGE_HEADER);
        Ok(Message {
            id,
            params: params(body)?,
        })
    }
}
