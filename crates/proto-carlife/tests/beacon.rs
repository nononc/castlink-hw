//! 直接驱动让车机找到转接盒的状态机：逐项核对它发出的数据报与时刻。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_types::datagram;
use box_types::neighbour;
use box_types::{Either, Input, Instant, Machine, Output, OutputOf, Strict};
use bytes::{Bytes, BytesMut};
use proto_carlife::beacon::{Beacon, Command, COOLDOWN, EVERY, LOCAL, MOST, PAYLOAD, PORT};

type Out = OutputOf<Beacon>;

fn host(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(192, 0, 2, last)
}

/// 发往 `to` 的一个数据报。
fn call(to: Ipv4Addr) -> Out {
    Output::Below(Either::Left(datagram::Request::Send {
        port: LOCAL,
        to: SocketAddr::new(IpAddr::V4(to), PORT),
        payload: Bytes::from_static(&PAYLOAD),
    }))
}

fn bind() -> Out {
    Output::Below(Either::Left(datagram::Request::Bind { port: LOCAL }))
}

fn list() -> Out {
    Output::Below(Either::Right(neighbour::Request::List))
}

struct Driven {
    beacon: Strict<Beacon>,
    now: Instant,
}

impl Driven {
    fn new() -> Self {
        let mut driven = Driven {
            beacon: Strict::new(Beacon::new()),
            now: Instant::ORIGIN,
        };
        assert_eq!(driven.drain(), [], "被要求寻找之前没有任何动作");
        assert_eq!(driven.beacon.next_wake(), None);
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.beacon.poll_output(self.now)).collect()
    }

    fn command(&mut self, command: Command) -> Vec<Out> {
        self.beacon.handle(self.now, Input::Above(command));
        self.drain()
    }

    /// 邻居的边界列出 `neighbours`。
    fn listed(&mut self, neighbours: &[Ipv4Addr]) -> Vec<Out> {
        let listed = neighbour::Notice::Listed(neighbours.to_vec());
        self.beacon
            .handle(self.now, Input::Below(Either::Right(listed)));
        self.drain()
    }

    /// 时间流逝 `by`：其间到达的每一个唤醒时刻各交付一次，返回各次的时刻与动作。
    fn pass(&mut self, by: Duration) -> Vec<(Duration, Vec<Out>)> {
        let until = self.now + by;
        let mut woken = Vec::new();
        while let Some(wake) = self.beacon.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            self.beacon.handle(self.now, Input::Tick);
            woken.push((self.now - Instant::ORIGIN, self.drain()));
        }
        self.now = until;
        woken
    }
}

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn a_car_at_a_known_address_is_called_at_once_and_then_every_two_seconds() {
    let mut driven = Driven::new();
    let car = Some(IpAddr::V4(host(7)));

    assert_eq!(
        driven.command(Command::Seek { car }),
        [bind(), call(host(7))]
    );
    assert_eq!(
        driven.pass(5 * SECOND),
        [
            (EVERY, vec![call(host(7))]),
            (2 * EVERY, vec![call(host(7))])
        ]
    );
    assert_eq!(EVERY, 2 * SECOND);
    assert_eq!((PORT, PAYLOAD), (7999, [1]));
    // 转接盒与虚拟车机位于同一台主机上时，各自绑定的端口不同。
    assert_ne!(LOCAL, PORT);
}

#[test]
fn nothing_is_sent_while_the_car_is_there_and_it_is_called_again_once_it_has_left() {
    let mut driven = Driven::new();
    let car = Some(IpAddr::V4(host(7)));
    driven.command(Command::Seek { car });
    driven.pass(SECOND);

    assert_eq!(driven.command(Command::Joined), []);
    assert_eq!(driven.beacon.next_wake(), None);
    assert_eq!(driven.pass(60 * SECOND), []);

    // 车机断开各条连接需要时间：稍后才发出，此后每隔两秒。
    assert_eq!(driven.command(Command::Left), []);
    let left = 61 * SECOND;
    assert_eq!(
        driven.pass(3 * SECOND),
        [
            (left + COOLDOWN, vec![call(host(7))]),
            (left + COOLDOWN + EVERY, vec![call(host(7))])
        ]
    );
    assert_eq!(COOLDOWN, Duration::from_millis(500));
}

