//! 让车机找到转接盒：经 Wi‑Fi 传输时车机不主动连接。
//!
//! 车机在数据报端口 [`PORT`] 上等待。它收到任何一个数据报，即把发出该数据报的地址当作手机，连接该地址上的
//! 六个端口（见 [`crate::sink::Medium`]）；数据报的内容不被查看。它正在连接或已经连接时到达的数据报不作处理。
//!
//! 本状态机在车机不在场期间每隔 [`EVERY`] 发出一轮数据报。车机的地址已知时只发往该地址；未知时向邻居的边界
//! 询问此刻有哪些邻居，逐台发出：其中的车机由此找到转接盒，其余的主机上没有程序在该端口上等待，数据报被丢弃。
//! 每一轮至多发往 [`MOST`] 台邻居，多出的留待此后各轮，每一轮自上一轮停下之处继续，各台邻居因此轮流得到。
//! 车机刚离开时，间隔 [`COOLDOWN`] 才发出：它断开各条连接需要时间，其间到达的数据报不被处理。
//!
//! 下方左边是数据报，右边是邻居的边界；上方是命令。此处只负责让车机找到转接盒，车机接入之后的处理在
//! [`crate::sink`]，二者互不了解对方：车机已接入、已离开，由上层告知（[`Command::Joined`]、[`Command::Left`]）。
//!
//! 车机等待数据报的端口与它对数据报的处理参照 Apollo-DuerOS 中车机一侧的实现写成，发出的间隔与内容参照
//! CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeDiscovery.swift`。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::time::Duration;

use box_types::datagram::{self, Datagrams};
use box_types::neighbour::{self, Neighbours};
use box_types::{Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;

/// 车机等待数据报的端口。
pub const PORT: u16 = 7999;
/// 转接盒发出数据报所用的本地端口。车机只取数据报的来源地址，不看来源端口；该端口与 [`PORT`] 不同，
/// 转接盒与一台虚拟车机因此可以位于同一台主机上。
pub const LOCAL: u16 = 7998;
/// 相邻两轮数据报的间隔。
pub const EVERY: Duration = Duration::from_secs(2);
/// 车机离开之后间隔该时长才发出数据报。
pub const COOLDOWN: Duration = Duration::from_millis(500);
/// 车机的地址未知时，每一轮至多发往的邻居数。
pub const MOST: usize = 32;
/// 数据报的内容。车机不查看内容。
pub const PAYLOAD: [u8; 1] = [1];

/// 下方的两道边界。
type Below = Both<Datagrams, Neighbours>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 开始寻找车机。`car` 是车机的地址；没有给出时在邻居中寻找。
    Seek { car: Option<IpAddr> },
    /// 车机已接入：不再发出数据报。
    Joined,
    /// 车机建立的连接已断开：重新发出数据报。
    Left,
}

/// 让车机找到转接盒的状态机。
#[derive(Default)]
pub struct Beacon {
    outputs: VecDeque<OutputOf<Beacon>>,
    /// 已被要求寻找车机：车机的地址，未知时为 `None`。
    sought: Option<Option<IpAddr>>,
    /// 车机在场。
    present: bool,
    /// 下一轮数据报发出的时刻。没有被要求寻找、或车机在场时没有。
    next: Option<Instant>,
    /// 上一轮最后发往的邻居：下一轮自邻居中位于它之后的一台开始。
    last: Option<Ipv4Addr>,
}

impl Beacon {
    pub fn new() -> Self {
        Self::default()
    }

    /// 向 `car` 发出一个数据报。
    fn call(&mut self, car: IpAddr) {
        let send = datagram::Request::Send {
            port: LOCAL,
            to: SocketAddr::new(car, PORT),
            payload: Bytes::from_static(&PAYLOAD),
        };
        self.outputs.push_back(Output::Below(Either::Left(send)));
    }

