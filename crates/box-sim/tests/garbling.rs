//! 注入的故障：字节流上的一块数据被改坏一个字节。

mod support;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{End, LinkProfile, Sim, Step};
use box_types::stream::{ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use support::{pattern_byte, Source, PORT};

/// 连接 [`Source`]，原样保留收到的每一块。
struct Collector {
    outputs: VecDeque<OutputOf<Collector>>,
    chunks: Vec<Vec<u8>>,
}

impl Collector {
    fn new(target: SocketAddr) -> Self {
        let connect = Request::Connect {
            request: ConnectRequest(0),
            to: target,
        };
        Collector {
            outputs: VecDeque::from([Output::Below(connect)]),
            chunks: Vec::new(),
        }
    }
}

impl Machine for Collector {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Below(Notice::Data { bytes, .. }) = input {
            self.chunks.push(bytes.to_vec());
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 连接建立后设定改坏的可能，再让数据传输一段时间。返回此后收到的每一块中与原样不同的字节数，
/// 以及经过中记录的改坏次数。
fn damage(per_mille: u16) -> (Vec<usize>, usize) {
    let mut sim = Sim::new(21);
    sim.set_default_profile(LinkProfile {
        max_chunk: 64,
        ..LinkProfile::default()
    });
    let source = sim.add_node("source", Source::new(PORT));
    let target = SocketAddr::new(sim.address(source.id()), PORT);
    let collector = sim.add_node("collector", Collector::new(target));
    sim.run_for(Duration::from_millis(3));
    let earlier = &sim.machine(collector).chunks;
    let (skipped, mut offset) = (earlier.len(), earlier.concat().len());
    sim.garble(sim.links()[0].id, End::Initiator, per_mille);
    sim.run_for(Duration::from_millis(3));

    let wrong = sim.machine(collector).chunks[skipped..]
        .iter()
        .map(|chunk| {
            let wrong = chunk
                .iter()
                .enumerate()
                .filter(|(index, byte)| **byte != pattern_byte(offset + index))
                .count();
            offset += chunk.len();
            wrong
        })
        .collect();
    let recorded = sim
        .trace()
        .of(collector.id())
        .filter(|entry| matches!(entry.step, Step::Garbled { .. }))
        .count();
    (wrong, recorded)
}

#[test]
fn a_link_that_is_not_garbled_delivers_every_byte_as_sent() {
    let (wrong, recorded) = damage(0);

    assert!(wrong.len() > 500);
    assert!(wrong.iter().all(|count| *count == 0));
    assert_eq!(recorded, 0);
}

#[test]
fn a_fully_garbled_link_changes_exactly_one_byte_in_every_chunk() {
    let (wrong, recorded) = damage(1000);

    assert!(wrong.len() > 500);
    assert!(wrong.iter().all(|count| *count == 1));
    assert_eq!(recorded, wrong.len());
}

#[test]
fn a_partly_garbled_link_changes_about_the_share_of_chunks_that_was_asked_for() {
    let (wrong, recorded) = damage(250);

    let damaged = wrong.iter().filter(|count| **count == 1).count();
    assert!(wrong.iter().all(|count| *count <= 1));
    assert!((wrong.len() / 5..wrong.len() / 3).contains(&damaged));
    assert_eq!(recorded, damaged);
}

#[test]
fn garbling_one_direction_leaves_the_other_alone() {
    let mut sim = Sim::new(21);
    let source = sim.add_node("source", Source::new(PORT));
    let target = SocketAddr::new(sim.address(source.id()), PORT);
    let collector = sim.add_node("collector", Collector::new(target));
    sim.run_for(Duration::from_millis(5));

    sim.garble(sim.links()[0].id, End::Acceptor, 1000);
    sim.run_for(Duration::from_millis(3));

    let received = sim.machine(collector).chunks.concat();
    assert!(received.len() > 10_000);
    assert!(received
        .iter()
        .enumerate()
        .all(|(index, byte)| *byte == pattern_byte(index)));
    assert!(sim
        .trace()
        .entries()
        .all(|entry| !matches!(entry.step, Step::Garbled { .. })));
}

#[test]
#[should_panic(expected = "可能性以千分之几计，不超过 1000")]
fn a_share_above_one_thousand_per_mille_is_refused() {
    let mut sim = Sim::new(21);
    let source = sim.add_node("source", Source::new(PORT));
    let target = SocketAddr::new(sim.address(source.id()), PORT);
    sim.add_node("collector", Collector::new(target));
    sim.run_for(Duration::from_millis(5));
    sim.garble(sim.links()[0].id, End::Initiator, 1001);
}
