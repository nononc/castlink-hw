//! CarLife 的封包：六条通道与两种包头。只负责字节，不涉及连接。
//!
//! 车机为一次连接建立六条字节流，每条承载一条通道。命令通道与触控通道的包头为 8 字节：
//! 正文的长度（2 字节）、保留（2 字节）、消息号（4 字节）；其余四条通道的包头为 12 字节：
//! 正文的长度（4 字节）、时间戳（4 字节，以毫秒计）、消息号（4 字节）。各字段均为大端。
//!
//! 消息号的高 16 位是通道的编号；其下的一位（`0x8000`）置位时消息由车机发出，否则由手机发出。
//!
//! 包头声明的长度超出上限时报告错误：不为它等待数据，也不为它保留缓冲。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeFraming.swift` 写成；包头中的时间戳与消息号中
//! 表示发送一方的一位另参照 Apollo-DuerOS 中车机一侧的实现。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use box_types::Inbox;
use bytes::{BufMut, BytesMut};

/// 一次连接中的六条通道。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Channel {
    /// 命令：握手、协商与各项通知。
    Command,
    /// 画面。
    Video,
    /// 媒体的声音。
    Media,
    /// 导航播报的声音。
    Guidance,
    /// 语音的声音，以及车机麦克风的声音。
    Voice,
    /// 车机上的触控与按键。
    Touch,
}

impl Channel {
    /// 全部通道，依车机建立连接的先后。
    pub const ALL: [Channel; 6] = [
        Channel::Command,
        Channel::Video,
        Channel::Media,
        Channel::Guidance,
        Channel::Voice,
        Channel::Touch,
    ];

    /// 通道的编号，即该通道上各消息号的高 16 位。
    pub const fn number(self) -> u16 {
        match self {
            Channel::Command => 1,
            Channel::Video => 2,
            Channel::Media => 3,
            Channel::Guidance => 4,
            Channel::Voice => 5,
            Channel::Touch => 6,
        }
    }

    /// 消息号所属的通道。高 16 位不是任何通道的编号时没有。
    pub fn of(id: u32) -> Option<Channel> {
        Channel::ALL
            .into_iter()
            .find(|channel| u32::from(channel.number()) == id >> 16)
    }

    /// 该通道上包头的字节数。
    pub const fn header(self) -> usize {
        match self.layout() {
            Layout::Short => 8,
            Layout::Long => 12,
        }
    }

    const fn layout(self) -> Layout {
        match self {
            Channel::Command | Channel::Touch => Layout::Short,
            Channel::Video | Channel::Media | Channel::Guidance | Channel::Voice => Layout::Long,
        }
    }
}

/// 包头的两种格式。
#[derive(Clone, Copy)]
enum Layout {
    /// 8 字节：长度占 2 字节，其后 2 字节保留。
    Short,
    /// 12 字节：长度占 4 字节，其后 4 字节是时间戳。
    Long,
}

/// 消息号是否属于车机发出的消息。
pub const fn from_car(id: u32) -> bool {
    id & 0x8000 != 0
}

/// 一条收到的消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u32,
    /// 包头中的时间戳。8 字节的包头没有时间戳，取零。
    pub stamp: u32,
    pub body: BytesMut,
}

/// 正文的长度超出上限：发送时是包头的长度字段无法表示，接收时是超出了接收一方设定的上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// 向 `out` 追加一条消息的包头，正文共 `body` 字节，由调用方接在其后：正文已另成一段时不必再复制一次。
///
/// 8 字节的包头没有时间戳，`stamp` 不被写出。
pub fn header(
    channel: Channel,
    id: u32,
    stamp: u32,
    body: usize,
    out: &mut BytesMut,
) -> Result<(), TooLong> {
    match channel.layout() {
        Layout::Short => {
            out.put_u16(u16::try_from(body).map_err(|_| TooLong)?);
            out.put_u16(0);
        }
        Layout::Long => {
            out.put_u32(u32::try_from(body).map_err(|_| TooLong)?);
            out.put_u32(stamp);
        }
    }
    out.put_u32(id);
    Ok(())
}

/// 向 `out` 追加一条完整的消息：包头与正文。
pub fn encode(
    channel: Channel,
    id: u32,
    stamp: u32,
    body: &[u8],
    out: &mut BytesMut,
) -> Result<(), TooLong> {
    header(channel, id, stamp, body.len(), out)?;
    out.put_slice(body);
    Ok(())
}

/// 累积一条通道上到达的字节，并逐条取出消息。
pub struct Decoder {
    channel: Channel,
    most: usize,
    inbox: Inbox,
    /// 已报告过错误：此后到达的字节不再保留，也不再给出消息。
    failed: bool,
}

impl Decoder {
    /// `most` 是接受的正文的字节数上限。
    pub fn new(channel: Channel, most: usize) -> Self {
        Decoder {
            channel,
            most,
            inbox: Inbox::new(),
            failed: false,
        }
    }

    /// 送入到达的一段字节。
    pub fn push(&mut self, bytes: BytesMut) {
        if !self.failed {
            self.inbox.push(bytes);
        }
    }

    /// 已到达而尚未构成一条完整消息的字节数。
    pub fn pending(&self) -> usize {
        self.inbox.len()
    }

    /// 取出下一条完整的消息。尚不完整时返回 `None`。
    ///
    /// 包头声明的长度超出上限时报告一次错误，已到达的字节随即丢弃。
    pub fn poll(&mut self) -> Result<Option<Message>, TooLong> {
        let Some((length, stamp, id)) = self.front() else {
            return Ok(None);
        };
        let header = self.channel.header();
        let whole = header.checked_add(length).filter(|_| length <= self.most);
        let Some(whole) = whole else {
            self.failed = true;
            self.inbox.clear();
            return Err(TooLong);
        };
        let Some(mut message) = self.inbox.take(whole) else {
            return Ok(None);
        };
        let body = message.split_off(header);
        Ok(Some(Message { id, stamp, body }))
    }

    /// 最前面的包头中的三项：正文的长度、时间戳与消息号。包头尚未到齐时没有。
    fn front(&self) -> Option<(usize, u32, u32)> {
        match self.channel.layout() {
            Layout::Short => {
                let [l0, l1, _, _, i0, i1, i2, i3] = self.inbox.peek()?;
                let length = usize::from(u16::from_be_bytes([l0, l1]));
                Some((length, 0, u32::from_be_bytes([i0, i1, i2, i3])))
            }
            Layout::Long => {
                let [l0, l1, l2, l3, s0, s1, s2, s3, i0, i1, i2, i3] = self.inbox.peek()?;
                // 长度无法以本机的字长表示时，必然超出任何上限。
                let length = usize::try_from(u32::from_be_bytes([l0, l1, l2, l3]));
                Some((
                    length.unwrap_or(usize::MAX),
                    u32::from_be_bytes([s0, s1, s2, s3]),
                    u32::from_be_bytes([i0, i1, i2, i3]),
                ))
            }
        }
    }
}
