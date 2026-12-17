//! 车机的麦克风：手机请求车机录制麦克风的声音，车机把录到的声音回传。
//!
//! - 开始录音：手机在下行通道上发送 [`crate::command::p2c::CAR_RECORD_START`]，正文是 JSON（[`Recording`]），
//!   车机应答「命令号加一」。三项缺少任何一项或不是整数时，车机丢弃该请求，不开始录音。
//! - 录到的声音：车机在请求通道上发送 [`crate::command::c2p::CAR_RECORD_DATA`]，正文是裸的 PCM。
//!   车机每发送一包都等待手机应答 [`crate::command::c2p::AUDIO_DATA_REPLY`]，长时间未收到时拆除整次投屏。
//! - 停止录音：手机在下行通道上发送 [`crate::command::p2c::CAR_RECORD_STOP`]，没有正文，车机应答「命令号加一」。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnMicUplink.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::format;
use alloc::vec::Vec;

use box_model::audio::Format;
use bytes::Bytes;
use serde_json::Value;

use crate::audio::FORMAT_S16LE;

/// 无法解析的正文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// 车机的麦克风可提供的格式，按优先顺序排列：单声道；在这几种采样率下，车机每包的时长约为三十毫秒。
pub fn formats() -> Vec<Format> {
    [16000, 48000, 8000]
        .into_iter()
        .map(|sample_rate| Format {
            sample_rate,
            channels: 1,
        })
        .collect()
}

/// 请求车机开始录音时声明的格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recording {
    pub sample_rate: i64,
    pub channels: i64,
    /// 编码的编号，见 [`FORMAT_S16LE`]。
    pub format: i64,
}

impl Recording {
    /// 按模型中的格式请求车机录制 16 位小端的 PCM。
    pub fn pcm(format: Format) -> Recording {
        Recording {
            sample_rate: i64::from(format.sample_rate),
            channels: i64::from(format.channels),
            format: FORMAT_S16LE,
        }
    }

    /// 正文的字节，键按字母顺序排列。
    pub fn encode(&self) -> Bytes {
        Bytes::from(format!(
            r#"{{"channel":{},"format":{},"sampleRate":{}}}"#,
            self.channels, self.format, self.sample_rate
        ))
    }

    /// 读取一份开始录音的请求。三项缺少任何一项，或有一项不是整数时，无法解析。
    pub fn parse(body: &[u8]) -> Result<Recording, Unreadable> {
        let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
            return Err(Unreadable);
        };
        let number = |key: &str| fields.get(key).and_then(Value::as_i64).ok_or(Unreadable);
        Ok(Recording {
            sample_rate: number("sampleRate")?,
            channels: number("channel")?,
            format: number("format")?,
        })
    }
}
