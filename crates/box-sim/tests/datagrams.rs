//! 数据报：送达、无人接收、解除绑定、多播，以及途中的丢失、重复、乱序与改坏。

mod support;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Census, DatagramProfile, Node, Rng, Sim, Step};
use box_types::datagram::{Datagrams, Notice, Request, MAX_PAYLOAD};
use box_types::{Beside, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;
use support::{at, pattern, Client, ClientCommand, ClientEvent, Echo, PORT};

const HERE: u16 = 5000;
const THERE: u16 = 6000;

enum Order {
    Send {
        to: SocketAddr,
        payload: Vec<u8>,
    },
    /// 从一个没有绑定的端口发出。
    SendFromElsewhere {
        to: SocketAddr,
    },
    Bind(u16),
    Unbind(u16),
    /// 在一个端口上加入多播组。
    Join(u16, IpAddr),
}

#[derive(Debug, PartialEq, Eq)]
struct Got {
    from: SocketAddr,
    payload: Vec<u8>,
}

/// 绑定一个端口，按命令发出数据报，把收到的逐个上报。
struct Station {
    outputs: VecDeque<OutputOf<Station>>,
    port: u16,
}

impl Station {
    fn new(port: u16) -> Self {
        Station {
            outputs: VecDeque::from([Output::Below(Request::Bind { port })]),
            port,
        }
    }
}

impl Machine for Station {
    type Down = Datagrams;
    type Up = Control<Order, Got>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Above(Order::Send { to, payload }) => Output::Below(Request::Send {
                port: self.port,
                to,
                payload: Bytes::from(payload),
            }),
            Input::Above(Order::SendFromElsewhere { to }) => Output::Below(Request::Send {
                port: self.port + 1,
                to,
                payload: Bytes::new(),
            }),
            Input::Above(Order::Bind(port)) => Output::Below(Request::Bind { port }),
            Input::Above(Order::Unbind(port)) => Output::Below(Request::Unbind { port }),
            Input::Above(Order::Join(port, group)) => Output::Below(Request::Join { port, group }),
            Input::Below(Notice::Received { from, payload, .. }) => Output::Above(Got {
                from,
                payload: payload.to_vec(),
            }),
            Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

struct Pair {
    sim: Sim,
    sender: Node<Station>,
    receiver: Node<Station>,
    /// 接收一方接收数据报的地址。
    to: SocketAddr,
    /// 发送一方发送数据报所用的地址。
    from: SocketAddr,
}

fn pair(profile: DatagramProfile) -> Pair {
    let mut sim = Sim::new(17);
    sim.set_datagram_profile(profile);
    let sender = sim.add_node("sender", Station::new(HERE));
    let receiver = sim.add_node("receiver", Station::new(THERE));
    let to = SocketAddr::new(sim.address(receiver.id()), THERE);
    let from = SocketAddr::new(sim.address(sender.id()), HERE);
    Pair {
        sim,
        sender,
        receiver,
        to,
        from,
    }
}

/// 第 `index` 个数据报的载荷：开头是编号，其后是随编号变化的填充。
fn numbered(index: u16) -> Vec<u8> {
    let mut payload = index.to_be_bytes().to_vec();
    payload.extend((0..40).map(|offset| (index as u8).wrapping_add(offset)));
    payload
}

/// 依次发出 `count` 个编号的数据报，每两个之间间隔 100 微秒，返回接收一方依次收到的载荷。
fn deliver(profile: DatagramProfile, count: u16) -> Vec<Vec<u8>> {
    let mut pair = pair(profile);
    for index in 0..count {
        let payload = numbered(index);
        pair.sim.command(
            pair.sender,
            Order::Send {
                to: pair.to,
                payload,
            },
        );
        pair.sim.run_for(Duration::from_micros(100));
    }
    assert!(pair.sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(pair.sim.census().datagrams_in_flight, 0);
    pair.sim
        .take_events(pair.receiver)
        .into_iter()
        .map(|got| got.payload)
        .collect()
}

fn sent(count: u16) -> Vec<Vec<u8>> {
    (0..count).map(numbered).collect()
}

fn with(change: impl FnOnce(&mut DatagramProfile)) -> DatagramProfile {
    let mut profile = DatagramProfile::default();
    change(&mut profile);
    profile
}

#[test]
fn a_datagram_reaches_the_port_it_was_sent_to_and_carries_the_senders_address() {
    let mut pair = pair(DatagramProfile::default());
    let payload = b"hello".to_vec();

    pair.sim.command(
        pair.sender,
        Order::Send {
            to: pair.to,
            payload,
        },
    );
    assert_eq!(pair.sim.census().datagrams_in_flight, 1);
    pair.sim.run_until(at(0));
    assert!(pair.sim.take_events(pair.receiver).is_empty());
    pair.sim.run_until(at(1));

    assert_eq!(
        pair.sim.take_events(pair.receiver),
        [Got {
            from: pair.from,
            payload: b"hello".to_vec(),
        }]
    );
    assert_eq!(
        pair.sim.census(),
        Census {
            bound: 2,
            ..Census::default()
        }
    );
}

#[test]
fn datagrams_arrive_whole_and_in_the_order_sent_when_nothing_interferes() {
    assert_eq!(deliver(DatagramProfile::default(), 50), sent(50));
}

#[test]
fn an_empty_datagram_is_delivered_as_an_empty_datagram() {
    let mut pair = pair(with(|profile| profile.garble = 1000));

    pair.sim.command(
        pair.sender,
        Order::Send {
            to: pair.to,
            payload: Vec::new(),
        },
    );
    pair.sim.run_for(Duration::from_millis(5));

    assert_eq!(
        pair.sim.take_events(pair.receiver),
        [Got {
            from: pair.from,
            payload: Vec::new(),
        }]
    );
}

#[test]
fn a_datagram_for_a_port_nobody_bound_or_a_host_that_is_not_there_disappears() {
    let mut pair = pair(DatagramProfile::default());
    let wrong_port = SocketAddr::new(pair.to.ip(), THERE + 1);
    let nobody = SocketAddr::new(Sim::nth_address(9), THERE);

    for to in [wrong_port, nobody] {
        let payload = b"lost".to_vec();
        pair.sim.command(pair.sender, Order::Send { to, payload });
    }
    assert!(pair.sim.run_until_quiet(Duration::from_secs(1)));

    assert!(pair.sim.take_events(pair.receiver).is_empty());
    assert_eq!(pair.sim.census().datagrams_in_flight, 0);
    let unclaimed: Vec<_> = pair
        .sim
        .trace()
        .of(pair.receiver.id())
        .filter(|entry| matches!(entry.step, Step::DatagramUnclaimed { .. }))
        .collect();
    assert_eq!(unclaimed.len(), 1);
}

#[test]
fn after_unbinding_a_port_nothing_more_is_delivered_to_it_not_even_what_was_on_its_way() {
    let mut pair = pair(DatagramProfile::default());
    let payload = b"late".to_vec();

    pair.sim.command(
        pair.sender,
        Order::Send {
            to: pair.to,
            payload,
        },
    );
    pair.sim.command(pair.receiver, Order::Unbind(THERE));
    assert!(pair.sim.run_until_quiet(Duration::from_secs(1)));

    assert!(pair.sim.take_events(pair.receiver).is_empty());
    assert_eq!(pair.sim.census().bound, 1);
}

#[test]
fn a_second_port_bound_later_receives_as_well() {
    let mut pair = pair(DatagramProfile::default());
    let second = SocketAddr::new(pair.to.ip(), THERE + 7);

    pair.sim.command(pair.receiver, Order::Bind(THERE + 7));
    let payload = b"second".to_vec();
    pair.sim.command(
        pair.sender,
        Order::Send {
            to: second,
            payload,
        },
    );
    pair.sim.run_for(Duration::from_millis(5));

    assert_eq!(pair.sim.take_events(pair.receiver).len(), 1);
    assert_eq!(pair.sim.census().bound, 3);
}

#[test]
fn certain_loss_delivers_nothing_and_partial_loss_about_the_share_asked_for() {
    assert!(deliver(with(|profile| profile.loss = 1000), 50).is_empty());

    let arrived = deliver(with(|profile| profile.loss = 300), 1000);
    assert!((600..800).contains(&arrived.len()), "{}", arrived.len());
    // 丢失的只是其中一部分：到达的仍为原样，先后不变。
    let mut expected = sent(1000);
    expected.retain(|payload| arrived.contains(payload));
    assert_eq!(arrived, expected);
}

#[test]
fn certain_duplication_delivers_every_datagram_twice() {
    let arrived = deliver(with(|profile| profile.duplicate = 1000), 20);

    let doubled: Vec<Vec<u8>> = sent(20)
        .into_iter()
        .flat_map(|payload| [payload.clone(), payload])
        .collect();
    assert_eq!(arrived, doubled);
}

#[test]
fn jitter_lets_datagrams_overtake_one_another_without_losing_any() {
    let arrived = deliver(
        with(|profile| profile.jitter = Duration::from_millis(5)),
        200,
    );

    assert_ne!(arrived, sent(200));
    let mut sorted = arrived;
    sorted.sort();
    assert_eq!(sorted, sent(200));
}

#[test]
fn certain_garbling_changes_exactly_one_byte_of_every_datagram() {
    let arrived = deliver(with(|profile| profile.garble = 1000), 100);

    assert_eq!(arrived.len(), 100);
    for (arrived, sent) in arrived.iter().zip(sent(100)) {
        assert_eq!(arrived.len(), sent.len());
        let wrong = arrived.iter().zip(&sent).filter(|(a, b)| a != b).count();
        assert_eq!(wrong, 1);
    }
}

#[test]
fn the_faults_that_happened_are_in_the_trace_and_follow_the_seed() {
    let faulty = with(|profile| {
        profile.loss = 200;
        profile.duplicate = 200;
        profile.garble = 200;
        profile.jitter = Duration::from_millis(2);
    });
    let run = |seed| {
        let mut sim = Sim::new(seed);
        sim.set_datagram_profile(faulty);
        let sender = sim.add_node("sender", Station::new(HERE));
        let receiver = sim.add_node("receiver", Station::new(THERE));
        let to = SocketAddr::new(sim.address(receiver.id()), THERE);
        for index in 0..200 {
            let payload = numbered(index);
            sim.command(sender, Order::Send { to, payload });
        }
        assert!(sim.run_until_quiet(Duration::from_secs(1)));
        let count = |wanted: fn(&Step) -> bool| {
            sim.trace()
                .entries()
                .filter(|entry| wanted(&entry.step))
                .count()
        };
        let lost = count(|step| matches!(step, Step::DatagramLost { .. }));
        let duplicated = count(|step| matches!(step, Step::DatagramDuplicated { .. }));
        let garbled = count(|step| matches!(step, Step::DatagramGarbled { .. }));
        let received = sim.take_events(receiver).len();
        assert_eq!(received, 200 - lost + duplicated);
        assert!(lost > 10 && duplicated > 10 && garbled > 10);
        sim.trace().digest()
    };

    assert_eq!(run(1), run(1));
    assert_ne!(run(1), run(2));
}

#[test]
fn sampled_datagram_profiles_stay_within_their_ranges_and_reach_both_ends_of_them() {
    let mut rng = Rng::new(4);
    let profiles: Vec<DatagramProfile> = (0..5_000)
        .map(|_| DatagramProfile::sample(&mut rng))
        .collect();

    for profile in &profiles {
        assert!(profile.latency >= Duration::from_micros(100));
        assert!(profile.latency <= Duration::from_millis(50));
        assert!(profile.jitter <= profile.latency);
        assert!(profile.loss <= 50 && profile.duplicate <= 20 && profile.garble <= 10);
    }
    let any = |wanted: fn(&DatagramProfile) -> bool| profiles.iter().any(wanted);
    assert!(any(|profile| profile.loss == 0) && any(|profile| profile.loss == 50));
    assert!(any(|profile| profile.duplicate == 0) && any(|profile| profile.duplicate == 20));
    assert!(any(|profile| profile.garble == 0) && any(|profile| profile.garble == 10));
}

#[test]
fn a_simulation_draws_its_datagram_profile_from_the_seed_when_asked() {
    let drawn = |seed| {
        let mut sim = Sim::new(seed);
        sim.sample_datagram_profile();
        sim.datagram_profile()
    };

    assert_eq!(Sim::new(8).datagram_profile(), DatagramProfile::default());
    assert_eq!(drawn(8), drawn(8));
    assert_ne!(drawn(8), drawn(9));
}

#[test]
fn a_machine_can_use_streams_and_datagrams_side_by_side() {
    let mut sim = Sim::new(3);
    let far = sim.add_node("far", Beside::new(Echo::new(PORT), Station::new(THERE)));
    let far_address = sim.address(far.id());
    let near = sim.add_node(
        "near",
        Beside::new(
            Client::new(SocketAddr::new(far_address, PORT), pattern(3_000)),
            Station::new(HERE),
        ),
    );

    sim.command(near, Either::Left(ClientCommand::Start));
    sim.command(
        near,
        Either::Right(Order::Send {
            to: SocketAddr::new(far_address, THERE),
            payload: b"beside".to_vec(),
        }),
    );
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(
        sim.take_events(near),
        [
            Either::Left(ClientEvent::Connected),
            Either::Left(ClientEvent::Completed { intact: true }),
        ]
    );
    let got: Vec<Got> = sim
        .take_events(far)
        .into_iter()
        .filter_map(|event| match event {
            Either::Right(got) => Some(got),
            Either::Left(_) => None,
        })
        .collect();
    assert_eq!(
        got,
        [Got {
            from: SocketAddr::new(sim.address(near.id()), HERE),
            payload: b"beside".to_vec(),
        }]
    );
}

#[test]
#[should_panic(expected = "节点「sender」从未绑定的端口 5001 发出数据报")]
fn sending_from_a_port_that_was_not_bound_is_reported() {
    let mut pair = pair(DatagramProfile::default());
    pair.sim
        .command(pair.sender, Order::SendFromElsewhere { to: pair.to });
}

#[test]
#[should_panic(expected = "节点「sender」重复绑定端口 5000")]
fn binding_a_port_twice_is_reported() {
    let mut pair = pair(DatagramProfile::default());
    pair.sim.command(pair.sender, Order::Bind(HERE));
}

#[test]
#[should_panic(expected = "节点「sender」解除未绑定的端口 5009")]
fn unbinding_a_port_that_was_not_bound_is_reported() {
    let mut pair = pair(DatagramProfile::default());
    pair.sim.command(pair.sender, Order::Unbind(HERE + 9));
}

#[test]
#[should_panic(expected = "节点「sender」发出的数据报有 65508 字节，超出上限 65507")]
fn a_datagram_larger_than_the_limit_is_reported() {
    let mut pair = pair(DatagramProfile::default());
    let payload = vec![0; MAX_PAYLOAD + 1];
    pair.sim.command(
        pair.sender,
        Order::Send {
            to: pair.to,
            payload,
        },
    );
}

#[test]
#[should_panic(expected = "可能性以千分之几计，不超过 1000")]
fn a_fault_share_above_one_thousand_per_mille_is_refused() {
    Sim::new(1).set_datagram_profile(with(|profile| profile.duplicate = 1001));
}

const GROUP: IpAddr = IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251));
const OTHER_GROUP: IpAddr = IpAddr::V4(Ipv4Addr::new(224, 0, 0, 252));

/// 四个节点：前三个绑定同一个端口，其中前两个加入多播组；第四个在另一个端口上加入同一个组。
fn stations() -> (Sim, [Node<Station>; 4]) {
    let mut sim = Sim::new(21);
    let nodes = [HERE, HERE, HERE, THERE].map(|port| sim.add_node("station", Station::new(port)));
    for (node, port) in [(nodes[0], HERE), (nodes[1], HERE), (nodes[3], THERE)] {
        sim.command(node, Order::Join(port, GROUP));
    }
    (sim, nodes)
}

/// 各个节点至此收到的载荷。
fn heard(sim: &mut Sim, nodes: [Node<Station>; 4]) -> [Vec<Vec<u8>>; 4] {
    nodes.map(|node| {
        let got = sim.take_events(node).into_iter();
        got.map(|got| got.payload).collect()
    })
}

#[test]
fn a_datagram_to_a_group_reaches_every_port_that_joined_it_the_sender_s_included() {
    let (mut sim, nodes) = stations();
    let payload = b"to the group".to_vec();
    let to = SocketAddr::new(GROUP, HERE);
    let from = SocketAddr::new(sim.address(nodes[0].id()), HERE);

    sim.command(
        nodes[0],
        Order::Send {
            to,
            payload: payload.clone(),
        },
    );
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    // 来源是发出一方自身的地址。没有加入该组的、在另一个端口上加入的均不会收到。
    let got = || Got {
        from,
        payload: payload.clone(),
    };
    assert_eq!(sim.take_events(nodes[0]), [got()]);
    assert_eq!(sim.take_events(nodes[1]), [got()]);
    assert!(sim.take_events(nodes[2]).is_empty());
    assert!(sim.take_events(nodes[3]).is_empty());
    assert_eq!(sim.census().datagrams_in_flight, 0);
    let joined = sim.trace().of(nodes[1].id()).filter(|entry| {
        entry.step
            == Step::Joined {
                port: HERE,
                group: GROUP,
            }
    });
    assert_eq!(joined.count(), 1);
}

#[test]
fn a_datagram_to_another_group_or_another_port_of_the_group_reaches_only_its_members() {
    let (mut sim, nodes) = stations();

    // 该组的另一个端口：只有在该端口上加入的第四个节点收到。
    let payload = b"other port".to_vec();
    let to = SocketAddr::new(GROUP, THERE);
    sim.command(nodes[0], Order::Send { to, payload });
    // 没有任何节点加入的组：没有接收方。
    let payload = b"nobody".to_vec();
    let to = SocketAddr::new(OTHER_GROUP, HERE);
    sim.command(nodes[0], Order::Send { to, payload });
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    let [first, second, third, fourth] = heard(&mut sim, nodes);
    assert!(first.is_empty() && second.is_empty() && third.is_empty());
    assert_eq!(fourth, [b"other port".to_vec()]);
}

#[test]
fn a_port_that_is_unbound_leaves_its_groups_and_one_bound_again_has_to_join_again() {
    let (mut sim, nodes) = stations();
    let to = SocketAddr::new(GROUP, HERE);
    let send = |sim: &mut Sim, payload: &[u8]| {
        let payload = payload.to_vec();
        sim.command(nodes[0], Order::Send { to, payload });
        assert!(sim.run_until_quiet(Duration::from_secs(1)));
    };

    sim.command(nodes[1], Order::Unbind(HERE));
    sim.command(nodes[1], Order::Bind(HERE));
    send(&mut sim, b"first");
    let [_, second, _, _] = heard(&mut sim, nodes);
    assert!(second.is_empty());

    sim.command(nodes[1], Order::Join(HERE, GROUP));
    send(&mut sim, b"second");
    let [_, second, _, _] = heard(&mut sim, nodes);
    assert_eq!(second, [b"second".to_vec()]);
}

#[test]
fn each_copy_of_a_datagram_to_a_group_takes_its_own_time_on_the_way() {
    let (mut sim, nodes) = stations();
    sim.set_datagram_profile(with(|profile| {
        profile.latency = Duration::from_millis(1);
        profile.jitter = Duration::from_millis(50);
    }));
    let to = SocketAddr::new(GROUP, HERE);

    for index in 0..20 {
        let payload = numbered(index);
        sim.command(nodes[0], Order::Send { to, payload });
    }
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    // 两个成员各收到全部二十份，先后各不相同。
    let [first, second, _, _] = heard(&mut sim, nodes);
    let sorted = |mut payloads: Vec<Vec<u8>>| {
        payloads.sort();
        payloads
    };
    assert_ne!(first, second);
    assert_eq!(sorted(first), sent(20));
    assert_eq!(sorted(second), sent(20));
}

#[test]
#[should_panic(expected = "在未绑定的端口 6000 上加入多播组")]
fn joining_a_group_on_a_port_that_is_not_bound_is_reported() {
    let mut sim = Sim::new(1);
    let station = sim.add_node("station", Station::new(HERE));
    sim.command(station, Order::Join(THERE, GROUP));
}

#[test]
#[should_panic(expected = "不是多播组")]
fn joining_an_address_that_is_not_a_group_is_reported() {
    let mut sim = Sim::new(1);
    let station = sim.add_node("station", Station::new(HERE));
    sim.command(
        station,
        Order::Join(HERE, IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9))),
    );
}
