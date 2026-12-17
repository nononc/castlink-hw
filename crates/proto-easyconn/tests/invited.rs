//! 车机需经邀请才接入的接法在仿真中完成整个过程：邀请车机的状态机与扮演手机的会话状态机并排，共用节点的网络；
//! 对端是虚拟亿连车机。两台状态机互不了解对方，车机已接入、已离开由用例充当的上层转告。

use std::net::SocketAddr;
use std::time::Duration;

use box_model::endpoint::{SinkNotice, SinkRequest};
use box_model::status::EndReason;
use box_sim::{sweep, Node, Sim};
use box_types::{Beside, Either, Strict};
use proto_easyconn::head_unit::{Car, Command, Event, Manner};
use proto_easyconn::invite::{self, Inviter, AGAIN_AFTER};
use proto_easyconn::sink::{Settings, Sink};
use teller::{Heard, Said, Teller};

type Boxed = Beside<Sink, Inviter>;
type Vehicle = Strict<Car>;

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    car: Node<Vehicle>,
}

/// 转接盒一侧发生的事件，按先后顺序。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Invited,
    Failed(invite::Failure),
    Offer,
    Ended(EndReason),
}

impl Scene {
    fn new(mut sim: Sim, package: &str) -> Scene {
        let boxed = sim.add_node(
            "box",
            Beside::new(
                Sink::new(Settings::default()),
                Inviter::new(invite::Settings {
                    package: package.to_string(),
                }),
            ),
        );
        let address = sim.address(boxed.id());
        let car = sim.add_node("car", Strict::new(Car::new(address, Manner::default())));
        Scene { sim, boxed, car }
    }

    fn invite(&mut self, command: invite::Command) {
        self.sim.command(self.boxed, Either::Right(command));
    }

    /// 把车机的地址交给邀请车机的状态机。
    fn point_at_the_car(&mut self) {
        let car = SocketAddr::new(self.sim.address(self.car.id()), invite::PORT);
        self.invite(invite::Command::Invite { car });
    }

    /// 时间推进 `span`。途中充当上层：会话状态机报告车机的能力时，转告车机已接入；报告结束时，转告车机已离开。
    fn run(&mut self, span: Duration) -> Vec<Seen> {
        let mut seen = Vec::new();
        let until = self.sim.now() + span;
        while self.sim.now() < until {
            self.sim.run_for(Duration::from_millis(5));
            for event in self.sim.take_events(self.boxed) {
                match event {
                    Either::Left(SinkNotice::Offer(_)) => {
                        self.invite(invite::Command::Joined);
                        seen.push(Seen::Offer);
                    }
                    Either::Left(SinkNotice::Ended(reason)) => {
                        self.invite(invite::Command::Left);
                        seen.push(Seen::Ended(reason));
                    }
                    Either::Left(_) => {}
                    Either::Right(invite::Event::Invited) => seen.push(Seen::Invited),
                    Either::Right(invite::Event::Failed(failure)) => {
                        seen.push(Seen::Failed(failure));
                    }
                }
            }
        }
        seen
    }

    fn car_events(&mut self) -> Vec<Event> {
        self.sim.take_events(self.car)
    }
}

fn invitations(events: &[Event]) -> Vec<bool> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Invited { comes, .. } => Some(*comes),
            _ => None,
        })
        .collect()
}

#[test]
fn a_car_that_is_invited_comes_and_the_box_offers_its_capability() {
    let mut scene = Scene::new(Sim::new(1), "org.example.box");

    scene.sim.run_for(Duration::from_secs(5));
    assert!(scene.car_events().is_empty(), "未被邀请时车机不接入");

    scene.point_at_the_car();
    let seen = scene.run(Duration::from_secs(5));

    assert_eq!(seen, [Seen::Invited, Seen::Offer]);
    let car = scene.car_events();
    assert_eq!(invitations(&car), [true], "邀请一次，车机接受");
    assert!(car.contains(&Event::Linked), "{car:?}");
    assert_eq!(
        scene.sim.census().links,
        4,
        "只保留投屏的四条连接，邀请所用的连接已关闭"
    );
}

