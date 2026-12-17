//! 事件通道：手机连接到配件事件端口的连接，两个方向均加密（见 [`crate::secure`]）。
//!
//! 在该连接上由配件发送请求、手机应答：每条命令是一条 `POST /command`，正文是属性列表，头部依次为内容类型、
//! 正文长度、序号，序号由配件从 1 开始递增。手机偶尔也在该连接上发送请求，配件立即回复一个空的应答。
//!
//! | 命令 | 正文 |
//! | --- | --- |
//! | 输入设备的一份报告 | `type` 为 `hidSendReport`，`uuid` 为设备的编号，`hidReport` 为报告 |
//! | 请求一个关键帧 | `type` 为 `forceKeyFrame` |
//! | 昼夜模式 | `type` 为 `setNightMode`，`params` 中有 `nightMode` |
//! | 语音键 | `type` 为 `requestSiri`，`params` 中有 `siriAction`：2 表示按下，3 表示松开 |
//! | 接管、归还主声音 | 见 [`crate::modes`] |
//!
//! 命令排队发送。发送速度不足时：纯移动的触控报告只保留最新的一份；已有关键帧请求在排队时不再加入第二条；
//! 昼夜模式只保留最新的一条。其他命令全部保留。排队的命令过多表明手机不再接收，该连接到此结束。
//!
//! 参照 CastLink 的 `Sources/MediaSources/CarPlayLoopback/EventBox.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::vec::Vec;

use bytes::{Bytes, BytesMut};

use crate::control::Reply;
use crate::hid::{Click, Device};
use crate::modes;
use crate::plist::{self, Value};
use crate::rtsp::{self, encode_request, Headers, Message, Request, Version};
use crate::secure::{self, Channel, Opener, Sealer};
use crate::touch::Update;

/// 排队待发送的命令数量上限。
pub const MOST_WAITING: usize = 64;

const PLIST: &str = "application/x-apple-binary-plist";

/// 该连接到此结束的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 手机发来的报文无法解析。
    Malformed,
    /// 加密的帧无法解密。
    Authentication,
    /// 加密帧的计数已耗尽。
    CounterExhausted,
    /// 排队待发送的命令过多：手机不再接收。
    Stalled,
}

impl From<rtsp::Error> for Failure {
    fn from(_: rtsp::Error) -> Self {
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

/// 排队中的一条命令能否被其后到来的命令替换。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 不能。
    Plain,
    /// 纯移动的触控报告：紧随其后的另一份纯移动报告替换它。有手指按下或抬起时，会有一份不可替换的报告排在
    /// 它之后，因此相邻的两份纯移动报告中处于按下状态的触点总是相同的。
    Move,
    /// 关键帧请求：已有一条在排队时不再加入。
    Keyframe,
    /// 昼夜模式：其后到来的替换它。
    Night,
}

enum Waiting {
    /// 一条命令的正文。
    Command(Kind, Vec<u8>),
    /// 对手机请求的应答，已完整编码。
    Reply(BytesMut),
}

/// 一条事件通道。
pub struct Events {
    sealer: Sealer,
    opener: Opener,
    messages: rtsp::Decoder,
    /// 已发送的命令中最大的序号。
    sequence: u32,
    waiting: VecDeque<Waiting>,
}

impl Events {
    /// 手机已连接事件端口。第一条命令通知当前的昼夜模式；配件持有主声音时，第二条命令接管主声音。
    pub fn new(shared: &[u8], night: bool, holds_main_audio: bool) -> Self {
        let (sealer, opener) = secure::accessory(shared, Channel::Events);
        let mut events = Events {
            sealer,
            opener,
            messages: rtsp::Decoder::new(),
            sequence: 0,
            waiting: VecDeque::new(),
        };
        events.push(Kind::Night, &night_mode(night));
        if holds_main_audio {
            events.push(Kind::Plain, &modes::take_main_audio());
        }
        events
    }

    /// 触控屏的一份报告。
    pub fn touched(&mut self, update: &Update) -> Result<(), Failure> {
        let command = report(Device::Touch, &update.report);
        if !update.pure_move {
            return self.queue(Kind::Plain, &command);
        }
        if update.keeps_previous || !self.replace_last(Kind::Move, &command) {
            return self.queue(Kind::Move, &command);
        }
        Ok(())
    }

    /// 排在最后的是否为一份纯移动的触控报告：是时，下一份纯移动的报告可能替换它。
    pub fn last_is_a_move(&self) -> bool {
        matches!(self.waiting.back(), Some(Waiting::Command(Kind::Move, _)))
    }

    /// 按一次键或旋钮转动一格：先报告按下，随即报告归位。
    pub fn clicked(&mut self, click: Click) -> Result<(), Failure> {
        self.queue(Kind::Plain, &report(click.device, click.pressed))?;
        self.queue(Kind::Plain, &report(click.device, click.released))
    }

    /// 触控屏上的手指全部作废：报告一份所有触点均已抬起的报告。
    pub fn released(&mut self, report_all_up: &[u8]) -> Result<(), Failure> {
        self.queue(Kind::Plain, &report(Device::Touch, report_all_up))
    }

