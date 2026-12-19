//! 各组用例共用的工具。
#![allow(dead_code)]

use box_model::audio::{Format, PerLane};
use box_model::capability::{Plan, VideoPlan};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};
use bytes::BytesMut;
use proto_carplay::info::{self, Profile};
use proto_carplay::pairing::{Identity, Phones};
use proto_carplay::phone::Manner;
use proto_carplay::plist::{self, Value};
use proto_carplay::receiver::{Records, Settings};
use proto_carplay::rtsp::{self, encode_request, Headers, Request, Response, Version};
use proto_carplay::screen::{Decoder, Error, Item, Key, Writer};
use proto_carplay::secure::{self, Channel, Opener, Sealer};
use proto_carplay::timing::Stamp;

pub fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("十六进制"))
        .collect()
}

/// 从 `from` 起逐一递增的 N 个字节。
pub fn counting<const N: usize>(from: u8) -> [u8; N] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

/// 一条请求在线上的字节。有正文时带上内容类型与长度。
pub fn written(
    method: &str,
    uri: &str,
    cseq: Option<u32>,
    body: &[u8],
    version: Version,
) -> Vec<u8> {
    let mut headers = Headers::new();
    if let Some(cseq) = cseq {
        headers.add("CSeq", &cseq.to_string());
    }
    if !body.is_empty() {
        headers.add("Content-Type", "application/octet-stream");
        headers.add("Content-Length", &body.len().to_string());
    }
    let request = Request {
        method: method.to_string(),
        uri: uri.to_string(),
        headers,
        body: body.to_vec().into(),
        version,
    };
    let mut out = BytesMut::new();
    encode_request(&request, &mut out);
    out.to_vec()
}

/// 一条没有正文的请求。
pub fn request(method: &str, uri: &str, cseq: u32) -> Vec<u8> {
    written(method, uri, Some(cseq), b"", Version::Rtsp)
}

/// 一条带正文的 `POST`。
pub fn posted(path: &str, cseq: u32, body: &[u8]) -> Vec<u8> {
    written("POST", path, Some(cseq), body, Version::Rtsp)
}

/// `wire` 中的各条应答。
pub fn responses(wire: &[u8]) -> Vec<Response> {
    let mut decoder = rtsp::Decoder::new();
    decoder.push(wire);
    let mut read = Vec::new();
    while let Some(response) = decoder.poll_response().expect("可以解析") {
        read.push(response);
    }
    read
}

/// `wire` 中恰好一条的应答。
pub fn response(wire: &[u8]) -> Response {
    let mut read = responses(wire);
    assert_eq!(read.len(), 1, "不是恰好一条应答");
    read.remove(0)
}

/// 应答的正文，须为一份属性列表。
pub fn plist_of(response: &Response) -> Value {
    assert_eq!(
        response.headers.get("Content-Type"),
        Some("application/x-apple-binary-plist")
    );
    plist::parse(&response.body).expect("可以解析")
}

/// 一条加密连接在一侧的两个方向。
pub struct Sealed {
    sealer: Sealer,
    opener: Opener,
}

impl Sealed {
    pub fn new(shared: &[u8], channel: Channel) -> Self {
        let (sealer, opener) = secure::phone(shared, channel);
        Sealed { sealer, opener }
    }

    /// 配件一侧同一条连接的两个方向。
    pub fn accessory(shared: &[u8], channel: Channel) -> Self {
        let (sealer, opener) = secure::accessory(shared, channel);
        Sealed { sealer, opener }
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let mut out = BytesMut::new();
        self.sealer.seal(plain, &mut out).expect("计数尚未耗尽");
        out.to_vec()
    }

    pub fn open(&mut self, wire: &[u8]) -> Vec<u8> {
        self.opener.push(BytesMut::from(wire));
        let mut plain = Vec::new();
        while let Some(frame) = self.opener.poll().expect("可以解密") {
            plain.extend(frame);
        }
        plain
    }
}

pub const SECRET: [u8; 32] = [7; 32];
pub const CONNECTION: u64 = 42;

