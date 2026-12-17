//! 违反状态机接口约定的状态机必须被仿真立即指出。

mod support;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use std::convert::Infallible;

use box_sim::Sim;
use box_types::stream::{ConnId, Request, Streams};
use box_types::{Control, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use support::{pattern, Client, ClientCommand, PORT};

/// 按给定的方式违反约定。
enum Fault {
    /// 交出的字节多于运行环境允许的数量。
    Overrun,
    /// 每次被询问时都仍有动作。
    EndlessOutputs,
    /// 始终要求在过去的时刻唤醒。
    StaleWake,
    /// 同一个端口监听两次。
    DoubleListen,
    /// 关闭一条不存在的连接。
    CloseUnknown,
}

struct Faulty {
    fault: Fault,
    outputs: VecDeque<OutputOf<Faulty>>,
}

impl Faulty {
    fn new(fault: Fault) -> Self {
        let listen = || Output::Below(Request::Listen { port: PORT });
        let outputs = match fault {
            Fault::DoubleListen => VecDeque::from([listen(), listen()]),
            Fault::CloseUnknown => {
                VecDeque::from([Output::Below(Request::Close { conn: ConnId(9) })])
            }
            _ => VecDeque::from([listen()]),
        };
        Faulty { fault, outputs }
    }
}

impl Machine for Faulty {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, _input: InputOf<Self>) {}

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        match self.fault {
            Fault::EndlessOutputs => Some(Output::Above(())),
            _ => self.outputs.pop_front(),
        }
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        _conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if let Fault::Overrun = self.fault {
            out.push(pattern(budget + 1));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        match self.fault {
            Fault::StaleWake => Some(Instant::ORIGIN),
            _ => None,
        }
    }
}

fn connect_to(fault: Fault) {
    let mut sim = Sim::new(1);
    let faulty = sim.add_node("faulty", Faulty::new(fault));
    let address = SocketAddr::new(sim.address(faulty.id()), PORT);
    let client = sim.add_node("client", Client::new(address, pattern(8)));
    sim.command(client, ClientCommand::Start);
    sim.run_for(Duration::from_secs(1));
}

#[test]
#[should_panic(expected = "状态机「faulty」一次交出 65537 字节，超出允许的 65536 字节")]
fn handing_out_more_than_the_budget_is_reported() {
    connect_to(Fault::Overrun);
}

#[test]
#[should_panic(expected = "无法收敛")]
fn a_machine_that_never_runs_out_of_outputs_is_reported() {
    let mut sim = Sim::new(1);
    sim.add_node("faulty", Faulty::new(Fault::EndlessOutputs));
}

#[test]
#[should_panic(expected = "反复要求立即唤醒")]
fn a_machine_that_keeps_asking_to_be_woken_in_the_past_is_reported() {
    let mut sim = Sim::new(1);
    sim.add_node("faulty", Faulty::new(Fault::StaleWake));
    sim.run_for(Duration::from_secs(1));
}

#[test]
#[should_panic(expected = "重复监听端口")]
fn listening_twice_on_one_port_is_reported() {
    let mut sim = Sim::new(1);
    sim.add_node("faulty", Faulty::new(Fault::DoubleListen));
}

#[test]
#[should_panic(expected = "关闭不存在的连接")]
fn closing_an_unknown_connection_is_reported() {
    let mut sim = Sim::new(1);
    sim.add_node("faulty", Faulty::new(Fault::CloseUnknown));
}
