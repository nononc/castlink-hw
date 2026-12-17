//! 虚拟车机：按车机一侧的行为实现的对端，供仿真与用例使用，不用于设备。
//!
//! 它提供建网服务，等待手机接入。对手机写入的块，它按简单的方式接收：一块以帧头开头时丢弃先前缓存的内容，
//! 缓存达到一帧的长度时取走，其余不保留。收到的内容不是手机会写入的形式时予以丢弃。
//! 它提供哪些特征、如何应答由 [`Manner`] 决定。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::time::Duration;

use box_types::attribute::peripheral::{Notice, Request};
use box_types::attribute::{Characteristic, Peripheral};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::{Bytes, BytesMut};

use super::message::{
    status, BuildNet, CarAddress, CarInfo, CarNetwork, FromCar, FromPhone, Password, ACKNOWLEDGED,
};
use super::negotiator::BIND_NOTICE;
use super::wire::{
    encode, Event as Reassembled, Frame, Reassembler, Wiring, B362, B363, B364, HEAD, SERVICE,
};

/// 车机提供的特征。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 一条既写入又通知的特征，内容经变换。
    Single,
    /// 一条写入、另一条通知，内容原样传输。
    Split,
    /// 另一条既写入又通知的特征，内容原样传输。
    Shared,
}

impl Layout {
    pub fn characteristics(self) -> Vec<Characteristic> {
        let found = |uuid, notifies, writes| Characteristic {
            uuid,
            notifies,
            writes,
        };
        match self {
            Layout::Single => vec![found(B364, true, true)],
            Layout::Split => vec![found(B363, false, true), found(B364, true, false)],
            Layout::Shared => vec![found(B362, true, true)],
        }
    }

    /// 手机面对如此提供的特征时应当选定的连接方式。
    pub fn wiring(self) -> Wiring {
        match self {
            Layout::Single => Wiring::Transformed {
                characteristic: B364,
            },
            Layout::Split => Wiring::Plain {
                write: B363,
                notify: B364,
            },
            Layout::Shared => Wiring::Plain {
                write: B362,
                notify: B362,
            },
        }
    }
}

/// 该车机对待手机的方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manner {
    pub layout: Layout,
    /// 推送给手机的每一段的字节数上限。
    pub notify_chunk: usize,
    /// 连接建立之后间隔该时长推送一条不成帧的通知。`None` 表示不推送。
    pub binds_after: Option<Duration>,
    /// 手机自报身份之后只应答一个确认，不应答能力。
    pub acknowledges: bool,
    /// 应答能力时附带的能力位。`None` 表示不带该项。
    pub support_function: Option<i64>,
    /// 先后各次建网请求应答的状态，用完之后重复最后一个。为空时不应答。
    pub statuses: Vec<i64>,
    /// 状态为「要求手机连接」时附带的热点。
    pub network: Option<CarNetwork>,
    /// 收到手机的热点之后推送的自身地址。`None` 表示不推送。
    pub address: Option<Ipv4Addr>,
}

