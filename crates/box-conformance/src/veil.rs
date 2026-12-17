use std::collections::VecDeque;
use std::convert::Infallible;

use box_types::stream::{ConnId, Notice, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Pool, Segments, Supply};

/// 一条把每个字节都与一个固定的值异或的链路。两端各叠一条并使用同一个值时，上层收发的字节不变，
/// 线上的字节则完全不同。
///
/// 收到的字节原地改写；待发出的字节属于上层，改写之前先复制到自身的缓冲池中。
pub struct Veil {
    key: u8,
    outputs: VecDeque<OutputOf<Veil>>,
    pool: Pool,
    pulled: Segments,
}

impl Veil {
    pub fn new(key: u8) -> Self {
        Veil {
            key,
            outputs: VecDeque::new(),
            pool: Pool::new(16 * 1024),
            pulled: Segments::new(),
        }
    }
}

impl Machine for Veil {
    type Down = Streams;
    type Up = Streams;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Data { conn, mut bytes }) => {
                for byte in bytes.iter_mut() {
                    *byte ^= self.key;
                }
                self.outputs
                    .push_back(Output::Above(Notice::Data { conn, bytes }));
            }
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
        above.pull(lane, budget, &mut self.pulled);
        if self.pulled.is_empty() {
            return;
        }
        let key = self.key;
        let buffer = self.pool.reserve(self.pulled.bytes());
        for part in self.pulled.parts() {
            buffer.extend(part.iter().map(|byte| byte ^ key));
        }
        out.push(buffer.split().freeze());
        self.pulled.clear();
    }
}
