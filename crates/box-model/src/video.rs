//! 画面：已经编码的视频，转接盒不解码。

use box_types::Instant;
use bytes::Bytes;

/// 视频的编码方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// 画面的大小，以像素计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

/// 画面的配置。内容源在第一帧之前给出，此后参数集变化时再次给出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    pub codec: Codec,
    /// 解码所需的参数集，各以 4 字节起始码开头。
    pub parameter_sets: Bytes,
}

/// 一帧画面：一个访问单元。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    /// 各 NAL 单元以起始码分隔。
    pub data: Bytes,
    /// 不依赖此前任何一帧即可解码。
    pub keyframe: bool,
    /// 转接盒收到该帧的时刻。
    pub received: Instant,
}