impl Default for Manner {
    /// 只有一条特征，每段 20 字节，连接建立 1.5 秒后推送该通知，只应答确认，
    /// 第一次建网请求即给出热点；收到手机的热点之后报告自身的地址。
    fn default() -> Self {
        Manner {
            layout: Layout::Single,
            notify_chunk: 20,
            binds_after: Some(Duration::from_millis(1500)),
            acknowledges: true,
            support_function: Some(3),
            statuses: vec![status::NEEDS_PHONE_TO_JOIN],
            network: Some(CarNetwork {
                ssid: Some(String::from("CarAP-1234")),
                password: Some(Password(String::from("car-secret-1"))),
                auth: Some(String::from("WPA2")),
                mac: Some(String::from("02:00:00:00:12:34")),
                name: Some(String::from("DemoHU")),
                mode: Some(1),
            }),
            address: Some(Ipv4Addr::new(192, 168, 43, 1)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 原样推送一段字节，按每段的上限切分。
    Push(Bytes),
    /// 断开已接入的手机。
    HangUp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 手机已接入。
    Connected,
    /// 已收齐手机的一条报文。
    Heard(FromPhone),
    /// 缓存达到一帧长度的字节不是手机会写入的形式，已丢弃。
    Discarded,
    /// 手机已断开。
    Disconnected,
}

/// 虚拟车机的状态机。
pub struct Car {
    manner: Manner,
    outputs: VecDeque<OutputOf<Car>>,
    /// 手机已写入而尚不足一帧的字节。
    buffer: Vec<u8>,
    /// 已收到的建网请求的次数。
    asked: usize,
    /// 到达该时刻时推送不成帧的通知。
    bind_at: Option<Instant>,
}

impl Car {
    pub fn new(manner: Manner) -> Self {
        let serve = Request::Serve {
            service: SERVICE,
            characteristics: manner.layout.characteristics(),
        };
        Car {
            manner,
            outputs: VecDeque::from([Output::Below(serve)]),
            buffer: Vec::new(),
            asked: 0,
            bind_at: None,
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn notify(&mut self, value: &[u8]) {
        self.outputs.push_back(Output::Below(Request::Notify {
            characteristic: self.manner.layout.wiring().notify(),
            value: Bytes::copy_from_slice(value),
        }));
    }

    /// 按每段的上限把一串字节推送给手机。
    fn push(&mut self, bytes: &[u8]) {
        for piece in bytes.chunks(self.manner.notify_chunk.max(1)) {
            self.notify(piece);
        }
    }

    fn send(&mut self, frame: &Frame) {
        let mut wire = BytesMut::new();
        if encode(frame, self.manner.layout.wiring().coding(), &mut wire).is_ok() {
            self.push(&wire);
        }
    }

    fn answer(&mut self, message: &FromPhone) {
        match message {
            FromPhone::ClientInfo { .. } => {
                let mut frame = FromCar::CarInfo(CarInfo {
                    identifier: Some(String::from("HU-0001-TEST")),
                    support_function: self.manner.support_function,
                    sdk: Some(2),
                })
                .frame();
                if self.manner.acknowledges {
                    frame.command = ACKNOWLEDGED;
                }
                self.send(&frame);
            }
            FromPhone::BuildNet => {
                let last = self.manner.statuses.len().saturating_sub(1);
                let Some(status) = self.manner.statuses.get(self.asked.min(last)).copied() else {
                    return;
                };
                self.asked += 1;
                let joins = status == status::NEEDS_PHONE_TO_JOIN;
                let reply = BuildNet {
                    status: Some(status),
                    phone_ap_frequency: (status == status::USES_PHONE_ACCESS_POINT).then_some(5745),
                    network: self.manner.network.clone().filter(|_| joins),
                };
                self.send(&FromCar::BuildNet(reply).frame());
            }
            FromPhone::AccessPoint(_) => {
                if let Some(address) = self.manner.address {
                    let address = CarAddress {
                        name: Some(String::from("wlan0")),
                        ip: Some(alloc::format!("{address}")),
                        mask: Some(String::from("255.255.255.0")),
                    };
                    self.send(&FromCar::Addresses(vec![address]).frame());
                }
            }
        }
    }

    /// 手机写入一块。
    fn written(&mut self, value: &[u8]) {
        if value.first() == Some(&HEAD) {
            self.buffer.clear();
        }
        self.buffer.extend_from_slice(value);
        let Some(length) = self.buffer.get(2).copied() else {
            return;
        };
        let total = usize::from(length) + 1;
        if self.buffer.len() < total {
            return;
        }
        self.buffer.truncate(total);
        let mut reassembled = Vec::new();
        Reassembler::new().receive(&self.buffer, &mut reassembled);
        self.buffer.clear();
        let heard = match reassembled.as_slice() {
            [Reassembled::Frame(frame)] => {
                FromPhone::read(frame.clone(), self.manner.layout.wiring().coding())
            }
            _ => None,
        };
        match heard {
            Some(message) => {
                self.answer(&message);
                self.report(Event::Heard(message));
            }
            None => self.report(Event::Discarded),
        }
    }
}

impl Machine for Car {
    type Down = Peripheral;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Push(bytes)) => self.push(&bytes),
            Input::Above(Command::HangUp) => {
                self.bind_at = None;
                self.outputs.push_back(Output::Below(Request::Disconnect));
            }
            Input::Below(Notice::Connected) => {
                self.buffer.clear();
                self.asked = 0;
                self.bind_at = self.manner.binds_after.map(|after| now + after);
                self.report(Event::Connected);
            }
            Input::Below(Notice::Written {
                characteristic,
                value,
            }) => {
                if self.manner.layout.wiring().write() == characteristic {
                    self.written(&value);
                }
            }
            Input::Below(Notice::Disconnected) => {
                self.bind_at = None;
                self.report(Event::Disconnected);
            }
            Input::Below(Notice::Subscribed { .. }) => {}
            Input::Tick => {
                if self.bind_at.is_some_and(|at| now >= at) {
                    self.bind_at = None;
                    self.notify(BIND_NOTICE);
                }
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.bind_at
    }
}
