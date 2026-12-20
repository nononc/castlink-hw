//! CarLife 的各种消息：消息号，以及正文的读写。
//!
//! 正文采用 `message_coding` 的编码，画面与声音的数据除外：它们的正文即是数据本身。
//! 读取时必需的字段缺失、取值为负或超出范围，均视为格式不符；未知的字段被略过。
//!
//! 各个消息号、正文中各字段的编号、车机各项功能的名称与按键的键码参照 Apollo-DuerOS 中车机一侧的实现写成；
//! 触控的两种多指写法（[`Action`] 中的第二个触点、[`Contacts`]）、认证结束的通知与加密生效的通知参照 CastLink 的
//! `Sources/Protocols/CarLifeProtocol/CarLifeSession.swift` 写成。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use alloc::vec::Vec;

use bytes::Bytes;

use crate::wire::Channel;
use message_coding::{Fields, Malformed, Writer};

/// 车机发出的消息的消息号。
pub mod car {
    /// 协议的版本：连接建立之后的第一条消息。
    pub const VERSION: u32 = 0x0001_8001;
    /// 车机的设备信息。
    pub const DEVICE: u32 = 0x0001_8003;
    /// 车机显示区域的大小：要求手机准备画面。
    pub const ENCODER: u32 = 0x0001_8007;
    /// 开始发送画面。车机此时需要一个关键帧。
    pub const START: u32 = 0x0001_8009;
    /// 暂停发送画面：车机不在显示投屏的界面。
    pub const PAUSE: u32 = 0x0001_800A;
    /// 画面从一个关键帧重新开始。
    pub const RESET: u32 = 0x0001_800B;
    /// 要求改变每秒的帧数。
    pub const FRAME_RATE: u32 = 0x0001_800C;
    /// 要求暂停媒体的播放。
    pub const PAUSE_MEDIA: u32 = 0x0001_800E;
    /// 车机的统计信息。
    pub const STATISTICS: u32 = 0x0001_8027;
    /// 车机告知某个模块的状态，见 [`super::Module`]。
    pub const MODULE: u32 = 0x0001_8028;
    /// 认证的挑战。
    pub const CHALLENGE: u32 = 0x0001_8048;
    /// 认证的结果。
    pub const VERDICT: u32 = 0x0001_804A;
    /// 认证已结束，车机等待手机询问它的各项功能。
    pub const AUTHENTICATED: u32 = 0x0001_804C;
    /// 车机的各项功能，见 [`super::Feature`]。
    pub const FEATURES: u32 = 0x0001_8052;
    /// 车机的公钥。
    pub const PUBLIC_KEY: u32 = 0x0001_806B;
    /// 车机已收到内容加密的密钥。
    pub const KEY_RECEIVED: u32 = 0x0001_806D;
    /// 车机声明内容加密已经生效。
    pub const CIPHER_ON: u32 = 0x0001_806F;
    /// 车机麦克风的一段声音，在语音通道上。
    pub const MICROPHONE: u32 = 0x0005_8001;
    /// 一次触控的动作，见 [`super::Action`]。
    pub const ACTION: u32 = 0x0006_8001;
    /// 手指按下，见 [`super::Spot`]。
    pub const DOWN: u32 = 0x0006_8002;
    /// 手指抬起。
    pub const UP: u32 = 0x0006_8003;
    /// 手指移动。
    pub const MOVE: u32 = 0x0006_8004;
    /// 单击。
    pub const CLICK: u32 = 0x0006_8005;
    /// 双击。
    pub const DOUBLE_CLICK: u32 = 0x0006_8006;
    /// 长按。
    pub const LONG_PRESS: u32 = 0x0006_8007;
    /// 车机上的按键，见 [`super::key`]。
    pub const KEY: u32 = 0x0006_8008;
    /// 手指接触屏幕：车机辨认手势之前的通知。
    pub const BEGIN: u32 = 0x0006_800A;
    /// 全部触点的位置，见 [`super::Contacts`]。
    pub const CONTACTS: u32 = 0x0006_800E;
}

