mod support;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Census, LinkProfile, Node, NodeId, Sim, Step};
use box_types::stream::ConnId;
use box_types::Instant;
use support::{
    at, pattern, Client, ClientCommand, ClientEvent, Echo, EchoCommand, EchoEvent, Mute, MuteEvent,
    Sink, Source, PORT,
};

fn slow_link() -> LinkProfile {
    LinkProfile {
        latency: Duration::from_millis(50),
        ..LinkProfile::default()
    }
}

fn echo_server(sim: &mut Sim) -> (Node<Echo>, SocketAddr) {
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    (server, address)
}

#[test]
fn the_acceptor_is_told_the_address_of_the_node_that_connected() {
    let mut sim = Sim::new(1);
    let (server, address) = echo_server(&mut sim);
    let clients =
        ["first", "second"].map(|name| sim.add_node(name, Client::new(address, pattern(1))));

    for client in clients {
        sim.command(client, ClientCommand::Start);
        assert!(sim.run_until_quiet(Duration::from_secs(1)));
    }

    let origins = clients.map(|client| SocketAddr::new(sim.address(client.id()), 0));
    assert_eq!(sim.machine(server).origins(), origins);
    assert_ne!(origins[0], origins[1]);
}

fn when(sim: &Sim, node: NodeId, matches: impl Fn(&Step) -> bool) -> Vec<Instant> {
    sim.trace()
        .of(node)
        .filter(|entry| matches(&entry.step))
        .map(|entry| entry.at)
        .collect()
}

/// 客户端发出的 10000 字节已全部由服务端送回、正在返回途中的时刻。
const ECHO_IN_FLIGHT: u64 = 155;

/// 以 50 毫秒的单向时延运行到 [`ECHO_IN_FLIGHT`]。
fn run_until_echo_is_in_flight(sim: &mut Sim) -> (Node<Echo>, Node<Client>) {
    sim.set_default_profile(slow_link());
    let (server, address) = echo_server(sim);
    let client = sim.add_node(
        "client",
        Client::new(address, pattern(10_000)).keeping_the_connection_open(),
    );
    sim.command(client, ClientCommand::Start);
    sim.run_until(at(ECHO_IN_FLIGHT));
    assert_eq!(sim.census().bytes_in_flight, 10_000);
    (server, client)
}

#[test]
fn data_comes_back_intact_and_everything_is_released() {
    let mut sim = Sim::new(1);
    let (server, address) = echo_server(&mut sim);
    let client = sim.add_node("client", Client::new(address, pattern(200_000)));

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(
        sim.take_events(server),
        [
            EchoEvent::Opened(ConnId(0)),
            EchoEvent::PeerClosed(ConnId(0))
        ]
    );
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );
}

#[test]
fn each_hop_of_setup_and_delivery_takes_one_latency() {
    let mut sim = Sim::new(1);
    sim.set_default_profile(LinkProfile {
        latency: Duration::from_millis(10),
        ..LinkProfile::default()
    });
    let (server, address) = echo_server(&mut sim);
    let client = sim.add_node("client", Client::new(address, pattern(1)));

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    let accepted = when(&sim, server.id(), |step| {
        matches!(step, Step::Accepted { .. })
    });
    let connected = when(&sim, client.id(), |step| {
        matches!(step, Step::Connected { .. })
    });
    let request_arrived = when(&sim, server.id(), |step| {
        matches!(step, Step::Received { .. })
    });
    let reply_arrived = when(&sim, client.id(), |step| {
        matches!(step, Step::Received { .. })
    });
    let closed = when(&sim, server.id(), |step| {
        matches!(step, Step::Closed { .. })
    });
    assert_eq!(accepted, [at(10)]);
    assert_eq!(connected, [at(20)]);
    assert_eq!(request_arrived, [at(30)]);
    assert_eq!(reply_arrived, [at(40)]);
    assert_eq!(closed, [at(50)]);
    assert_eq!(sim.now(), at(50));
}

#[test]
fn connecting_where_nobody_listens_is_refused() {
    let mut sim = Sim::new(1);
    let (_server, address) = echo_server(&mut sim);
    let wrong_port = SocketAddr::new(address.ip(), PORT + 1);
    let nowhere = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 200)), PORT);
    let first = sim.add_node("first", Client::new(wrong_port, pattern(8)));
    let second = sim.add_node("second", Client::new(nowhere, pattern(8)));

    sim.command(first, ClientCommand::Start);
    sim.command(second, ClientCommand::Start);
    assert_eq!(sim.census().pending_connects, 2);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(sim.take_events(first), [ClientEvent::Refused]);
    assert_eq!(sim.take_events(second), [ClientEvent::Refused]);
    assert_eq!(sim.now(), at(2));
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );
}

