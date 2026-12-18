//! 页面与转接盒之间的消息。
//!
//! 页面在 `/stream` 上以 WebSocket 连接转接盒。文本消息是 JSON 写成的控制消息；二进制消息是媒体，
//! 第一个字节给出种类，时刻一律是 64 位、高位在前的微秒数。
//!
//! | 种类 | 内容 |
//! | --- | --- |
//! | [`VIDEO_KEY`]、[`VIDEO_DELTA`] | 时刻，其后是一帧画面（各 NAL 单元以起始码分隔，关键帧以参数集开头） |
//! | [`AUDIO`] | 时刻、采样率（四个字节）、声道数、所属的一路，其后是 16 位小端的 PCM |
//! | [`INIT`] | 分片的 MP4 的初始化段 |
//! | [`FRAGMENT_KEY`]、[`FRAGMENT_DELTA`] | 时刻，其后是一帧的片段 |
//!
//! 页面自行选择解码的途径并在第一条消息中告知（[`Decoder`]）：逐帧解码，或交给 `<video>` 播放分片的 MP4。
//!
//! 参照 CastLink 的 `Sources/Sinks/BrowserReceiver/BrowserWire.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use box_model::audio::{Format, Lane};
use box_model::video::Size;
use serde_json::{json, Value};

/// 一帧画面，关键帧。
pub const VIDEO_KEY: u8 = 1;
/// 一帧画面，依赖此前的帧。
pub const VIDEO_DELTA: u8 = 2;
/// 一段声音。
pub const AUDIO: u8 = 3;
/// 分片的 MP4 的初始化段。
pub const INIT: u8 = 4;
/// 分片的 MP4 的一个片段，关键帧。
pub const FRAGMENT_KEY: u8 = 5;
/// 分片的 MP4 的一个片段，依赖此前的帧。
pub const FRAGMENT_DELTA: u8 = 6;

/// 一条 `touches` 消息中至多采用的触点数；其余的不予采用。
pub const MOST_POINTS: usize = 10;
/// 窗口一条边的像素数上限：更大的数不是屏幕的大小。
pub const MOST_SIDE: u32 = 16_384;

/// 浏览器解码画面的途径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoder {
    /// 逐帧解码，画到画布上。
    Frames,
    /// 把分片的 MP4 交给 `<video>` 播放。
    Segments,
}

impl Decoder {
    /// 消息中的写法。
    pub fn name(self) -> &'static str {
        match self {
            Decoder::Frames => "webcodecs",
            Decoder::Segments => "mse",
        }
    }
}

/// 一帧画面或一个片段之前的九个字节：种类与时刻。
pub fn timed(kind: u8, micros: u64) -> [u8; 9] {
    let mut head = [kind; 9];
    for (byte, digit) in head.iter_mut().skip(1).zip(micros.to_be_bytes()) {
        *byte = digit;
    }
    head
}

/// 一路声音在消息中的编号。
pub fn stream(lane: Lane) -> u8 {
    match lane {
        Lane::Media => 0,
        Lane::Guidance => 1,
        // 页面为编号 2 的一路预留较长的缓冲，适用于成批到达的声音；此处各路均逐段到达。
        Lane::Voice => 3,
        Lane::Call => 4,
    }
}

/// 一段声音之前的十五个字节：种类、时刻、采样率、声道数、所属的一路。
pub fn sound(micros: u64, format: Format, lane: Lane) -> [u8; 15] {
    let mut head = [0; 15];
    let timed = timed(AUDIO, micros);
    let rate = format.sample_rate.to_be_bytes();
    let rest = [format.channels, stream(lane)];
    let parts = timed.iter().chain(&rate).chain(&rest);
    for (byte, part) in head.iter_mut().zip(parts) {
        *byte = *part;
    }
    head
}

/// 连接建立之后的第一条消息：页面的版本，是否显示触点，是否有声音。
///
/// 页面自身的版本与此不同时，说明浏览器中打开的是更新之前的页面，页面随即重新载入。
pub fn hello(page: &str, audio: bool) -> String {
    let hello = json!({
        "type": "hello", "page": page, "showTouches": true, "audio": audio, "securePort": 0,
    });
    hello.to_string()
}

/// 画面的格式：解码的途径、编码串、大小、每秒的帧数，以及显示的名称。
pub fn format(decoder: Decoder, codec: &str, size: Size, frame_rate: u8, name: &str) -> String {
    let format = json!({
        "type": "format", "decoder": decoder.name(), "codec": codec, "description": "",
        "width": size.width, "height": size.height, "fps": frame_rate, "name": name,
    });
    format.to_string()
}