/// 手机发出的消息的消息号。
pub mod phone {
    /// 协议的版本是否相符。
    pub const MATCH: u32 = 0x0001_0002;
    /// 手机的设备信息。
    pub const DEVICE: u32 = 0x0001_0004;
    /// 画面的大小与每秒的帧数：手机已准备好画面。
    pub const ENCODER_READY: u32 = 0x0001_0008;
    /// 每秒的帧数已按车机的要求改变。
    pub const FRAME_RATE_SET: u32 = 0x0001_000D;
    /// 手机上的投屏应用位于前台。
    pub const FOREGROUND: u32 = 0x0001_001B;
    /// 手机上的投屏应用位于后台。
    pub const BACKGROUND: u32 = 0x0001_001C;
    /// 要求车机开始录音，用于等待唤醒词。
    pub const MICROPHONE_WAKE: u32 = 0x0001_0022;
    /// 要求车机停止录音。
    pub const MICROPHONE_END: u32 = 0x0001_0023;
    /// 要求车机开始录音。
    pub const MICROPHONE_START: u32 = 0x0001_0024;
    /// 手机上各个模块的状态，见 [`super::Module`]。
    pub const MODULES: u32 = 0x0001_0026;
    /// 对认证挑战的应答。
    pub const ANSWER: u32 = 0x0001_0049;
    /// 手机已得知认证的结果。
    pub const VERDICT_SEEN: u32 = 0x0001_004B;
    /// 询问车机的各项功能。
    pub const FEATURES_WANTED: u32 = 0x0001_0051;
    /// 手机退出投屏。
    pub const EXIT: u32 = 0x0001_0059;
    /// 索取车机的公钥。
    pub const PUBLIC_KEY_WANTED: u32 = 0x0001_006A;
    /// 以车机的公钥加密的内容加密密钥。
    pub const KEY: u32 = 0x0001_006C;
    /// 手机已准备好内容加密。
    pub const CIPHER_READY: u32 = 0x0001_006E;
    /// 一帧画面。
    pub const PICTURE: u32 = 0x0002_0001;
    /// 画面通道上的心跳，正文为空。
    pub const HEARTBEAT: u32 = 0x0002_0002;
    /// 媒体的播放暂停。
    pub const MEDIA_PAUSE: u32 = 0x0003_0003;
    /// 媒体的播放继续。
    pub const MEDIA_RESUME: u32 = 0x0003_0004;
    /// 丢弃车机尚未播放的语音。
    pub const VOICE_INTERRUPT: u32 = 0x0005_0006;
}

/// 一条声音通道上的三种消息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sound {
    /// 开始：正文是 [`Pcm`]。
    pub start: u32,
    /// 一段声音：正文是 16 位小端、各声道交错的 PCM。
    pub data: u32,
    /// 停止：正文为空。
    pub stop: u32,
}

impl Sound {
    /// 该通道上声音的三种消息。不承载声音的通道没有。
    pub const fn on(channel: Channel) -> Option<Sound> {
        match channel {
            Channel::Media => Some(Sound {
                start: 0x0003_0001,
                data: 0x0003_0006,
                stop: 0x0003_0002,
            }),
            Channel::Guidance => Some(Sound {
                start: 0x0004_0001,
                data: 0x0004_0003,
                stop: 0x0004_0002,
            }),
            Channel::Voice => Some(Sound {
                start: 0x0005_0002,
                data: 0x0005_0003,
                stop: 0x0005_0004,
            }),
            Channel::Command | Channel::Video | Channel::Touch => None,
        }
    }
}

/// 必需的、不小于零的 32 位整数。
fn needed(fields: &Fields<'_>, number: u32) -> Result<u32, Malformed> {
    fields.count(number).ok_or(Malformed)
}

/// 可以省略的、不小于零的 32 位整数：省略时取零，取值为负或超出范围时格式不符。
fn optional(fields: &Fields<'_>, number: u32) -> Result<u32, Malformed> {
    match fields.number(number) {
        None => Ok(0),
        Some(_) => needed(fields, number),
    }
}

/// 协议的版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}

