//! 虚拟主机与设备一侧在仿真中完成预检：主机上的程序在预检通过之后才连接设备上的其他端口。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Census, End, LinkProfile, Sim};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Stack, Supply,
};
use bytes::Bytes;
use link_lockdown::device::Device;
use link_lockdown::host::{Exit, Failure, Host};
use link_lockdown::key::{PublicKey, MODULUS};

/// 设备上被连接的端口。
const ECHO: u16 = 7;
const PAYLOAD: usize = 3_000;

/// 设备上的服务：在 [`ECHO`] 端口上等待连接，把收到的字节原样发回。
struct Echo {
    outputs: VecDeque<OutputOf<Echo>>,
    pending: Segments,
}

impl Echo {
    fn new() -> Self {
        Echo {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: ECHO })]),
            pending: Segments::new(),
        }
    }
}

impl Machine for Echo {
    type Down = Streams;
    type Up = Control<Infallible, Infallible>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Below(Notice::Data { bytes, .. }) = input {
            self.pending.push(bytes.freeze());
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        self.pending.transfer(budget, out);
    }
}

/// 主机上的程序观察到的事。
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Connected,
    Refused,
    Echoed(usize),
    Closed,
}

/// 主机上的程序：被要求时连接设备上的 [`ECHO`] 端口，发出一段字节，上报发回的字节数。
struct Caller {
    outputs: VecDeque<OutputOf<Caller>>,
    device: SocketAddr,
    conn: Option<ConnId>,
    pending: Segments,
}

impl Caller {
    fn new(device: SocketAddr) -> Self {
        Caller {
            outputs: VecDeque::new(),
            device,
            conn: None,
            pending: Segments::new(),
        }
    }
}

/// 要求主机上的程序连接设备。
struct Dial;

impl Machine for Caller {
    type Down = Streams;
    type Up = Control<Dial, Seen>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Above(Dial) => Output::Below(Request::Connect {
                request: ConnectRequest(0),
                to: self.device,
            }),
            Input::Below(Notice::Connected { conn, .. }) => {
                self.conn = Some(conn);
                self.pending.clear();
                self.pending.push(Bytes::from(vec![0x5A; PAYLOAD]));
                Output::Above(Seen::Connected)
            }
            Input::Below(Notice::ConnectFailed { .. }) => Output::Above(Seen::Refused),
            Input::Below(Notice::Data { bytes, .. }) => Output::Above(Seen::Echoed(bytes.len())),
            Input::Below(Notice::Closed { .. }) => {
                self.conn = None;
                Output::Above(Seen::Closed)
            }
            Input::Below(Notice::Accepted { .. }) | Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.conn == Some(lane) {
            self.pending.transfer(budget, out);
        }
    }
}

fn paired_device() -> Stack<Device, Echo> {
    Stack::new(
        Device::new(PublicKey::from_bytes([0x42; MODULUS])),
        Echo::new(),
    )
}

/// 主机上的程序收到的回声的字节数之和，连同其余的事。
fn tally(seen: Vec<Seen>) -> (usize, Vec<Seen>) {
    let echoed = seen.iter().map(|seen| match seen {
        Seen::Echoed(len) => *len,
        _ => 0,
    });
    let echoed = echoed.sum();
    let rest = seen
        .into_iter()
        .filter(|seen| !matches!(seen, Seen::Echoed(_)));
    (echoed, rest.collect())
}

#[test]
fn a_program_on_the_host_reaches_the_device_once_the_host_has_paired_with_it() {
    let mut sim = Sim::new(1);
    let device = sim.add_node("device", paired_device());
    let at = SocketAddr::new(sim.address(device.id()), ECHO);
    let host = sim.add_node("host", Stack::new(Host::new(), Caller::new(at)));

    sim.command(host, Dial);
    sim.run_for(Duration::from_secs(5));

    assert_eq!(
        tally(sim.take_events(host)),
        (PAYLOAD, vec![Seen::Connected])
    );
    let preflight = sim.machine(host).lower();
    assert_eq!(preflight.last(), Some(Ok(Exit::Paired)));
    assert_eq!(preflight.runs(), 1);
    // 预检的连接已关闭：设备一侧不再办理任何连接，两个节点之间只剩程序的一条连接。
    assert_eq!(sim.machine(device).lower().serving(), 0);
    assert_eq!(
        sim.census(),
        Census {
            listeners: 2,
            links: 1,
            ..Census::default()
        }
    );
}

