//! Android Auto 的各种消息：消息号，以及正文的读写。
//!
//! 正文采用 `message_coding` 的编码，以下几种除外：协议的版本（定长的整数）、握手的字节、画面与声音的数据。
//! 读取时必需的字段缺失、取值为负或超出范围，均视为格式不符；未知的字段被略过。
//!
//! 每种消息既可以写出也可以读取：转接盒写出车机一侧的消息、读取手机一侧的消息，虚拟手机相反。
//!
//! 各个消息号、正文中各字段的编号与各项取值参照 aa-proxy-rs 的 `src/protos/protos.proto` 与 aasdk 的
//! `src/Channel/` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use alloc::vec::Vec;

use bytes::{BufMut, Bytes, BytesMut};
use message_coding::{Fields, Malformed, Writer};

/// 控制通道上的消息号。带有 [`crate::wire::SHARED`] 标志的消息在任何通道上均按此解释。
pub mod control {
    /// 协议的版本：连接建立之后车机发出的第一条消息，见 [`super::Version`]。
    pub const VERSION: u16 = 1;
    /// 手机对版本的答复。
    pub const VERSION_ANSWER: u16 = 2;
    /// 握手的一段字节，双向。
    pub const HANDSHAKE: u16 = 3;
    /// 车机告知握手已完成，见 [`super::Authenticated`]。
    pub const AUTHENTICATED: u16 = 4;
    /// 手机询问车机有哪些服务，见 [`super::Wanted`]。
    pub const SERVICES_WANTED: u16 = 5;
    /// 车机的各项服务，见 [`super::Services`]。
    pub const SERVICES: u16 = 6;
    /// 手机请求打开一条通道，见 [`super::Open`]。在该通道上发送，带有共有的标志。
    pub const OPEN: u16 = 7;
    /// 车机对打开通道的答复，见 [`super::Opened`]。
    pub const OPENED: u16 = 8;
    /// 询问对方是否仍在，双向，见 [`super::Ping`]。
    pub const PING: u16 = 11;
    /// 对询问的答复，原样带回时间戳。
    pub const PONG: u16 = 12;
    /// 手机请求导航的焦点，见 [`super::NavigationFocus`]。
    pub const NAVIGATION_FOCUS_WANTED: u16 = 13;
    /// 车机告知导航的焦点的归属。
    pub const NAVIGATION_FOCUS: u16 = 14;
    /// 告别，双向，见 [`super::Bye`]。
    pub const BYE: u16 = 15;
    /// 对告别所作的答复，正文为空。
    pub const BYE_ANSWER: u16 = 16;
    /// 手机告知语音助手开始或结束聆听。
    pub const VOICE_SESSION: u16 = 17;
    /// 手机请求声音的焦点，见 [`super::AudioFocusWanted`]。
    pub const AUDIO_FOCUS_WANTED: u16 = 18;
    /// 车机告知声音的焦点，见 [`super::AudioFocus`]。
    pub const AUDIO_FOCUS: u16 = 19;
}

/// 画面、声音与麦克风各通道上的消息号。
pub mod media {
    /// 一段数据：8 字节的时间戳（高字节在前），其后是数据本身。
    pub const DATA: u16 = 0;
    /// 画面的参数集。
    pub const CODEC: u16 = 1;
    /// 手机准备在该通道上发送，见 [`super::Setup`]。
    pub const SETUP: u16 = 0x8000;
    /// 手机开始发送，见 [`super::Start`]。
    pub const START: u16 = 0x8001;
    /// 手机停止发送，正文为空。
    pub const STOP: u16 = 0x8002;
    /// 车机对 [`SETUP`] 的答复，见 [`super::Config`]。
    pub const CONFIG: u16 = 0x8003;
    /// 对收到的数据的确认，见 [`super::Ack`]。
    pub const ACK: u16 = 0x8004;
    /// 手机要求开始或停止使用车机的麦克风，见 [`super::MicrophoneWanted`]。
    pub const MICROPHONE_WANTED: u16 = 0x8005;
    /// 车机对麦克风请求的答复，见 [`super::Microphone`]。
    pub const MICROPHONE: u16 = 0x8006;
    /// 手机请求画面的焦点，见 [`super::VideoFocusWanted`]。
    pub const VIDEO_FOCUS_WANTED: u16 = 0x8007;
    /// 车机告知画面的焦点，见 [`super::VideoFocus`]。
    pub const VIDEO_FOCUS: u16 = 0x8008;
}

