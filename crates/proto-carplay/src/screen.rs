//! 画面流：手机经一条字节流发来的视频。
//!
//! 流由一条条记录组成，每条记录是 128 字节的头加正文。头的前 4 个字节是正文的长度（小端），
//! 第 5 个字节是记录的种类：
//!
//! - 0：加密的访问单元。ChaCha20-Poly1305，随机数是 4 个零字节后接 8 字节小端的计数，
//!   计数从零开始，每条该种记录加一；附加认证数据是整个头；正文是密文后接 16 字节的校验值。
//!   明文是以 4 字节大端长度前缀分隔的 NAL 单元，或已经是 Annex-B。
//! - 1：不加密的配置记录（avcC 或 hvcC），可以直接给出，也可以包含在带有 `avcC`、`hvcC` 标识的盒子中。
//!   正文为空的配置记录没有内容，予以跳过。
//! - 其他：不含画面，予以跳过。
//!
//! 密钥由配对得到的共享值派生：HKDF-SHA512，盐是 `DataStream-Salt` 后接连接编号的十进制表示，
//! 信息是 `DataStream-Output-Encryption-Key`，取 32 字节。
//!
//! 线上格式参照 CastLink 的 `Sources/Protocols/CarPlayScreenStream/ScreenStream.swift` 写成，
//! 出处见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use core::fmt;

use box_model::video::Codec;
use box_types::Inbox;
use bytes::{Bytes, BytesMut};
use video_framing::annex_b::{length_prefixed_to_annex_b, units, START_CODE};
use video_framing::config::{avc_parameter_sets, hevc_parameter_sets, ParameterSets};

use crate::crypt::{self, Counted, Failure, TAG};

/// 记录头的长度。
pub const HEADER: usize = 128;
/// 一条记录的正文的长度上限。
pub const MAX_BODY: usize = video_framing::MAX_UNIT;

const ENCRYPTED_FRAME: u8 = 0;
const CONFIGURATION: u8 = 1;

/// 画面流出错的原因。出错之后该流不再可用：密钥流一旦错位便无法恢复。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 记录的正文超过 [`MAX_BODY`]。
    RecordTooLarge,
    /// 加密记录的长度不足以容纳校验值。
    ShortRecord,
    /// 校验不符：密钥、计数或内容与发送方不一致。
    Authentication,
    /// 加密记录的条数超出计数的范围。
    CounterExhausted,
    /// 画面数据或配置记录的结构不符。
    Framing(video_framing::Error),
    /// 配置记录给出的长度前缀不是 4 字节。
    UnsupportedLengthSize,
    /// 配置记录缺少解码必需的参数集。
    MissingParameterSets,
}

impl From<video_framing::Error> for Error {
    fn from(error: video_framing::Error) -> Self {
        Error::Framing(error)
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Exhausted => Error::CounterExhausted,
            Failure::Authentication => Error::Authentication,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::RecordTooLarge => formatter.write_str("画面流的记录超过长度上限"),
            Error::ShortRecord => formatter.write_str("加密记录的长度不足以容纳校验值"),
            Error::Authentication => formatter.write_str("画面流的校验不符"),
            Error::CounterExhausted => formatter.write_str("加密记录的条数超出计数的范围"),
            Error::Framing(error) => write!(formatter, "画面流的内容结构不符：{error}"),
            Error::UnsupportedLengthSize => formatter.write_str("配置记录的长度前缀不是 4 字节"),
            Error::MissingParameterSets => formatter.write_str("配置记录缺少必需的参数集"),
        }
    }
}

impl core::error::Error for Error {}

/// 一条画面流的密钥。
pub struct Key(crypt::Key);

impl Key {
    /// 由配对得到的共享值与该流的连接编号派生。
    pub fn derive(shared_secret: &[u8], connection: u64) -> Self {
        Key(crypt::Key::of_stream(
            shared_secret,
            connection,
            crypt::FROM_PHONE,
        ))
    }
}

