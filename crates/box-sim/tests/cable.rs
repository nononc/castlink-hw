//! 把仿真中的一条连接作为一条 USB 线缆。

mod support;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Cable, Sim};
use box_types::stream::{ConnId, Notice};
use box_types::usb::{self, Function, ToHost};
use box_types::{
    Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Stack, Strict, Supply,
};
use bytes::Bytes;
use support::{pattern, Client, ClientCommand, ClientEvent};

const PORT: u16 = 9;

/// 线缆上的设备：把主机发来的字节原样发回，并上报管道的状况。
#[derive(Default)]
struct Loopback {
    outputs: VecDeque<OutputOf<Loopback>>,
    pending: VecDeque<Bytes>,
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Enabled,
    Disabled,
}

impl Machine for Loopback {
    type Down = Function;
    type Up = Control<(), Seen>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Below(usb::Notice::Enabled) => Output::Above(Seen::Enabled),
            Input::Below(usb::Notice::Disabled) => {
                self.pending.clear();
                Output::Above(Seen::Disabled)
            }
            Input::Below(usb::Notice::Received(bytes)) => {
                self.pending.push_back(bytes.freeze());
                return;
            }
            Input::Above(()) => Output::Below(usb::Request::Reconnect),
            Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _lane: ToHost,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if let Some(front) = self.pending.front_mut() {
            if front.len() > budget {
                out.push(front.split_to(budget));
            } else {
                out.extend(self.pending.pop_front());
            }
        }
    }
}

fn device() -> Stack<Cable, Loopback> {
    Stack::new(Cable::new(PORT), Loopback::default())
}