impl Version {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Version {
            major: needed(&fields, 1)?,
            minor: optional(&fields, 2)?,
        })
    }

    pub fn encode(&self) -> Bytes {
        let writer = Writer::new().number(1, u64::from(self.major));
        writer.number(2, u64::from(self.minor)).finish()
    }
}

/// 协议的版本是否相符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Matched(pub bool);

impl Matched {
    const YES: u32 = 1;
    const NO: u32 = 2;

    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        Ok(Matched(needed(&Fields::parse(body)?, 1)? == Self::YES))
    }

    pub fn encode(&self) -> Bytes {
        let status = if self.0 { Self::YES } else { Self::NO };
        Writer::new().number(1, u64::from(status)).finish()
    }
}

/// 设备信息中保留的每一项文本的字节数上限。
pub const MOST_TEXT: usize = 64;

/// 设备信息：手机与车机各自报告一份。此处只保留其中用于辨认设备的几项。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// 操作系统的名称。
    pub os: String,
    /// 品牌。
    pub brand: String,
    /// 制造商。
    pub manufacturer: String,
    /// 型号。
    pub model: String,
    /// 操作系统的版本。
    pub release: String,
    /// 操作系统接口的级别，文本的写法。
    pub sdk: String,
    /// 操作系统接口的级别。
    pub level: u32,
    /// 投屏应用的版本。
    pub app: String,
}

impl Device {
    /// 读取设备信息。每一项文本至多保留 [`MOST_TEXT`] 个字节，超出的部分被略去。
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        let text = |number| String::from(clipped(fields.text(number).unwrap_or_default()));
        Ok(Device {
            os: text(1),
            brand: text(4),
            manufacturer: text(13),
            model: text(14),
            release: text(19),
            sdk: text(20),
            level: optional(&fields, 21)?,
            app: text(24),
        })
    }

    /// 写出设备信息。空的各项不写出。
    pub fn encode(&self) -> Bytes {
        let texts = [
            (1, &self.os),
            (4, &self.brand),
            (13, &self.manufacturer),
            (14, &self.model),
            (19, &self.release),
            (20, &self.sdk),
        ];
        let mut writer = Writer::new();
        for (number, text) in texts {
            if !text.is_empty() {
                writer = writer.text(number, text);
            }
        }
        if self.level != 0 {
            writer = writer.number(21, u64::from(self.level));
        }
        if !self.app.is_empty() {
            writer = writer.text(24, &self.app);
        }
        writer.finish()
    }
}

/// `text` 最前面的至多 [`MOST_TEXT`] 个字节，截断处不落在一个字符的中间。
fn clipped(text: &str) -> &str {
    let mut end = text.len().min(MOST_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

/// 画面的大小与每秒的帧数。车机以它报告显示区域的大小，手机以它报告实际输出的画面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoder {
    pub width: u32,
    pub height: u32,
    /// 每秒的帧数。零表示没有要求。
    pub frame_rate: u32,
}

impl Encoder {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Encoder {
            width: needed(&fields, 1)?,
            height: needed(&fields, 2)?,
            frame_rate: optional(&fields, 3)?,
        })
    }

    pub fn encode(&self) -> Bytes {
        let writer = Writer::new().number(1, u64::from(self.width));
        let writer = writer.number(2, u64::from(self.height));
        writer.number(3, u64::from(self.frame_rate)).finish()
    }
}

/// 每秒的帧数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRate(pub u32);

impl FrameRate {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        Ok(FrameRate(needed(&Fields::parse(body)?, 1)?))
    }

    pub fn encode(&self) -> Bytes {
        Writer::new().number(1, u64::from(self.0)).finish()
    }
}

/// 某个模块的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Module {
    pub module: u32,
    pub status: u32,
}

impl Module {
    /// 电话。状态：0 空闲，1 来电，2 去电。
    pub const PHONE: u32 = 1;
    /// 导航。状态：0 空闲，1 开始，2 结束。
    pub const NAVIGATION: u32 = 2;
    /// 音乐。状态：0 空闲，1 播放。
    pub const MUSIC: u32 = 3;
    /// 语音。状态：0 空闲，1 识别。
    pub const VOICE: u32 = 4;
    /// 连接。状态是连接的方式，见 [`Module::WIRELESS`]。
    pub const CONNECTION: u32 = 5;
    /// 麦克风。状态：0 使用车机的麦克风，1 使用手机的麦克风，2 不支持。
    pub const MICROPHONE: u32 = 6;