#[test]
fn a_graceful_close_arrives_after_everything_sent_before_it() {
    let mut sim = Sim::new(1);
    let (server, client) = run_until_echo_is_in_flight(&mut sim);

    sim.command(server, EchoCommand::CloseAll);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true },
            ClientEvent::PeerClosed { received: 10_000 }
        ]
    );
    assert_eq!(sim.now(), at(ECHO_IN_FLIGHT + 50));
    assert_eq!(sim.census().links, 0);
}

#[test]
fn a_reset_drops_data_in_flight_and_tells_both_ends_at_once() {
    let mut sim = Sim::new(1);
    let (server, client) = run_until_echo_is_in_flight(&mut sim);
    let link = sim.links()[0].id;

    sim.reset_link(link);

    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::PeerClosed { received: 0 }
        ]
    );
    assert_eq!(
        sim.take_events(server),
        [
            EchoEvent::Opened(ConnId(0)),
            EchoEvent::PeerClosed(ConnId(0))
        ]
    );
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );

    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert!(sim.machine(client).received().is_empty());
    assert!(sim.take_events(client).is_empty());
}

#[test]
fn data_arriving_at_an_end_that_closed_is_discarded() {
    let mut sim = Sim::new(1);
    let (server, client) = run_until_echo_is_in_flight(&mut sim);

    sim.command(client, ClientCommand::Close);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(sim.take_events(client), [ClientEvent::Connected]);
    assert!(sim.machine(client).received().is_empty());
    assert_eq!(
        sim.take_events(server),
        [
            EchoEvent::Opened(ConnId(0)),
            EchoEvent::PeerClosed(ConnId(0))
        ]
    );
    assert_eq!(sim.census().links, 0);
    assert_eq!(sim.census().bytes_in_flight, 0);
}

#[test]
fn both_ends_closing_before_hearing_from_each_other_releases_the_link() {
    let mut sim = Sim::new(1);
    let (server, client) = run_until_echo_is_in_flight(&mut sim);

    sim.command(client, ClientCommand::Close);
    sim.command(server, EchoCommand::CloseAll);

    assert_eq!(sim.census().links, 0);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(client), [ClientEvent::Connected]);
    assert_eq!(sim.take_events(server), [EchoEvent::Opened(ConnId(0))]);
}

#[test]
fn a_connection_closed_on_accept_is_seen_as_connected_then_closed() {
    let mut sim = Sim::new(1);
    let server = sim.add_node("server", Mute::new(PORT).closing_at_once());
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node("client", Client::new(address, pattern(8)));

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::PeerClosed { received: 0 }
        ]
    );
    assert!(sim.take_events(server).is_empty());
    assert_eq!(sim.census().links, 0);
}

#[test]
fn a_closed_listener_refuses_new_connections_and_keeps_existing_ones() {
    let mut sim = Sim::new(1);
    let (server, address) = echo_server(&mut sim);
    let early = sim.add_node(
        "early",
        Client::new(address, pattern(64)).keeping_the_connection_open(),
    );
    sim.command(early, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    sim.command(server, EchoCommand::StopListening);
    let late = sim.add_node("late", Client::new(address, pattern(64)));
    sim.command(late, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(sim.take_events(late), [ClientEvent::Refused]);
    assert_eq!(
        sim.take_events(early),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(sim.machine(server).open_connections(), 1);
    assert_eq!(
        sim.census(),
        Census {
            links: 1,
            ..Census::default()
        }
    );
}

#[test]
fn a_peer_that_never_answers_is_given_up_on_at_the_deadline() {
    let mut sim = Sim::new(1);
    let server = sim.add_node("server", Mute::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node(
        "client",
        Client::new(address, pattern(8)).with_timeout(Duration::from_secs(2)),
    );

    sim.command(client, ClientCommand::Start);
    sim.run_until(at(1_999));
    assert_eq!(sim.take_events(client), [ClientEvent::Connected]);
    assert_eq!(sim.census().armed_wakes, 1);

    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(client), [ClientEvent::TimedOut]);
    assert_eq!(sim.take_events(server), [MuteEvent::PeerClosed]);
    assert_eq!(
        when(&sim, client.id(), |step| matches!(step, Step::Tick)),
        [at(2_000)]
    );
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );
}

#[test]
fn changing_a_link_mid_stream_keeps_the_bytes_in_order() {
    let mut sim = Sim::new(9);
    let source = sim.add_node("source", Source::new(PORT));
    let address = SocketAddr::new(sim.address(source.id()), PORT);
    let sink = sim.add_node("sink", Sink::new(address));
    sim.command(sink, ());
    sim.run_for(Duration::from_millis(20));
    let before = sim.machine(sink).received();
    assert!(before > 0);

    let link = sim.links()[0].id;
    sim.set_link_profile(
        link,
        LinkProfile {
            latency: Duration::from_millis(20),
            jitter: Duration::from_millis(5),
            max_chunk: 7,
            window: 2_000,
        },
    );
    sim.run_for(Duration::from_millis(200));

    assert!(sim.machine(sink).received() > before);
    assert!(sim.machine(sink).in_order());
    assert!(!sim.machine(sink).closed());
}
