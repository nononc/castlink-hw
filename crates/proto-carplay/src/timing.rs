//! 时间同步：手机与配件在一个数据报端口上互相询问时间，双方的声音据此对齐。
//!
//! 每份报文 32 字节：`0x80`、类型（210 为询问，211 为应答）、`0`、`7`，其后 4 字节零，再是三个 8 字节的时刻。
//! 时刻采用 NTP 的表示，大端：高 32 位是 1900 年起的秒数，低 32 位是不足一秒的部分。询问只填写最后一个时刻，
//! 即发出的时刻；应答依次为询问中的时刻、收到询问的时刻、发出应答的时刻。
//!
//! 配件应答手机的询问；配件自身也每隔一段时间询问手机一次，并按应答把自身的时钟向手机的时钟校正。
//! 往返耗时超过一秒的应答不予采用。
//!
//! 参照 CastLink 的 `Sources/Experimental/CarPlaySameDevice/CarPlayMediaTiming.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use core::time::Duration;

use box_types::Instant;

/// 一份报文的字节数。
pub const LENGTH: usize = 32;
/// 配件向手机询问的间隔。
pub const INTERVAL: Duration = Duration::from_secs(1);

const ASK: u8 = 210;
const ANSWER: u8 = 211;
/// 1900 年至 1970 年的秒数。
const TO_1970: u64 = 2_208_988_800;
/// 一秒，按时刻的表示。
const SECOND: i64 = 1 << 32;

/// NTP 表示的时刻：高 32 位是秒，低 32 位是不足一秒的部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp(pub u64);

impl Stamp {
    /// 自 1900 年起经过该时长的时刻。
    pub fn after(since_1900: Duration) -> Stamp {
        let fraction = (u64::from(since_1900.subsec_nanos()) << 32) / 1_000_000_000;
        Stamp((since_1900.as_secs() << 32) | fraction)
    }

    /// 自 1970 年起经过该时长的时刻：操作系统的日历时刻通常以此表示。
    pub fn unix(since_1970: Duration) -> Stamp {
        Stamp::after(since_1970 + Duration::from_secs(TO_1970))
    }

    fn later(self, by: Duration) -> Stamp {
        Stamp(self.0.wrapping_add(Stamp::after(by).0))
    }

    /// 该时刻晚于 `earlier` 的量；更早时为负值。
    fn since(self, earlier: Stamp) -> i64 {
        self.0.wrapping_sub(earlier.0).cast_signed()
    }
}

/// 配件的时钟：运行环境给出的起点，加上此后经过的时间，再加上按手机校正的量。
pub struct Clock {
    origin: Stamp,
    started: Instant,
    /// 按手机校正的量。
    adjusted: i64,
    /// 上一次询问手机时填写的时刻；应答与之相符，或再次询问之后即被替换。
    asked: Option<Stamp>,
}

impl Clock {
    /// `origin` 是 `started` 对应的时刻。
    pub fn new(origin: Stamp, started: Instant) -> Self {
        Clock {
            origin,
            started,
            adjusted: 0,
            asked: None,
        }
    }

    /// 当前时刻。
    pub fn now(&self, now: Instant) -> Stamp {
        let elapsed = now.saturating_duration_since(self.started);
        Stamp(
            self.origin
                .later(elapsed)
                .0
                .wrapping_add(self.adjusted.cast_unsigned()),
        )
    }

    /// 向手机询问的一份报文。
    pub fn ask(&mut self, now: Instant) -> [u8; LENGTH] {
        let sent = self.now(now);
        self.asked = Some(sent);
        packet(ASK, [Stamp(0), Stamp(0), sent])
    }

    /// 收到一份报文。是手机的询问时给出应答；是对上一次询问的应答时据此校正时钟。其他报文不处理。
    pub fn receive(&mut self, now: Instant, datagram: &[u8]) -> Option<[u8; LENGTH]> {
        let (kind, [first, second, third]) = parsed(datagram)?;
        let here = self.now(now);
        match kind {
            ASK => Some(packet(ANSWER, [third, here, here])),
            ANSWER if self.asked == Some(first) => {
                self.asked = None;
                let (sent, received_there, sent_there) = (first, second, third);
                // 手机填写的两个时刻由对端决定。往返的时长超出可表示的范围时，该应答不可信；
                // 两只时钟可以相差数十年，两段差值之和可能超出范围，取二者的中点而不先相加。
                let stayed = sent_there.since(received_there);
                let round_trip = here.since(sent).checked_sub(stayed);
                if round_trip.is_some_and(|round_trip| (0..SECOND).contains(&round_trip)) {
                    let ahead = received_there.since(sent).midpoint(sent_there.since(here));
                    self.adjusted = self.adjusted.wrapping_add(ahead);
                }
                None
            }
            _ => None,
        }
    }
}

fn packet(kind: u8, stamps: [Stamp; 3]) -> [u8; LENGTH] {
    let mut packet = [0; LENGTH];
    let (head, stamped) = packet.split_at_mut(8);
    head.copy_from_slice(&[0x80, kind, 0, 7, 0, 0, 0, 0]);
    let (slots, _) = stamped.as_chunks_mut::<8>();
    for (slot, stamp) in slots.iter_mut().zip(stamps) {
        *slot = stamp.0.to_be_bytes();
    }
    packet
}

/// 一份报文的类型与三个时刻。长度不符或第一个字节不是 `0x80` 时不是时间同步的报文。
fn parsed(datagram: &[u8]) -> Option<(u8, [Stamp; 3])> {
    let packet = <&[u8; LENGTH]>::try_from(datagram).ok()?;
    let ([0x80, kind, ..], stamped) = packet.split_first_chunk::<8>()? else {
        return None;
    };
    let (stamps, _) = stamped.as_chunks::<8>();
    let stamps = <[[u8; 8]; 3]>::try_from(stamps).ok()?;
    Some((*kind, stamps.map(|stamp| Stamp(u64::from_be_bytes(stamp)))))
}