    /// 音乐与语音两个模块的状态：空闲。
    pub const IDLE: u32 = 0;
    /// 音乐与语音两个模块的状态：正在播放或识别。
    pub const RUNNING: u32 = 1;
    /// 连接的方式：无线网络。
    pub const WIRELESS: u32 = 5;
    /// 连接的方式：USB 上的复用通道。
    pub const MULTIPLEXED: u32 = 8;

    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Module {
            module: needed(&fields, 1)?,
            status: needed(&fields, 2)?,
        })
    }

    pub fn encode(&self) -> Bytes {
        let writer = Writer::new().number(1, u64::from(self.module));
        writer.number(2, u64::from(self.status)).finish()
    }

    /// 读取一份模块状态的列表。列表至多 [`MOST_LISTED`] 项，超出时格式不符。
    pub fn parse_list(body: &[u8]) -> Result<Vec<Module>, Malformed> {
        let fields = Fields::parse(body)?;
        if fields.each(2).count() > MOST_LISTED {
            return Err(Malformed);
        }
        fields.each(2).map(Module::parse).collect()
    }

    /// 写出一份模块状态的列表。
    pub fn encode_list(modules: &[Module]) -> Bytes {
        let mut writer = Writer::new().number(1, modules.len() as u64);
        for module in modules {
            writer = writer.bytes(2, &module.encode());
        }
        writer.finish()
    }
}

/// 一份列表的项数上限。
pub const MOST_LISTED: usize = 64;

/// 车机的一项功能：名称与取值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feature<'a> {
    pub name: &'a str,
    pub value: i32,
}

impl<'a> Feature<'a> {
    /// 车机的麦克风：0 可以使用，1 使用手机的麦克风，2 不支持。
    pub const MICROPHONE: &'static str = "VOICE_MIC";
    /// 声音的传送方式：0 经本协议的声音通道，1 经蓝牙。
    pub const SOUND_PATH: &'static str = "AUDIO_TRANSMISSION_MODE";
    /// 媒体声音的采样率：0 按手机给出的采样率，1 固定为 48000 Hz。
    pub const MEDIA_RATE: &'static str = "MEDIA_SAMPLE_RATE";
    /// 内容加密：1 表示车机要求加密。
    pub const ENCRYPTION: &'static str = "CONTENT_ENCRYPTION";
    /// 连接的方式，见 [`Module::WIRELESS`]。
    pub const CONNECTION: &'static str = "CONNECT_TYPE";
    /// 手机是否支持以 AAC 编码的声音。
    pub const AAC: &'static str = "AAC_SUPPORT";

    fn parse(body: &'a [u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Feature {
            name: fields.text(1).ok_or(Malformed)?,
            value: fields.int(2).ok_or(Malformed)?,
        })
    }

    /// 读取一份功能的列表，逐项交给 `each`。列表至多 [`MOST_LISTED`] 项，超出时格式不符；
    /// 格式不符时一项也不交出。
    pub fn parse_list(body: &'a [u8], mut each: impl FnMut(Feature<'a>)) -> Result<(), Malformed> {
        let fields = Fields::parse(body)?;
        if fields.each(2).count() > MOST_LISTED {
            return Err(Malformed);
        }
        for feature in fields.each(2) {
            Feature::parse(feature)?;
        }
        fields
            .each(2)
            .filter_map(|feature| Feature::parse(feature).ok())
            .for_each(&mut each);
        Ok(())
    }

    /// 写出一份功能的列表。
    pub fn encode_list(features: &[Feature<'_>]) -> Bytes {
        let mut writer = Writer::new().number(1, features.len() as u64);
        for feature in features {
            let entry = Writer::new().text(1, feature.name);
            writer = writer.bytes(2, &entry.int(2, feature.value).finish());
        }
        writer.finish()
    }
}

/// 一路声音的格式：声音开始时给出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub sample_rate: u32,
    pub channels: u32,
    /// 每个采样的位数。
    pub bits: u32,
}

