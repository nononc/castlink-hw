//! 在状态机之下垫入不做任何处理的一层，仿真中的经过必须与不垫入时完全相同。

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Census, Sim};
use support::{
    exchange, pad, pattern, teardown, Client, ClientCommand, ClientEvent, Echo, Worker,
    WorkerCommand, WorkerEvent, DIGEST_FOR_SEED_42, PORT,
};

#[test]
fn a_padded_exchange_runs_exactly_like_a_plain_one() {
    for seed in 0..16 {
        let plain = exchange(seed, |echo| echo, |client| client);
        let padded = exchange(seed, pad, pad);

        assert_eq!(padded, plain, "种子 {seed}");
    }
}

#[test]
fn padding_only_one_side_or_padding_twice_changes_nothing_either() {
    let plain = exchange(7, |echo| echo, |client| client);

    assert_eq!(exchange(7, pad, |client| client), plain);
    assert_eq!(exchange(7, |echo| echo, pad), plain);
    assert_eq!(
        exchange(7, |echo| pad(pad(echo)), |client| pad(pad(client))),
        plain
    );
}

#[test]
fn a_padded_run_gives_the_published_digest() {
    assert_eq!(exchange(42, pad, pad).digest(), DIGEST_FOR_SEED_42);
}

#[test]
fn a_padded_teardown_runs_exactly_like_a_plain_one() {
    for seed in 0..16 {
        let plain = teardown(seed, |echo| echo, |client| client);
        let padded = teardown(seed, pad, pad);

        assert_eq!(padded, plain, "种子 {seed}");
    }
}

#[test]
fn the_machine_under_test_stays_reachable_through_the_stack() {
    let mut sim = Sim::new(1);
    let server = sim.add_node("server", pad(Echo::new(PORT)));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node(
        "client",
        pad(Client::new(address, pattern(64)).keeping_the_connection_open()),
    );

    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(sim.machine(server).upper().inner().open_connections(), 1);
    assert_eq!(sim.machine(client).upper().inner().received().len(), 64);
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            links: 1,
            ..Census::default()
        }
    );
}

#[test]
fn a_job_issued_above_the_padding_finds_its_way_back() {
    let run = |padded: bool| {
        let mut sim = Sim::new(3);
        sim.set_job_delay(Duration::from_millis(4), Duration::from_millis(9));
        let events = if padded {
            let worker = sim.add_node("worker", pad(Worker::default()));
            sim.command(worker, WorkerCommand::Sum(vec![1, 2, 3]));
            sim.command(worker, WorkerCommand::Sum(vec![40, 2]));
            assert!(sim.run_until_quiet(Duration::from_secs(1)));
            sim.take_events(worker)
        } else {
            let worker = sim.add_node("worker", Worker::default());
            sim.command(worker, WorkerCommand::Sum(vec![1, 2, 3]));
            sim.command(worker, WorkerCommand::Sum(vec![40, 2]));
            assert!(sim.run_until_quiet(Duration::from_secs(1)));
            sim.take_events(worker)
        };
        (events, sim.trace().clone())
    };

    let (plain_events, plain_trace) = run(false);
    let (padded_events, padded_trace) = run(true);

    assert!(plain_events.contains(&WorkerEvent::Summed { id: 0, total: 6 }));
    assert!(plain_events.contains(&WorkerEvent::Summed { id: 1, total: 42 }));
    assert_eq!(padded_events, plain_events);
    assert_eq!(padded_trace, plain_trace);
}
