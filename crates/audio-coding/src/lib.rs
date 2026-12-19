//! 声音的编解码：Opus 的各包与未压缩的采样之间的转换。
//!
//! 中间模型中的声音是未压缩的：16 位、低字节在前、各声道交错。对端只以 Opus 传送的一路声音由协议的状态机
//! 经此解码，送往对端的声音经此编码。编解码的算法由 `opus-rs` 提供（见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`）；此处规定使用它的方式：
//!
//! - 解码器给出的采样率与声道数由使用方确定，与各包编码时的采样率无关：一包之中写有它所用的带宽，
//!   解码器把它解成使用方要求的采样率。编码器的输入同样可以是 [`RATES`] 中的任何一种采样率。
//! - 编码器面向语音，每包 [`FRAME`]，码率由使用方给出；输入须恰为一包的采样。
//! - 各包来自对端。解码器无法解码的包被拒绝，其后的包仍然解码；面对任意字节时不 panic，由用例核对。
//! - 只有一个字节的包表示对端在该段时间内没有声音需要传送：解码器给出相应时长的声音。
//!   包未到达时不作补偿：使用方只交付到达的包。
//! - 稳定之后，编码与解码自身均不分配内存：所需的空间在构造时取得。结果追加到使用方给出的缓冲区，
//!   其容量由使用方安排。
//!
//! 有标准库的目标上，编解码器的状态位于堆上，各个对象本身很小。没有标准库的目标上，状态内联在对象之中：
//! 一个对象有数百 KB，构造时经过栈。

#![no_std]
#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::cast_possible_truncation
    )
)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::time::Duration;

use opus_rs::{Application, OpusDecoder, OpusEncoder};

/// 可以采用的采样率，以赫兹计：解码器的输出与编码器的输入均须是其中之一。
pub const RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];
/// 编码器每包的时长。
pub const FRAME: Duration = Duration::from_millis(20);
/// 一包至多的时长：解码器按它准备空间。
pub const LONGEST: Duration = Duration::from_millis(120);
/// [`LONGEST`] 是 [`FRAME`] 的多少倍。
const LONGEST_IN_FRAMES: u32 = 6;
/// 编码器给出的一包的字节数上限。
pub const MOST_PACKET: usize = 1275;
/// 编码器接受的码率的范围，以比特每秒计。
pub const BITRATES: core::ops::RangeInclusive<u32> = 6_000..=510_000;

/// 一包无法解码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Undecodable;

/// 每秒 `sample_rate` 个采样帧时，编码器的一包（[`FRAME`]）所含的采样帧数。
pub const fn frames_per_packet(sample_rate: u32) -> u32 {
    sample_rate / 50
}

/// 一段声音的采样帧数换算为 `usize`。
fn count(frames: u32) -> usize {
    usize::try_from(frames).unwrap_or(usize::MAX)
}

/// 编解码器接受的采样率与声道数：采样率是 [`RATES`] 之一，声道数是 1 或 2。
fn accepted(sample_rate: u32, channels: u8) -> Option<(i32, usize)> {
    let known = RATES.contains(&sample_rate) && (1..=2).contains(&channels);
    let rate = i32::try_from(sample_rate).ok().filter(|_| known)?;
    Some((rate, usize::from(channels)))
}

/// 是否有该采样率与声道数的编解码器：解码器可以给出、编码器可以接受这样的声音。
pub fn supports(sample_rate: u32, channels: u8) -> bool {
    accepted(sample_rate, channels).is_some()
}

