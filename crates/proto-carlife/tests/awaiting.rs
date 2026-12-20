//! 等待数据报的虚拟车机：直接驱动时逐项核对它对数据报的处理；在仿真中，它由转接盒发出的数据报找到转接盒，
//! 车机的地址已知与未知时各一组。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::Lane;
use box_model::endpoint::{SinkNotice, SinkRequest};
use box_model::peer::{CarCommand, CarEvent};
use box_model::status::EndReason;
use box_sim::{Node, Roster, Sim};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Beside, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Passthrough, Segments,
    Stack, Strict, Top,
};
use bytes::BytesMut;
use proto_carlife::beacon::{self, Beacon};
use proto_carlife::head_unit::{Awaiting, Manner, WATCH_AFTER, WATCH_EVERY};
use proto_carlife::message::{car, phone, Matched, Version};
use proto_carlife::sink::{Medium, Settings, Sink};
use proto_carlife::wire::{self, Channel};

type Out = OutputOf<Awaiting>;

fn host(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

/// 来自 `from` 的一个数据报到达车机等待的端口。
fn heard(from: IpAddr) -> InputOf<Awaiting> {
    Input::Below(Either::Right(datagram::Notice::Received {
        port: beacon::PORT,
        from: SocketAddr::new(from, beacon::LOCAL),
        payload: BytesMut::from(&[0x5A][..]),
    }))
}

/// 车机向 `to` 上的六个端口各发起一条连接。
fn dials(to: IpAddr) -> Vec<Out> {
    let dial = |channel: Channel| {
        let request = ConnectRequest(u32::from(channel.number()));
        let to = SocketAddr::new(to, Medium::Network.port(channel));
        Output::Below(Either::Left(Request::Connect { request, to }))
    };
    Channel::ALL.map(dial).into()
}

struct Driven {
    car: Strict<Awaiting>,
    now: Instant,
}

impl Driven {
    fn new() -> Self {
        let mut driven = Driven {
            car: Strict::new(Awaiting::new(Manner::default())),
            now: Instant::ORIGIN,
        };
        assert_eq!(driven.drain(), [], "被要求出现之前没有任何动作");
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.car.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Awaiting>) -> Vec<Out> {
        self.car.handle(self.now, input);
        self.drain()
    }

    fn order(&mut self, command: CarCommand) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    /// 六条连接均建立：连接的编号自 `first` 起。
    fn connect(&mut self, first: u32) {
        for (index, channel) in (first..).zip(Channel::ALL) {
            let request = ConnectRequest(u32::from(channel.number()));
            let conn = ConnId(index);
            let connected = Notice::Connected { request, conn };
            self.feed(Input::Below(Either::Left(connected)));
        }
    }
}

fn listen(listening: bool) -> Out {
    let port = beacon::PORT;
    Output::Below(Either::Right(match listening {
        true => datagram::Request::Bind { port },
        false => datagram::Request::Unbind { port },
    }))
}

#[test]
fn it_waits_on_the_datagram_port_and_dials_whoever_sends_a_datagram() {
    let mut driven = Driven::new();

    // 尚未被要求出现：到达的数据报不作处理。
    assert_eq!(driven.feed(heard(host(1))), []);

    // 被要求出现：在数据报端口上等待，不主动连接；再次被要求时不重复。
    assert_eq!(driven.order(CarCommand::Arrive), [listen(true)]);
    assert_eq!(driven.order(CarCommand::Arrive), []);

    // 数据报的内容不被查看：连接的是发出它的地址。
    assert_eq!(driven.feed(heard(host(1))), dials(host(1)));
}

#[test]
fn a_datagram_that_comes_while_it_dials_or_is_connected_is_passed_over() {
    let mut driven = Driven::new();
    driven.order(CarCommand::Arrive);
    driven.feed(heard(host(1)));

    // 正在连接。
    assert_eq!(driven.feed(heard(host(2))), []);
    // 六条连接均已建立：车机给出版本，此后到达的数据报同样不作处理。
    driven.connect(100);
    assert_eq!(driven.feed(heard(host(2))), []);

    // 连接断开之后继续等待：下一个数据报由何处发出，即连接何处。
    let closed = Notice::Closed { conn: ConnId(100) };
    let outputs = driven.feed(Input::Below(Either::Left(closed)));
    assert!(
        outputs.contains(&Output::Above(CarEvent::Gone)),
        "{outputs:?}"
    );
    assert_eq!(driven.feed(heard(host(2))), dials(host(2)));
}

#[test]
fn told_to_leave_it_hangs_up_and_no_longer_waits() {
    let mut driven = Driven::new();
    driven.order(CarCommand::Arrive);
    driven.feed(heard(host(1)));
    driven.connect(100);

    let outputs = driven.order(CarCommand::Leave);
    assert_eq!(outputs.first(), Some(&listen(false)));
    let closes = outputs
        .iter()
        .filter(|output| matches!(output, Output::Below(Either::Left(Request::Close { .. }))));
    assert_eq!(closes.count(), 6);
    assert_eq!(outputs.last(), Some(&Output::Above(CarEvent::Gone)));

    assert_eq!(driven.feed(heard(host(1))), []);
    // 再次被要求出现时重新等待。
    assert_eq!(driven.order(CarCommand::Arrive), [listen(true)]);
    assert_eq!(driven.feed(heard(host(3))), dials(host(3)));
}

#[test]
fn what_it_is_told_and_what_reaches_it_pass_to_the_car_within() {
    let mut driven = Driven::new();
    driven.order(CarCommand::Arrive);
    driven.feed(heard(host(1)));
    driven.connect(100);
    let command = Either::Left(ConnId(100));
    let said = |driven: &mut Driven| {
        let mut out = Segments::new();
        driven
            .car
            .poll_transmit(driven.now, command, usize::MAX, &mut out, &mut Top);
        assert_eq!(driven.drain(), []);
        out.parts().concat()
    };
    // 六条连接建立之后车机给出版本。
    let version = Version { major: 1, minor: 0 }.encode();
    let mut expected = BytesMut::new();
    wire::encode(Channel::Command, car::VERSION, 0, &version, &mut expected).expect("可以容纳");
    assert_eq!(said(&mut driven), expected);

    // 上层下达的命令交给其中的车机：它失去声音的焦点时要求手机停止播放媒体的声音。
    let busy = CarCommand::Busy {
        lane: Lane::Media,
        busy: true,
    };
    assert_eq!(driven.order(busy), []);
    assert!(!said(&mut driven).is_empty());

    // 手机答复版本相符：车机开始查看画面通道；此后画面通道上始终没有数据，车机到时断开。
    let mut matched = BytesMut::new();
    let body = Matched(true).encode();
    wire::encode(Channel::Command, phone::MATCH, 0, &body, &mut matched).expect("可以容纳");
    let data = Notice::Data {
        conn: ConnId(100),
        bytes: matched,
    };
    assert_eq!(driven.feed(Input::Below(Either::Left(data))), []);
    let mut outputs = Vec::new();
    while let Some(wake) = driven.car.next_wake() {
        driven.now = wake;
        outputs.extend(driven.feed(Input::Tick));
    }
    // 第一次查看时版本相符的答复算作到达过数据，此后连续三次查看之间均没有数据。
    assert_eq!(driven.now - Instant::ORIGIN, WATCH_AFTER + 3 * WATCH_EVERY);
    assert_eq!(outputs.last(), Some(&Output::Above(CarEvent::Gone)));
    assert_eq!(driven.car.inner().car().phone(), None);
}

/// 仿真中接在转接盒下方的各个端口：字节流、数据报与邻居表。
type Ports = Beside<Passthrough<Streams>, Beside<Passthrough<Datagrams>, Roster>>;
/// 扮演手机的会话状态机与让车机找到转接盒的状态机并排。
type Boxed = Stack<Ports, Beside<Sink, Beacon>>;

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    car: Node<Awaiting>,
}

