mod support;

use std::net::SocketAddr;
use std::time::Duration;

use box_budget::{measure, MeteredAllocator};
use box_sim::{End, LinkId, LinkProfile, Node, Sim};
use support::{Sink, Source, PORT};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

const WINDOW: usize = 10_000;
const MAX_CHUNK: usize = 1_000;

/// 一条数据持续流向接收方的链路。接收方是连接的发起方。
fn flowing(seed: u64) -> (Sim, Node<Source>, Node<Sink>, LinkId) {
    let mut sim = Sim::new(seed);
    sim.set_default_profile(LinkProfile {
        window: WINDOW,
        max_chunk: MAX_CHUNK,
        ..LinkProfile::default()
    });
    let source = sim.add_node("source", Source::new(PORT));
    let address = SocketAddr::new(sim.address(source.id()), PORT);
    let sink = sim.add_node("sink", Sink::new(address));
    sim.command(sink, ());
    sim.run_for(Duration::from_millis(20));
    assert!(sim.machine(sink).received() > 0);
    let link = sim.links()[0].id;
    (sim, source, sink, link)
}

#[test]
fn a_stalled_receiver_stops_the_sender_at_the_window() {
    let (mut sim, source, sink, link) = flowing(3);

    sim.stall(link, End::Initiator);
    sim.run_for(Duration::from_secs(1));

    let received = sim.machine(sink).received();
    let handed_out = sim.machine(source).handed_out();
    let in_flight = handed_out - received;
    assert!(in_flight <= WINDOW);
    assert!(in_flight > WINDOW - MAX_CHUNK);
    assert_eq!(sim.bytes_in_flight(link, End::Initiator), in_flight);
    assert!(sim.machine(source).largest_budget() <= WINDOW);

    sim.run_for(Duration::from_secs(10));
    assert_eq!(sim.machine(source).handed_out(), handed_out);
    assert_eq!(sim.machine(sink).received(), received);
}

#[test]
fn delivery_resumes_in_order_after_a_stall() {
    let (mut sim, source, sink, link) = flowing(4);
    sim.stall(link, End::Initiator);
    sim.run_for(Duration::from_secs(1));
    let received_while_stalled = sim.machine(sink).received();

    sim.resume(link, End::Initiator);
    sim.run_for(Duration::from_millis(50));

    let received = sim.machine(sink).received();
    assert!(received > received_while_stalled + WINDOW - MAX_CHUNK);
    assert!(sim.machine(sink).in_order());
    assert!(sim.machine(source).handed_out() - received <= WINDOW);
}

#[test]
fn a_stalled_link_holds_memory_steady() {
    let (mut sim, _source, _sink, link) = flowing(5);
    sim.stall(link, End::Initiator);
    sim.run_for(Duration::from_secs(1));

    let ((), usage) = measure(|| sim.run_for(Duration::from_secs(60)));

    assert_eq!(usage.allocations, 0);
    assert_eq!(usage.retained_bytes, 0);
}