#[test]
fn until_told_the_car_is_in_it_keeps_asking_and_the_car_only_answers() {
    let mut scene = Scene::new(Sim::new(1), "org.example.box");
    scene.point_at_the_car();

    // 上层始终不转告车机已接入。
    scene.sim.run_for(AGAIN_AFTER * 6);

    let invited: Vec<bool> = invitations(&scene.car_events());
    assert!(invited.len() >= 5, "每隔一段时间邀请一次：{invited:?}");
    assert_eq!(invited.iter().filter(|comes| **comes).count(), 1);
    assert!(invited[0], "第一次接受，其后只应答");
    assert_eq!(
        scene
            .sim
            .take_events(scene.boxed)
            .iter()
            .filter(|event| matches!(event, Either::Left(SinkNotice::Offer(_))))
            .count(),
        1,
        "重复的邀请不影响已建立的投屏"
    );
}

/// 一台未被邀请的虚拟车机，以及若干只在它的邀请端口上发送一个包的对端。邀请车机的状态机不会发出这些内容。
fn tellers<const N: usize>(
    said: [Option<Said>; N],
) -> (Sim, Node<Vehicle>, [Node<Strict<Teller>>; N]) {
    let mut sim = Sim::new(1);
    let car = sim.add_node(
        "car",
        Strict::new(Car::new(Sim::nth_address(1), Manner::default())),
    );
    let to = SocketAddr::new(sim.address(car.id()), invite::PORT);
    let tellers = said.map(|said| sim.add_node("teller", Strict::new(Teller::new(to, said))));
    (sim, car, tellers)
}

#[test]
fn an_invitation_naming_another_kind_of_phone_is_answered_but_the_car_does_not_come() {
    let invitation = br#"{"packageName":"org.example.box","phoneType":"iPhone"}"#;
    let (mut sim, car, [phone]) = tellers([Some((0x7000_0010, invitation))]);

    sim.command(phone, ());
    sim.run_for(Duration::from_secs(3));

    let package = Some("org.example.box".to_string());
    let answered = Event::Invited {
        comes: false,
        package,
    };
    assert_eq!(sim.take_events(car), [answered]);
    assert_eq!(sim.take_events(phone), [Heard::Answer(0x7000_0011)]);
}

#[test]
fn anything_but_an_invitation_on_the_invite_port_gets_the_connection_closed() {
    let (mut sim, car, [stranger]) = tellers([Some((0x7000_0001, b""))]);

    sim.command(stranger, ());
    sim.run_for(Duration::from_secs(3));

    assert_eq!(sim.take_events(car), []);
    assert_eq!(sim.take_events(stranger), [Heard::Closed]);
}

#[test]
fn a_second_connection_to_the_invite_port_takes_the_place_of_the_first() {
    let invitation = br#"{"packageName":"org.example.box","phoneType":"iOS"}"#;
    let (mut sim, car, [silent, phone]) = tellers([None, Some((0x7000_0010, invitation))]);

    sim.command(silent, ());
    sim.run_for(Duration::from_secs(1));
    assert_eq!(
        sim.take_events(silent),
        [],
        "连接保持而没有数据时，车机暂时保留该连接"
    );

    sim.command(phone, ());
    sim.run_for(Duration::from_secs(1));

    assert_eq!(sim.take_events(silent), [Heard::Closed]);
    assert_eq!(sim.take_events(phone), [Heard::Answer(0x7000_0011)]);
    let package = Some("org.example.box".to_string());
    let came = Event::Invited {
        comes: true,
        package,
    };
    assert!(sim.take_events(car).contains(&came));
}

#[test]
fn a_car_that_leaves_is_invited_back() {
    let mut scene = Scene::new(Sim::new(1), "org.example.box");
    scene.point_at_the_car();
    scene.run(Duration::from_secs(5));
    scene.car_events();

    scene.sim.command(scene.car, Command::HangUp);
    let seen = scene.run(Duration::from_secs(5));

    assert_eq!(
        seen,
        [
            Seen::Ended(EndReason::PeerClosed),
            Seen::Invited,
            Seen::Offer
        ]
    );
    let car = scene.car_events();
    assert_eq!(invitations(&car), [true]);
    assert_eq!(car.iter().filter(|e| **e == Event::Linked).count(), 1);
}

#[test]
fn a_box_that_stops_and_tells_the_inviter_gets_the_car_back() {
    let mut scene = Scene::new(Sim::new(1), "org.example.box");
    scene.point_at_the_car();
    scene.run(Duration::from_secs(5));
    scene.car_events();

    // 会话要求停止：会话状态机关闭连接、不报告结束，上层自行得知车机即将离开。
    scene.sim.command(
        scene.boxed,
        Either::Left(SinkRequest::Stop(EndReason::Requested)),
    );
    scene.invite(invite::Command::Left);
    let seen = scene.run(Duration::from_secs(5));

    assert_eq!(seen, [Seen::Invited, Seen::Offer]);
    let car = scene.car_events();
    assert_eq!(car.first(), Some(&Event::Ended));
    assert_eq!(invitations(&car), [true]);
}

