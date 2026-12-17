//! 状态机交出的计算：结果经过一段时间才返回，其间状态机正常工作。

mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use box_sim::{Census, Node, Sim, Step};
use support::{at, Worker, WorkerCommand, WorkerEvent};

fn worker(seed: u64, delay: Duration, jitter: Duration) -> (Sim, Node<Worker>) {
    let mut sim = Sim::new(seed);
    sim.set_job_delay(delay, jitter);
    let worker = sim.add_node("worker", Worker::default());
    (sim, worker)
}

#[test]
fn a_result_comes_back_after_the_delay_and_the_machine_answers_meanwhile() {
    let (mut sim, worker) = worker(1, Duration::from_millis(10), Duration::ZERO);

    sim.command(worker, WorkerCommand::Sum(vec![1, 2, 3, 4]));
    sim.run_until(at(5));
    sim.command(worker, WorkerCommand::Ping);

    assert_eq!(
        sim.take_events(worker),
        [WorkerEvent::Started { id: 0 }, WorkerEvent::Pong]
    );
    assert_eq!(
        sim.census(),
        Census {
            pending_jobs: 1,
            ..Census::default()
        }
    );

    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(
        sim.take_events(worker),
        [WorkerEvent::Summed { id: 0, total: 10 }]
    );
    assert_eq!(sim.now(), at(10));
    assert_eq!(sim.census(), Census::default());
}

#[test]
fn the_trace_records_when_a_job_starts_and_when_it_is_done() {
    let (mut sim, worker) = worker(1, Duration::from_millis(10), Duration::ZERO);
    sim.run_until(at(2));
    sim.command(worker, WorkerCommand::Sum(vec![5]));
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    let jobs: Vec<_> = sim
        .trace()
        .of(worker.id())
        .filter(|entry| matches!(entry.step, Step::JobStarted { .. } | Step::JobDone { .. }))
        .map(|entry| (entry.at, entry.step.clone()))
        .collect();

    assert_eq!(
        jobs,
        [
            (at(2), Step::JobStarted { ticket: 0 }),
            (at(12), Step::JobDone { ticket: 0 })
        ]
    );
}

/// 一次交出八项计算，返回各项结果返回的先后。
fn completion_order(seed: u64) -> Vec<u32> {
    let (mut sim, worker) = worker(seed, Duration::from_millis(1), Duration::from_millis(20));
    for id in 0..8 {
        sim.command(worker, WorkerCommand::Sum(vec![id, 100]));
    }
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    let mut order = Vec::new();
    for event in sim.take_events(worker) {
        if let WorkerEvent::Summed { id, total } = event {
            assert_eq!(total, u64::from(id) + 100);
            order.push(id);
        }
    }
    assert_eq!(order.len(), 8);
    order
}

#[test]
fn results_may_come_back_in_any_order_and_each_carries_its_own_answer() {
    let orders: BTreeSet<Vec<u32>> = (0..32).map(completion_order).collect();

    assert!(orders.len() > 1);
    assert!(orders.iter().any(|order| !order.is_sorted()));
}

#[test]
fn the_order_results_come_back_in_is_fixed_by_the_seed() {
    assert_eq!(completion_order(11), completion_order(11));
}
