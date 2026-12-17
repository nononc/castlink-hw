//! 声音：按用途分为几路，每一路有明确的开始与停止。
//!
//! 模型中的声音只有一种编码：16 位有符号整数、小端、各声道交错的 PCM。

use core::time::Duration;

use box_types::Instant;
use bytes::Bytes;

/// 声音的用途。各协议自身的划分方式由插件对应到这四路。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    /// 音乐与其他媒体。
    Media,
    /// 导航播报与提示音，可以叠加在媒体之上。
    Guidance,
    /// 语音助手。
    Voice,
    /// 通话。
    Call,
}

impl Lane {
    pub const ALL: [Lane; 4] = [Lane::Media, Lane::Guidance, Lane::Voice, Lane::Call];
}

/// 每一路各有一份的数据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerLane<T> {
    pub media: T,
    pub guidance: T,
    pub voice: T,
    pub call: T,
}

impl<T> PerLane<T> {
    pub fn get(&self, lane: Lane) -> &T {
        match lane {
            Lane::Media => &self.media,
            Lane::Guidance => &self.guidance,
            Lane::Voice => &self.voice,
            Lane::Call => &self.call,
        }
    }

    pub fn get_mut(&mut self, lane: Lane) -> &mut T {
        match lane {
            Lane::Media => &mut self.media,
            Lane::Guidance => &mut self.guidance,
            Lane::Voice => &mut self.voice,
            Lane::Call => &mut self.call,
        }
    }
}

/// PCM 的采样率与声道数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u8,
}

/// 某一路上的一段声音。格式在该路开始时给出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFrame {
    pub lane: Lane,
    pub data: Bytes,
    /// 转接盒收到该段的时刻。
    pub received: Instant,
}

/// 麦克风的一段声音。格式由打开麦克风时给出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicrophoneAudio {
    pub data: Bytes,
    /// 转接盒收到该段的时刻。
    pub received: Instant,
}

/// 压低媒体的音量，使其他声音清晰可闻。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Duck {
    /// 压低之后的音量，以原音量的百分之几计。100 表示恢复原音量。
    pub percent: u8,
    /// 变化到该音量所用的时长。
    pub ramp: Duration,
}
