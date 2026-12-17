mod support;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Sim, Trace};
use support::{exchange, pattern, Client, ClientCommand, Echo, DIGEST_FOR_SEED_42, PORT};

fn plain(seed: u64) -> u64 {
    exchange(seed, |echo| echo, |client| client).digest()
}

#[test]
fn the_same_seed_gives_the_same_run() {
    let first = exchange(42, |echo| echo, |client| client);
    let second = exchange(42, |echo| echo, |client| client);

    assert_eq!(first, second);
    assert_eq!(first.digest(), second.digest());
}

#[test]
fn different_seeds_give_different_runs_with_the_same_outcome() {
    let digests: BTreeSet<u64> = (0..64).map(plain).collect();

    assert_eq!(digests.len(), 64);
}

#[test]
fn a_run_is_identical_on_every_target() {
    assert_eq!(plain(42), DIGEST_FOR_SEED_42);
}

fn kept(limit: Option<usize>) -> Trace {
    let mut sim = Sim::new(42);
    if let Some(limit) = limit {
        sim.set_trace_limit(limit);
    }
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node("client", Client::new(address, pattern(5_000)));
    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(60)));
    sim.trace().clone()
}

#[test]
fn a_run_that_keeps_only_part_of_its_trace_has_the_same_digest() {
    let whole = kept(None);
    let tail = kept(Some(10));
    let nothing = kept(Some(0));

    let total = whole.entries().count();
    assert!(total > 10);
    assert_eq!(whole.dropped(), 0);
    assert_eq!(tail.digest(), whole.digest());
    assert_eq!(nothing.digest(), whole.digest());
    assert!(tail.tail().eq(whole.entries().skip(total - 10)));
    assert_eq!(tail.dropped(), total as u64 - 10);
    assert_eq!(nothing.tail().count(), 0);
    assert_eq!(nothing.dropped(), total as u64);
}
