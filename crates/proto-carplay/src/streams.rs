//! 手机建立会话、打开各路流时提出的要求与配件的应答（`SETUP`），各路声音的近况（`/feedback` 的应答），
//! 以及关闭若干路流的要求（`TEARDOWN`）。正文均为属性列表；此处只负责读写，不决定端口的取值。
//!
//! 验证通过之后，手机先发送一段不带流的 `SETUP`，给出它的时间同步端口与提议的功能；配件应答事件端口、
//! 时间同步端口与启用的功能。此后的 `SETUP` 带有 `streams`，其中每一项是一路流：类型 110 是画面，
//! 100、101、102 是声音。配件逐路应答数据端口，声音流另有控制端口，流的编号原样返回。
//!
//! 参照 CastLink 的 `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift` 与
//! `Sources/Experimental/CarPlaySameDevice/CarPlayUDPAudioReceiver.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::string::String;
use alloc::vec::Vec;

use box_model::audio::Lane;
use box_model::video::{Codec, Size};

use crate::audio::Format;
use crate::plist::Value;
use crate::timing::Stamp;

/// 一段 `SETUP` 中至多处理的流的数量。
pub const MOST_STREAMS: usize = 32;

const SCREEN: i64 = 110;

/// 声音流的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 100：主声音流，双向传输（通话与语音助手也使用它）。
    Main,
    /// 101：可与其他声音叠加播放的另一路。
    Alternate,
    /// 102：先缓冲后播放的媒体。
    MainHigh,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Main, Kind::Alternate, Kind::MainHigh];

    pub fn number(self) -> i64 {
        match self {
            Kind::Main => 100,
            Kind::Alternate => 101,
            Kind::MainHigh => 102,
        }
    }

    fn of(number: i64) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.number() == number)
    }
}

/// 一路声音的用途。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// 语音助手。
    Speech,
    /// 通话。
    Telephony,
    /// 提示音。
    Alert,
    /// 未特别指明。
    Default,
    /// 其他，或未填写。
    Other,
}

impl Purpose {
    /// 手机填写的用途名称（不区分大小写）对应的用途。
    pub fn named(name: &str) -> Purpose {
        const NAMES: [(&str, Purpose); 4] = [
            ("speechrecognition", Purpose::Speech),
            ("telephony", Purpose::Telephony),
            ("alert", Purpose::Alert),
            ("default", Purpose::Default),
        ];
        NAMES
            .into_iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name))
            .map_or(Purpose::Other, |(_, purpose)| purpose)
    }
}

/// 手机请求打开的一路声音。
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub kind: Kind,
    pub purpose: Purpose,
    /// 流的编号，保留手机填写的原样：应答中按相同的写法返回。未填写时没有。
    pub connection: Option<Value>,
    /// 手机指定的格式；未填写，或不是恰好一种可识别的格式时没有。
    pub format: Option<Format>,
    /// 手机在该路上请求车机麦克风的声音时，它接收这些声音的端口。
    pub microphone: Option<u16>,
    /// 手机明确声明不再在该路上请求麦克风的声音。
    pub withdraws_microphone: bool,
    /// 手机指定的每包的采样帧数；未填写，或不是正整数时没有。
    pub frames_per_packet: Option<u32>,
}

impl Audio {
    /// 流的编号的 64 位取值。未填写时为零。
    pub fn connection_id(&self) -> u64 {
        self.connection
            .as_ref()
            .and_then(Value::bits64)
            .unwrap_or(0)
    }

    /// 该路声音在中间模型中对应哪一路。
    pub fn lane(&self) -> Lane {
        lane(self.kind, self.purpose)
    }
}

/// 给定种类的流、给定用途的声音在中间模型中对应哪一路。
pub fn lane(kind: Kind, purpose: Purpose) -> Lane {
    match (kind, purpose) {
        (Kind::MainHigh, _) => Lane::Media,
        (Kind::Alternate, _) | (Kind::Main, Purpose::Alert) => Lane::Guidance,
        (Kind::Main, Purpose::Speech) => Lane::Voice,
        (Kind::Main, Purpose::Telephony) => Lane::Call,
        (Kind::Main, Purpose::Default | Purpose::Other) => Lane::Media,
    }
}