#[test]
fn a_car_whose_address_is_not_known_is_called_among_the_neighbours() {
    let mut driven = Driven::new();

    // 每一轮先询问邻居，列出的每一台各得到一个数据报。
    assert_eq!(
        driven.command(Command::Seek { car: None }),
        [bind(), list()]
    );
    assert_eq!(
        driven.listed(&[host(3), host(4), host(9)]),
        [call(host(3)), call(host(4)), call(host(9))]
    );
    assert_eq!(driven.pass(2 * SECOND), [(EVERY, vec![list()])]);
    // 邻居有变化时按新列出的发出；没有邻居时不发出。
    assert_eq!(driven.listed(&[host(4)]), [call(host(4))]);
    assert_eq!(driven.pass(2 * SECOND), [(2 * EVERY, vec![list()])]);
    assert_eq!(driven.listed(&[]), []);
}

#[test]
fn more_neighbours_than_one_round_takes_are_called_in_turn() {
    let mut driven = Driven::new();
    let neighbours: Vec<Ipv4Addr> = (1..=40).map(host).collect();
    let calls = |hosts: &[Ipv4Addr]| hosts.iter().copied().map(call).collect::<Vec<Out>>();
    driven.command(Command::Seek { car: None });

    assert_eq!(MOST, 32);
    assert_eq!(driven.listed(&neighbours), calls(&neighbours[..32]));
    // 下一轮自上一轮停下之处继续，到末尾之后从头开始。
    driven.pass(2 * SECOND);
    let second = [&neighbours[32..], &neighbours[..24]].concat();
    assert_eq!(driven.listed(&neighbours), calls(&second));
    driven.pass(2 * SECOND);
    let third = [&neighbours[24..], &neighbours[..16]].concat();
    assert_eq!(driven.listed(&neighbours), calls(&third));

    // 上一轮停下之处的邻居已不在其中：从头开始。
    driven.pass(2 * SECOND);
    assert_eq!(
        driven.listed(&neighbours[20..30]),
        calls(&neighbours[20..30])
    );
    // 邻居不多于一轮的数量时，每一台每一轮各得到一个：自上一轮最后一台之后的一台起。
    driven.pass(2 * SECOND);
    let turned = [&neighbours[30..], &neighbours[25..30]].concat();
    assert_eq!(driven.listed(&neighbours[25..]), calls(&turned));
}

#[test]
fn neighbours_listed_when_they_are_not_wanted_are_not_called() {
    // 没有被要求寻找。
    let mut driven = Driven::new();
    assert_eq!(driven.listed(&[host(3)]), []);

    // 车机的地址已知：只发往该地址。
    let car = Some(IpAddr::V4(host(7)));
    driven.command(Command::Seek { car });
    assert_eq!(driven.listed(&[host(3)]), []);

    // 车机已接入：此前询问的结果到达时不再发出。
    let mut driven = Driven::new();
    driven.command(Command::Seek { car: None });
    driven.command(Command::Joined);
    assert_eq!(driven.listed(&[host(3)]), []);
}

#[test]
fn the_car_is_sought_from_the_moment_it_is_asked_for_whatever_came_before() {
    // 尚未被要求寻找时得知车机已离开：没有任何动作。
    let mut driven = Driven::new();
    assert_eq!(driven.command(Command::Left), []);
    assert_eq!(driven.beacon.next_wake(), None);

    // 车机已在场时被要求寻找：只绑定端口，待它离开之后才发出。
    let mut driven = Driven::new();
    assert_eq!(driven.command(Command::Joined), []);
    let car = Some(IpAddr::V4(host(7)));
    assert_eq!(driven.command(Command::Seek { car }), [bind()]);
    assert_eq!(driven.pass(10 * SECOND), []);
    assert_eq!(driven.command(Command::Left), []);
    assert_eq!(
        driven.pass(SECOND),
        [(10 * SECOND + COOLDOWN, vec![call(host(7))])]
    );

    // 再次被要求寻找时不重复绑定：此后按新给出的地址，随即发出一轮。
    let moved = Some(IpAddr::V4(host(8)));
    assert_eq!(
        driven.command(Command::Seek { car: moved }),
        [call(host(8))]
    );
    assert_eq!(
        driven.pass(2 * SECOND),
        [(13 * SECOND, vec![call(host(8))])]
    );
    assert_eq!(driven.command(Command::Seek { car: None }), [list()]);
}

#[test]
fn a_datagram_that_arrives_on_its_own_port_changes_nothing() {
    let mut driven = Driven::new();
    driven.command(Command::Seek { car: None });
    let wake = driven.beacon.next_wake();

    let received = datagram::Notice::Received {
        port: LOCAL,
        from: SocketAddr::new(IpAddr::V4(host(3)), PORT),
        payload: BytesMut::from(&b"anything"[..]),
    };
    driven
        .beacon
        .handle(driven.now, Input::Below(Either::Left(received)));

    assert_eq!(driven.drain(), []);
    assert_eq!(driven.beacon.next_wake(), wake);
}