/// 转接盒与等待数据报的车机。邻居表中除车机之外另有两台主机：一台并不存在，一台上没有程序在等待。
fn scene(seed: u64) -> Scene {
    let mut sim = Sim::new(seed);
    let (bystander_at, car_at) = (Sim::nth_address(1), Sim::nth_address(2));
    let v4 = |address: IpAddr| match address {
        IpAddr::V4(address) => address,
        IpAddr::V6(_) => panic!("仿真中的地址是 IPv4"),
    };
    let listed = [Ipv4Addr::new(192, 0, 2, 200), v4(bystander_at), v4(car_at)];
    let ports = Beside::new(
        Passthrough::new(),
        Beside::new(Passthrough::new(), Roster::new(listed)),
    );
    let machines = Beside::new(Sink::new(Settings::new([7; 32])), Beacon::new());
    let boxed = sim.add_node("box", Stack::new(ports, machines));
    // 邻居表中的另一台主机：它没有在数据报端口上等待。
    sim.add_node("bystander", Awaiting::new(Manner::default()));
    let car = sim.add_node("car", Awaiting::new(Manner::default()));
    assert_eq!(sim.address(car.id()), car_at);
    Scene { sim, boxed, car }
}

impl Scene {
    fn beacon(&mut self, command: beacon::Command) {
        self.sim.command(self.boxed, Either::Right(command));
    }