/// 手机请求打开的一路流。
#[derive(Clone, Debug, PartialEq)]
pub enum Stream {
    /// 画面，及其流的编号。
    Screen {
        connection: u64,
    },
    Audio(Audio),
}

/// 一段 `SETUP` 中手机的要求。
#[derive(Clone, Debug, PartialEq)]
pub enum Setup {
    /// 建立会话：手机的时间同步端口（没有时为零），以及它提议的功能（未列出时为 `None`）。
    Session {
        timing_port: u16,
        proposed: Option<Vec<String>>,
    },
    /// 打开若干路流。无法识别的种类不包含在内。
    Streams(Vec<Stream>),
}

fn port(value: Option<&Value>) -> Option<u16> {
    u16::try_from(value?.bits64()?).ok()
}

/// 读取一段 `SETUP` 的正文。正文不是字典时无法读取。
pub fn read(request: &Value) -> Option<Setup> {
    let Value::Dict(_) = request else {
        return None;
    };
    let Some(streams) = request.get("streams").and_then(Value::as_array) else {
        let proposed = request.get("features").and_then(Value::as_array);
        return Some(Setup::Session {
            timing_port: port(request.get("timingPort")).unwrap_or(0),
            proposed: proposed.map(|proposed| {
                let names = proposed.iter().filter_map(Value::as_str);
                names.map(String::from).collect()
            }),
        });
    };
    let streams = streams.iter().take(MOST_STREAMS).filter_map(stream);
    Some(Setup::Streams(streams.collect()))
}

fn stream(fields: &Value) -> Option<Stream> {
    let number = fields.get("type")?.as_i64()?;
    let connection = fields
        .get("streamConnectionID")
        .filter(|id| id.bits64().is_some());
    if number == SCREEN {
        let connection = connection.and_then(Value::bits64).unwrap_or(0);
        return Some(Stream::Screen { connection });
    }
    let kind = Kind::of(number)?;
    let purpose = fields.get("audioType").and_then(Value::as_str);
    let purpose = purpose.map_or(Purpose::Other, Purpose::named);
    let format = fields.get("audioFormat").and_then(Value::bits64);
    let format = format.and_then(Format::of_bit);
    let input = fields.get("input");
    let wants_input = input.is_none_or(|input| *input == Value::Bool(true));
    let asks = kind == Kind::Main
        && matches!(
            purpose,
            Purpose::Telephony | Purpose::Speech | Purpose::Default
        )
        && wants_input
        && format.is_some_and(|format| format.channels == 1);
    Some(Stream::Audio(Audio {
        kind,
        purpose,
        connection: connection.cloned(),
        format,
        microphone: port(fields.get("dataPort")).filter(|port| asks && *port != 0),
        withdraws_microphone: !wants_input,
        frames_per_packet: frames_per_packet(fields),
    }))
}

/// 手机为一路声音指定的每包的采样帧数：两种写法中先取 `spf`，没有时取 `framesPerPacket`。
fn frames_per_packet(fields: &Value) -> Option<u32> {
    let stated = fields.get("spf").or_else(|| fields.get("framesPerPacket"));
    u32::try_from(stated?.bits64()?)
        .ok()
        .filter(|frames| *frames != 0)
}

/// 本次会话启用的功能：分区显示；画面为 H.265 时在前面增加一项，手机据此按 H.265 输出画面；
/// 画面为 H.264 且大于 1920×1080 时再增加一项。手机列出了提议的功能时，只应答双方共有的功能。
pub fn enabled_features(
    codec: Codec,
    size: Size,
    proposed: Option<&[String]>,
) -> Vec<&'static str> {
    let large = u32::from(size.width) * u32::from(size.height) > 1920 * 1080;
    let wanted = [
        (codec == Codec::H265).then_some("hevc"),
        Some("viewAreas"),
        (codec == Codec::H264 && large).then_some("h.264Level5.1"),
    ];
    let offered = |name: &&str| proposed.is_none_or(|proposed| proposed.iter().any(|p| p == name));
    wanted.into_iter().flatten().filter(offered).collect()
}

/// 建立会话的应答：事件端口、时间同步端口（没有时为零）、启用的功能。
pub fn session_reply(event_port: u16, timing_port: u16, features: &[&str]) -> Value {
    let features = features.iter().map(|name| Value::string(name));
    Value::dict([
        ("eventPort", Value::integer(event_port)),
        ("timingPort", Value::integer(timing_port)),
        ("enabledFeatures", Value::Array(features.collect())),
    ])
}

