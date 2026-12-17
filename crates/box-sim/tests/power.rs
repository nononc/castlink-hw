//! 节点断电后重新上电：状态机换为新的一台，此前的连接、唤醒、计算与连接请求一并失去，对端得知连接关闭。

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Census, LinkProfile, Sim, Step};
use support::{
    at, pattern, Alarm, AlarmCommand, AlarmEvent, Client, ClientCommand, ClientEvent, Echo,
    EchoEvent, Worker, WorkerCommand, WorkerEvent,
};

const PORT: u16 = 7000;

/// 时延固定的链路，便于按时刻描述经过。
fn steady(latency: u64) -> LinkProfile {
    LinkProfile {
        latency: Duration::from_millis(latency),
        jitter: Duration::ZERO,
        max_chunk: 4096,
        window: 1 << 16,
    }
}

/// 一台回声服务端与一个保持连接的客户端：数据已原样收回，连接仍在。
fn connected() -> (Sim, box_sim::Node<Echo>, box_sim::Node<Client>) {
    let mut sim = Sim::new(4);
    sim.set_default_profile(steady(5));
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = Client::new(address, pattern(300)).keeping_the_connection_open();
    let client = sim.add_node("client", client);
    sim.command(client, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(
        sim.take_events(client),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(sim.census().links, 1);
    (sim, server, client)
}

#[test]
fn a_node_that_lost_power_is_a_new_machine_and_its_peer_learns_the_connection_is_closed() {
    let (mut sim, server, client) = connected();
    assert_eq!(sim.machine(server).open_connections(), 1);
    let before = sim.now();

    // 服务端此前上报的事件尚未取走：随断电失去。
    sim.power_cycle(server, Echo::new(PORT));

    assert_eq!(sim.take_events(server), []);
    assert_eq!(sim.machine(server).open_connections(), 0);
    // 对端当即得知连接关闭；链路不复存在，新的状态机重新监听。
    assert_eq!(
        sim.take_events(client),
        [ClientEvent::PeerClosed { received: 300 }]
    );
    assert_eq!(sim.now(), before);
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );
    // 断电的一方自身不被告知任何事：经过中它名下只有断电一项，以及新的状态机重新监听。
    let since: Vec<Step> = sim
        .trace()
        .of(server.id())
        .filter(|entry| entry.at == before)
        .map(|entry| entry.step.clone())
        .collect();
    assert_eq!(since, [Step::PowerCycle, Step::Listen { port: PORT }]);

    // 新的状态机正常工作：另一个客户端连接并收回数据。
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let second = sim.add_node("second", Client::new(address, pattern(500)));
    sim.command(second, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(
        sim.take_events(second),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(
        sim.take_events(server),
        [
            EchoEvent::Opened(box_types::stream::ConnId(1)),
            EchoEvent::PeerClosed(box_types::stream::ConnId(1))
        ]
    );
}

#[test]
fn the_side_that_dialled_can_lose_power_too() {
    let (mut sim, server, client) = connected();
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    sim.take_events(server);

    sim.power_cycle(client, Client::new(address, pattern(10)));

    assert_eq!(sim.take_events(client), []);
    assert_eq!(
        sim.take_events(server),
        [EchoEvent::PeerClosed(box_types::stream::ConnId(0))]
    );
    assert_eq!(sim.census().links, 0);
}

#[test]
fn a_connection_asked_for_before_the_power_was_lost_is_not_reported_to_the_new_machine() {
    let mut sim = Sim::new(5);
    sim.set_default_profile(steady(10));
    let server = sim.add_node("server", Echo::new(PORT));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let client = sim.add_node("client", Client::new(address, pattern(10)));

    // 请求在 10 毫秒时到达服务端，应答在 20 毫秒时返回；客户端在其间断电。
    sim.command(client, ClientCommand::Start);
    sim.run_until(at(15));
    assert_eq!(sim.census().pending_connects, 1);
    sim.power_cycle(client, Client::new(address, pattern(10)));
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    // 新的状态机没有提出过请求，不被告知结果；服务端接受的连接随即关闭。
    assert_eq!(sim.take_events(client), []);
    assert_eq!(
        sim.take_events(server),
        [
            EchoEvent::Opened(box_types::stream::ConnId(0)),
            EchoEvent::PeerClosed(box_types::stream::ConnId(0))
        ]
    );
    assert_eq!(
        sim.census(),
        Census {
            listeners: 1,
            ..Census::default()
        }
    );

    // 请求尚未到达服务端时断电：同样不被告知结果。
    sim.command(client, ClientCommand::Start);
    sim.power_cycle(client, Client::new(address, pattern(10)));
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(client), []);
    assert_eq!(sim.census().pending_connects, 0);
    assert_eq!(sim.census().links, 0);
}

#[test]
fn a_computation_handed_out_before_the_power_was_lost_does_not_come_back_to_the_new_machine() {
    let mut sim = Sim::new(6);
    sim.set_job_delay(Duration::from_millis(10), Duration::ZERO);
    let worker = sim.add_node("worker", Worker::default());
    sim.command(worker, WorkerCommand::Sum(vec![1, 2, 3]));
    sim.run_until(at(5));
    assert_eq!(sim.census().pending_jobs, 1);

    sim.power_cycle(worker, Worker::default());
    // 新的状态机交出的计算与先前的一项编号相同，各自的结果不相混淆。
    sim.command(worker, WorkerCommand::Sum(vec![10, 20]));
    assert!(sim.run_until_quiet(Duration::from_secs(1)));

    assert_eq!(
        sim.take_events(worker),
        [
            WorkerEvent::Started { id: 0 },
            WorkerEvent::Summed { id: 0, total: 30 }
        ]
    );
    assert_eq!(sim.now(), at(15));
    assert_eq!(sim.census(), Census::default());
}

#[test]
fn a_wake_asked_for_before_the_power_was_lost_does_not_reach_the_new_machine_and_the_clock_goes_on()
{
    let mut sim = Sim::new(7);
    let alarm = sim.add_node("alarm", Alarm::default());
    // 该节点的时钟每走 10 个单位比仿真的时间线多走 1 个单位。
    sim.set_clock_rate(alarm.id(), 100_000);
    sim.command(alarm, AlarmCommand::Set(at(60)));
    sim.run_until(at(20));
    assert_eq!(sim.census().armed_wakes, 1);
    let reading = sim.clock(alarm.id());
    assert_eq!(reading, at(22));

    sim.power_cycle(alarm, Alarm::default());

    // 节点的时钟不因断电而改变读数与快慢。
    assert_eq!(sim.clock(alarm.id()), reading);
    assert_eq!(sim.census().armed_wakes, 0);
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(alarm), []);

    // 新的状态机要求的唤醒如期到来：时钟读数为 99 毫秒时，仿真的时间线上是 90 毫秒。
    sim.command(alarm, AlarmCommand::Set(at(99)));
    assert!(sim.run_until_quiet(Duration::from_secs(1)));
    assert_eq!(sim.take_events(alarm), [AlarmEvent::Fired(at(99))]);
    assert_eq!(sim.now(), at(90));
}

#[test]
fn the_same_seed_and_the_same_losses_of_power_give_the_same_course_of_events() {
    let run = || {
        let (mut sim, server, client) = connected();
        let address = SocketAddr::new(sim.address(server.id()), PORT);
        sim.power_cycle(server, Echo::new(PORT));
        sim.power_cycle(client, Client::new(address, pattern(700)));
        sim.command(client, ClientCommand::Start);
        assert!(sim.run_until_quiet(Duration::from_secs(1)));
        sim.trace().digest()
    };

    assert_eq!(run(), run());
}
