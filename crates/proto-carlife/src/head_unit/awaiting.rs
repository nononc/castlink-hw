//! 等待数据报的虚拟车机：经 Wi‑Fi 传输时车机不主动连接。
//!
//! 它被要求出现时在数据报端口（[`beacon::PORT`]）上等待。收到一个数据报时，它把发出该数据报的地址当作手机，
//! 连接该地址上的六个端口；数据报的内容不被查看。它正在连接或已经连接时到达的数据报不作处理；
//! 连接断开之后继续等待，直到被要求离开。
//!
//! 下方左边是字节流，右边是数据报；上方是各协议的虚拟对端共用的命令与事件。其余各项同 [`HeadUnit`]。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr};

use box_model::peer::{CarCommand, CarEvent};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, Streams};
use box_types::{
    Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
};

use super::{HeadUnit, Manner};
use crate::beacon;

/// 等待数据报的虚拟 CarLife 车机。
pub struct Awaiting {
    car: HeadUnit,
    /// 对数据报端口的要求。
    outputs: VecDeque<datagram::Request>,
    /// 正在数据报端口上等待。
    listening: bool,
}

impl Awaiting {
    pub fn new(manner: Manner) -> Self {
        Awaiting {
            car: HeadUnit::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), manner),
            outputs: VecDeque::new(),
            listening: false,
        }
    }

    /// 其中的虚拟车机。
    pub fn car(&self) -> &HeadUnit {
        &self.car
    }

    /// 开始或停止在数据报端口上等待。
    fn listen(&mut self, listening: bool) {
        if core::mem::replace(&mut self.listening, listening) == listening {
            return;
        }
        let port = beacon::PORT;
        self.outputs.push_back(match listening {
            true => datagram::Request::Bind { port },
            false => datagram::Request::Unbind { port },
        });
    }

    /// 一个数据报到达：正在等待时连接发出它的地址。已在连接或已连接时车机不作处理。
    fn heard(&mut self, from: IpAddr) {
        if self.listening {
            self.car.arrive_at(from);
        }
    }
}

impl Machine for Awaiting {
    type Down = Both<Streams, Datagrams>;
    type Up = Control<CarCommand, CarEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(CarCommand::Arrive) => self.listen(true),
            Input::Above(CarCommand::Leave) => {
                self.listen(false);
                self.car.handle(now, Input::Above(CarCommand::Leave));
            }
            Input::Above(command) => self.car.handle(now, Input::Above(command)),
            Input::Below(Either::Left(notice)) => self.car.handle(now, Input::Below(notice)),
            Input::Below(Either::Right(datagram::Notice::Received { from, .. })) => {
                self.heard(from.ip());
            }
            Input::Tick => self.car.handle(now, Input::Tick),
            Input::Done(never) => match never {},
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.car.next_wake()
    }

    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>> {
        if let Some(request) = self.outputs.pop_front() {
            return Some(Output::Below(Either::Right(request)));
        }
        Some(match self.car.poll_output(now)? {
            Output::Below(request) => Output::Below(Either::Left(request)),
            Output::Above(event) => Output::Above(event),
            Output::Job(never) => match never {},
        })
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: Either<ConnId, Infallible>,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<Infallible>,
    ) {
        let Either::Left(conn) = lane;
        self.car.poll_transmit(now, conn, budget, out, above);
    }

    fn check(&self) -> Result<(), String> {
        self.car.check()
    }
}