/// 对 [`Inbound::Ping`] 的应答：原样带回页面给出的时刻，并给出转接盒此刻的微秒数。
pub fn pong(asked: f64, micros: u64) -> String {
    json!({ "type": "pong", "t0": asked, "s": micros }).to_string()
}

/// 本次投屏如何结束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// 没有出过画面即结束。
    NotStarted,
    /// 出过画面之后结束。
    Stopped,
}

/// 本次投屏已经结束：该连接上的最后一条消息。
pub fn end(how: End) -> String {
    let code = match how {
        End::NotStarted => "not-started",
        End::Stopped => "stopped",
    };
    json!({ "type": "end", "code": code }).to_string()
}

/// 页面的窗口可用于显示画面的大小，以屏幕的像素计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub width: u32,
    pub height: u32,
}

/// 页面报告的一个触点：位置是它在画面内所占的比例，0 至 1。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub id: i64,
    pub x: f64,
    pub y: f64,
}

/// 页面发来的一条控制消息。
#[derive(Clone, Debug, PartialEq)]
pub enum Inbound {
    /// 页面已就绪：它解码的途径，以及窗口的大小（没有给出时为 `None`）。
    Ready {
        decoder: Decoder,
        view: Option<View>,
    },
    /// 页面每秒发出一次，带有它此刻的时刻；每一条均须应答。
    Ping { asked: f64 },
    /// 此刻处于按下状态的全部触点。
    Touches(Vec<Point>),
    /// 页面需要一个关键帧才能继续显示。
    Keyframe,
    /// 页面自报的播放情况。
    Report,
}

/// 一个数。超出可表示范围的数无法读出，读出的数因而总是有限的。
fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// 一个数的整数部分：小于一时为零，不小于 `most` 时为 `most`。
///
/// 由该数的二进制表示直接取出，不经过可能截断的转换。
pub fn whole(value: f64, most: u32) -> u32 {
    if value.is_nan() || value < 1.0 {
        return 0;
    }
    if value >= f64::from(most) {
        return most;
    }
    // 此时该数不小于一且小于 2 的 32 次方：指数在 0 与 31 之间。
    let bits = value.to_bits();
    let exponent = (bits >> 52) & 0x7FF;
    let mantissa = bits & ((1 << 52) - 1) | 1 << 52;
    let shift = 1075u64.saturating_sub(exponent).min(63);
    u32::try_from(mantissa >> shift).unwrap_or(most)
}

/// 窗口的大小：页面给出的是布局的像素数与每个布局像素对应的屏幕像素数。
fn view(message: &Value) -> Option<View> {
    let side = |key: &str| number(message.get(key)).filter(|side| *side >= 1.0);
    let (width, height) = (side("viewW")?, side("viewH")?);
    let ratio = number(message.get("dpr")).filter(|ratio| (0.25..=8.0).contains(ratio));
    let ratio = ratio.unwrap_or(1.0);
    let pixels = |side: f64| whole(side * ratio + 0.5, MOST_SIDE).max(1);
    Some(View {
        width: pixels(width),
        height: pixels(height),
    })
}

fn point(entry: &Value) -> Option<Point> {
    let (x, y) = (number(entry.get("x"))?, number(entry.get("y"))?);
    // 编号只用于区分同时按下的几个触点：不是整数时按零计。
    let id = entry.get("id").and_then(Value::as_i64).unwrap_or(0);
    Some(Point { id, x, y })
}

/// 读出页面发来的一条控制消息。不是 JSON、没有种类、种类未知、缺少必需的内容时没有。
pub fn inbound(text: &str) -> Option<Inbound> {
    let message: Value = serde_json::from_str(text).ok()?;
    match message.get("type")?.as_str()? {
        "ready" => {
            let named = message.get("decoder").and_then(Value::as_str);
            let decoder = match named {
                Some("webcodecs") => Decoder::Frames,
                _ => Decoder::Segments,
            };
            let view = view(&message);
            Some(Inbound::Ready { decoder, view })
        }
        "ping" => {
            let asked = number(message.get("t0"))?;
            Some(Inbound::Ping { asked })
        }
        "touches" => {
            let listed = message.get("points").and_then(Value::as_array);
            let listed = listed.map(Vec::as_slice).unwrap_or_default();
            let points = listed.iter().take(MOST_POINTS).filter_map(point);
            Some(Inbound::Touches(points.collect()))
        }
        "keyframe" => Some(Inbound::Keyframe),
        "report" => Some(Inbound::Report),
        _ => None,
    }
}
