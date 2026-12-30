//! 声音流：手机发来的各路声音，以及发送给手机的麦克风声音。每包是一个数据报。两个方向各有发送一侧
//! （[`Sender`]）与接收一侧（[`Receiver`]），配件使用其中一对，另一对属于手机一侧，供仿真与用例使用。
//!
//! 一包依次为 12 字节的头、密文、16 字节的校验值、8 字节的计数（小端）。头由 `0x80`、载荷类型、
//! 序号（大端 2 字节）、时间戳（大端 4 字节）、4 字节的流标识组成。加密算法为 ChaCha20-Poly1305，随机数是
//! 4 个零字节后接末尾的 8 字节计数，附加认证数据是头的后 8 字节。密钥由配对得到的共享值派生：HKDF-SHA512，
//! 盐是 `DataStream-Salt` 后接连接编号的十进制表示，手机发来的方向使用 `DataStream-Output-Encryption-Key`，
//! 发送给手机的方向使用 `DataStream-Input-Encryption-Key`。
//!
//! 数据报可能乱序、重复。接收一侧记录已见到的最大计数，以及其前 64 个计数中哪些已见到：已见到的包不再接收，
//! 更早的包同样不接收。
//!
//! 未压缩的声音在线上是 16 位、高字节在前、各声道交错。Opus 的声音每包的载荷是一个 Opus 包；
//! 时间戳同样以采样帧计，按协商的格式的采样率。此处只负责封包与解包，不编码也不解码。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayScreenStream/AudioStream.swift` 写成，该文件的一部分在
//! CastLink 中改写自 CarWithin；Opus 的码率参照 CastLink 的
//! `Sources/Experimental/CarPlaySameDeviceApple/AppleCarPlayAudioEncoder.swift`。出处见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use bytes::{BufMut, BytesMut};
use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::ChaCha20Poly1305;

use crate::crypt::{nonce, Key, FROM_PHONE, TAG, TO_PHONE};

const HEADER: usize = 12;
const COUNT: usize = 8;
/// 记录计数最大的一包及其之前该数量的包是否已见到。
const WINDOW: u64 = 64;

/// 最短的一包：没有载荷。
pub const SMALLEST: usize = HEADER + TAG + COUNT;
/// 最长的一包：一个数据报所能容纳的长度。
pub const LARGEST: usize = 65507;
/// 发送给手机的一包中载荷的字节数上限。
pub const MOST_PAYLOAD: usize = 64000;

/// 发送给手机的麦克风声音所用的载荷类型。
const MICROPHONE: u8 = 100;
/// 手机发来的声音所用的载荷类型。
const SOUND: u8 = 96;

/// 声音的编码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// 未压缩的 16 位采样。
    Pcm,
    AacLc,
    Opus,
}

/// 一种声音格式。协商时每种格式以一个标志位表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub codec: Codec,
    pub sample_rate: u32,
    pub channels: u8,
}

const FORMATS: [(u64, Codec, u32, u8); 17] = [
    (0x4, Codec::Pcm, 8000, 1),
    (0x8, Codec::Pcm, 8000, 2),
    (0x10, Codec::Pcm, 16000, 1),
    (0x20, Codec::Pcm, 16000, 2),
    (0x40, Codec::Pcm, 24000, 1),
    (0x80, Codec::Pcm, 24000, 2),
    (0x100, Codec::Pcm, 32000, 1),
    (0x200, Codec::Pcm, 32000, 2),
    (0x400, Codec::Pcm, 44100, 1),
    (0x800, Codec::Pcm, 44100, 2),
    (0x4000, Codec::Pcm, 48000, 1),
    (0x8000, Codec::Pcm, 48000, 2),
    (0x40_0000, Codec::AacLc, 44100, 2),
    (0x80_0000, Codec::AacLc, 48000, 2),
    (0x1000_0000, Codec::Opus, 16000, 1),
    (0x2000_0000, Codec::Opus, 24000, 1),
    (0x4000_0000, Codec::Opus, 48000, 1),
];

/// 一路声音以 Opus 传送时，编码一侧所用的码率，以比特每秒计：`sample_rate` 是协商的格式的采样率。
pub const fn opus_bitrate(sample_rate: u32) -> u32 {
    if sample_rate < 48_000 {
        32_000
    } else {
        64_000
    }
}

impl Format {
    /// 该标志位表示的格式。不是恰好一个可识别的标志位时没有。
    pub fn of_bit(bit: u64) -> Option<Format> {
        let (_, codec, sample_rate, channels) =
            FORMATS.into_iter().find(|(known, ..)| *known == bit)?;
        Some(Format {
            codec,
            sample_rate,
            channels,
        })
    }

    /// 表示该格式的标志位。协商中没有的格式没有对应的标志位。
    pub fn bit(self) -> Option<u64> {
        FORMATS
            .into_iter()
            .find(|(_, codec, sample_rate, channels)| {
                (*codec, *sample_rate, *channels) == (self.codec, self.sample_rate, self.channels)
            })
            .map(|(bit, ..)| bit)
    }
}