/// 解码器给出的一个采样换算为 16 位：1.0 对应 32768，四舍五入，超出范围的取端点。
///
/// 整数部分由该数的二进制表示直接取出，不经过可能截断的转换。
fn sixteen(sample: f32) -> i16 {
    let scaled = sample * 32768.0;
    // 绝对值加上二分之一之后的整数部分，即四舍五入之后的绝对值。
    let bits = (scaled.abs() + 0.5).to_bits();
    let exponent = (bits >> 23) & 0xFF;
    let mantissa = (bits & 0x007F_FFFF) | 0x0080_0000;
    let magnitude = match exponent {
        // 小于一。
        0..=126 => 0,
        // 不小于一且小于 2 的 16 次方：该数等于 `mantissa` 乘以 2 的 `exponent - 150` 次方。
        127..=142 => mantissa >> (150 - exponent),
        // 更大的数、无穷大与不是数的值。
        _ => u32::from(u16::MAX),
    };
    let magnitude = i32::try_from(magnitude).unwrap_or(i32::MAX);
    let value = if scaled.is_sign_negative() {
        -magnitude
    } else {
        magnitude
    };
    let clamped = value.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
    i16::try_from(clamped).unwrap_or(0)
}

/// Opus 的解码器：一路声音自始至终使用同一个，相邻的包之间有状态。
pub struct Decoder {
    codec: Box<OpusDecoder>,
    channels: usize,
    /// 一包至多解出的采样帧数。
    most: usize,
    /// 解出的采样在换算为 16 位之前的存放处。
    scratch: Vec<f32>,
}

impl Decoder {
    /// 解出的声音每秒 `sample_rate` 个采样帧、`channels` 个声道。
    /// 采样率不是 [`RATES`] 之一、声道数不是 1 或 2 时没有。
    pub fn new(sample_rate: u32, channels: u8) -> Option<Decoder> {
        let (rate, channels) = accepted(sample_rate, channels)?;
        let codec = OpusDecoder::new(rate, channels).ok()?;
        let most = count(frames_per_packet(sample_rate).saturating_mul(LONGEST_IN_FRAMES));
        Some(Decoder {
            codec: Box::new(codec),
            channels,
            most,
            scratch: alloc::vec![0.0; most.saturating_mul(channels)],
        })
    }

    /// 解码一包：采样（16 位、低字节在前、各声道交错）追加到 `out`，返回采样帧数。
    /// 该包被拒绝时 `out` 不变。
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<u8>) -> Result<usize, Undecodable> {
        // 空的包在编解码器中表示一包未到达，须另行指明时长：使用方不以此补偿。
        if packet.is_empty() {
            return Err(Undecodable);
        }
        let decoded = self.codec.decode(packet, self.most, &mut self.scratch);
        let frames = decoded.map_err(|_| Undecodable)?;
        let samples = frames.saturating_mul(self.channels);
        let samples = self.scratch.get(..samples).ok_or(Undecodable)?;
        out.reserve(samples.len().saturating_mul(2));
        for sample in samples {
            out.extend_from_slice(&sixteen(*sample).to_le_bytes());
        }
        Ok(frames)
    }
}

/// Opus 的编码器：一路声音自始至终使用同一个，相邻的包之间有状态。
pub struct Encoder {
    codec: Box<OpusEncoder>,
    channels: usize,
    /// 一包的采样帧数。
    frame: usize,
    /// 一包的采样在交给编码器之前的存放处。
    samples: Vec<i16>,
    /// 编码器写出一包的存放处。
    packet: Vec<u8>,
}

impl Encoder {
    /// 输入是每秒 `sample_rate` 个采样帧、`channels` 个声道的语音，编码为每秒约 `bitrate` 比特。
    /// 采样率不是 [`RATES`] 之一、声道数不是 1 或 2、码率不在 [`BITRATES`] 之内时没有。
    pub fn new(sample_rate: u32, channels: u8, bitrate: u32) -> Option<Encoder> {
        let (rate, channels) = accepted(sample_rate, channels)?;
        let bitrate = Some(bitrate).filter(|bitrate| BITRATES.contains(bitrate))?;
        let bitrate = i32::try_from(bitrate).ok()?;
        let mut codec = OpusEncoder::new(rate, channels, Application::Voip).ok()?;
        codec.bitrate_bps = bitrate;
        let frame = count(frames_per_packet(sample_rate));
        Some(Encoder {
            codec: Box::new(codec),
            channels,
            frame,
            samples: Vec::with_capacity(frame.saturating_mul(channels)),
            packet: alloc::vec![0; MOST_PACKET],
        })
    }

