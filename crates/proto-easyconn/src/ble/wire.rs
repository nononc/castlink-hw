//! 经低功耗蓝牙与车机协商热点时的线上格式：所用的特征、帧、内容的变换、分片与重组。
//!
//! 只负责字节的编解码，不涉及蓝牙连接。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnBluetoothLink.swift` 写成，
//! 见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use box_types::attribute::{Characteristic, Uuid};
use bytes::{BufMut, Bytes, BytesMut};

/// 车机的建网服务及其下属的三条特征。
pub const SERVICE: Uuid = Uuid(0x0000_B360_D6D8_C7EC_BDF0_EAB1_BFC6_BCBC);
pub const B362: Uuid = Uuid(0x0000_B362_D6D8_C7EC_BDF0_EAB1_BFC6_BCBC);
pub const B363: Uuid = Uuid(0x0000_B363_D6D8_C7EC_BDF0_EAB1_BFC6_BCBC);
pub const B364: Uuid = Uuid(0x0000_B364_D6D8_C7EC_BDF0_EAB1_BFC6_BCBC);

/// 向哪条特征写入、订阅哪条特征的通知。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wiring {
    /// 帧的内容原样传输：一条特征既写入又通知，或一条写入、另一条通知。
    Plain { write: Uuid, notify: Uuid },
    /// 一条特征既写入又通知，帧的内容另经一层变换（见 [`transform`]）。
    Transformed { characteristic: Uuid },
}

impl Wiring {
    /// 向该特征写入。
    pub fn write(self) -> Uuid {
        match self {
            Wiring::Plain { write, .. } => write,
            Wiring::Transformed { characteristic } => characteristic,
        }
    }

    /// 订阅该特征的通知。
    pub fn notify(self) -> Uuid {
        match self {
            Wiring::Plain { notify, .. } => notify,
            Wiring::Transformed { characteristic } => characteristic,
        }
    }

    /// 该连接方式下帧内容的传输方式。
    pub fn coding(self) -> Coding {
        match self {
            Wiring::Plain { .. } => Coding::Plain,
            Wiring::Transformed { .. } => Coding::Transformed,
        }
    }
}

/// 帧内容的传输方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    Plain,
    Transformed,
}

/// 按固定的优先顺序三选一；特征不全时返回 `None`。
///
/// 1. [`B364`] 既可通知又可写入：只使用它，内容经变换；
/// 2. [`B364`] 可通知、[`B363`] 可写入：两条分开使用，内容原样；
/// 3. [`B362`] 既可通知又可写入：只使用它，内容原样。
pub fn wiring(characteristics: &[Characteristic]) -> Option<Wiring> {
    let find = |uuid| characteristics.iter().find(|found| found.uuid == uuid);
    if let Some(notify) = find(B364).filter(|found| found.notifies) {
        if notify.writes {
            return Some(Wiring::Transformed {
                characteristic: B364,
            });
        }
        if find(B363).is_some_and(|found| found.writes) {
            return Some(Wiring::Plain {
                write: B363,
                notify: B364,
            });
        }
    }
    find(B362)
        .filter(|found| found.notifies && found.writes)
        .map(|_| Wiring::Plain {
            write: B362,
            notify: B362,
        })
}

/// 只使用一条特征的连接方式下，帧内容所经的变换。
///
/// 每三个字节一组（末尾不足三个的同样作为一组），每组的第一个字节先与 `0x66` 异或，
/// 然后每六位查一次表得到一个字符；表是固定的 64 个字符，补位使用 `W`。没有密钥，不是加密。
pub mod transform {
    use alloc::vec::Vec;

    use bytes::{BufMut, BytesMut};

    const ALPHABET: &[u8; 64] = b"mLV6J0=uApH7gDztwaKlZ5/UQXqjfPShRoGiBnYy9cb2FC81E3kd4vMeO+sITxNr";
    const PADDING: u8 = b'W';
    const MASK: u8 = 0x66;
    /// 变换之后仍可放入一帧的内容，在变换之前的最大字节数。
    pub const MAX_PLAIN: usize = super::MAX_PAYLOAD / 4 * 3;

    fn letter(sextet: u8) -> u8 {
        ALPHABET
            .get(usize::from(sextet & 0x3F))
            .copied()
            .unwrap_or(PADDING)
    }

    fn sextet(letter: u8) -> Option<u8> {
        let index = ALPHABET.iter().position(|known| *known == letter)?;
        u8::try_from(index).ok()
    }