    /// 被要求寻找车机：首次被要求时绑定本地端口。车机不在场时随即发出一轮。
    fn seek(&mut self, now: Instant, car: Option<IpAddr>) {
        if self.sought.replace(car).is_none() {
            let bind = datagram::Request::Bind { port: LOCAL };
            self.outputs.push_back(Output::Below(Either::Left(bind)));
        }
        if !self.present {
            self.next = Some(now);
        }
    }

    /// 车机接入或离开。离开时间隔 [`COOLDOWN`] 发出一轮。
    fn attend(&mut self, now: Instant, present: bool) {
        self.present = present;
        self.next = (!present && self.sought.is_some()).then_some(now + COOLDOWN);
    }

    /// 发出一轮的时刻已到：车机的地址已知时发往该地址，未知时询问邻居。
    fn round(&mut self, now: Instant) {
        let Some(car) = self.sought else {
            return;
        };
        self.next = Some(now + EVERY);
        match car {
            Some(car) => self.call(car),
            None => {
                let list = Either::Right(neighbour::Request::List);
                self.outputs.push_back(Output::Below(list));
            }
        }
    }

    /// 邻居已列出：车机的地址未知而它不在场时，自上一轮停下之处起逐台发出，至多 [`MOST`] 台。
    fn listed(&mut self, neighbours: &[Ipv4Addr]) {
        if self.sought != Some(None) || self.present {
            return;
        }
        let last = self.last;
        let resume = neighbours.iter().position(|address| Some(*address) == last);
        let start = resume.map_or(0, |index| index + 1);
        let count = neighbours.len().min(MOST);
        for address in neighbours.iter().cycle().skip(start).take(count) {
            self.call(IpAddr::V4(*address));
            self.last = Some(*address);
        }
    }
}

impl Machine for Beacon {
    type Down = Below;
    type Up = Control<Command, Infallible>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Seek { car }) => self.seek(now, car),
            Input::Above(Command::Joined) => self.attend(now, true),
            Input::Above(Command::Left) => self.attend(now, false),
            Input::Below(Either::Right(neighbour::Notice::Listed(neighbours))) => {
                self.listed(&neighbours);
            }
            // 本地端口上到达的数据报不作处理：车机不经该端口答复。
            Input::Below(Either::Left(datagram::Notice::Received { .. })) | Input::Tick => {}
        }
        if self.next.is_some_and(|at| at <= now) {
            self.round(now);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.next
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn check(&self) -> Result<(), String> {
        let calling = self.sought.is_some() && !self.present;
        if self.next.is_some() != calling {
            return Err(String::from(
                "发出数据报的时刻与是否在寻找车机、车机是否在场不一致",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正在寻找车机的一台，其状态经 `change` 改动之后自检的结果。
    fn broken(change: impl FnOnce(&mut Beacon)) -> Result<(), String> {
        let mut beacon = Beacon::new();
        assert_eq!(beacon.check(), Ok(()));
        beacon.sought = Some(None);
        beacon.next = Some(Instant::ORIGIN);
        assert_eq!(beacon.check(), Ok(()));
        change(&mut beacon);
        beacon.check()
    }

    #[test]
    fn a_time_to_call_that_does_not_fit_what_is_sought_and_who_is_there_does_not_pass() {
        let unfit = Err(String::from(
            "发出数据报的时刻与是否在寻找车机、车机是否在场不一致",
        ));
        // 车机不在场，却没有下一轮的时刻。
        assert_eq!(broken(|beacon| beacon.next = None), unfit);
        // 车机在场，或没有被要求寻找，却有下一轮的时刻。
        assert_eq!(broken(|beacon| beacon.present = true), unfit);
        assert_eq!(broken(|beacon| beacon.sought = None), unfit);
        // 车机在场而没有下一轮的时刻时成立。
        let attended = |beacon: &mut Beacon| {
            beacon.present = true;
            beacon.next = None;
        };
        assert_eq!(broken(attended), Ok(()));
    }
}
