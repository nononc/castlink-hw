//! 端口：状态机下方的每一道边界，在运行时由一个端口提供。
//!
//! 驱动把状态机提出的要求交给端口执行，把端口报告的事交付状态机；通道可以发出数据时，端口向驱动索取数据
//! 并发出。状态机的下方边界由几道边界合并而成时，端口相应地由几个端口组成：`Both<A, B>` 的端口是
//! `A` 的端口与 `B` 的端口组成的一对，不存在的边界（[`Nothing`]）的端口是 [`Absent`]。
//!
//! 端口不决定何时等待：全部端口共用一个 [`Reactor`]，由驱动在无事可做时调用它等待。
//!
//! 须长期保存的内容（例如配对记录）由存放处的端口保存，启动时读回；每一种内容如何保存由 [`Format`] 说明，
//! 保存的格式与步骤见 [`storage`]。

pub mod storage;

use std::task::Waker;

use box_types::identity::{self, Identity};
use box_types::{Both, Boundary, Either, Instant, Nothing, Segments, Supply};

/// 提供边界 `B` 的端口。
pub trait Port<B: Boundary> {
    /// 执行状态机提出的一项要求。
    fn request(&mut self, request: B::Request);

    /// 取出下一项报告。此刻没有时为 `None`。
    fn poll(&mut self) -> Option<B::Notice>;

    /// 同 [`poll`](Port::poll)，由几个端口组成的端口按 `turn` 决定先询问其中哪一个。
    ///
    /// 驱动每取一项报告，给出的 `turn` 加一。一对端口在 `turn` 为偶数时先询问左边，为奇数时先询问右边，
    /// 其余各位交给被询问的一方：一侧的报告接连不断时，另一侧的报告因此不会一直等待。
    /// 不由几个端口组成的端口与 `turn` 无关。
    fn poll_turn(&mut self, turn: u32) -> Option<B::Notice> {
        let _ = turn;
        self.poll()
    }

    /// 对每一条此刻可以发出数据的通道，以它的编号与至多可发出的字节数向 `supply` 索取数据，并把取到的数据发出。
    /// 取到了数据时返回 `true`。
    fn pull(&mut self, supply: &mut dyn Supply<B::Lane>) -> bool;
}

/// 不存在的边界的端口。
pub struct Absent;

impl Port<Nothing> for Absent {
    fn request(&mut self, request: <Nothing as Boundary>::Request) {
        match request {}
    }

    fn poll(&mut self) -> Option<<Nothing as Boundary>::Notice> {
        None
    }

    fn pull(&mut self, _supply: &mut dyn Supply<<Nothing as Boundary>::Lane>) -> bool {
        false
    }
}

/// 没有配件身份的设备上，配件身份边界的端口：每项要求的答复都是无法完成，按要求提出的先后给出。
#[derive(Debug, Default)]
pub struct Unidentified {
    /// 已提出而尚未答复的要求的项数。
    owed: usize,
}

impl Port<Identity> for Unidentified {
    fn request(&mut self, _request: identity::Request) {
        self.owed += 1;
    }

    fn poll(&mut self) -> Option<identity::Notice> {
        self.owed = self.owed.checked_sub(1)?;
        Some(identity::Notice::Unavailable)
    }

    fn pull(&mut self, _supply: &mut dyn Supply<<Identity as Boundary>::Lane>) -> bool {
        false
    }
}

impl<A, B, P, Q> Port<Both<A, B>> for (P, Q)
where
    A: Boundary,
    B: Boundary,
    P: Port<A>,
    Q: Port<B>,
{
    fn request(&mut self, request: Either<A::Request, B::Request>) {
        match request {
            Either::Left(request) => self.0.request(request),
            Either::Right(request) => self.1.request(request),
        }
    }

    fn poll(&mut self) -> Option<Either<A::Notice, B::Notice>> {
        self.poll_turn(0)
    }

    fn poll_turn(&mut self, turn: u32) -> Option<Either<A::Notice, B::Notice>> {
        let rest = turn >> 1;
        let left = |port: &mut P| port.poll_turn(rest).map(Either::Left);
        let right = |port: &mut Q| port.poll_turn(rest).map(Either::Right);
        match turn & 1 {
            0 => left(&mut self.0).or_else(|| right(&mut self.1)),
            _ => right(&mut self.1).or_else(|| left(&mut self.0)),
        }
    }

    fn pull(&mut self, supply: &mut dyn Supply<Either<A::Lane, B::Lane>>) -> bool {
        let mut left = |lane: A::Lane, budget: usize, out: &mut Segments| {
            supply.pull(Either::Left(lane), budget, out);
        };
        let sent = self.0.pull(&mut left);
        let mut right = |lane: B::Lane, budget: usize, out: &mut Segments| {
            supply.pull(Either::Right(lane), budget, out);
        };
        self.1.pull(&mut right) || sent
    }
}