/// 输入通道上的消息号。
pub mod input {
    /// 车机上的一次输入，见 [`super::Report`]。
    pub const REPORT: u16 = 0x8001;
    /// 手机声明它需要哪些按键，见 [`super::Binding`]。
    pub const BINDING: u16 = 0x8002;
    /// 车机对按键声明的答复，见 [`super::Status`]。
    pub const BOUND: u16 = 0x8003;
}

/// 传感器通道上的消息号。
pub mod sensor {
    /// 手机要求车机开始报告一种传感器，见 [`super::SensorWanted`]。
    pub const WANTED: u16 = 0x8001;
    /// 车机的答复，见 [`super::Status`]。
    pub const STARTED: u16 = 0x8002;
    /// 传感器的取值，见 [`super::Batch`]。
    pub const BATCH: u16 = 0x8003;
}

/// 编码的种类。
pub mod codec {
    /// 未压缩的声音。
    pub const PCM: u32 = 1;
    /// H.264 基线档次的画面。
    pub const H264: u32 = 3;
}

/// 一路声音的用途。
pub mod stream {
    /// 导航播报与语音助手的答话。
    pub const GUIDANCE: u32 = 1;
    /// 系统提示音。
    pub const SYSTEM: u32 = 2;
    /// 媒体。
    pub const MEDIA: u32 = 3;
    /// 通话。
    pub const TELEPHONY: u32 = 4;
}

/// 画面的焦点。
pub mod video_focus {
    /// 车机显示投屏的画面。
    pub const PROJECTED: u32 = 1;
    /// 车机显示它自身的界面。
    pub const NATIVE: u32 = 2;
    /// 车机暂时显示它自身的界面。
    pub const NATIVE_TRANSIENT: u32 = 3;
}

/// 手机请求的声音焦点。
pub mod audio_wanted {
    /// 长期占用。
    pub const GAIN: u32 = 1;
    /// 暂时占用。
    pub const TRANSIENT: u32 = 2;
    /// 暂时占用，其他声音可以压低之后继续播放。
    pub const TRANSIENT_MAY_DUCK: u32 = 3;
    /// 释放。
    pub const RELEASE: u32 = 4;
}

/// 车机告知的声音焦点。
pub mod audio_focus {
    /// 手机取得长期的焦点。
    pub const GAIN: u32 = 1;
    /// 手机取得暂时的焦点。
    pub const GAIN_TRANSIENT: u32 = 2;
    /// 手机失去焦点。
    pub const LOSS: u32 = 3;
    /// 手机暂时失去焦点，可以压低之后继续播放。
    pub const LOSS_CAN_DUCK: u32 = 4;
    /// 手机暂时失去焦点。
    pub const LOSS_TRANSIENT: u32 = 5;
}

/// 导航的焦点。
pub mod navigation {
    /// 车机自身的导航。
    pub const NATIVE: u32 = 1;
    /// 手机的导航。
    pub const PROJECTED: u32 = 2;
}

/// 告别时给出的原因。
pub mod bye {
    /// 使用者退出。
    pub const USER: u32 = 1;
    /// 换用另一部设备。
    pub const SWITCH: u32 = 2;
    /// 不支持。
    pub const UNSUPPORTED: u32 = 3;
}

/// 触控的动作。
pub mod action {
    /// 第一根手指按下。
    pub const DOWN: u32 = 0;
    /// 最后一根手指抬起。
    pub const UP: u32 = 1;
    /// 手指移动。
    pub const MOVED: u32 = 2;
    /// 又一根手指按下。
    pub const POINTER_DOWN: u32 = 5;
    /// 一根手指抬起，另有手指仍处于按下状态。
    pub const POINTER_UP: u32 = 6;
}

/// 按键的键码。
pub mod key {
    pub const HOME: u32 = 3;
    pub const BACK: u32 = 4;
    /// 接听来电，或拨出电话。
    pub const CALL: u32 = 5;
    /// 挂断电话。
    pub const END_CALL: u32 = 6;
    pub const UP: u32 = 19;
    pub const DOWN: u32 = 20;
    pub const LEFT: u32 = 21;
    pub const RIGHT: u32 = 22;
    pub const SELECT: u32 = 23;
    pub const VOLUME_UP: u32 = 24;
    pub const VOLUME_DOWN: u32 = 25;
    pub const MENU: u32 = 82;
    /// 唤起语音助手的键。
    pub const VOICE: u32 = 84;
    pub const PLAY_PAUSE: u32 = 85;
    pub const STOP: u32 = 86;
    pub const NEXT: u32 = 87;
    pub const PREVIOUS: u32 = 88;
    pub const REWIND: u32 = 89;
    pub const FAST_FORWARD: u32 = 90;
    pub const PLAY: u32 = 126;
    pub const PAUSE: u32 = 127;
    pub const MUTE: u32 = 164;
    /// 旋钮：以相对量报告，每转过一格为一。
    pub const ROTARY: u32 = 65536;
}