    /// 自上次取走以来接收端向上层报告的能力的个数；其间不应有其他报告。
    fn offers(&mut self) -> usize {
        let noticed = self.sim.take_events(self.boxed);
        let offer =
            |notice: &Either<SinkNotice, _>| matches!(notice, Either::Left(SinkNotice::Offer(_)));
        assert!(noticed.iter().all(offer), "{noticed:?}");
        noticed.len()
    }
}

#[test]
fn a_car_that_waits_for_a_datagram_is_found_among_the_neighbours() {
    let mut scene = scene(3);
    scene.sim.command(scene.car, CarCommand::Arrive);
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(scene.offers(), 0, "转接盒尚未寻找车机");

    scene.beacon(beacon::Command::Seek { car: None });
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(scene.offers(), 1, "车机找到转接盒，握手之后报告能力");

    // 车机已接入：上层告知之后不再发出数据报；此后车机的连接始终是同一组。
    scene.beacon(beacon::Command::Joined);
    scene.sim.run_for(Duration::from_secs(30));
    assert_eq!(scene.offers(), 0);
    assert_eq!(scene.sim.take_events(scene.car), []);
}

#[test]
fn a_car_told_that_the_phone_exits_comes_again_once_it_is_called_again() {
    let mut scene = scene(5);
    scene.sim.command(scene.car, CarCommand::Arrive);
    scene.beacon(beacon::Command::Seek { car: None });
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(scene.offers(), 1);
    scene.beacon(beacon::Command::Joined);

    // 上层要求停止：车机被告知手机退出并断开。没有数据报时它不再接入。
    let stop = SinkRequest::Stop(EndReason::Requested);
    scene.sim.command(scene.boxed, Either::Left(stop));
    scene.sim.run_for(Duration::from_secs(10));
    assert_eq!(
        scene.sim.take_events(scene.car),
        [CarEvent::Ended, CarEvent::Gone]
    );
    assert_eq!(scene.offers(), 0);

    // 上层告知车机已离开：数据报再次发出，车机重新接入。
    scene.beacon(beacon::Command::Left);
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(scene.offers(), 1);
}

#[test]
fn a_car_at_a_known_address_is_called_there_and_nowhere_else() {
    let mut scene = scene(7);
    let car_at = scene.sim.address(scene.car.id());
    scene.sim.command(scene.car, CarCommand::Arrive);

    // 给出的地址上没有车机：邻居中的车机不被找到。
    let elsewhere = Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 200)));
    scene.beacon(beacon::Command::Seek { car: elsewhere });
    scene.sim.run_for(Duration::from_secs(10));
    assert_eq!(scene.offers(), 0);

    scene.beacon(beacon::Command::Seek { car: Some(car_at) });
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(scene.offers(), 1);
}