/// 画面流的应答：数据端口。
pub fn screen_reply(data_port: u16) -> Value {
    Value::dict([
        ("type", Value::integer(SCREEN)),
        ("dataPort", Value::integer(data_port)),
    ])
}

/// 一路声音的应答：数据端口、控制端口；流的编号按手机的写法返回，未填写时应答零。
pub fn audio_reply(audio: &Audio, data_port: u16, control_port: u16) -> Value {
    let connection = audio.connection.clone();
    Value::dict([
        ("type", Value::integer(audio.kind.number())),
        ("dataPort", Value::integer(data_port)),
        ("controlPort", Value::integer(control_port)),
        (
            "streamConnectionID",
            connection.unwrap_or(Value::integer(0)),
        ),
    ])
}

/// 打开若干路流的应答：各路的应答按手机提出的顺序排列。
pub fn streams_reply(replies: Vec<Value>) -> Value {
    Value::dict([("streams", Value::Array(replies))])
}

/// 手机已打开的一路声音，供运行环境查看。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    pub kind: Kind,
    /// 该路声音在中间模型中对应的一路。
    pub lane: Lane,
    /// 手机指定的格式。
    pub wire: Format,
    /// 该路声音向上层交付时所用的格式；不交付时没有。
    pub forward: Option<box_model::audio::Format>,
    pub microphone: Microphone,
    /// 该路上已有通过验证的包到达。
    pub arrived: bool,
    /// 该路的声音已开始向上层交付。
    pub delivered: bool,
    /// 车机麦克风的声音已开始在该路上发送给手机。
    pub returned: bool,
}

/// 手机在一路声音上对车机麦克风的请求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Microphone {
    /// 手机没有在该路上请求麦克风的声音。
    Unasked,
    /// 手机请求麦克风的声音：向上层索取的格式。
    Asked(box_model::audio::Format),
    /// 手机请求麦克风的声音，而车机的麦克风没有可以按手机指定的格式送回的声音：不向上层索取。
    Unusable,
}

/// 一路声音的近况。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    pub kind: Kind,
    pub sample_rate: u32,
    /// 流的编号。
    pub connection: u64,
    /// 最近接收的一包的时间戳；尚未接收过时没有。
    pub sample_time: Option<u32>,
}

/// `/feedback` 的应答：各路声音最近接收到的位置，以及配件的当前时刻。没有任何一路声音时没有正文。
pub fn feedback(now: Stamp, heard: &[Heard]) -> Option<Value> {
    let entry = |heard: &Heard| {
        let mut entry = Vec::from([
            ("type", Value::integer(heard.kind.number())),
            ("sampleRate", Value::integer(heard.sample_rate)),
        ]);
        if let Some(sample_time) = heard.sample_time {
            entry.extend([
                ("sampleTime", Value::integer(sample_time)),
                ("timestamp", Value::uint64(now.0)),
                ("streamConnectionID", Value::uint64(heard.connection)),
            ]);
        }
        Value::Dict(
            entry
                .into_iter()
                .map(|(key, value)| (String::from(key), value))
                .collect(),
        )
    };
    let streams: Vec<Value> = heard.iter().map(entry).collect();
    (!streams.is_empty()).then(|| streams_reply(streams))
}

/// 手机要求关闭的流。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closing {
    /// 整个会话。
    Everything,
    /// 指明的若干路；无法识别的种类不包含在内。
    These { screen: bool, audio: Vec<Kind> },
}

/// 读取 `TEARDOWN` 的正文。没有正文，或未列出具体的流时，表示整个会话。
pub fn closing(body: Option<&Value>) -> Closing {
    let Some(streams) = body.and_then(|body| body.get("streams")?.as_array()) else {
        return Closing::Everything;
    };
    let numbers = streams
        .iter()
        .filter_map(|stream| stream.get("type")?.as_i64());
    let numbers: Vec<i64> = numbers.collect();
    Closing::These {
        screen: numbers.contains(&SCREEN),
        audio: numbers.into_iter().filter_map(Kind::of).collect(),
    }
}