/// 转换一段未压缩声音的字节序：线上高字节在前，转接盒内低字节在前，两个方向是同一操作。
/// 长度不是整数个采样帧时不作改动，返回 `false`。
pub fn swap_byte_order(samples: &mut [u8], channels: u8) -> bool {
    let frame = 2 * usize::from(channels);
    if frame == 0 || !samples.len().is_multiple_of(frame) {
        return false;
    }
    let (pairs, _) = samples.as_chunks_mut::<2>();
    for pair in pairs {
        pair.reverse();
    }
    true
}

/// 一包声音无法接收的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 不是一包声音：长度不符，或第一个字节不是 `0x80`。
    Malformed,
    /// 该包已见到，或早于记录范围内的所有包。
    Stale,
    /// 校验不符。
    Authentication,
}

/// 接收到的一包。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// 该包第一个采样的时间戳，以采样帧计。
    pub timestamp: u32,
    /// 载荷：位于收到的数据报所在的内存中。
    pub payload: BytesMut,
}

/// 接收一侧：手机发来的一路声音。
pub struct Receiver {
    cipher: ChaCha20Poly1305,
    /// 已见到的最大计数。
    newest: Option<u64>,
    /// 第 n 位为 1：计数比 `newest` 小 n 的包已见到。
    seen: u64,
}

impl Receiver {
    /// 配件一侧：接收手机发来的一路声音。
    pub fn new(shared: &[u8], connection: u64) -> Self {
        Receiver::keyed(&Key::of_stream(shared, connection, FROM_PHONE))
    }

    /// 手机一侧：接收配件发来的麦克风声音。供仿真与用例使用。
    pub fn phone(shared: &[u8], connection: u64) -> Self {
        Receiver::keyed(&Key::of_stream(shared, connection, TO_PHONE))
    }

    fn keyed(key: &Key) -> Self {
        Receiver {
            cipher: key.cipher(),
            newest: None,
            seen: 0,
        }
    }

    /// 解密一个数据报：密文在数据报所在的内存中原地解密，载荷不复制。无法解密的包不记为已见到。
    pub fn open(&mut self, mut datagram: BytesMut) -> Result<Packet, Error> {
        if !(SMALLEST..=LARGEST).contains(&datagram.len()) || !datagram.starts_with(&[0x80]) {
            return Err(Error::Malformed);
        }
        let mut body = datagram.split_off(HEADER);
        let header = datagram.first_chunk::<HEADER>().ok_or(Error::Malformed)?;
        let [_, _, _, _, associated @ ..] = *header;
        let [t0, t1, t2, t3, ..] = associated;
        let (sealed, count) = body.split_last_chunk::<COUNT>().ok_or(Error::Malformed)?;
        let (_, tag) = sealed.split_last_chunk::<TAG>().ok_or(Error::Malformed)?;
        let (count, tag) = (*count, *tag);
        body.truncate(body.len() - COUNT - TAG);

        let number = u64::from_le_bytes(count);
        let behind = self.newest.and_then(|newest| newest.checked_sub(number));
        if behind.is_some_and(|behind| behind >= WINDOW || self.seen & (1 << behind) != 0) {
            return Err(Error::Stale);
        }
        self.cipher
            .decrypt_inout_detached(
                &nonce(count).into(),
                &associated,
                body.as_mut().into(),
                &tag.into(),
            )
            .map_err(|_| Error::Authentication)?;
        match behind {
            Some(behind) => self.seen |= 1 << behind,
            None => {
                let ahead = self.newest.map_or(0, |newest| number - newest);
                let earlier = if ahead < WINDOW {
                    self.seen << ahead
                } else {
                    0
                };
                self.seen = earlier | 1;
                self.newest = Some(number);
            }
        }
        Ok(Packet {
            timestamp: u32::from_be_bytes([t0, t1, t2, t3]),
            payload: body,
        })
    }
}

/// 发送一侧：把各段声音分别封装为一包。
///
/// 各个封装的方法把一包写在 `out` 的末尾并切出：载荷复制一次，在 `out` 中原地加密。`out` 的末尾可以容纳
/// 一包（[`SMALLEST`] 加载荷的长度）时不分配内存。
pub struct Sender {
    cipher: ChaCha20Poly1305,
    /// 写入头部的载荷类型。
    kind: u8,
    sequence: u16,
    timestamp: u32,
    counter: u64,
}

impl Sender {
    /// 配件一侧：发送给手机的麦克风声音。
    pub fn microphone(shared: &[u8], connection: u64) -> Self {
        Sender::keyed(&Key::of_stream(shared, connection, TO_PHONE), MICROPHONE)
    }

    /// 手机一侧：发送给配件的一路声音。供仿真与用例使用。
    pub fn phone(shared: &[u8], connection: u64) -> Self {
        Sender::keyed(&Key::of_stream(shared, connection, FROM_PHONE), SOUND)
    }

