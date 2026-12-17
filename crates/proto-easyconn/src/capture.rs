//! 亿连的视频能力协商：车机在控制端口上发送 `0x10` 并附带一段 32 字节的视频配置，手机读取之后应答 `0x11`。
//!
//! 32 字节之后可能附有一段加密的车机编号，因此按「至少 32 字节」解析，只取前 32 字节。只有使会话无法成立的取值
//! 才予以拒绝（尺寸过小、编码器不是 H.264）；帧率、码率、采集偏好均为提示，原样记录，由协商限定范围。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnCapture.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use bytes::{BufMut, Bytes, BytesMut};

/// 控制端口上视频配置的命令号。
pub const COMMAND: u32 = 0x0010;
/// 视频配置的最少字节数。
pub const CONFIG: usize = 32;
/// H.264 的编码器编号。
pub const H264: u32 = 2;
/// 应答的码流尺寸的边长上限；车机请求的尺寸更大时先等比缩小。
pub const MAX_STREAM_DIMENSION: u32 = 3840;

/// 一段 32 字节视频配置的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    /// 车机请求的帧率；0 表示按需拉帧，不作限定。
    pub fps: u32,
    /// 车机要求的编码器。2 是 H.264。
    pub encoder: u32,
    /// 车机可解码的编码器。
    pub supported_codecs: u32,
    /// 画质的下限与上限。
    pub min_quality: u32,
    pub max_quality: u32,
    /// 码率提示（bit/s），不是帧率。
    pub bit_rate: u32,
    pub cap_screen_mode: u32,
    pub touch_mode: u32,
    /// 屏幕的方向与形状：1 为横向，2 为竖向，3 为横向的圆屏，4 为竖向的圆屏。
    pub orientation: u32,
    /// 画面显示在车机的哪一块屏幕上。
    pub display_id: u32,
    pub video_type: u32,
    pub support_extended_protocol: u32,
}

/// 视频配置无法读取的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 不足 32 字节。
    TooShort,
    /// 尺寸过小，无法输出画面。
    Size,
    /// 编码器不是 H.264。
    Encoder,
}

fn byte(config: &[u8; CONFIG], offset: usize) -> u32 {
    u32::from(*config.get(offset).unwrap_or(&0))
}

fn le(config: &[u8; CONFIG], offset: usize, count: usize) -> u32 {
    (0..count).fold(0, |value, i| value | byte(config, offset + i) << (i * 8))
}

impl Config {
    /// 读取一段视频配置。
    pub fn parse(body: &[u8]) -> Result<Config, Error> {
        let Some(config) = body.first_chunk::<CONFIG>() else {
            return Err(Error::TooShort);
        };
        let width = le(config, 0, 2);
        let height = le(config, 2, 2);
        let encoder = le(config, 8, 4);
        if width < 16 || height < 16 {
            return Err(Error::Size);
        }
        if encoder != H264 {
            return Err(Error::Encoder);
        }
        Ok(Config {
            width,
            height,
            fps: le(config, 4, 4),
            encoder,
            supported_codecs: le(config, 12, 4),
            min_quality: le(config, 16, 2),
            max_quality: le(config, 18, 2),
            bit_rate: le(config, 20, 4),
            cap_screen_mode: le(config, 24, 1),
            touch_mode: le(config, 25, 1),
            orientation: le(config, 26, 1),
            display_id: le(config, 27, 1),
            video_type: le(config, 28, 1),
            support_extended_protocol: le(config, 29, 1),
        })
    }

    /// 一台横屏的车机请求 H.264 画面时通常发送的配置：帧率不作限定，码率提示为 4 Mbit/s。
    /// 供虚拟车机与用例在此基础上改动个别项。
    pub fn h264(width: u32, height: u32) -> Config {
        Config {
            width,
            height,
            fps: 0,
            encoder: H264,
            supported_codecs: H264,
            min_quality: 0,
            max_quality: 0,
            bit_rate: 0x40_0000,
            cap_screen_mode: 0,
            touch_mode: 1,
            orientation: 1,
            display_id: 0,
            video_type: 0,
            support_extended_protocol: 0,
        }
    }