/// 传感器的种类。
pub mod sensing {
    /// 昼夜。
    pub const NIGHT: u32 = 10;
    /// 行驶状态。
    pub const DRIVING: u32 = 13;
}

/// 行驶状态的各项限制，可以合并。
pub mod driving {
    /// 没有限制：车辆停驻。
    pub const UNRESTRICTED: i32 = 0;
    /// 不得播放视频。
    pub const NO_VIDEO: i32 = 1;
    /// 不得使用键盘输入。
    pub const NO_KEYBOARD: i32 = 2;
    /// 不得进行设置。
    pub const NO_CONFIG: i32 = 8;
    /// 限制消息的长度。
    pub const LIMIT_MESSAGE: i32 = 16;
    /// 车辆行驶期间的全部限制。
    pub const MOVING: i32 = NO_VIDEO | NO_KEYBOARD | NO_CONFIG | LIMIT_MESSAGE;
}

/// 画面大小的各个档位，下标加一即档位的编号。
const TIERS: [(u16, u16); 9] = [
    (800, 480),
    (1280, 720),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
    (720, 1280),
    (1080, 1920),
    (1440, 2560),
    (2160, 3840),
];

/// 档位对应的画面大小：宽与高。档位不存在时没有。
pub fn tier_size(tier: u32) -> Option<(u16, u16)> {
    let index = usize::try_from(tier).ok()?.checked_sub(1)?;
    TIERS.get(index).copied()
}

/// 画面大小对应的档位。没有这样的档位时没有。
pub fn tier_of(width: u16, height: u16) -> Option<u32> {
    let index = TIERS.iter().position(|size| *size == (width, height))?;
    u32::try_from(index + 1).ok()
}

/// 每秒帧数的档位：60 帧。
pub const RATE_SIXTY: u32 = 1;
/// 每秒帧数的档位：30 帧。
pub const RATE_THIRTY: u32 = 2;

fn number(fields: &Fields<'_>, field: u32) -> Result<u64, Malformed> {
    fields.number(field).ok_or(Malformed)
}

fn count(fields: &Fields<'_>, field: u32) -> Result<u32, Malformed> {
    fields.count(field).ok_or(Malformed)
}

fn int(fields: &Fields<'_>, field: u32) -> Result<i32, Malformed> {
    fields.int(field).ok_or(Malformed)
}

/// 可以省略的不小于零的整数：省略时为零，取值为负或超出范围时格式不符。
fn optional(fields: &Fields<'_>, field: u32) -> Result<u32, Malformed> {
    match fields.number(field) {
        None => Ok(0),
        Some(_) => count(fields, field),
    }
}

fn nested<'a>(fields: &Fields<'a>, field: u32) -> Result<Option<Fields<'a>>, Malformed> {
    fields.bytes(field).map(Fields::parse).transpose()
}

fn text(fields: &Fields<'_>, field: u32) -> String {
    String::from(fields.text(field).unwrap_or_default())
}

/// 协议的版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
}

impl Version {
    /// 答复中的状态：版本相符。
    pub const MATCH: u16 = 0;
    /// 答复中的状态：版本不相符。
    pub const MISMATCH: u16 = 0xFFFF;

    /// 车机报告的版本。
    pub fn request(self) -> [u8; 4] {
        let [a, b] = self.major.to_be_bytes();
        let [c, d] = self.minor.to_be_bytes();
        [a, b, c, d]
    }

    /// 手机的答复：它的版本与状态。
    pub fn answer(self, status: u16) -> [u8; 6] {
        let [a, b, c, d] = self.request();
        let [high, low] = status.to_be_bytes();
        [a, b, c, d, high, low]
    }

    /// 读取车机报告的版本。其后的字节不读。
    pub fn read(body: &[u8]) -> Option<Version> {
        let [a, b, c, d] = *body.first_chunk()?;
        Some(Version {
            major: u16::from_be_bytes([a, b]),
            minor: u16::from_be_bytes([c, d]),
        })
    }

    /// 读取手机的答复：它的版本与状态。其后的字节不读。
    pub fn read_answer(body: &[u8]) -> Option<(Version, u16)> {
        let [a, b, c, d, high, low] = *body.first_chunk()?;
        let version = Version::read(&[a, b, c, d])?;
        Some((version, u16::from_be_bytes([high, low])))
    }
}

/// 只有一项状态的消息：零表示成功，负数是各种错误。
///
/// 握手完成的通知、打开通道的答复、按键声明的答复与传感器请求的答复均是如此。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(pub i32);