    /// 向手机请求一个关键帧。
    pub fn keyframe(&mut self) -> Result<(), Failure> {
        let asked = self
            .waiting
            .iter()
            .any(|waiting| matches!(waiting, Waiting::Command(Kind::Keyframe, _)));
        if asked {
            return Ok(());
        }
        let command = Value::dict([("type", Value::string("forceKeyFrame"))]);
        self.queue(Kind::Keyframe, &command)
    }

    /// 车机界面的昼夜模式发生变化。
    pub fn night(&mut self, night: bool) -> Result<(), Failure> {
        let command = night_mode(night);
        let waiting = self.waiting.iter_mut().find_map(|waiting| match waiting {
            Waiting::Command(Kind::Night, body) => Some(body),
            _ => None,
        });
        match waiting {
            Some(body) => {
                *body = encoded(&command);
                Ok(())
            }
            None => self.queue(Kind::Night, &command),
        }
    }

    /// 语音键按下或松开。
    pub fn siri(&mut self, pressed: bool) -> Result<(), Failure> {
        let action = if pressed { 2 } else { 3 };
        let command = Value::dict([
            ("type", Value::string("requestSiri")),
            (
                "params",
                Value::dict([("siriAction", Value::integer(action))]),
            ),
        ]);
        self.queue(Kind::Plain, &command)
    }

    /// 配件接管或归还主声音。
    pub fn main_audio(&mut self, taken: bool) -> Result<(), Failure> {
        let command = if taken {
            modes::take_main_audio()
        } else {
            modes::untake_main_audio()
        };
        self.queue(Kind::Plain, &command)
    }

    /// 下一段需要发送给手机的字节：排在最前的一条，已加密。没有排队的内容时为 `Ok(None)`。
    pub fn transmit(&mut self) -> Result<Option<Bytes>, Failure> {
        let plain = match self.waiting.pop_front() {
            None => return Ok(None),
            Some(Waiting::Reply(reply)) => reply,
            Some(Waiting::Command(_, body)) => {
                self.sequence = self.sequence.wrapping_add(1);
                let mut headers = Headers::new();
                headers.add("Content-Type", PLIST);
                headers.add("Content-Length", &body.len().to_string());
                headers.add("CSeq", &self.sequence.to_string());
                let request = Request {
                    method: "POST".to_string(),
                    uri: "/command".to_string(),
                    headers,
                    body: Bytes::from(body),
                    version: Version::Rtsp,
                };
                let mut plain = BytesMut::new();
                encode_request(&request, &mut plain);
                plain
            }
        };
        let mut sealed = BytesMut::new();
        self.sealer.seal(&plain, &mut sealed)?;
        Ok(Some(sealed.freeze()))
    }

    /// 送入一段收到的字节。手机对命令的应答读取后即丢弃；对手机发来的请求，加入一条空的应答。
    pub fn receive(&mut self, bytes: BytesMut) -> Result<(), Failure> {
        self.opener.push(bytes);
        while let Some(plain) = self.opener.poll()? {
            self.messages.push(&plain);
        }
        while let Some(message) = self.messages.poll_message()? {
            if let Message::Request(request) = message {
                self.room()?;
                let reply = Reply::to(&request).written(200, "OK", None);
                self.waiting.push_back(Waiting::Reply(reply));
            }
        }
        Ok(())
    }

    fn room(&self) -> Result<(), Failure> {
        if self.waiting.len() < MOST_WAITING {
            Ok(())
        } else {
            Err(Failure::Stalled)
        }
    }

    fn queue(&mut self, kind: Kind, command: &Value) -> Result<(), Failure> {
        self.room()?;
        self.push(kind, command);
        Ok(())
    }

    fn push(&mut self, kind: Kind, command: &Value) {
        self.waiting
            .push_back(Waiting::Command(kind, encoded(command)));
    }

    /// 排在最后的是同一种可替换的命令时，用本条命令替换它。
    fn replace_last(&mut self, kind: Kind, command: &Value) -> bool {
        match self.waiting.back_mut() {
            Some(Waiting::Command(last, body)) if *last == kind => {
                *body = encoded(command);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
impl Events {
    /// 把发送一侧的计数置为上限：此后无法再发送。
    pub(crate) fn exhaust(&mut self) {
        self.sealer.exhaust();
    }
}

/// 一条命令的正文。此处的命令均为层数很少的小字典，必定可以序列化。
fn encoded(command: &Value) -> Vec<u8> {
    let body = plist::serialize(command);
    debug_assert!(body.is_ok());
    body.map(|body| body.to_vec()).unwrap_or_default()
}

fn report(device: Device, report: &[u8]) -> Value {
    Value::dict([
        ("type", Value::string("hidSendReport")),
        ("uuid", Value::string(device.uuid())),
        ("hidReport", Value::Data(Bytes::copy_from_slice(report))),
    ])
}

fn night_mode(night: bool) -> Value {
    Value::dict([
        ("type", Value::string("setNightMode")),
        ("params", Value::dict([("nightMode", Value::Bool(night))])),
    ])
}