/// 一种须长期保存的内容如何保存：所用的名称与版本，以及编码与解码的方式。
///
/// 内容跨越固件的各个版本保留：`decode` 须能读出此前各个版本写入的内容。
pub struct Format<T> {
    /// 保存所用的名称。
    pub name: &'static str,
    /// `encode` 所得内容的版本。
    pub version: u16,
    /// 按当前的版本编码。
    pub encode: fn(&T) -> Vec<u8>,
    /// 按给定的版本解码。版本无法识别，或内容与该版本的格式不符时没有。
    pub decode: fn(u16, &[u8]) -> Option<T>,
}

/// 时钟与等待。驱动据此得知此刻的时刻，并在无事可做时等待。
pub trait Reactor {
    /// 此刻的单调时刻。各次调用单调不减。
    fn now(&mut self) -> Instant;

    /// 等待，直到任一端口可能有新的报告、可能可以发出更多数据，或到达 `deadline`。可以提前返回。
    fn wait(&mut self, deadline: Option<Instant>);

    /// 供其他线程结束等待的句柄：它被调用之后，进行中的等待随即返回；此刻没有进行中的等待时，
    /// 下一次等待随即返回。
    fn waker(&self) -> Waker;
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use bytes::Bytes;

    use super::*;

    /// 要求与报告都是一个数，通道以一个字节编号。
    enum Wire {}

    impl Boundary for Wire {
        type Request = u32;
        type Notice = u32;
        type Lane = u8;
    }

    /// 记录收到的要求，按顺序给出预置的报告；被拉取时，对预置的每条通道各索取一次。
    #[derive(Default)]
    struct Scripted {
        asked: Vec<u32>,
        notices: VecDeque<u32>,
        lanes: Vec<(u8, usize)>,
        sent: Vec<(u8, Vec<u8>)>,
    }

    impl Port<Wire> for Scripted {
        fn request(&mut self, request: u32) {
            self.asked.push(request);
        }

        fn poll(&mut self) -> Option<u32> {
            self.notices.pop_front()
        }

        fn pull(&mut self, supply: &mut dyn Supply<u8>) -> bool {
            let mut any = false;
            for (lane, budget) in self.lanes.clone() {
                let mut out = Segments::new();
                supply.pull(lane, budget, &mut out);
                if out.bytes() > 0 {
                    any = true;
                    let data = out.parts().iter().flat_map(|part| part.to_vec()).collect();
                    self.sent.push((lane, data));
                }
            }
            any
        }
    }

    fn pair() -> (Scripted, Scripted) {
        (Scripted::default(), Scripted::default())
    }

    #[test]
    fn a_request_goes_to_the_port_of_the_boundary_it_belongs_to() {
        let mut ports = pair();

        Port::<Both<Wire, Wire>>::request(&mut ports, Either::Right(7));
        Port::<Both<Wire, Wire>>::request(&mut ports, Either::Left(5));

        assert_eq!((ports.0.asked, ports.1.asked), (vec![5], vec![7]));
    }

    #[test]
    fn notices_of_both_ports_come_out_marked_with_their_side() {
        let mut ports = pair();
        ports.0.notices.extend([1, 2]);
        ports.1.notices.extend([9]);

        let seen: Vec<_> =
            std::iter::from_fn(|| Port::<Both<Wire, Wire>>::poll(&mut ports)).collect();

        assert_eq!(seen, [Either::Left(1), Either::Left(2), Either::Right(9)]);
    }

    #[test]
    fn the_two_ports_of_a_pair_take_turns_at_being_asked_first() {
        let mut ports = pair();
        ports.0.notices.extend([1, 2, 3]);
        ports.1.notices.extend([7, 8, 9]);

        let seen: Vec<_> = (0..6)
            .map_while(|turn| Port::<Both<Wire, Wire>>::poll_turn(&mut ports, turn))
            .collect();

        // 两侧都有报告时交替取出：一侧接连不断时，另一侧不会一直等待。
        assert_eq!(
            seen,
            [
                Either::Left(1),
                Either::Right(7),
                Either::Left(2),
                Either::Right(8),
                Either::Left(3),
                Either::Right(9)
            ]
        );
        // 轮到的一侧没有报告时，取另一侧的。
        ports.0.notices.extend([4]);
        let turned = Port::<Both<Wire, Wire>>::poll_turn(&mut ports, 1);
        assert_eq!(turned, Some(Either::Left(4)));
        assert_eq!(Port::<Both<Wire, Wire>>::poll_turn(&mut ports, 1), None);
    }