impl Status {
    pub const SUCCESS: Status = Status(0);

    pub fn write(self) -> Bytes {
        Writer::new().int(1, self.0).finish()
    }

    pub fn read(body: &[u8]) -> Result<Status, Malformed> {
        int(&Fields::parse(body)?, 1).map(Status)
    }
}

/// 握手完成的通知。
pub type Authenticated = Status;
/// 打开通道的答复。
pub type Opened = Status;

/// 手机询问车机有哪些服务，并报告它自身的名称。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    /// 手机的名称。
    pub name: String,
    /// 在车机上显示的标签。
    pub label: String,
}

impl Wanted {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .text(4, &self.label)
            .text(5, &self.name)
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<Wanted, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Wanted {
            name: text(&fields, 5),
            label: text(&fields, 4),
        })
    }
}

/// 车机自身的说明。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unit {
    /// 车辆的厂商。
    pub make: String,
    /// 车辆的型号。
    pub model: String,
    /// 车辆的年款。
    pub year: String,
    /// 车辆的标识。
    pub vehicle: String,
    /// 车机的厂商。
    pub head_make: String,
    /// 车机的型号。
    pub head_model: String,
    /// 车机软件的构建号。
    pub build: String,
    /// 车机软件的版本。
    pub version: String,
}

impl Unit {
    /// 各项在两处的字段编号：其一是整条消息中的编号，其二是单独的说明中的编号。
    const FIELDS: [(u32, u32); 8] = [
        (2, 1),
        (3, 2),
        (4, 3),
        (5, 4),
        (7, 5),
        (8, 6),
        (9, 7),
        (10, 8),
    ];

    fn items(&self) -> [&String; 8] {
        [
            &self.make,
            &self.model,
            &self.year,
            &self.vehicle,
            &self.head_make,
            &self.head_model,
            &self.build,
            &self.version,
        ]
    }

    fn read(fields: &Fields<'_>, field: impl Fn(&(u32, u32)) -> u32) -> Unit {
        let [make, model, year, vehicle, head_make, head_model, build, version] =
            Unit::FIELDS.map(|numbers| text(fields, field(&numbers)));
        Unit {
            make,
            model,
            year,
            vehicle,
            head_make,
            head_model,
            build,
            version,
        }
    }
}

/// 车机的各项服务及其自身的说明。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Services {
    pub services: Vec<Service>,
    pub unit: Unit,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
    /// 在手机上显示的名称。
    pub name: String,
}

impl Services {
    /// 车机自身的说明写出两次：整条消息中的各个字段，以及单独的一份说明。较早的手机读取前者，较新的读取后者。
    pub fn write(&self) -> Bytes {
        let mut writer = Writer::new();
        for service in &self.services {
            writer = writer.message(1, service.write());
        }
        let mut unit = Writer::new();
        for (item, (whole, alone)) in self.unit.items().into_iter().zip(Unit::FIELDS) {
            writer = writer.text(whole, item);
            unit = unit.text(alone, item);
        }
        writer
            .number(6, u64::from(self.right_hand_drive))
            .text(14, &self.name)
            .message(17, unit)
            .finish()
    }

    /// 读取时以单独的一份说明为准，没有时取整条消息中的各个字段。
    pub fn read(body: &[u8]) -> Result<Services, Malformed> {
        let fields = Fields::parse(body)?;
        let services = fields.each(1).map(Service::read);
        let unit = match nested(&fields, 17)? {
            Some(alone) => Unit::read(&alone, |(_, alone)| *alone),
            None => Unit::read(&fields, |(whole, _)| *whole),
        };
        Ok(Services {
            services: services.collect::<Result<_, _>>()?,
            unit,
            right_hand_drive: fields.number(6) == Some(1),
            name: text(&fields, 14),
        })
    }
}

/// 一项服务：它的通道号与内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub channel: u8,
    pub offer: Offer,
}

/// 一项服务的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    /// 接收画面：可选的各种配置。
    Video(Vec<VideoConfig>),
    /// 接收一路声音：用途（见 [`stream`]）与可选的各种格式。
    Audio {
        stream: u32,
        formats: Vec<AudioConfig>,
    },
    /// 提供麦克风的声音。
    Microphone(AudioConfig),
    /// 提供输入：车机上的各个按键（见 [`key`]），以及触摸屏的大小。
    Input {
        keys: Vec<u32>,
        screen: Option<Screen>,
    },
    /// 提供传感器：各种传感器（见 [`sensing`]）。
    Sensors(Vec<u32>),
    /// 此处不识别的服务。
    Other,
}