/// 从画面流中解出的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// 参数集，各以 4 字节起始码开头。此后的画面按 `codec` 解码。
    ParameterSets { codec: Codec, annex_b: Bytes },
    /// 一个访问单元，Annex-B。除非它跨越了内存中不相连的两段送入的字节，它与送入的字节共用内存。
    Frame(Bytes),
}

/// 把收到的字节解析为参数集与访问单元。
///
/// 每送入一段字节（[`push`](Decoder::push)），就反复调用 [`poll`](Decoder::poll) 直到它返回 `Ok(None)`。
pub struct Decoder {
    /// 加密记录的解密状态，计数对应下一条加密记录。
    records: Counted,
    /// 已收到、尚不足完整记录的字节。
    inbox: Inbox,
    failed: bool,
    /// 已取走的记录的条数，包括被跳过的。
    taken: u64,
}

impl Decoder {
    pub fn new(key: &Key) -> Self {
        Decoder {
            records: Counted::new(&key.0),
            inbox: Inbox::new(),
            failed: false,
            taken: 0,
        }
    }

    /// 送入一段收到的字节。
    pub fn push(&mut self, bytes: BytesMut) {
        if !self.failed {
            self.inbox.push(bytes);
        }
    }

    /// 已送入而尚不足一条完整记录的字节数。
    pub fn pending(&self) -> usize {
        self.inbox.len()
    }

    /// 已取走的记录的条数，包括被跳过的，自创建起累计。
    pub fn taken(&self) -> u64 {
        self.taken
    }

    /// 因记录跨越内存中不相连的两段送入的字节而被复制过的字节数，自创建起累计。
    pub fn copied(&self) -> u64 {
        self.inbox.joined()
    }

    /// 取出下一项。已送入的字节不足一条完整的记录时返回 `Ok(None)`。
    ///
    /// 出错时报告一次，已送入的字节随之丢弃，此后也不再接收字节：此后不再给出任何内容。
    pub fn poll(&mut self) -> Result<Option<Item>, Error> {
        let item = self.advance();
        if item.is_err() {
            self.failed = true;
            self.inbox.clear();
        }
        item
    }

    fn advance(&mut self) -> Result<Option<Item>, Error> {
        loop {
            let Some([l0, l1, l2, l3, kind]) = self.inbox.peek() else {
                return Ok(None);
            };
            let length = usize::try_from(u32::from_le_bytes([l0, l1, l2, l3]))
                .map_err(|_| Error::RecordTooLarge)?;
            if length > MAX_BODY {
                return Err(Error::RecordTooLarge);
            }
            let Some(mut header) = self.inbox.take(HEADER + length) else {
                return Ok(None);
            };
            self.taken += 1;
            let body = header.split_off(HEADER);
            match kind {
                ENCRYPTED_FRAME => return self.frame(&header, body).map(Some),
                CONFIGURATION if !body.is_empty() => return configuration(&body).map(Some),
                _ => {}
            }
        }
    }

    /// 解密一条加密记录。`body` 是密文后接校验值，原地解密并原地转换为 Annex-B。
    fn frame(&mut self, header: &[u8], mut body: BytesMut) -> Result<Item, Error> {
        let sealed = body.len().checked_sub(TAG).ok_or(Error::ShortRecord)?;
        let tag = body.split_off(sealed);
        self.records.open(header, &mut body, &tag)?;
        if body.starts_with(&START_CODE) {
            for unit in units(&body) {
                unit?;
            }
        } else {
            length_prefixed_to_annex_b(&mut body)?;
        }
        Ok(Item::Frame(body.freeze()))
    }
}

/// `body` 中 `marker` 之后的部分。
fn after_marker(body: &[u8], marker: [u8; 4]) -> Option<&[u8]> {
    let at = body
        .windows(marker.len())
        .position(|window| window == marker)?;
    body.get(at + marker.len()..)
}

/// 没有盒子标识的配置记录是否符合 avcC 的特征：至少一个序列参数集，且第一个参数集的类型是 7。
fn looks_like_avc(body: &[u8]) -> bool {
    matches!(body, [_, _, _, _, _, count, _, _, first, ..] if count & 0x1F >= 1 && first & 0x1F == 7)
}

