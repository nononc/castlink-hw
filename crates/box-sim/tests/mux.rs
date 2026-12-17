//! 一条有自身帧格式的链路叠在使用字节流的状态机之下：上层的代码无需任何改动即可正常收发。

mod support;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Census, End, Hostable, LinkProfile, Node, Sim};
use box_types::stream::{ConnId, Streams};
use box_types::{Machine, Stack, Strict};
use support::mux::Mux;
use support::{
    pattern, Client, ClientCommand, ClientEvent, Echo, EchoCommand, EchoEvent, Fanout, FanoutEvent,
    Sink, Source, PORT,
};

/// 复用链路自身使用的端口。上层的端口（[`PORT`]）只存在于复用链路之内。
const CARRIER: u16 = 9000;

type Via<M> = Stack<Strict<Mux>, Strict<M>>;

fn via<M: Machine<Down = Streams>>(mux: Mux, machine: M) -> Via<M> {
    Stack::new(Strict::named("复用", mux), Strict::named("上层", machine))
}

/// 上层发起连接时给出的地址。复用链路只使用其中的端口。
fn inside(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
}

/// 服务端在复用链路之内监听 [`PORT`]，客户端经复用链路连接。
fn pair<S, C>(sim: &mut Sim, server: S, client: C) -> (Node<Via<S>>, Node<Via<C>>)
where
    S: Machine<Down = Streams>,
    C: Machine<Down = Streams>,
    Via<S>: Hostable,
    Via<C>: Hostable,
{
    let server = sim.add_node("server", via(Mux::answer(CARRIER), server));
    let carrier = SocketAddr::new(sim.address(server.id()), CARRIER);
    let client = sim.add_node("client", via(Mux::dial(carrier), client));
    (server, client)
}

/// 链路把数据拆成小于复用链路帧头的块，并带有抖动。
fn rough() -> LinkProfile {
    LinkProfile {
        latency: Duration::from_millis(5),
        jitter: Duration::from_millis(3),
        max_chunk: 3,
        window: 4096,
    }
}

/// 只剩复用链路自身的监听与一条承载的连接。
fn only_the_carrier() -> Census {
    Census {
        listeners: 1,
        links: 1,
        ..Census::default()
    }
}

#[test]
fn an_exchange_through_the_mux_comes_back_intact() {
    for seed in 0..4 {
        let mut sim = Sim::new(seed);
        sim.set_default_profile(rough());
        let (server, client) = pair(
            &mut sim,
            Echo::new(PORT),
            Client::new(inside(PORT), pattern(6_000)),
        );

        sim.command(client, ClientCommand::Start);
        assert!(sim.run_until_quiet(Duration::from_secs(600)));

        assert_eq!(
            sim.take_events(client),
            [
                ClientEvent::Connected,
                ClientEvent::Completed { intact: true }
            ],
            "种子 {seed}"
        );
        assert_eq!(
            sim.take_events(server),
            [
                EchoEvent::Opened(ConnId(0)),
                EchoEvent::PeerClosed(ConnId(0))
            ]
        );
        assert_eq!(sim.machine(server).lower().inner().open_channels(), 0);
        assert_eq!(sim.machine(client).lower().inner().open_channels(), 0);
        assert_eq!(sim.census(), only_the_carrier());
    }
}

#[test]
fn several_streams_share_the_one_connection_underneath() {
    let mut sim = Sim::new(5);
    sim.set_default_profile(LinkProfile {
        max_chunk: 50,
        window: 600,
        ..rough()
    });
    let (server, client) = pair(
        &mut sim,
        Echo::new(PORT),
        Fanout::new(inside(PORT), 4, 9_000),
    );

    sim.command(client, ());
    sim.run_for(Duration::from_millis(100));
    assert_eq!(sim.machine(server).upper().inner().open_connections(), 4);
    assert_eq!(sim.census().links, 1);

    assert!(sim.run_until_quiet(Duration::from_secs(600)));

    let mut events = sim.take_events(client);
    assert_eq!(events.pop(), Some(FanoutEvent::AllCompleted));
    events.sort_by_key(|event| match event {
        FanoutEvent::Completed { flow, .. } => *flow,
        _ => usize::MAX,
    });
    assert_eq!(
        events,
        [0, 1, 2, 3].map(|flow| FanoutEvent::Completed { flow, intact: true })
    );
    assert_eq!(sim.machine(server).upper().inner().open_connections(), 0);
    assert_eq!(sim.census(), only_the_carrier());
}

#[test]
fn a_port_nobody_listens_on_inside_the_mux_is_refused() {
    let mut sim = Sim::new(1);
    let (server, client) = pair(
        &mut sim,
        Echo::new(PORT),
        Client::new(inside(PORT + 1), pattern(8)),
    );

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(sim.take_events(client), [ClientEvent::Refused]);
    assert!(sim.take_events(server).is_empty());
    assert_eq!(sim.census(), only_the_carrier());
}

