mod support;

use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, DatagramProfile, LinkProfile, Rng, Sim, Step};
use support::{at, pattern, Client, ClientCommand, ClientEvent, Echo, Worker, WorkerCommand, PORT};

const KIB: usize = 1024;

#[test]
fn sampled_profiles_stay_within_their_ranges_and_reach_both_ends_of_them() {
    let mut rng = Rng::new(11);
    let profiles: Vec<LinkProfile> = (0..20_000).map(|_| LinkProfile::sample(&mut rng)).collect();

    for profile in &profiles {
        assert!(profile.latency >= Duration::from_micros(100));
        assert!(profile.latency <= Duration::from_millis(50));
        assert!(profile.jitter <= profile.latency);
        assert!((1..=4096).contains(&profile.max_chunk));
        assert!((2 * KIB..=256 * KIB).contains(&profile.window));
        assert!(profile.window >= profile.max_chunk);
    }
    let any = |wanted: fn(&LinkProfile) -> bool| profiles.iter().any(wanted);
    assert!(any(|profile| profile.latency < Duration::from_millis(1)));
    assert!(any(|profile| profile.latency > Duration::from_millis(40)));
    assert!(any(|profile| profile.jitter < Duration::from_micros(50)));
    assert!(any(|profile| profile.max_chunk == 1));
    assert!(any(|profile| profile.max_chunk > 4_000));
    assert!(any(|profile| profile.window < 4 * KIB));
    assert!(any(|profile| profile.window > 250 * KIB));
}

#[test]
fn no_sampled_profile_is_worse_in_any_respect_than_the_harshest_one() {
    let worst = LinkProfile::HARSHEST;
    assert_eq!(
        (worst.latency, worst.jitter, worst.max_chunk, worst.window),
        (
            Duration::from_millis(50),
            Duration::from_millis(50),
            1,
            2 * KIB
        )
    );

    let mut rng = Rng::new(12);
    for _ in 0..20_000 {
        let profile = LinkProfile::sample(&mut rng);

        assert!(profile.latency <= worst.latency, "{profile:?}");
        assert!(profile.jitter <= worst.jitter, "{profile:?}");
        assert!(profile.max_chunk >= worst.max_chunk, "{profile:?}");
        assert!(profile.window >= worst.window, "{profile:?}");
    }
}

/// 两个客户端各连接一次回显服务端，返回两条链路各自抽取的传输特性。
fn drawn(seed: u64) -> Vec<LinkProfile> {
    let mut sim = Sim::new(seed);
    sim.sample_profiles();
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    for name in ["first", "second"] {
        let client = sim.add_node(
            name,
            Client::new(address, pattern(64)).keeping_the_connection_open(),
        );
        sim.command(client, ClientCommand::Start);
    }
    sim.run_for(Duration::from_secs(1));
    let links = sim.links();
    assert_eq!(links.len(), 2);
    links.iter().map(|link| sim.link_profile(link.id)).collect()
}

#[test]
fn with_sampling_each_link_draws_its_own_profile_and_the_seed_decides_which() {
    let profiles = drawn(5);

    assert_ne!(profiles[0], profiles[1]);
    assert_eq!(drawn(5), profiles);
    assert_ne!(drawn(6), profiles);
}

#[test]
fn without_sampling_every_link_gets_the_profile_that_was_set() {
    let mut sim = Sim::new(5);
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node(
        "client",
        Client::new(address, pattern(64)).keeping_the_connection_open(),
    );
    sim.command(client, ClientCommand::Start);
    sim.run_for(Duration::from_secs(1));

    let link = sim.links()[0].id;
    assert_eq!(sim.link_profile(link), LinkProfile::default());
}

#[test]
fn an_exchange_completes_intact_whatever_profile_the_seed_gives() {
    sweep(0..32, |seed| {
        let mut sim = Sim::new(seed);
        sim.sample_profiles();
        let server = sim.add_node("server", Echo::new(PORT));
        let address = SocketAddr::new(sim.address(server.id()), PORT);
        let client = sim.add_node("client", Client::new(address, pattern(5_000)));
        sim.command(client, ClientCommand::Start);

        assert!(sim.run_until_quiet(Duration::from_secs(600)));

        assert_eq!(
            sim.take_events(client),
            [
                ClientEvent::Connected,
                ClientEvent::Completed { intact: true }
            ]
        );
        assert_eq!(sim.census().links, 0);
    });
}

#[test]
fn a_harsh_simulation_draws_links_datagrams_clocks_and_job_delays_from_the_seed() {
    let observed = |seed| {
        let mut sim = Sim::harsh(seed);
        let server = sim.add_node("server", Echo::new(PORT));
        let address = SocketAddr::new(sim.address(server.id()), PORT);
        let client = sim.add_node(
            "client",
            Client::new(address, pattern(64)).keeping_the_connection_open(),
        );
        let worker = sim.add_node("worker", Worker::default());
        sim.command(client, ClientCommand::Start);
        sim.command(worker, WorkerCommand::Sum(vec![1, 2]));
        sim.run_for(Duration::from_secs(1_000));
        let done = sim
            .trace()
            .of(worker.id())
            .find(|entry| matches!(entry.step, Step::JobDone { .. }))
            .map(|entry| entry.at);
        (
            sim.link_profile(sim.links()[0].id),
            sim.datagram_profile(),
            sim.clock(server.id()),
            done,
        )
    };

    let (link, datagrams, clock, job) = observed(2);

    assert_ne!(link, LinkProfile::default());
    assert_ne!(datagrams, DatagramProfile::default());
    assert_ne!(clock, at(1_000_000));
    assert!(job.is_some_and(|done| done > at(1) && done <= at(21)));
    assert_eq!(observed(2), (link, datagrams, clock, job));
    assert_ne!(observed(3), (link, datagrams, clock, job));
}
