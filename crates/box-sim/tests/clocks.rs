mod support;

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Rng, Sim};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Control, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Segments, Supply,
};
use bytes::Bytes;
use support::{at, Alarm, AlarmCommand, AlarmEvent, Echo, PORT};

/// 每一百万个单位多走十万个：快十分之一。
const FAST: i32 = 100_000;
const SLOW: i32 = -100_000;

#[test]
fn a_clock_that_was_never_tuned_reads_the_simulation_time() {
    let mut sim = Sim::new(1);
    let node = sim.add_node("alarm", Alarm::default());

    sim.run_until(at(12_345));

    assert_eq!(sim.clock(node.id()), at(12_345));
}

#[test]
fn a_fast_clock_reads_ahead_and_its_alarm_fires_sooner() {
    let mut sim = Sim::new(1);
    let node = sim.add_node("alarm", Alarm::default());
    sim.set_clock_rate(node.id(), FAST);

    sim.command(node, AlarmCommand::Set(at(1_100)));
    sim.run_until(at(999));
    assert!(sim.take_events(node).is_empty());
    sim.run_until(at(1_000));

    assert_eq!(sim.take_events(node), [AlarmEvent::Fired(at(1_100))]);
    assert_eq!(sim.clock(node.id()), at(1_100));
}

#[test]
fn a_slow_clock_reads_behind_and_its_alarm_fires_later() {
    let mut sim = Sim::new(1);
    let node = sim.add_node("alarm", Alarm::default());
    sim.set_clock_rate(node.id(), SLOW);

    sim.command(node, AlarmCommand::Set(at(900)));
    sim.run_until(at(999));
    assert!(sim.take_events(node).is_empty());
    sim.run_until(at(1_000));

    assert_eq!(sim.take_events(node), [AlarmEvent::Fired(at(900))]);
}

#[test]
fn each_node_keeps_its_own_time() {
    let mut sim = Sim::new(1);
    let fast = sim.add_node("fast", Alarm::default());
    let slow = sim.add_node("slow", Alarm::default());
    let exact = sim.add_node("exact", Alarm::default());
    sim.set_clock_rate(fast.id(), FAST);
    sim.set_clock_rate(slow.id(), SLOW);

    sim.run_until(at(10_000));

    assert_eq!(sim.clock(fast.id()), at(11_000));
    assert_eq!(sim.clock(slow.id()), at(9_000));
    assert_eq!(sim.clock(exact.id()), at(10_000));
}

#[test]
fn retuning_a_clock_carries_its_reading_on_and_moves_a_pending_alarm() {
    let mut sim = Sim::new(1);
    let node = sim.add_node("alarm", Alarm::default());
    sim.set_clock_rate(node.id(), FAST);
    sim.command(node, AlarmCommand::Set(at(2_000)));
    sim.run_until(at(1_000));
    assert_eq!(sim.clock(node.id()), at(1_100));

    // 还差 900 个单位。时钟改慢十分之一之后，须经过 1000 个单位才能达到。
    sim.set_clock_rate(node.id(), SLOW);
    assert_eq!(sim.clock(node.id()), at(1_100));
    sim.run_until(at(1_999));
    assert!(sim.take_events(node).is_empty());
    sim.run_until(at(2_000));

    assert_eq!(sim.take_events(node), [AlarmEvent::Fired(at(2_000))]);
}

#[test]
fn an_alarm_fires_at_the_first_moment_the_nodes_clock_has_reached_it() {
    let mut rng = Rng::new(9);
    for _ in 0..200 {
        let ppm = rng.below(200_001) as i32 - 100_000;
        let wanted = Instant::from_origin(Duration::from_nanos(1 + rng.below(3_000_000_000)));
        let mut sim = Sim::new(1);
        let node = sim.add_node("alarm", Alarm::default());
        sim.set_clock_rate(node.id(), ppm);
        sim.command(node, AlarmCommand::Set(wanted));

        assert!(sim.run_until_quiet(Duration::from_secs(60)));

        let fired = sim.take_events(node);
        let [AlarmEvent::Fired(read)] = fired.as_slice() else {
            panic!("定时器应当恰好触发一次：{fired:?}");
        };
        assert!(
            *read >= wanted,
            "快慢 {ppm}：读数 {read:?} 尚未达到 {wanted:?}"
        );
        // 早一纳秒时读数尚未达到：这是最早的时刻。
        let just_before = sim.now().since_origin() - Duration::from_nanos(1);
        let mut earlier = Sim::new(1);
        let twin = earlier.add_node("alarm", Alarm::default());
        earlier.set_clock_rate(twin.id(), ppm);
        earlier.run_until(Instant::from_origin(just_before));
        assert!(earlier.clock(twin.id()) < wanted, "快慢 {ppm}");
    }
}

