//! 各组用例共用的工具。
#![allow(dead_code)]

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::IpAddr;

use box_conformance::fake::{cedar, maple, orchid, tulip};
use box_conformance::Veil;
use box_model::video::Size;
use box_types::stream::{ConnId, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Stack, Supply};

pub const WIDE: Size = Size {
    width: 1908,
    height: 672,
};
pub const HD: Size = Size {
    width: 1280,
    height: 720,
};
pub const SMALL: Size = Size {
    width: 800,
    height: 480,
};

/// 手机与转接盒之间、车机与转接盒之间各用一个不同的值改写线上的字节。
pub const TOWARD_PHONE: u8 = 0x5A;
pub const TOWARD_CAR: u8 = 0xC3;

/// 在 `make` 构造的状态机之下垫入一条改写每个字节的链路。
pub fn veiled<M: Machine<Down = Streams>>(
    key: u8,
    make: impl Fn(IpAddr) -> M,
) -> impl Fn(IpAddr) -> Stack<Veil, M> {
    move |peer| Stack::new(Veil::new(key), make(peer))
}

pub fn orchid_source(_phone: IpAddr) -> orchid::Orchid {
    orchid::Orchid::new()
}

pub fn tulip_source(_phone: IpAddr) -> tulip::Tulip {
    tulip::Tulip::new()
}

/// 可输出两种大小的手机。
pub fn tulip_phone(source: IpAddr) -> tulip::Phone {
    tulip::Phone::new(source, vec![SMALL, HD])
}

pub fn maple_sink(_car: IpAddr) -> maple::Maple {
    maple::Maple::new()
}

/// 屏幕为 `HD` 的车机。
pub fn maple_car(sink: IpAddr) -> maple::Car {
    maple::Car::new(sink, HD)
}

/// 可显示两种尺寸、优先选择较宽一种的车机。
pub fn cedar_car(_sink: IpAddr) -> cedar::Car {
    cedar::Car::new(vec![WIDE, HD])
}

/// 故意带有错误的链路：上层一次交出的数据多于下层本次可取走的数据时，无法取走的部分被丢弃。
/// 窗口宽裕时该错误不会显现。
pub struct Clip {
    outputs: VecDeque<OutputOf<Clip>>,
    pulled: Segments,
}

/// 向上层索取时给出的上限：长于虚构协议中最长的消息。
const GENEROUS: usize = 128 * 1024;

impl Machine for Clip {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(notice) => self.outputs.push_back(Output::Above(notice)),
            Input::Above(request) => self.outputs.push_back(Output::Below(request)),
            Input::Tick => {}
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
        above: &mut dyn Supply<ConnId>,
    ) {
        above.pull(lane, GENEROUS, &mut self.pulled);
        self.pulled.transfer(budget, out);
        self.pulled.clear();
    }
}

/// 在 `make` 构造的状态机之下垫入一条 [`Clip`]。
pub fn clipped<M: Machine<Down = Streams>>(
    make: impl Fn(IpAddr) -> M,
) -> impl Fn(IpAddr) -> Stack<Clip, M> {
    move |peer| {
        let clip = Clip {
            outputs: VecDeque::new(),
            pulled: Segments::new(),
        };
        Stack::new(clip, make(peer))
    }
}