fn configuration(body: &[u8]) -> Result<Item, Error> {
    let (codec, sets) = if let Some(record) = after_marker(body, *b"hvcC") {
        (Codec::H265, hevc_parameter_sets(record)?)
    } else if let Some(record) = after_marker(body, *b"avcC") {
        (Codec::H264, avc_parameter_sets(record)?)
    } else if looks_like_avc(body) {
        (Codec::H264, avc_parameter_sets(body)?)
    } else {
        (Codec::H265, hevc_parameter_sets(body)?)
    };
    let ParameterSets {
        annex_b,
        length_size,
        video,
        sequence,
        picture,
    } = sets;
    // 此后的画面按 4 字节的长度前缀拆分，其他宽度无法正确拆分。
    if length_size != 4 {
        return Err(Error::UnsupportedLengthSize);
    }
    let complete = match codec {
        Codec::H264 => sequence > 0 && picture > 0,
        Codec::H265 => video > 0 && sequence > 0 && picture > 0,
    };
    if !complete {
        return Err(Error::MissingParameterSets);
    }
    Ok(Item::ParameterSets { codec, annex_b })
}

/// 发送方（手机）一侧：把访问单元与配置封装为记录。供仿真与用例使用。
pub struct Writer {
    records: Counted,
}

impl Writer {
    pub fn new(key: &Key) -> Self {
        Writer {
            records: Counted::new(&key.0),
        }
    }

    /// 把一个访问单元加密为一条记录，追加到 `out`。失败时 `out` 不变。
    pub fn frame(&mut self, plain: &[u8], out: &mut BytesMut) -> Result<(), Error> {
        let header = header(ENCRYPTED_FRAME, plain.len().saturating_add(TAG))?;
        let start = out.len();
        out.extend_from_slice(&header);
        let mut body = out.split_off(out.len());
        body.extend_from_slice(plain);
        match self.records.seal(&header, &mut body) {
            Ok(tag) => {
                body.extend_from_slice(&tag);
                out.unsplit(body);
                Ok(())
            }
            Err(failure) => {
                out.truncate(start);
                Err(failure.into())
            }
        }
    }

    /// 把一条不加密的记录追加到 `out`。`kind` 为 1 时 `body` 是配置记录。
    pub fn plain(&mut self, kind: u8, body: &[u8], out: &mut BytesMut) -> Result<(), Error> {
        out.extend_from_slice(&header(kind, body.len())?);
        out.extend_from_slice(body);
        Ok(())
    }
}

/// 种类为 `kind`、正文长 `length` 的记录头。长度与种类之外的字节为零。
fn header(kind: u8, length: usize) -> Result<[u8; HEADER], Error> {
    if length > MAX_BODY {
        return Err(Error::RecordTooLarge);
    }
    let length = u32::try_from(length).map_err(|_| Error::RecordTooLarge)?;
    let mut header = [0; HEADER];
    let [l0, l1, l2, l3] = length.to_le_bytes();
    let [b0, b1, b2, b3, b4, ..] = &mut header;
    (*b0, *b1, *b2, *b3, *b4) = (l0, l1, l2, l3, kind);
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_whose_counter_has_run_out_is_refused_on_both_sides() {
        let key = Key::derive(b"shared", 1);
        let mut writer = Writer::new(&key);
        writer.records.counter = u64::MAX - 1;
        let mut wire = BytesMut::new();
        assert_eq!(writer.frame(&[0, 0, 0, 1, 0x65], &mut wire), Ok(()));
        let one_record = wire.clone();
        assert_eq!(
            writer.frame(&[0, 0, 0, 1, 0x65], &mut wire),
            Err(Error::CounterExhausted)
        );
        assert_eq!(wire, one_record);

        let mut decoder = Decoder::new(&key);
        decoder.records.counter = u64::MAX - 1;
        decoder.push(wire.clone());
        assert!(matches!(decoder.poll(), Ok(Some(Item::Frame(_)))));

        let mut exhausted = Decoder::new(&key);
        exhausted.records.counter = u64::MAX;
        exhausted.push(wire);
        assert_eq!(exhausted.poll(), Err(Error::CounterExhausted));
    }
}