    /// 向 `out` 追加变换之后的字节。空内容变换之后仍为空。
    pub fn encode(plain: &[u8], out: &mut BytesMut) {
        for group in plain.chunks(3) {
            let first = group.first().copied().unwrap_or(0) ^ MASK;
            let second = group.get(1).copied().unwrap_or(0);
            let third = group.get(2).copied().unwrap_or(0);
            out.put_u8(letter(first >> 2));
            out.put_u8(letter((first & 0x03) << 4 | second >> 4));
            out.put_u8(if group.len() > 1 {
                letter((second & 0x0F) << 2 | third >> 6)
            } else {
                PADDING
            });
            out.put_u8(if group.len() > 2 {
                letter(third)
            } else {
                PADDING
            });
        }
    }

    /// 逆变换。长度不是 4 的倍数、含有表中没有的字符、补位不在最后一组的末尾时返回 `None`。
    pub fn decode(wire: &[u8]) -> Option<Vec<u8>> {
        if !wire.len().is_multiple_of(4) {
            return None;
        }
        let groups = wire.len() / 4;
        let mut plain = Vec::with_capacity(groups * 3);
        for (index, group) in wire.chunks(4).enumerate() {
            let padded = group
                .iter()
                .rev()
                .take_while(|letter| **letter == PADDING)
                .count();
            if padded > 2 || (padded > 0 && index + 1 != groups) {
                return None;
            }
            let mut sextets = [0u8; 4];
            let kept = group.len() - padded;
            for (slot, letter) in sextets.iter_mut().zip(group.iter().take(kept)) {
                *slot = sextet(*letter)?;
            }
            let [a, b, c, d] = sextets;
            plain.push((a << 2 | b >> 4) ^ MASK);
            if kept > 2 {
                plain.push((b & 0x0F) << 4 | c >> 2);
            }
            if kept > 3 {
                plain.push((c & 0x03) << 6 | d);
            }
        }
        Some(plain)
    }
}

/// 一帧：一个字节的命令号与内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub command: u8,
    pub payload: Bytes,
}

/// 帧头与帧尾。
pub const HEAD: u8 = b'$';
pub const TAIL: u8 = b'\n';
/// 线上内容的字节数上限：长度字段只有一个字节，其值为内容长度加 4。
pub const MAX_PAYLOAD: usize = 251;
/// 内容之外的五个字节：帧头、命令号、长度、校验、帧尾。
pub const OVERHEAD: usize = 5;
/// 长度字段比内容长度多出的值。
const LENGTH_BIAS: usize = 4;

/// 内容变换之后超过 [`MAX_PAYLOAD`]，无法编成一帧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// 校验：帧头、命令号、长度、内容逐字节异或。
fn checksum(command: u8, length: u8, payload: &[u8]) -> u8 {
    payload
        .iter()
        .fold(HEAD ^ command ^ length, |sum, byte| sum ^ byte)
}

/// 向 `out` 追加一帧在线上的字节：帧头、命令号、长度、内容、校验、帧尾。
///
/// `coding` 为 [`Coding::Transformed`] 时内容先经变换，长度与校验按变换之后的内容计算。
pub fn encode(frame: &Frame, coding: Coding, out: &mut BytesMut) -> Result<(), TooLong> {
    let mut transformed = BytesMut::new();
    let payload: &[u8] = match coding {
        Coding::Plain => &frame.payload,
        Coding::Transformed => {
            transform::encode(&frame.payload, &mut transformed);
            &transformed
        }
    };
    let length = u8::try_from(payload.len() + LENGTH_BIAS).map_err(|_| TooLong)?;
    out.put_slice(&[HEAD, frame.command, length]);
    out.put_slice(payload);
    out.put_slice(&[checksum(frame.command, length, payload), TAIL]);
    Ok(())
}

/// 把重组得到的一帧（内容仍是线上的形式）读为内容原样的一帧。内容无法逆变换时返回 `None`。
pub fn decoded(frame: Frame, coding: Coding) -> Option<Frame> {
    if coding == Coding::Plain {
        return Some(frame);
    }
    let payload = Bytes::from(transform::decode(&frame.payload)?);
    Some(Frame {
        command: frame.command,
        payload,
    })
}

/// 单次写出的一块的字节数上限。
pub const CHUNK: usize = 20;