#[test]
fn a_host_that_has_paired_before_only_starts_a_session() {
    let mut sim = Sim::new(2);
    let device = sim.add_node("device", paired_device());
    let at = SocketAddr::new(sim.address(device.id()), ECHO);
    let host = sim.add_node("host", Stack::new(Host::paired(), Caller::new(at)));

    sim.command(host, Dial);
    sim.run_for(Duration::from_secs(5));

    assert_eq!(
        tally(sim.take_events(host)),
        (PAYLOAD, vec![Seen::Connected])
    );
    assert_eq!(sim.machine(host).lower().last(), Some(Ok(Exit::Session)));
}

#[test]
fn after_the_cable_is_cut_the_host_checks_again_with_the_record_it_kept() {
    let mut sim = Sim::new(3);
    let device = sim.add_node("device", paired_device());
    let at = SocketAddr::new(sim.address(device.id()), ECHO);
    let host = sim.add_node("host", Stack::new(Host::new(), Caller::new(at)));
    sim.command(host, Dial);
    sim.run_for(Duration::from_secs(5));
    assert_eq!(
        tally(sim.take_events(host)),
        (PAYLOAD, vec![Seen::Connected])
    );

    for link in sim.links() {
        sim.reset_link(link.id);
    }
    sim.run_for(Duration::from_secs(1));
    assert_eq!(sim.take_events(host), [Seen::Closed]);
    sim.command(host, Dial);
    sim.run_for(Duration::from_secs(5));

    assert_eq!(
        tally(sim.take_events(host)),
        (PAYLOAD, vec![Seen::Connected])
    );
    let preflight = sim.machine(host).lower();
    assert_eq!(preflight.last(), Some(Ok(Exit::Session)));
    assert_eq!(preflight.runs(), 2);
}

#[test]
fn a_device_without_the_service_is_never_reached() {
    let mut sim = Sim::new(4);
    let device = sim.add_node("device", Echo::new());
    let at = SocketAddr::new(sim.address(device.id()), ECHO);
    let host = sim.add_node("host", Stack::new(Host::new(), Caller::new(at)));

    sim.command(host, Dial);
    sim.run_for(Duration::from_secs(5));

    // 端口本身可以连接，主机上的程序却无从连接：设备没有通过预检。
    assert_eq!(sim.take_events(host), [Seen::Refused]);
    assert_eq!(
        sim.machine(host).lower().last(),
        Some(Err(Failure::Unreachable))
    );
    assert_eq!(sim.census().links, 0);
}

#[test]
fn the_check_passes_whatever_the_delays_and_however_small_the_pieces() {
    for seed in 0..40 {
        let mut sim = Sim::harsh(seed);
        if seed == 0 {
            sim.set_default_profile(LinkProfile::HARSHEST);
        }
        let device = sim.add_node("device", paired_device());
        let at = SocketAddr::new(sim.address(device.id()), ECHO);
        let host = sim.add_node("host", Stack::new(Host::new(), Caller::new(at)));

        sim.command(host, Dial);
        sim.run_for(Duration::from_secs(120));

        assert_eq!(
            tally(sim.take_events(host)),
            (PAYLOAD, vec![Seen::Connected]),
            "种子 {seed}"
        );
        assert_eq!(
            sim.machine(host).lower().last(),
            Some(Ok(Exit::Paired)),
            "种子 {seed}"
        );
    }
}

#[test]
fn garbled_bytes_fail_the_check_or_pass_it_and_leave_nothing_behind() {
    let mut passed = 0;
    for seed in 0..60 {
        let mut sim = Sim::new(seed);
        let device = sim.add_node("device", paired_device());
        let at = SocketAddr::new(sim.address(device.id()), ECHO);
        let host = sim.add_node("host", Stack::new(Host::new(), Caller::new(at)));
        sim.command(host, Dial);
        // 预检的连接刚建立时，使其上两个方向的字节各有一部分被改坏。
        sim.run_for(Duration::from_millis(1));
        for link in sim.links() {
            sim.garble(link.id, End::Initiator, (seed as u16 % 6) * 8);
            sim.garble(link.id, End::Acceptor, (seed as u16 % 5) * 8);
        }

        sim.run_for(Duration::from_secs(60));

        // 每一次预检都有结果：没有一个请求无限期地等待。
        let seen = sim.take_events(host);
        let preflight = sim.machine(host).lower();
        assert_eq!(preflight.runs(), 1, "种子 {seed}");
        match preflight.last() {
            Some(Ok(_)) => {
                passed += 1;
                assert_eq!(seen.first(), Some(&Seen::Connected), "种子 {seed}");
            }
            Some(Err(_)) => assert_eq!(seen, [Seen::Refused], "种子 {seed}"),
            None => panic!("种子 {seed}：预检没有结果"),
        }
        assert_eq!(sim.machine(device).lower().serving(), 0, "种子 {seed}");
        assert_eq!(sim.census().armed_wakes, 0, "种子 {seed}");
    }
    assert!((1..60).contains(&passed), "{passed}");
}