impl Service {
    fn write(&self) -> Writer {
        let writer = Writer::new().number(1, u64::from(self.channel));
        match &self.offer {
            Offer::Video(configs) => {
                let mut sink = Writer::new().number(1, u64::from(codec::H264));
                for config in configs {
                    sink = sink.message(4, config.write());
                }
                writer.message(3, sink.flag(5, true))
            }
            Offer::Audio { stream, formats } => {
                let mut sink = Writer::new()
                    .number(1, u64::from(codec::PCM))
                    .number(2, u64::from(*stream));
                for format in formats {
                    sink = sink.message(3, format.write());
                }
                writer.message(3, sink.flag(5, true))
            }
            Offer::Microphone(format) => {
                let source = Writer::new()
                    .number(1, u64::from(codec::PCM))
                    .message(2, format.write());
                writer.message(5, source)
            }
            Offer::Input { keys, screen } => {
                let mut source = Writer::new().packed(1, keys.iter().map(|key| u64::from(*key)));
                if let Some(screen) = screen {
                    source = source.message(2, screen.write());
                }
                writer.message(4, source)
            }
            Offer::Sensors(kinds) => {
                let mut source = Writer::new();
                for kind in kinds {
                    source = source.message(1, Writer::new().number(1, u64::from(*kind)));
                }
                writer.message(2, source)
            }
            Offer::Other => writer,
        }
    }

    fn read(body: &[u8]) -> Result<Service, Malformed> {
        let fields = Fields::parse(body)?;
        let channel = u8::try_from(number(&fields, 1)?).map_err(|_| Malformed)?;
        let offer = if let Some(sink) = nested(&fields, 3)? {
            let formats = sink.each(3).map(AudioConfig::read);
            let configs = sink.each(4).map(VideoConfig::read);
            // 编码的种类省略时是未压缩的声音。
            match sink.count(1).unwrap_or(codec::PCM) {
                codec::H264 => Offer::Video(configs.collect::<Result<_, _>>()?),
                codec::PCM => Offer::Audio {
                    stream: count(&sink, 2)?,
                    formats: formats.collect::<Result<_, _>>()?,
                },
                _ => Offer::Other,
            }
        } else if let Some(source) = nested(&fields, 5)? {
            let format = source.bytes(2).ok_or(Malformed)?;
            Offer::Microphone(AudioConfig::read(format)?)
        } else if let Some(source) = nested(&fields, 4)? {
            let keys = source.numbers(1).map(u32::try_from);
            Offer::Input {
                keys: keys.collect::<Result<_, _>>().map_err(|_| Malformed)?,
                screen: source.bytes(2).map(Screen::read).transpose()?,
            }
        } else if let Some(source) = nested(&fields, 2)? {
            let kinds = source
                .each(1)
                .map(|sensor| count(&Fields::parse(sensor)?, 1));
            Offer::Sensors(kinds.collect::<Result<_, _>>()?)
        } else {
            Offer::Other
        };
        Ok(Service { channel, offer })
    }
}

/// 画面的一种配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    /// 画面大小的档位，见 [`tier_size`]。
    pub tier: u32,
    /// 每秒帧数的档位：[`RATE_SIXTY`] 或 [`RATE_THIRTY`]。
    pub rate: u32,
    /// 左右两侧合计留出的宽度：界面只绘制在其余的部分，画面的大小不变。
    pub margin_width: u32,
    /// 上下两侧合计留出的高度。
    pub margin_height: u32,
    /// 屏幕的像素密度，每英寸的点数。
    pub density: u32,
}

impl VideoConfig {
    fn write(&self) -> Writer {
        Writer::new()
            .number(1, u64::from(self.tier))
            .number(2, u64::from(self.rate))
            .number(3, u64::from(self.margin_width))
            .number(4, u64::from(self.margin_height))
            .number(5, u64::from(self.density))
    }

    fn read(body: &[u8]) -> Result<VideoConfig, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(VideoConfig {
            tier: count(&fields, 1)?,
            rate: count(&fields, 2)?,
            margin_width: optional(&fields, 3)?,
            margin_height: optional(&fields, 4)?,
            density: optional(&fields, 5)?,
        })
    }
}

/// 未压缩的声音的一种格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// 采样率。
    pub rate: u32,
    /// 每个采样的位数。
    pub bits: u32,
    /// 声道数。
    pub channels: u32,
}

impl AudioConfig {
    fn write(&self) -> Writer {
        Writer::new()
            .number(1, u64::from(self.rate))
            .number(2, u64::from(self.bits))
            .number(3, u64::from(self.channels))
    }