impl Pcm {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Pcm {
            sample_rate: needed(&fields, 1)?,
            channels: needed(&fields, 2)?,
            bits: needed(&fields, 3)?,
        })
    }

    pub fn encode(&self) -> Bytes {
        let writer = Writer::new().number(1, u64::from(self.sample_rate));
        let writer = writer.number(2, u64::from(self.channels));
        writer.number(3, u64::from(self.bits)).finish()
    }
}

/// 只有一段文本的正文：认证的挑战与应答、车机的公钥、加密之后的密钥。
pub fn text(body: &[u8]) -> Result<&str, Malformed> {
    Fields::parse(body)?.text(1).ok_or(Malformed)
}

/// 写出只有一段文本的正文。
pub fn with_text(text: &str) -> Bytes {
    Writer::new().text(1, text).finish()
}

/// 只有一个真假值的正文：认证的结果。
pub fn flag(body: &[u8]) -> Result<bool, Malformed> {
    Fields::parse(body)?.flag(1).ok_or(Malformed)
}

/// 写出只有一个真假值的正文。
pub fn with_flag(flag: bool) -> Bytes {
    Writer::new().flag(1, flag).finish()
}

/// 屏幕上的一点，以手机所报告的画面中的像素计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    pub x: i32,
    pub y: i32,
}

impl Spot {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Spot {
            x: fields.int(1).ok_or(Malformed)?,
            y: fields.int(2).ok_or(Malformed)?,
        })
    }

    pub fn encode(&self) -> Bytes {
        Writer::new().int(1, self.x).int(2, self.y).finish()
    }
}

/// 一次触控的动作。
///
/// 动作码的低 8 位是动作的种类（见 [`Action::DOWN`] 等），其上的 8 位在一个触点按下或抬起
/// 而另一个触点仍处于按下状态时，是发生变化的触点的序号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Action {
    pub code: i32,
    /// 第一个触点的位置。抬起与取消时可以省略。
    pub first: Option<Spot>,
    /// 第二个触点的位置；只有一个触点时没有。
    pub second: Option<Spot>,
}

impl Action {
    /// 唯一的触点按下。
    pub const DOWN: i32 = 0;
    /// 最后一个触点抬起。
    pub const UP: i32 = 1;
    /// 触点移动。
    pub const MOVE: i32 = 2;
    /// 本次触控被取消。
    pub const CANCEL: i32 = 3;
    /// 已有触点处于按下状态时，另一个触点按下。
    pub const ANOTHER_DOWN: i32 = 5;
    /// 仍有其他触点处于按下状态时，一个触点抬起。
    pub const ANOTHER_UP: i32 = 6;

    /// 动作的种类。
    pub const fn kind(&self) -> i32 {
        self.code & 0xFF
    }

    /// 发生变化的触点的序号。
    pub const fn index(&self) -> usize {
        ((self.code >> 8) & 0xFF) as usize
    }

    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let fields = Fields::parse(body)?;
        let spot = |x, y| match (fields.int(x), fields.int(y)) {
            (Some(x), Some(y)) => Some(Spot { x, y }),
            _ => None,
        };
        // 第二个触点不存在时，车机把它的两个坐标写为零。
        let second = spot(4, 5).filter(|spot| spot.x != 0 || spot.y != 0);
        Ok(Action {
            code: fields.int(1).ok_or(Malformed)?,
            first: spot(2, 3),
            second,
        })
    }

    pub fn encode(&self) -> Bytes {
        let mut writer = Writer::new().int(1, self.code);
        if let Some(spot) = self.first {
            writer = writer.int(2, spot.x).int(3, spot.y);
        }
        if let Some(spot) = self.second {
            writer = writer.int(4, spot.x).int(5, spot.y);
        }
        writer.finish()
    }
}

/// 同时识别的触点数上限。
pub const MOST_CONTACTS: usize = 10;

/// 一个触点：编号与位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contact {
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

