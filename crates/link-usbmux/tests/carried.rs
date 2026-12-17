//! 复用通道之上的协议不作任何改动：一个等待车机连接的虚构接收端，其下方换为「USB 线缆加复用通道」，
//! 车机一侧换为虚拟主机，仍然通过各个一致性场景。线缆再窄，包的划分也不随之改变。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_conformance::fake::{maple, orchid};
use box_conformance::model::audio::Lane;
use box_conformance::model::video::Size;
use box_conformance::suite;
use box_sim::{Cable, LinkProfile, Sim, Step};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Stack, Supply,
};
use bytes::Bytes;
use link_usbmux::device::Device;
use link_usbmux::host::Host;

/// 线缆在仿真中占用的端口。
const CABLE: u16 = 9;
const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

/// 转接盒中的接收端：最下方是线缆，其上是复用通道的设备一侧，再上方是接收端本身。
fn sink(_car: IpAddr) -> Stack<Stack<Cable, Device>, maple::Maple> {
    Stack::new(
        Stack::new(Cable::new(CABLE), Device::new()),
        maple::Maple::new(),
    )
}

/// 车机：虚拟主机经线缆连接转接盒，车机的协议叠在其上。
fn car(sink: IpAddr) -> Stack<Host, maple::Car> {
    Stack::new(
        Host::new(SocketAddr::new(sink, CABLE)),
        maple::Car::new(sink, SCREEN),
    )
}

#[test]
fn a_sink_keeps_to_the_agreement_when_the_car_reaches_it_through_the_multiplexer() {
    suite::sink(car, sink);
}

#[test]
fn a_pair_runs_the_same_when_the_car_side_goes_through_the_multiplexer() {
    let boxed = suite::assembled(|_| orchid::Orchid::new(), sink);
    let joined = suite::pair(orchid::Phone::new, car, boxed);

    assert_eq!(
        joined,
        suite::Joined {
            size: SCREEN,
            sound: Some((Lane::Media, orchid::MEDIA)),
            microphone: false,
        }
    );
}

#[test]
fn a_pair_starts_again_after_garbled_bytes_and_cut_connections_on_the_multiplexer() {
    let boxed = suite::assembled(|_| orchid::Orchid::new(), sink);
    suite::disturbed(orchid::Phone::new, car, boxed);
}

/// 复用通道上被连接的端口。
const ECHO: u16 = 7;

/// 设备上的服务：在 [`ECHO`] 端口上等待连接，把收到的字节原样发回。
#[derive(Default)]
struct Echo {
    outputs: VecDeque<OutputOf<Echo>>,
    pending: Segments,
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

/// 主机上的程序：连接设备上的 [`ECHO`] 端口，发出一段字节，上报发回的字节数。
struct Caller {
    outputs: VecDeque<OutputOf<Caller>>,
    conn: Option<ConnId>,
    pending: Segments,
}

impl Machine for Caller {
    type Down = Streams;
    type Up = Control<Infallible, usize>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Connected { conn, .. }) => self.conn = Some(conn),
            Input::Below(Notice::Data { bytes, .. }) => {
                self.outputs.push_back(Output::Above(bytes.len()));
            }
            _ => {}
        }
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

#[test]
fn however_narrow_the_cable_a_packet_is_a_whole_transfer_and_the_headers_stay_a_small_share() {
    const PAYLOAD: usize = 4_000;
    // 线缆每次只容一个字节通过，窗口最窄。
    let mut sim = Sim::new(3);
    sim.set_default_profile(LinkProfile::HARSHEST);
    sim.set_trace_limit(1 << 20);
    let listening = VecDeque::from([Output::Below(Request::Listen { port: ECHO })]);
    let echo = Echo {
        outputs: listening,
        pending: Segments::new(),
    };
    let device = sim.add_node(
        "device",
        Stack::new(Stack::new(Cable::new(CABLE), Device::new()), echo),
    );
    let at = sim.address(device.id());
    let mut pending = Segments::new();
    pending.push(Bytes::from(vec![0x5A; PAYLOAD]));
    let dialing = Output::Below(Request::Connect {
        request: ConnectRequest(1),
        to: SocketAddr::new(at, ECHO),
    });
    let caller = Caller {
        outputs: VecDeque::from([dialing]),
        conn: None,
        pending,
    };
    let host = sim.add_node(
        "host",
        Stack::new(Host::new(SocketAddr::new(at, CABLE)), caller),
    );

    sim.run_for(Duration::from_secs(20));

    // 全部字节经复用通道到达设备并原样发回。
    assert_eq!(sim.take_events(host).iter().sum::<usize>(), PAYLOAD);
    // 线缆上两个方向各自写出的字节数：载荷之外只有版本的商定、连接的建立与为数不多的确认。
    // 每个包若按线缆此刻可以写入的字节数划分，每个字节的载荷将各带一份包头，总数将是载荷的数十倍。
    let written = |node| {
        let sent = sim.trace().of(node).filter_map(|entry| match entry.step {
            Step::Sent { len, .. } => Some(len),
            _ => None,
        });
        sent.sum::<u64>() as usize
    };
    for (side, total) in [("主机", written(host.id())), ("设备", written(device.id()))] {
        assert!(
            (PAYLOAD..PAYLOAD + 1_024).contains(&total),
            "{side}写出 {total} 个字节"
        );
    }
}