pub fn key() -> Key {
    Key::derive(&SECRET, CONNECTION)
}

pub fn pair() -> (Writer, Decoder) {
    (Writer::new(&key()), Decoder::new(&key()))
}

/// 以 4 字节大端长度前缀分隔的一组 NAL 单元。
pub fn length_prefixed(units: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

/// 以 4 字节起始码分隔的一组 NAL 单元。
pub fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    }
    out
}

/// 把 `wire` 按每次 `chunk` 字节送入，取出全部的项。出错时返回此前已取出的项与错误。
pub fn feed(decoder: &mut Decoder, wire: &[u8], chunk: usize) -> (Vec<Item>, Option<Error>) {
    let mut items = Vec::new();
    for piece in wire.chunks(chunk.max(1)) {
        decoder.push(BytesMut::from(piece));
        loop {
            match decoder.poll() {
                Ok(Some(item)) => items.push(item),
                Ok(None) => break,
                Err(error) => return (items, Some(error)),
            }
        }
    }
    (items, None)
}

pub fn frame(bytes: &[u8]) -> Item {
    Item::Frame(bytes.to_vec().into())
}

pub fn sets(codec: Codec, bytes: &[u8]) -> Item {
    Item::ParameterSets {
        codec,
        annex_b: bytes.to_vec().into(),
    }
}

/// avcC 记录：长度前缀 4 字节。
pub fn avc_record(sequence: &[&[u8]], picture: &[&[u8]]) -> Vec<u8> {
    let mut record = vec![1, 0x64, 0x00, 0x1F, 0xFF, 0xE0 | sequence.len() as u8];
    for set in sequence {
        record.extend_from_slice(&(set.len() as u16).to_be_bytes());
        record.extend_from_slice(set);
    }
    record.push(picture.len() as u8);
    for set in picture {
        record.extend_from_slice(&(set.len() as u16).to_be_bytes());
        record.extend_from_slice(set);
    }
    record
}

/// hvcC 记录：长度前缀 4 字节，其后是给定的各数组（类型与其中的单元）。
pub fn hevc_record(arrays: &[(u8, &[&[u8]])]) -> Vec<u8> {
    let mut record = vec![0; 23];
    record[0] = 1;
    record[21] = 0xF3;
    record[22] = arrays.len() as u8;
    for (kind, units) in arrays {
        record.push(*kind);
        record.extend_from_slice(&(units.len() as u16).to_be_bytes());
        for unit in *units {
            record.extend_from_slice(&(unit.len() as u16).to_be_bytes());
            record.extend_from_slice(unit);
        }
    }
    record
}

pub const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC, 0x2B];
pub const PPS: &[u8] = &[0x68, 0xEE, 0x3C, 0xB0];
pub const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x0A, 0x0B, 0x0C];
pub const SLICE: &[u8] = &[0x41, 0x9A, 0x01, 0x02];

pub const ALL_INPUTS: InputKinds = InputKinds {
    touch: true,
    keys: true,
    rotary: true,
};

/// 单调时刻的起点对应的时刻：1900 年起的秒数与不足一秒的部分。
pub const EPOCH: Stamp = Stamp(3_975_000_000 << 32 | 0x4000_0000);
pub const PIN: &str = "3939";
pub const NAME: &str = "前排的屏";
pub const DEVICE: &str = "02:00:5E:10:00:01";
pub const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