#[test]
fn a_host_that_connects_enables_the_function_and_its_bytes_flow_both_ways() {
    let mut sim = Sim::new(1);
    let device = sim.add_node("device", device());
    let target = SocketAddr::new(sim.address(device.id()), PORT);
    let host = sim.add_node("host", Client::new(target, pattern(5_000)));

    sim.command(host, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(
        sim.take_events(host),
        [
            ClientEvent::Connected,
            ClientEvent::Completed { intact: true }
        ]
    );
    assert_eq!(sim.take_events(device), [Seen::Enabled, Seen::Disabled]);
}

#[test]
fn a_second_host_is_turned_away_while_the_first_is_plugged_in() {
    let mut sim = Sim::new(1);
    let device = sim.add_node("device", device());
    let target = SocketAddr::new(sim.address(device.id()), PORT);
    let first = sim.add_node(
        "first",
        Client::new(target, pattern(8)).keeping_the_connection_open(),
    );
    let second = sim.add_node(
        "second",
        Client::new(target, pattern(8)).keeping_the_connection_open(),
    );

    sim.command(first, ClientCommand::Start);
    sim.run_for(Duration::from_millis(50));
    sim.command(second, ClientCommand::Start);
    sim.run_for(Duration::from_millis(50));

    assert_eq!(sim.take_events(device), [Seen::Enabled]);
    assert_eq!(sim.census().links, 1);
    assert!(matches!(
        sim.take_events(second).last(),
        Some(ClientEvent::PeerClosed { .. })
    ));
}

#[test]
fn asking_to_reconnect_drops_the_host_and_lets_it_plug_in_again() {
    let mut sim = Sim::new(1);
    let device = sim.add_node("device", device());
    let target = SocketAddr::new(sim.address(device.id()), PORT);
    let host = sim.add_node(
        "host",
        Client::new(target, pattern(8)).keeping_the_connection_open(),
    );
    sim.command(host, ClientCommand::Start);
    sim.run_for(Duration::from_millis(50));
    sim.take_events(device);
    sim.take_events(host);

    sim.command(device, ());
    sim.run_for(Duration::from_millis(50));
    assert_eq!(sim.take_events(device), [Seen::Disabled]);
    assert!(matches!(
        sim.take_events(host).as_slice(),
        [ClientEvent::PeerClosed { .. }]
    ));
    assert_eq!(sim.census().links, 0);

    // 没有主机接入时再次要求，不产生任何动作。
    sim.command(device, ());
    assert_eq!(sim.take_events(device), []);
    sim.command(host, ClientCommand::Start);
    sim.run_for(Duration::from_millis(50));
    assert_eq!(sim.take_events(device), [Seen::Enabled]);
}

#[test]
fn only_the_hosts_connection_is_given_what_the_function_sends() {
    let mut cable = Strict::new(Cable::new(PORT));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    let host = ConnId(1);
    let accepted = Notice::Accepted {
        port: PORT,
        conn: host,
        from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
    };
    cable.handle(Instant::ORIGIN, Input::Below(accepted));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    let mut asked = 0;
    let mut above = |_lane: ToHost, _budget: usize, out: &mut Segments| {
        asked += 1;
        out.push(Bytes::from_static(b"to the host"));
    };

    let mut elsewhere = Segments::new();
    cable.poll_transmit(Instant::ORIGIN, ConnId(2), 64, &mut elsewhere, &mut above);
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    let mut to_host = Segments::new();
    cable.poll_transmit(Instant::ORIGIN, host, 64, &mut to_host, &mut above);

    assert!(elsewhere.is_empty());
    assert_eq!(to_host.bytes(), 11);
    assert_eq!(asked, 1);
}

/// 一条线缆，主机已经接入；给出主机的连接。
fn plugged() -> (Strict<Cable>, ConnId) {
    let mut cable = Strict::new(Cable::new(PORT));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    let host = ConnId(1);
    plug(&mut cable, host);
    (cable, host)
}

/// 主机经连接 `host` 接入。
fn plug(cable: &mut Strict<Cable>, host: ConnId) {
    let accepted = Notice::Accepted {
        port: PORT,
        conn: host,
        from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
    };
    cable.handle(Instant::ORIGIN, Input::Below(accepted));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
}

/// 上层的功能：每次被拉取时交出一次 10 个字节的传输，各字节是该次传输的序号；记下每次拉取的预算。
struct Counting {
    budgets: Vec<usize>,
}

impl Supply<ToHost> for Counting {
    fn pull(&mut self, _lane: ToHost, budget: usize, out: &mut Segments) {
        self.budgets.push(budget);
        out.push(Bytes::from(vec![self.budgets.len() as u8; 10]));
    }
}

/// 连接此刻可以写入 `budget` 个字节时，线缆写出的字节。
fn written(
    cable: &mut Strict<Cable>,
    host: ConnId,
    budget: usize,
    above: &mut Counting,
) -> Vec<u8> {
    let mut out = Segments::new();
    cable.poll_transmit(Instant::ORIGIN, host, budget, &mut out, above);
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    out.parts().concat()
}

#[test]
fn a_transfer_is_taken_whole_and_the_next_one_only_once_it_has_been_written_out() {
    let (mut cable, host) = plugged();
    let mut above = Counting {
        budgets: Vec::new(),
    };

    // 连接此刻只能写入 4 个字节：向上层拉取的预算仍是一次传输的预算，取得的传输分几次写出。
    assert_eq!(written(&mut cable, host, 4, &mut above), [1; 4]);
    assert_eq!(written(&mut cable, host, 4, &mut above), [1; 4]);
    assert_eq!(written(&mut cable, host, 4, &mut above), [1; 2]);
    assert_eq!(above.budgets, [box_sim::TRANSFER]);

    // 上一次传输已全部写出：此时才拉取下一次。
    assert_eq!(written(&mut cable, host, 64, &mut above), [2; 10]);
    assert_eq!(above.budgets, [box_sim::TRANSFER; 2]);
}

#[test]
fn what_was_not_yet_written_out_is_void_once_the_host_is_gone() {
    // 主机断开。
    let (mut cable, host) = plugged();
    let mut above = Counting {
        budgets: Vec::new(),
    };
    assert_eq!(written(&mut cable, host, 4, &mut above), [1; 4]);
    cable.handle(Instant::ORIGIN, Input::Below(Notice::Closed { conn: host }));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    let again = ConnId(2);
    plug(&mut cable, again);
    // 重新接入的主机得到的是新的一次传输，不是上一次余下的部分。
    assert_eq!(written(&mut cable, again, 64, &mut above), [2; 10]);

    // 上层要求从总线上断开后重新连接。
    let (mut cable, host) = plugged();
    let mut above = Counting {
        budgets: Vec::new(),
    };
    assert_eq!(written(&mut cable, host, 4, &mut above), [1; 4]);
    cable.handle(Instant::ORIGIN, Input::Above(usb::Request::Reconnect));
    while cable.poll_output(Instant::ORIGIN).is_some() {}
    plug(&mut cable, again);
    assert_eq!(written(&mut cable, again, 64, &mut above), [2; 10]);
}