    fn read(body: &[u8]) -> Result<AudioConfig, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(AudioConfig {
            rate: count(&fields, 1)?,
            bits: count(&fields, 2)?,
            channels: count(&fields, 3)?,
        })
    }
}

/// 触摸屏的大小：触控的位置以其中的像素计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
}

impl Screen {
    fn write(&self) -> Writer {
        Writer::new()
            .number(1, u64::from(self.width))
            .number(2, u64::from(self.height))
    }

    fn read(body: &[u8]) -> Result<Screen, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Screen {
            width: count(&fields, 1)?,
            height: count(&fields, 2)?,
        })
    }
}

/// 手机请求打开一条通道。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    /// 该通道上的消息相对于其他通道的优先程度。
    pub priority: i32,
    /// 服务的通道号。
    pub channel: u8,
}

impl Open {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .sint(1, self.priority)
            .number(2, u64::from(self.channel))
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<Open, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Open {
            priority: fields.sint(1).ok_or(Malformed)?,
            channel: u8::try_from(number(&fields, 2)?).map_err(|_| Malformed)?,
        })
    }
}

/// 询问对方是否仍在，以及对它的答复：答复原样带回时间戳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ping {
    pub timestamp: i64,
}

impl Ping {
    fn fields<B: BufMut>(&self, writer: Writer<B>) -> Writer<B> {
        writer.number(1, self.timestamp as u64)
    }

    pub fn write(&self) -> Bytes {
        self.fields(Writer::new()).finish()
    }

    /// 写在 `out` 已有的内容之后：反复写出时不分配内存。
    pub fn write_onto(&self, out: &mut BytesMut) {
        self.fields(Writer::onto(out));
    }

    pub fn read(body: &[u8]) -> Result<Ping, Malformed> {
        let timestamp = number(&Fields::parse(body)?, 1)? as i64;
        Ok(Ping { timestamp })
    }
}

/// 只有一项取值的消息：导航的焦点（见 [`navigation`]）、告别时给出的原因（见 [`bye`]）、手机请求的声音焦点
/// （见 [`audio_wanted`]）与手机准备发送时声明的编码（见 [`codec`]）均是如此。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice(pub u32);

impl Choice {
    pub fn write(self) -> Bytes {
        Writer::new().number(1, u64::from(self.0)).finish()
    }

    pub fn read(body: &[u8]) -> Result<Choice, Malformed> {
        count(&Fields::parse(body)?, 1).map(Choice)
    }
}

/// 导航的焦点：手机的请求与车机的告知同此。
pub type NavigationFocus = Choice;
/// 告别及其原因。
pub type Bye = Choice;
/// 手机请求的声音焦点。
pub type AudioFocusWanted = Choice;
/// 手机准备在一条通道上发送，并声明所用的编码。
pub type Setup = Choice;

/// 车机告知的声音焦点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFocus {
    /// 见 [`audio_focus`]。
    pub state: u32,
    /// 不是对手机请求的答复。
    pub unsolicited: bool,
}

impl AudioFocus {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .number(1, u64::from(self.state))
            .flag(2, self.unsolicited)
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<AudioFocus, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(AudioFocus {
            state: count(&fields, 1)?,
            unsolicited: fields.flag(2).unwrap_or(false),
        })
    }
}

/// 车机对 [`Setup`] 的答复。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// 车机已准备好接收；否则手机须等待。
    pub ready: bool,
    /// 尚未确认的数据至多几段：达到时手机暂停发送。
    pub unacked: u32,
    /// 车机接受的各种配置在服务说明中的序号。
    pub indices: Vec<u32>,
}

impl Config {
    const WAIT: u64 = 1;
    const READY: u64 = 2;

    pub fn write(&self) -> Bytes {
        let status = if self.ready {
            Config::READY
        } else {
            Config::WAIT
        };
        let mut writer = Writer::new()
            .number(1, status)
            .number(2, u64::from(self.unacked));
        for index in &self.indices {
            writer = writer.number(3, u64::from(*index));
        }
        writer.finish()
    }

    pub fn read(body: &[u8]) -> Result<Config, Malformed> {
        let fields = Fields::parse(body)?;
        let indices = fields.numbers(3).map(u32::try_from);
        Ok(Config {
            ready: number(&fields, 1)? == Config::READY,
            unacked: optional(&fields, 2)?,
            indices: indices.collect::<Result<_, _>>().map_err(|_| Malformed)?,
        })
    }
}

/// 手机开始在一条通道上发送。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    /// 本次发送的编号：确认时原样带回。
    pub session: i32,
    /// 所用的配置在服务说明中的序号。
    pub index: u32,
}