    /// 一包的采样的字节数：[`Encoder::encode`] 的输入须恰为该长度。
    pub fn frame_bytes(&self) -> usize {
        self.frame.saturating_mul(self.channels).saturating_mul(2)
    }

    /// 编码一包：`pcm` 是恰为一包的采样（16 位、低字节在前、各声道交错）。包的字节追加到 `out`，
    /// 返回其字节数，至多 [`MOST_PACKET`]。长度不符、或编码器无法编码时没有，`out` 不变。
    pub fn encode(&mut self, pcm: &[u8], out: &mut Vec<u8>) -> Option<usize> {
        if pcm.len() != self.frame_bytes() {
            return None;
        }
        let (pairs, _) = pcm.as_chunks::<2>();
        self.samples.clear();
        self.samples
            .extend(pairs.iter().map(|pair| i16::from_le_bytes(*pair)));
        let written = self
            .codec
            .encode_i16(&self.samples, self.frame, &mut self.packet);
        let packet = self.packet.get(..written.ok()?)?;
        out.extend_from_slice(packet);
        Some(packet.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_is_rounded_to_sixteen_bits_and_kept_within_their_range() {
        let cases = [
            (0.0, 0),
            (-0.0, 0),
            (1.0 / 32768.0, 1),
            (-1.0 / 32768.0, -1),
            (0.4 / 32768.0, 0),
            (-0.4 / 32768.0, 0),
            (0.5 / 32768.0, 1),
            (-0.5 / 32768.0, -1),
            (1.4 / 32768.0, 1),
            (1.6 / 32768.0, 2),
            (0.5, 16384),
            (-0.5, -16384),
            (32766.4 / 32768.0, 32766),
            (32766.6 / 32768.0, 32767),
            (1.0, 32767),
            (-1.0, -32768),
            (-32767.6 / 32768.0, -32768),
            (1.999, 32767),
            (-1.999, -32768),
            (2.0, 32767),
            (-2.0, -32768),
            (7.5, 32767),
            (-7.5, -32768),
            (f32::MAX, 32767),
            (f32::MIN, -32768),
            (f32::INFINITY, 32767),
            (f32::NEG_INFINITY, -32768),
            (f32::MIN_POSITIVE, 0),
            (f32::MIN_POSITIVE / 2.0, 0),
        ];
        for (sample, expected) in cases {
            assert_eq!(sixteen(sample), expected, "{sample}");
        }
        // 不是数的值不使换算出错：取某一个端点。
        assert!(sixteen(f32::NAN).unsigned_abs() >= 32767);
        // 每一个 16 位的值经两次换算之后不变。
        for value in i16::MIN..=i16::MAX {
            assert_eq!(sixteen(f32::from(value) / 32768.0), value);
        }
    }

    #[test]
    fn a_packet_of_the_encoder_lasts_a_fiftieth_of_a_second() {
        assert_eq!(FRAME * 50, Duration::from_secs(1));
        assert_eq!(FRAME * LONGEST_IN_FRAMES, LONGEST);
        assert_eq!(RATES.map(frames_per_packet), [160, 240, 320, 480, 960]);
        assert_eq!(count(7), 7);
    }

    #[test]
    fn only_the_listed_rates_in_one_or_two_channels_are_accepted() {
        for rate in RATES {
            let signed = i32::try_from(rate).expect("在范围之内");
            assert_eq!(accepted(rate, 1), Some((signed, 1)));
            assert_eq!(accepted(rate, 2), Some((signed, 2)));
            assert_eq!(accepted(rate, 0), None);
            assert_eq!(accepted(rate, 3), None);
        }
        for rate in [0, 7_999, 11_025, 32_000, 44_100, 96_000, u32::MAX] {
            assert_eq!(accepted(rate, 1), None, "{rate}");
        }
    }
}