    /// 写出 32 字节的视频配置。布局只在此处定义，供虚拟车机与用例共用。
    pub fn encode(&self) -> Bytes {
        let mut body = [0u8; CONFIG];
        let mut put = |value: u32, offset: usize, count: usize| {
            for i in 0..count {
                if let Some(slot) = body.get_mut(offset + i) {
                    *slot = ((value >> (i * 8)) & 0xFF) as u8;
                }
            }
        };
        put(self.width, 0, 2);
        put(self.height, 2, 2);
        put(self.fps, 4, 4);
        put(self.encoder, 8, 4);
        put(self.supported_codecs, 12, 4);
        put(self.min_quality, 16, 2);
        put(self.max_quality, 18, 2);
        put(self.bit_rate, 20, 4);
        put(self.cap_screen_mode, 24, 1);
        put(self.touch_mode, 25, 1);
        put(self.orientation, 26, 1);
        put(self.display_id, 27, 1);
        put(self.video_type, 28, 1);
        put(self.support_extended_protocol, 29, 1);
        Bytes::copy_from_slice(&body)
    }

    /// 协商的应答：编码器（4）、码流宽（2）、码流高（2）；车机声明了扩展能力时再追加一个 0。
    pub fn reply(&self, width: u32, height: u32) -> Bytes {
        let mut out = BytesMut::new();
        out.put_u32_le(self.encoder);
        out.put_u16_le(low16(width));
        out.put_u16_le(low16(height));
        if self.support_extended_protocol != 0 {
            out.put_u8(0);
        }
        out.freeze()
    }

    /// 手机应答并据以输出画面的码流尺寸：车机请求的尺寸先等比缩小到长边不超过 `maximum`，再向下取为 16 的倍数。
    ///
    /// 车机对首帧进行一项严格的校验：SPS 的宏块数乘以 16 必须等于应答的宽与高，否则丢弃全部帧。H.264 的编码尺寸必然
    /// 是 16 的倍数，因此只有应答按宏块对齐的尺寸、且内容源按相同尺寸输出画面时，校验才能通过。
    pub fn stream_size(&self, maximum: u32) -> (u32, u32) {
        let (mut width, mut height) = (self.width, self.height);
        let longest = width.max(height);
        if longest > maximum && maximum > 0 {
            // 按整数计算，长边恰好等于上限。
            width = (width.saturating_mul(maximum)) / longest;
            height = (height.saturating_mul(maximum)) / longest;
        }
        (floor16(width), floor16(height))
    }
}

fn low16(value: u32) -> u16 {
    (value & 0xFFFF) as u16
}

/// 向下取为 16 的倍数，但不小于 16。
fn floor16(value: u32) -> u32 {
    (value & !15).max(16)
}

/// 车机镜像视图的像素尺寸（宽、高）：车机回传的触控坐标位于该空间内。
///
/// 车机把应答的码流（`stream`）等比放入屏区（`requested`，即它请求的尺寸）并居中。屏区的宽高比与码流不同时，
/// 视图既不等于请求的尺寸，也不等于应答的尺寸，必须按相同的算法计算才能使触点对准。运算采用单精度并向零取整，
/// 与车机的计算结果逐像素一致。码流尺寸为零时视图即为屏区。
pub fn view_size(requested: (u32, u32), stream: (u32, u32)) -> (u32, u32) {
    let (area_width, area_height) = requested;
    let (stream_width, stream_height) = stream;
    if stream_width == 0 || stream_height == 0 {
        return requested;
    }
    let ratio_width = area_width as f32 / stream_width as f32;
    let ratio_height = area_height as f32 / stream_height as f32;
    if ratio_width >= ratio_height {
        (truncate(ratio_height * stream_width as f32), area_height)
    } else {
        (area_width, truncate(ratio_width * stream_height as f32))
    }
}

/// 镜像视图在屏区内的留边（横向、纵向）：视图居中，有留边的方向上为「屏区减视图」整除 2，另一个方向上为 0。
///
/// 车机回传触控时，线上的坐标比视图内的位置少一段留边，接收的一方须把它加上。
pub fn view_offset(requested: (u32, u32), stream: (u32, u32)) -> (u32, u32) {
    let (view_width, view_height) = view_size(requested, stream);
    (
        requested.0.saturating_sub(view_width) / 2,
        requested.1.saturating_sub(view_height) / 2,
    )
}

/// 把一个单精度数向零取整。负数与非数取 0，超出范围的取上限。
fn truncate(value: f32) -> u32 {
    const MANTISSA_BITS: u32 = 23;
    const BIAS: u32 = 127;
    let bits = value.to_bits();
    let exponent = (bits >> MANTISSA_BITS) & 0xFF;
    if bits >> 31 != 0 || exponent < BIAS || value.is_nan() {
        return 0;
    }
    let mantissa = (bits & 0x007F_FFFF) | 0x0080_0000;
    match exponent - BIAS {
        shift @ 0..=MANTISSA_BITS => mantissa >> (MANTISSA_BITS - shift),
        shift @ 24..=31 => mantissa << (shift - MANTISSA_BITS),
        _ => u32::MAX,
    }
}