#[test]
fn a_car_taken_away_is_no_longer_asked() {
    let mut scene = Scene::new(Sim::new(1), "org.example.box");
    scene.point_at_the_car();
    scene.run(Duration::from_secs(5));
    scene.sim.command(scene.car, Command::HangUp);
    scene.invite(invite::Command::Withdraw);
    scene.car_events();

    let seen = scene.run(Duration::from_secs(10));

    assert_eq!(seen, [Seen::Ended(EndReason::PeerClosed)]);
    assert!(scene.car_events().iter().all(|e| *e == Event::Ended));
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn in_harsh_worlds_the_car_is_brought_in_and_brought_back() {
    sweep(0..80, |seed| {
        let mut scene = Scene::new(Sim::harsh(seed), "org.example.box");
        scene.point_at_the_car();

        let seen = scene.run(Duration::from_secs(15));
        assert!(seen.contains(&Seen::Offer), "种子 {seed}：{seen:?}");
        let car = scene.car_events();
        assert_eq!(
            invitations(&car).iter().filter(|comes| **comes).count(),
            1,
            "种子 {seed}：车机只接受一次"
        );

        scene.sim.command(scene.car, Command::HangUp);
        let seen = scene.run(Duration::from_secs(15));

        let offers = seen.iter().filter(|s| **s == Seen::Offer).count();
        assert_eq!(offers, 1, "种子 {seed}：{seen:?}");
        assert_eq!(seen.first(), Some(&Seen::Ended(EndReason::PeerClosed)));
        assert_eq!(scene.sim.census().links, 4, "种子 {seed}");
    });
}

mod teller {
    //! 只在邀请端口上发送一个包的对端：建立连接，发送该包（或不发送任何内容），并上报车机应答的命令号
    //! 以及车机关闭连接的事件。

    use std::collections::VecDeque;
    use std::convert::Infallible;
    use std::net::SocketAddr;

    use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
    use box_types::{
        Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
    };
    use bytes::{Bytes, BytesMut};
    use proto_easyconn::business::{self, Kind, Packet};

    /// 要发送的包：命令号与正文。
    pub type Said = (u32, &'static [u8]);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Heard {
        /// 车机应答了一个包：其命令号。
        Answer(u32),
        /// 车机关闭了连接。
        Closed,
    }

    pub struct Teller {
        to: SocketAddr,
        said: Option<Said>,
        outputs: VecDeque<OutputOf<Teller>>,
        conn: Option<ConnId>,
        outbox: Segments,
        decoder: business::Decoder,
    }

    impl Teller {
        pub fn new(to: SocketAddr, said: Option<Said>) -> Self {
            Teller {
                to,
                said,
                outputs: VecDeque::new(),
                conn: None,
                outbox: Segments::new(),
                decoder: business::Decoder::new(Kind::Business),
            }
        }
    }

    impl Machine for Teller {
        type Down = Streams;
        type Up = Control<(), Heard>;
        type Job = Infallible;

        fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
            match input {
                Input::Above(()) => self.outputs.push_back(Output::Below(Request::Connect {
                    request: ConnectRequest(1),
                    to: self.to,
                })),
                Input::Below(Notice::Connected { conn, .. }) => {
                    if let Some((command, body)) = self.said {
                        let mut wire = BytesMut::new();
                        let packet = Packet {
                            command,
                            body: Bytes::from_static(body),
                            extra: 0,
                        };
                        business::encode(Kind::Business, &packet, &mut wire).expect("可以容纳");
                        self.outbox.push(wire.freeze());
                    }
                    self.conn = Some(conn);
                }
                Input::Below(Notice::Data { bytes, .. }) => {
                    self.decoder.push(&bytes);
                    while let Ok(Some(packet)) = self.decoder.poll() {
                        self.outputs
                            .push_back(Output::Above(Heard::Answer(packet.command)));
                    }
                }
                Input::Below(Notice::Closed { .. }) => {
                    self.outputs.push_back(Output::Above(Heard::Closed));
                }
                _ => {}
            }
        }

        fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
            self.outputs.pop_front()
        }

        fn poll_transmit(
            &mut self,
            _now: Instant,
            lane: ConnId,
            budget: usize,
            out: &mut Segments,
            _above: &mut dyn Supply<Infallible>,
        ) {
            if self.conn == Some(lane) {
                self.outbox.transfer(budget, out);
            }
        }
    }
}