impl Start {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .int(1, self.session)
            .number(2, u64::from(self.index))
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<Start, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Start {
            session: int(&fields, 1)?,
            index: optional(&fields, 2)?,
        })
    }
}

/// 对收到的数据的确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    /// 发送的编号。
    pub session: i32,
    /// 确认的段数。
    pub count: u32,
}

impl Ack {
    fn fields<B: BufMut>(&self, writer: Writer<B>) -> Writer<B> {
        writer.int(1, self.session).number(2, u64::from(self.count))
    }

    pub fn write(&self) -> Bytes {
        self.fields(Writer::new()).finish()
    }

    /// 写在 `out` 已有的内容之后：反复写出时不分配内存。
    pub fn write_onto(&self, out: &mut BytesMut) {
        self.fields(Writer::onto(out));
    }

    /// 段数省略时为一。
    pub fn read(body: &[u8]) -> Result<Ack, Malformed> {
        let fields = Fields::parse(body)?;
        let given = fields.number(2).is_some();
        Ok(Ack {
            session: int(&fields, 1)?,
            count: if given { count(&fields, 2)? } else { 1 },
        })
    }
}

/// 手机请求画面的焦点：使用者在投屏的界面上要求返回车机自身的界面时，请求的是 [`video_focus::NATIVE`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFocusWanted {
    /// 见 [`video_focus`]。
    pub mode: u32,
}

impl VideoFocusWanted {
    pub fn write(&self) -> Bytes {
        Writer::new().number(2, u64::from(self.mode)).finish()
    }

    pub fn read(body: &[u8]) -> Result<VideoFocusWanted, Malformed> {
        let mode = optional(&Fields::parse(body)?, 2)?;
        Ok(VideoFocusWanted { mode })
    }
}

/// 车机告知的画面焦点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFocus {
    /// 见 [`video_focus`]。
    pub mode: u32,
    /// 不是对手机请求的答复。
    pub unsolicited: bool,
}

impl VideoFocus {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .number(1, u64::from(self.mode))
            .flag(2, self.unsolicited)
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<VideoFocus, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(VideoFocus {
            mode: count(&fields, 1)?,
            unsolicited: fields.flag(2).unwrap_or(false),
        })
    }
}

/// 手机要求开始或停止使用车机的麦克风。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicrophoneWanted {
    pub open: bool,
    /// 尚未确认的数据至多几段；省略时为零，表示没有限制。
    pub unacked: u32,
}

impl MicrophoneWanted {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .flag(1, self.open)
            .number(4, u64::from(self.unacked))
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<MicrophoneWanted, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(MicrophoneWanted {
            open: fields.flag(1).ok_or(Malformed)?,
            unacked: optional(&fields, 4)?,
        })
    }
}

/// 车机对麦克风请求的答复。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Microphone {
    /// 零表示成功。
    pub status: i32,
    /// 本次发送的编号。
    pub session: i32,
}

impl Microphone {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .int(1, self.status)
            .int(2, self.session)
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<Microphone, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(Microphone {
            status: int(&fields, 1)?,
            session: fields.int(2).unwrap_or(0),
        })
    }
}

/// 一段数据的时间戳与数据本身。不足 8 字节时没有。
pub fn stamped(body: &Bytes) -> Option<(u64, Bytes)> {
    let stamp = u64::from_be_bytes(*body.first_chunk()?);
    Some((stamp, body.slice(8..)))
}

/// 一个触点：编号与位置，位置以触摸屏中的像素计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub x: u32,
    pub y: u32,
    pub id: u32,
}

/// 一个按键的按下或抬起。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keystroke {
    /// 见 [`key`]。
    pub code: u32,
    pub down: bool,
}

/// 一次输入的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 触控：动作（见 [`action`]）、引起该动作的触点在 `pointers` 中的序号、此刻处于按下状态的各个触点。
    Touch {
        action: u32,
        index: u32,
        pointers: Vec<Pointer>,
    },
    /// 按键。
    Keys(Vec<Keystroke>),
    /// 相对量：键码与变化的量。旋钮（[`key::ROTARY`]）以此报告。
    Relative(Vec<(u32, i32)>),
}

/// 车机上的一次输入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// 输入发生的时刻。
    pub timestamp: u64,
    pub event: Event,
}