/// 把一帧的字节分块写出时，`rest` 是尚未写出的部分，返回下一块应取的字节数。
///
/// 每块至多 `min(maximum, CHUNK)` 字节，至少 1 字节。除第一块之外，各块尽量不以帧头字节开头：
/// 内容中恰有该字节位于块首时，上一块少取几个字节。接收方若在块首见到帧头即丢弃先前收到的内容，
/// 这样处理可避免误丢。连续一整块均为该字节时无法避开，仍按原样取。
pub fn chunk(rest: &[u8], maximum: usize) -> usize {
    let size = maximum.clamp(1, CHUNK);
    if rest.len() <= size {
        return rest.len();
    }
    let starts_with_head = |at: usize| rest.get(at) == Some(&HEAD);
    if !starts_with_head(size) {
        return size;
    }
    (2..size)
        .rev()
        .find(|shorter| !starts_with_head(*shorter))
        .or((!starts_with_head(1)).then_some(1))
        .unwrap_or(size)
}

/// 重组时得到的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Frame(Frame),
    /// 一段字节不成帧，已丢弃。
    Rejected(Rejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// 长度字段小于 4。
    Length,
    Checksum,
    /// 帧尾不符。
    Tail,
    /// 一帧尚未收完，下一帧已从某一块的块首开始：未收完的一帧被丢弃。
    Abandoned,
}

/// 把车机逐块推送的字节重组为各帧。
///
/// 按字节流重组：找到帧头，读取命令号与长度，等待足够的字节，核对校验与帧尾；不符时从下一个帧头重新查找。
/// 缓存的字节不超过一帧的最大长度：达到一帧的长度时立即判定，无论是否成帧都不保留。
#[derive(Default)]
pub struct Reassembler {
    buffer: Vec<u8>,
    /// 缓存有半帧时到达的、以帧头开头的各块在 `buffer` 中的起始位置。
    /// 未收完的一帧若实际已被对方放弃，新的一帧即从此处开始。
    restarts: Vec<usize>,
}

impl Reassembler {
    pub fn new() -> Self {
        Reassembler::default()
    }

    /// 已缓存、尚未成帧的字节数。
    pub fn pending(&self) -> usize {
        self.buffer.len()
    }

    /// 收到一块，把由此到齐的帧与丢弃的段按先后顺序追加到 `events`。
    pub fn receive(&mut self, chunk: &[u8], events: &mut Vec<Event>) {
        if !self.buffer.is_empty() && chunk.first() == Some(&HEAD) {
            self.restarts.push(self.buffer.len());
        }
        self.buffer.extend_from_slice(chunk);

        let mut start = 0;
        loop {
            start += self
                .buffer
                .iter()
                .skip(start)
                .take_while(|byte| **byte != HEAD)
                .count();
            let Some(length) = self.buffer.get(start + 2).copied().map(usize::from) else {
                break;
            };
            if length < LENGTH_BIAS {
                events.push(Event::Rejected(Rejection::Length));
                start += 1;
                continue;
            }
            match self.verdict(start) {
                Some(Ok(frame)) => {
                    events.push(Event::Frame(frame));
                    start += length + 1;
                }
                Some(Err(rejection)) => {
                    events.push(Event::Rejected(rejection));
                    start += 1;
                }
                None => {
                    // 该帧尚未收完。它若已被对方放弃，其后某一块的块首即为新一帧的开头：
                    // 该处已有完整的一帧时，从该处继续读取。
                    let restart = self
                        .restarts
                        .iter()
                        .copied()
                        .find(|at| *at > start && matches!(self.verdict(*at), Some(Ok(_))));
                    let Some(restart) = restart else {
                        break;
                    };
                    events.push(Event::Rejected(Rejection::Abandoned));
                    start = restart;
                }
            }
        }
        self.buffer.drain(..start.min(self.buffer.len()));
        self.restarts.retain(|at| *at > start);
        for at in &mut self.restarts {
            *at -= start;
        }
    }

    /// `buffer` 的 `start` 处是帧头：该处的一帧是否已收齐，收齐时是否正确。
    fn verdict(&self, start: usize) -> Option<Result<Frame, Rejection>> {
        let [_, command, length] = *self.buffer.get(start..)?.first_chunk::<3>()?;
        let total = usize::from(length).checked_sub(LENGTH_BIAS)? + OVERHEAD;
        let frame = self.buffer.get(start..start + total)?;
        let (body, [sum, tail]) = frame.split_last_chunk::<2>()?;
        let payload = body.get(3..)?;
        Some(if *sum != checksum(command, length, payload) {
            Err(Rejection::Checksum)
        } else if *tail != TAIL {
            Err(Rejection::Tail)
        } else {
            Ok(Frame {
                command,
                payload: Bytes::copy_from_slice(payload),
            })
        })
    }
}