/// 全部触点的位置，连同一个动作码（含义同 [`Action`]）。
///
/// 正文不采用 `message_coding` 的编码：4 字节大端的动作码，其后每个触点 5 字节
/// （编号 1 字节，横、纵坐标各 2 字节大端）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contacts {
    pub code: i32,
    contacts: [Contact; MOST_CONTACTS],
    count: usize,
}

impl Contacts {
    /// 至多取 `contacts` 中最前面的 [`MOST_CONTACTS`] 个触点。
    pub fn new(code: i32, contacts: &[Contact]) -> Self {
        let mut kept = [Contact { id: 0, x: 0, y: 0 }; MOST_CONTACTS];
        let count = contacts.len().min(MOST_CONTACTS);
        for (slot, contact) in kept.iter_mut().zip(contacts) {
            *slot = *contact;
        }
        Contacts {
            code,
            contacts: kept,
            count,
        }
    }

    /// 各个触点，依正文中的先后。
    pub fn contacts(&self) -> &[Contact] {
        self.contacts.get(..self.count).unwrap_or_default()
    }

    /// 动作的种类与发生变化的触点的序号，读法同 [`Action`]。
    pub const fn action(&self) -> Action {
        Action {
            code: self.code,
            first: None,
            second: None,
        }
    }

    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        let (code, rest) = body.split_first_chunk::<4>().ok_or(Malformed)?;
        let (each, rest) = rest.as_chunks::<5>();
        if !rest.is_empty() || each.len() > MOST_CONTACTS {
            return Err(Malformed);
        }
        let mut contacts = [Contact { id: 0, x: 0, y: 0 }; MOST_CONTACTS];
        for (slot, &[id, x0, x1, y0, y1]) in contacts.iter_mut().zip(each) {
            *slot = Contact {
                id,
                x: u16::from_be_bytes([x0, x1]),
                y: u16::from_be_bytes([y0, y1]),
            };
        }
        Ok(Contacts {
            code: i32::from_be_bytes(*code),
            contacts,
            count: each.len(),
        })
    }

    pub fn encode(&self) -> Bytes {
        let mut out = Vec::with_capacity(4 + 5 * self.count);
        out.extend_from_slice(&self.code.to_be_bytes());
        for contact in self.contacts() {
            out.push(contact.id);
            out.extend_from_slice(&contact.x.to_be_bytes());
            out.extend_from_slice(&contact.y.to_be_bytes());
        }
        Bytes::from(out)
    }
}

/// 车机上的一次按键：键码见 [`key`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pressed(pub u32);

impl Pressed {
    pub fn parse(body: &[u8]) -> Result<Self, Malformed> {
        Ok(Pressed(needed(&Fields::parse(body)?, 1)?))
    }

    pub fn encode(&self) -> Bytes {
        Writer::new().number(1, u64::from(self.0)).finish()
    }
}

/// 车机上各个按键的键码。
pub mod key {
    pub const HOME: u32 = 0x01;
    /// 接听电话。
    pub const CALL: u32 = 0x02;
    /// 挂断电话。
    pub const HANG_UP: u32 = 0x03;
    /// 焦点移到下一项：旋钮顺时针转过一格。
    pub const NEXT_ITEM: u32 = 0x06;
    /// 焦点移到上一项：旋钮逆时针转过一格。
    pub const PREVIOUS_ITEM: u32 = 0x07;
    pub const BACK: u32 = 0x0E;
    /// 上一首。
    pub const PREVIOUS_TRACK: u32 = 0x0F;
    /// 下一首。
    pub const NEXT_TRACK: u32 = 0x10;
    pub const VOLUME_DOWN: u32 = 0x11;
    pub const VOLUME_UP: u32 = 0x12;
    pub const MUTE: u32 = 0x13;
    /// 确认。
    pub const SELECT: u32 = 0x14;
    pub const LEFT: u32 = 0x15;
    pub const RIGHT: u32 = 0x16;
    pub const UP: u32 = 0x17;
    pub const DOWN: u32 = 0x18;
    /// 开始播放媒体。
    pub const PLAY: u32 = 0x1F;
    /// 停止播放媒体。
    pub const STOP: u32 = 0x20;
    /// 唤起语音助手。
    pub const VOICE: u32 = 0x21;
}