impl Report {
    pub fn write(&self) -> Bytes {
        let writer = Writer::new().number(1, self.timestamp);
        let writer = match &self.event {
            Event::Touch {
                action,
                index,
                pointers,
            } => {
                let mut touch = Writer::new();
                for pointer in pointers {
                    let pointer = Writer::new()
                        .number(1, u64::from(pointer.x))
                        .number(2, u64::from(pointer.y))
                        .number(3, u64::from(pointer.id));
                    touch = touch.message(1, pointer);
                }
                let touch = touch
                    .number(2, u64::from(*index))
                    .number(3, u64::from(*action));
                writer.message(3, touch)
            }
            Event::Keys(strokes) => {
                let mut keys = Writer::new();
                for stroke in strokes {
                    let stroke = Writer::new()
                        .number(1, u64::from(stroke.code))
                        .flag(2, stroke.down)
                        .number(3, 0);
                    keys = keys.message(1, stroke);
                }
                writer.message(4, keys)
            }
            Event::Relative(changes) => {
                let mut relative = Writer::new();
                for (code, delta) in changes {
                    let change = Writer::new().number(1, u64::from(*code)).int(2, *delta);
                    relative = relative.message(1, change);
                }
                writer.message(6, relative)
            }
        };
        writer.finish()
    }

    pub fn read(body: &[u8]) -> Result<Report, Malformed> {
        let fields = Fields::parse(body)?;
        let event = if let Some(touch) = nested(&fields, 3)? {
            let pointers = touch.each(1).map(|pointer| {
                let pointer = Fields::parse(pointer)?;
                Ok(Pointer {
                    x: count(&pointer, 1)?,
                    y: count(&pointer, 2)?,
                    id: count(&pointer, 3)?,
                })
            });
            Event::Touch {
                action: optional(&touch, 3)?,
                index: optional(&touch, 2)?,
                pointers: pointers.collect::<Result<_, Malformed>>()?,
            }
        } else if let Some(keys) = nested(&fields, 4)? {
            let strokes = keys.each(1).map(|stroke| {
                let stroke = Fields::parse(stroke)?;
                Ok(Keystroke {
                    code: count(&stroke, 1)?,
                    down: stroke.flag(2).ok_or(Malformed)?,
                })
            });
            Event::Keys(strokes.collect::<Result<_, Malformed>>()?)
        } else if let Some(relative) = nested(&fields, 6)? {
            let changes = relative.each(1).map(|change| {
                let change = Fields::parse(change)?;
                Ok((count(&change, 1)?, int(&change, 2)?))
            });
            Event::Relative(changes.collect::<Result<_, Malformed>>()?)
        } else {
            return Err(Malformed);
        };
        Ok(Report {
            timestamp: number(&fields, 1)?,
            event,
        })
    }
}

/// 手机声明它需要哪些按键。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// 见 [`key`]。
    pub codes: Vec<u32>,
}

impl Binding {
    pub fn write(&self) -> Bytes {
        let codes = self.codes.iter().map(|code| u64::from(*code));
        Writer::new().packed(1, codes).finish()
    }

    pub fn read(body: &[u8]) -> Result<Binding, Malformed> {
        let fields = Fields::parse(body)?;
        let codes = fields.numbers(1).map(u32::try_from);
        Ok(Binding {
            codes: codes.collect::<Result<_, _>>().map_err(|_| Malformed)?,
        })
    }
}

/// 手机要求车机开始报告一种传感器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorWanted {
    /// 见 [`sensing`]。
    pub kind: u32,
    /// 相邻两次报告的最短间隔。
    pub period: i64,
}

impl SensorWanted {
    pub fn write(&self) -> Bytes {
        Writer::new()
            .number(1, u64::from(self.kind))
            .number(2, self.period as u64)
            .finish()
    }

    pub fn read(body: &[u8]) -> Result<SensorWanted, Malformed> {
        let fields = Fields::parse(body)?;
        Ok(SensorWanted {
            kind: count(&fields, 1)?,
            period: fields.number(2).unwrap_or(0) as i64,
        })
    }
}

/// 传感器的取值。一条消息可以带有几种传感器的取值，此处识别其中两种。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// 行驶状态，见 [`driving`]。
    pub driving: Option<i32>,
    /// 是否夜间。
    pub night: Option<bool>,
}

impl Batch {
    pub fn write(&self) -> Bytes {
        let mut writer = Writer::new();
        if let Some(night) = self.night {
            writer = writer.message(10, Writer::new().flag(1, night));
        }
        if let Some(driving) = self.driving {
            writer = writer.message(13, Writer::new().int(1, driving));
        }
        writer.finish()
    }

    pub fn read(body: &[u8]) -> Result<Batch, Malformed> {
        let fields = Fields::parse(body)?;
        let driving = nested(&fields, 13)?.map(|driving| int(&driving, 1));
        let night = nested(&fields, 10)?.map(|night| night.flag(1).unwrap_or(false));
        Ok(Batch {
            driving: driving.transpose()?,
            night,
        })
    }
}