#[test]
fn a_listener_closed_above_the_mux_refuses_later_streams() {
    let mut sim = Sim::new(1);
    let (server, client) = pair(
        &mut sim,
        Echo::new(PORT),
        Client::new(inside(PORT), pattern(8)),
    );
    sim.command(server, EchoCommand::StopListening);

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(sim.take_events(client), [ClientEvent::Refused]);
}

#[test]
fn a_mux_that_cannot_reach_its_peer_fails_the_streams_asked_of_it() {
    let mut sim = Sim::new(1);
    let nowhere = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 200)), CARRIER);
    let client = sim.add_node(
        "client",
        via(Mux::dial(nowhere), Client::new(inside(PORT), pattern(8))),
    );

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(client), [ClientEvent::Refused]);

    let late = sim.add_node(
        "late",
        via(Mux::dial(nowhere), Client::new(inside(PORT), pattern(8))),
    );
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    sim.command(late, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(late), [ClientEvent::Refused]);
    assert_eq!(sim.census(), Census::default());
}

#[test]
fn a_stream_closed_on_one_side_is_closed_on_the_other_after_its_data() {
    let mut sim = Sim::new(2);
    sim.set_default_profile(rough());
    let (server, client) = pair(
        &mut sim,
        Echo::new(PORT),
        Client::new(inside(PORT), pattern(3_000)).keeping_the_connection_open(),
    );
    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(600)));
    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );

    sim.command(server, EchoCommand::CloseAll);
    assert!(sim.run_until_quiet(Duration::from_secs(600)));

    assert_eq!(
        sim.take_events(client),
        [ClientEvent::PeerClosed { received: 3_000 }]
    );
    assert_eq!(sim.take_events(server), [EchoEvent::Opened(ConnId(0))]);
    assert_eq!(sim.census(), only_the_carrier());
}

#[test]
fn losing_the_connection_underneath_closes_every_stream_on_both_sides() {
    let mut sim = Sim::new(3);
    let (server, client) = pair(
        &mut sim,
        Echo::new(PORT),
        Client::new(inside(PORT), pattern(64)).keeping_the_connection_open(),
    );
    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    sim.take_events(client);
    sim.take_events(server);

    let carrier = sim.links()[0].id;
    sim.reset_link(carrier);

    assert_eq!(
        sim.take_events(client),
        [ClientEvent::PeerClosed { received: 64 }]
    );
    assert_eq!(sim.take_events(server), [EchoEvent::PeerClosed(ConnId(0))]);
    assert_eq!(sim.machine(server).upper().inner().open_connections(), 0);
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );
}

const WINDOW: usize = 10_000;

/// 数据经复用链路持续从服务端流向客户端。
fn flowing(seed: u64) -> (Sim, Node<Via<Source>>, Node<Via<Sink>>) {
    let mut sim = Sim::new(seed);
    sim.set_default_profile(LinkProfile {
        window: WINDOW,
        max_chunk: 1_000,
        ..LinkProfile::default()
    });
    let (server, client) = pair(&mut sim, Source::new(PORT), Sink::new(inside(PORT)));
    sim.command(client, ());
    sim.run_for(Duration::from_millis(50));
    assert!(sim.machine(client).upper().inner().received() > 0);
    (sim, server, client)
}

#[test]
fn a_stall_underneath_stops_the_sender_above_the_mux() {
    let (mut sim, server, client) = flowing(6);
    let carrier = sim.links()[0].id;

    sim.stall(carrier, End::Initiator);
    sim.run_for(Duration::from_secs(1));

    let handed_out = sim.machine(server).upper().inner().handed_out();
    let received = sim.machine(client).upper().inner().received();
    assert!(handed_out - received <= WINDOW);
    assert!(sim.bytes_in_flight(carrier, End::Initiator) <= WINDOW);

    sim.run_for(Duration::from_secs(10));
    assert_eq!(sim.machine(server).upper().inner().handed_out(), handed_out);

    sim.resume(carrier, End::Initiator);
    sim.run_for(Duration::from_millis(50));
    assert!(sim.machine(client).upper().inner().received() > received + WINDOW / 2);
    assert!(sim.machine(client).upper().inner().in_order());
}

#[test]
fn the_same_seed_gives_the_same_run_through_the_mux() {
    let run = |seed: u64| {
        let mut sim = Sim::new(seed);
        sim.set_default_profile(rough());
        let (_server, client) = pair(
            &mut sim,
            Echo::new(PORT),
            Fanout::new(inside(PORT), 3, 2_000),
        );
        sim.command(client, ());
        assert!(sim.run_until_quiet(Duration::from_secs(600)));
        sim.trace().digest()
    };

    assert_eq!(run(21), run(21));
    assert_ne!(run(21), run(22));
}