fn sampled(seed: u64) -> Vec<Instant> {
    let mut sim = Sim::new(seed);
    sim.sample_clocks(500);
    let nodes: Vec<_> = (0..8)
        .map(|index| sim.add_node(&format!("node{index}"), Alarm::default()))
        .collect();
    sim.run_until(at(1_000_000));
    nodes.iter().map(|node| sim.clock(node.id())).collect()
}

#[test]
fn sampled_clocks_differ_from_node_to_node_within_the_spread_and_follow_the_seed() {
    let readings = sampled(3);

    for reading in &readings {
        assert!((at(999_500)..=at(1_000_500)).contains(reading));
    }
    assert!(readings.iter().any(|reading| *reading < at(1_000_000)));
    assert!(readings.iter().any(|reading| *reading > at(1_000_000)));
    assert_eq!(sampled(3), readings);
    assert_ne!(sampled(4), readings);
}

#[test]
#[should_panic(expected = "时钟的快慢不超过正负百万分之 100000")]
fn a_rate_beyond_the_limit_is_refused() {
    let mut sim = Sim::new(1);
    let node = sim.add_node("alarm", Alarm::default());
    sim.set_clock_rate(node.id(), 100_001);
}

/// 记录每一种调用各自收到的时刻。
#[derive(Default)]
struct Witness {
    outputs: VecDeque<OutputOf<Witness>>,
    conn: Option<ConnId>,
    unsent: bool,
    seen: BTreeMap<&'static str, Instant>,
}

struct Nothing;

impl Job for Nothing {
    type Done = ();

    fn run(self) {}
}

impl Machine for Witness {
    type Down = Streams;
    type Up = Control<SocketAddr, ()>;
    type Job = Nothing;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        let kind = match input {
            Input::Above(to) => {
                let request = ConnectRequest(0);
                self.outputs
                    .push_back(Output::Below(Request::Connect { request, to }));
                self.outputs.push_back(Output::Job(Nothing));
                "命令"
            }
            Input::Below(Notice::Connected { conn, .. }) => {
                self.conn = Some(conn);
                self.unsent = true;
                "连接"
            }
            Input::Below(_) => "数据",
            Input::Done(()) => "计算完成",
            Input::Tick => "唤醒",
        };
        self.seen.insert(kind, now);
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        self.seen.insert("取动作", now);
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: ConnId,
        _budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        self.seen.insert("拉取", now);
        if self.conn == Some(lane) && std::mem::take(&mut self.unsent) {
            out.push(Bytes::from_static(b"ping"));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        (!self.seen.contains_key("唤醒")).then_some(at(1_200))
    }
}

#[test]
fn every_kind_of_call_is_given_the_nodes_own_time() {
    let mut sim = Sim::new(1);
    let server = sim.add_node("server", Echo::new(PORT));
    let witness = sim.add_node("witness", Witness::default());
    sim.set_clock_rate(witness.id(), FAST);
    sim.run_until(at(1_000));

    // 仿真的时间线从 1000 推进到 1099；该节点的时钟读数从 1100 开始。
    sim.command(witness, SocketAddr::new(sim.address(server.id()), PORT));
    sim.run_until(at(1_099));

    let seen = &sim.machine(witness).seen;
    let mut kinds = ["命令", "连接", "数据", "计算完成", "唤醒", "取动作", "拉取"];
    kinds.sort_unstable();
    assert!(seen.keys().eq(kinds.iter()), "{seen:?}");
    for (kind, read) in seen {
        assert!(*read >= at(1_100), "{kind}：{read:?}");
    }
}