    fn keyed(key: &Key, kind: u8) -> Self {
        Sender {
            cipher: key.cipher(),
            kind,
            sequence: 0,
            timestamp: 0,
            counter: 0,
        }
    }

    /// 把一段声音封装为一包。`frames` 是该段的采样帧数，下一包的时间戳据此递增。
    ///
    /// 空的、长度超过 [`MOST_PAYLOAD`] 的、不占时长的声音不封装；计数耗尽之后同样不再封装。
    pub fn seal(&mut self, payload: &[u8], frames: u32, out: &mut BytesMut) -> Option<BytesMut> {
        if payload.is_empty() || frames == 0 {
            return None;
        }
        let packet = self.seal_at(self.timestamp, payload, out)?;
        self.timestamp = self.timestamp.wrapping_add(frames);
        Some(packet)
    }

    /// 把一段未压缩的声音封装为一包：`samples` 是低字节在前、`channels` 个声道交错的采样，写入包中时转换为
    /// 线上的字节序。该段的采样帧数由其长度得出。
    ///
    /// 长度不是整数个采样帧的不封装，其余与 [`seal`](Sender::seal) 相同。
    pub fn seal_samples(
        &mut self,
        samples: &[u8],
        channels: u8,
        out: &mut BytesMut,
    ) -> Option<BytesMut> {
        let frame = 2 * usize::from(channels);
        if frame == 0 || samples.is_empty() || !samples.len().is_multiple_of(frame) {
            return None;
        }
        let frames = u32::try_from(samples.len() / frame).ok()?;
        let packet = self.pack(self.timestamp, samples.len(), out, |body| {
            body.copy_from_slice(samples);
            swap_byte_order(body, channels);
        })?;
        self.timestamp = self.timestamp.wrapping_add(frames);
        Some(packet)
    }

    /// 封装一包，时间戳由调用方给出，[`seal`](Sender::seal) 所维护的时间戳不变。
    /// 用于构造时间戳不递增的包与空包。
    ///
    /// 长度超过 [`MOST_PAYLOAD`] 的不封装；计数耗尽之后同样不再封装。
    pub fn seal_at(
        &mut self,
        timestamp: u32,
        payload: &[u8],
        out: &mut BytesMut,
    ) -> Option<BytesMut> {
        self.pack(timestamp, payload.len(), out, |body| {
            body.copy_from_slice(payload);
        })
    }

    /// 在 `out` 的末尾写出一包并切出：载荷占 `len` 个字节，由 `fill` 填入。
    fn pack(
        &mut self,
        timestamp: u32,
        len: usize,
        out: &mut BytesMut,
        fill: impl FnOnce(&mut [u8]),
    ) -> Option<BytesMut> {
        if len > MOST_PAYLOAD {
            return None;
        }
        let next = self.counter.checked_add(1)?;
        let [s0, s1] = self.sequence.to_be_bytes();
        let [t0, t1, t2, t3] = timestamp.to_be_bytes();
        let associated = [t0, t1, t2, t3, 0, 0, 0, 0];
        let count = self.counter.to_le_bytes();
        let kept = out.len();
        out.reserve(SMALLEST + len);
        out.put_slice(&[0x80, self.kind, s0, s1]);
        out.put_slice(&associated);
        out.put_bytes(0, len);
        let body = out.get_mut(kept + HEADER..)?;
        fill(body);
        let sealed =
            self.cipher
                .encrypt_inout_detached(&nonce(count).into(), &associated, body.into());
        let Ok(tag) = sealed else {
            out.truncate(kept);
            return None;
        };
        out.put_slice(&tag);
        out.put_slice(&count);
        self.counter = next;
        self.sequence = self.sequence.wrapping_add(1);
        Some(out.split_off(kept))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_microphone_whose_counter_has_run_out_seals_nothing_more() {
        let mut microphone = Sender::microphone(b"shared", 1);
        microphone.counter = u64::MAX - 1;

        let mut out = BytesMut::new();
        assert!(microphone.seal(&[1, 2], 1, &mut out).is_some());
        assert_eq!(microphone.seal(&[1, 2], 1, &mut out), None);
        assert!(out.is_empty());
    }

    #[test]
    fn the_sequence_number_and_the_timestamp_wrap_around() {
        let mut microphone = Sender::microphone(b"shared", 1);
        microphone.sequence = u16::MAX;
        microphone.timestamp = u32::MAX - 1;

        let mut out = BytesMut::new();
        let last = microphone.seal(&[1, 2], 5, &mut out).expect("可以封装");
        let next = microphone.seal(&[1, 2], 5, &mut out).expect("可以封装");

        assert_eq!(last[..8], [0x80, 100, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        assert_eq!(next[..8], [0x80, 100, 0, 0, 0, 0, 0, 3]);
    }
}