/// 配件的长期身份。
pub fn accessory() -> Identity {
    Identity::new(b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33", counting(0x20))
}

/// 车主的手机。
pub fn owner() -> Identity {
    Identity::new(b"9A6F1C0E-7B2D-4F3A-8E15-0D4C6B7A2E91", counting(0x60))
}

/// 配件通知昼夜模式的命令。
pub fn night_mode(night: bool) -> Value {
    Value::dict([
        ("type", Value::string("setNightMode")),
        ("params", Value::dict([("nightMode", Value::Bool(night))])),
    ])
}

/// 配件请求关键帧的命令。
pub fn force_keyframe() -> Value {
    Value::dict([("type", Value::string("forceKeyFrame"))])
}

/// 配件转达语音键的命令：`action` 为 2 表示按下，为 3 表示松开。
pub fn request_siri(action: i64) -> Value {
    Value::dict([
        ("type", Value::string("requestSiri")),
        (
            "params",
            Value::dict([("siriAction", Value::integer(action))]),
        ),
    ])
}

/// 配件发送输入报告的命令：`device` 是输入设备的编号。
pub fn report(device: &str, bytes: &[u8]) -> Value {
    Value::dict([
        ("type", Value::string("hidSendReport")),
        ("uuid", Value::string(device)),
        ("hidReport", Value::Data(bytes.to_vec().into())),
    ])
}

/// 车主的手机，已与配件配对。它的时钟与配件的一致。
pub fn known() -> Manner {
    Manner {
        identity: owner(),
        accessory: Some(accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0x70),
        epoch: EPOCH,
    }
}

/// 乘客的手机。
pub fn passenger() -> Identity {
    Identity::new(b"C41D7E55-0B6A-4D2F-A3C8-5E9F1B2D7A60", counting(0x80))
}

/// 包含这些手机的配对记录，排在前面的最久未接入。
pub fn knowing(phones: &[Identity]) -> Phones {
    let mut known = Phones::new();
    for phone in phones {
        known.remember(phone.id(), phone.public());
    }
    known
}

pub fn settings() -> Settings {
    Settings {
        name: NAME.to_string(),
        device_id: DEVICE.to_string(),
        identity: accessory(),
        pin: PIN.to_string(),
        seed: counting(0x05),
        width_mm: 180,
        right_hand_drive: true,
        epoch: EPOCH,
    }
}

pub fn plan_of(codec: Codec, size: Size) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec,
            size,
            frame_rate: 50,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: ALL_INPUTS,
    }
}

pub fn plan() -> Plan {
    plan_of(Codec::H264, SIZE)
}

/// 按该计划应当报告给手机的能力表。
pub fn capabilities(plan: &Plan) -> Value {
    let video = plan.video.expect("有画面");
    info::info(&Profile {
        name: NAME.to_string(),
        device_id: DEVICE.to_string(),
        size: video.size,
        max_frame_rate: video.frame_rate,
        width_mm: 180,
        audio: plan.audio.clone(),
        microphone: plan.microphone.clone(),
        hevc: video.codec == Codec::H265,
        right_hand_drive: true,
    })
}

pub const STEREO: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
pub const WIDE: Format = Format {
    sample_rate: 24_000,
    channels: 1,
};
pub const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

/// 有声音的计划：媒体与播报 48 kHz 双声道，语音助手 24 kHz 单声道，通话与麦克风 16 kHz 单声道。
pub fn sounding_plan() -> Plan {
    Plan {
        audio: PerLane {
            media: Some(STEREO),
            guidance: Some(STEREO),
            voice: Some(WIDE),
            call: Some(SPEECH),
        },
        microphone: vec![SPEECH],
        ..plan()
    }
}

/// 接收端下方属于配件自身的两处：配对记录的存放处（把交来的记录保存在内存中），以及仿真的配件身份。
pub type Shelf = box_types::Beside<box_sim::Shelf<Records>, box_sim::Signer>;

/// 一段单声道的正弦波（16 位、低字节在前）：自第 `from` 个采样帧起的 `frames` 个采样帧。
pub fn tone(sample_rate: u32, from: usize, frames: usize) -> Vec<u8> {
    box_conformance::tone::tone(sample_rate, 1, from, frames)
}

/// 一段声音（16 位、低字节在前、各声道交错）是 [`tone`] 给出的正弦波，每个声道均如此。
pub fn assert_tone(sound: &[u8], sample_rate: u32, channels: u8) {
    let heard = box_conformance::tone::is_tone(sound, sample_rate, channels);
    assert!(heard, "不是送出的正弦波");
}
