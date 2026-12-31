use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;

use box_types::panel::{Light, Panel, Pressed};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::Bytes;

/// 按了一次按键时发出的字节。
const PRESS: u8 = b'p';

/// 指示灯的一种状态在连接上的写法。
fn written(light: Light) -> u8 {
    match light {
        Light::Dark => b'd',
        Light::Blinking => b'b',
        Light::Steady => b's',
    }
}

/// 连接上的一个字节所表示的指示灯状态。
fn read(byte: u8) -> Option<Light> {
    [Light::Dark, Light::Blinking, Light::Steady]
        .into_iter()
        .find(|light| written(*light) == byte)
}

/// 把仿真中的连接作为面板，转接盒一端：上方是面板的边界。
///
/// 加入仿真时即在一个端口上等待 [`Finger`] 接入：对方每发来一个表示按键的字节，它报告按了一次；
/// 指示灯此刻的状态在对方接入时告知，此后每次被要求改变时告知。这两个适配器之间的格式只在二者之间使用。
pub struct Faceplate {
    outputs: VecDeque<OutputOf<Faceplate>>,
    /// 指示灯此刻的状态。
    light: Light,
    /// 各条连接上待发出的字节。
    watching: BTreeMap<ConnId, Vec<u8>>,
}

impl Faceplate {
    /// `port` 是等待对方接入的端口。
    pub fn new(port: u16) -> Self {
        let listen = Output::Below(Request::Listen { port });
        Faceplate {
            outputs: VecDeque::from([listen]),
            light: Light::Dark,
            watching: BTreeMap::new(),
        }
    }
}

impl Machine for Faceplate {
    type Down = Streams;
    type Up = Panel;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(light) => {
                self.light = light;
                for unsent in self.watching.values_mut() {
                    unsent.push(written(light));
                }
            }
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.watching.insert(conn, Vec::from([written(self.light)]));
            }
            Input::Below(Notice::Data { bytes, .. }) => {
                let presses = bytes.iter().filter(|byte| **byte == PRESS).count();
                self.outputs
                    .extend((0..presses).map(|_| Output::Above(Pressed)));
            }
            Input::Below(Notice::Closed { conn }) => {
                self.watching.remove(&conn);
            }
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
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
        let Some(unsent) = self.watching.get_mut(&lane) else {
            return;
        };
        let count = budget.min(unsent.len());
        if count > 0 {
            out.push(Bytes::from_iter(unsent.drain(..count)));
        }
    }
}

/// 下达给 [`Finger`] 的命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    /// 接入位于 `to` 的 [`Faceplate`]：此后得知指示灯的状态，可以按键。
    Reach { to: SocketAddr },
    /// 按一次按键。尚未接入时，接入之后按。
    Press,
}

/// 使用者的手与眼：按命令接入 [`Faceplate`]，按它的按键，上报看到的指示灯状态。
#[derive(Default)]
pub struct Finger {
    outputs: VecDeque<OutputOf<Finger>>,
    conn: Option<ConnId>,
    /// 待发出的字节。
    unsent: Vec<u8>,
}

impl Finger {
    pub fn new() -> Self {
        Finger::default()
    }
}

impl Machine for Finger {
    type Down = Streams;
    type Up = Control<Touch, Light>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Touch::Reach { to }) => {
                let request = ConnectRequest(0);
                self.outputs
                    .push_back(Output::Below(Request::Connect { request, to }));
            }
            Input::Above(Touch::Press) => self.unsent.push(PRESS),
            Input::Below(Notice::Connected { conn, .. }) => self.conn = Some(conn),
            Input::Below(Notice::Data { conn, bytes }) => {
                if self.conn == Some(conn) {
                    let seen = bytes.iter().filter_map(|byte| read(*byte));
                    self.outputs.extend(seen.map(Output::Above));
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.conn == Some(conn) {
                    self.conn = None;
                }
            }
            Input::Below(Notice::ConnectFailed { .. } | Notice::Accepted { .. }) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Finger>> {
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
        if self.conn != Some(lane) {
            return;
        }
        let count = budget.min(self.unsent.len());
        if count > 0 {
            out.push(Bytes::from_iter(self.unsent.drain(..count)));
        }
    }
}