    #[test]
    fn within_nested_pairs_the_turn_reaches_every_port() {
        type Three = Both<Both<Wire, Wire>, Wire>;
        let mut ports = (pair(), Scripted::default());
        for port in [&mut ports.0 .0, &mut ports.0 .1, &mut ports.1] {
            port.notices.extend([0; 8]);
        }
        let mut firsts = Vec::new();

        // 各个端口始终都有报告：先取到哪一个只取决于轮次。
        for turn in 0..4 {
            let first = match Port::<Three>::poll_turn(&mut ports, turn) {
                Some(Either::Left(Either::Left(_))) => "左中的左",
                Some(Either::Left(Either::Right(_))) => "左中的右",
                Some(Either::Right(_)) => "右",
                None => "无",
            };
            firsts.push(first);
        }

        assert_eq!(firsts, ["左中的左", "右", "左中的右", "右"]);
    }

    #[test]
    fn each_port_pulls_its_own_lanes_and_the_supply_sees_them_marked() {
        let mut ports = pair();
        ports.0.lanes = vec![(3, 10)];
        ports.1.lanes = vec![(4, 20), (5, 30)];
        let mut asked = Vec::new();
        let mut supply = |lane: Either<u8, u8>, budget: usize, out: &mut Segments| {
            asked.push((lane, budget));
            if lane != Either::Right(4) {
                out.push(Bytes::from_static(b"x"));
            }
        };

        assert!(Port::<Both<Wire, Wire>>::pull(&mut ports, &mut supply));

        assert_eq!(
            asked,
            [
                (Either::Left(3), 10),
                (Either::Right(4), 20),
                (Either::Right(5), 30)
            ]
        );
        assert_eq!(ports.0.sent, [(3, b"x".to_vec())]);
        assert_eq!(ports.1.sent, [(5, b"x".to_vec())]);
    }

    #[test]
    fn a_pull_reports_whether_either_port_got_data() {
        let nothing = |_: Either<u8, u8>, _: usize, _: &mut Segments| {};
        let something = |_: Either<u8, u8>, _: usize, out: &mut Segments| {
            out.push(Bytes::from_static(b"x"));
        };
        let with_lanes = |left: bool, right: bool| {
            let mut ports = pair();
            ports.0.lanes = if left { vec![(1, 8)] } else { Vec::new() };
            ports.1.lanes = if right { vec![(2, 8)] } else { Vec::new() };
            ports
        };
        let pulled = |mut ports: (Scripted, Scripted), supply: &mut dyn Supply<Either<u8, u8>>| {
            Port::<Both<Wire, Wire>>::pull(&mut ports, supply)
        };

        assert!(pulled(with_lanes(true, false), &mut { something }));
        assert!(pulled(with_lanes(false, true), &mut { something }));
        assert!(!pulled(with_lanes(false, false), &mut { something }));
        assert!(!pulled(with_lanes(true, true), &mut { nothing }));
    }

    #[test]
    fn the_port_of_a_boundary_that_does_not_exist_reports_nothing_and_pulls_nothing() {
        let mut absent = Absent;
        let mut supply = |lane: std::convert::Infallible, _: usize, _: &mut Segments| match lane {};

        assert_eq!(absent.poll(), None);
        assert!(!absent.pull(&mut supply));
    }

    #[test]
    fn a_device_without_an_accessory_identity_answers_each_request_that_it_cannot() {
        let mut port = Unidentified::default();
        assert_eq!(port.poll(), None);
        port.request(identity::Request::Certificate);
        port.request(identity::Request::Sign {
            challenge: Bytes::from_static(b"challenge"),
        });
        // 一项要求恰好对应一项答复。
        assert_eq!(port.poll(), Some(identity::Notice::Unavailable));
        assert_eq!(port.poll(), Some(identity::Notice::Unavailable));
        assert_eq!(port.poll(), None);
        let mut nothing =
            |lane: core::convert::Infallible, _: usize, _: &mut Segments| match lane {};
        assert!(!port.pull(&mut nothing));
    }
}
