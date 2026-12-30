use std::convert::Infallible;

use box_types::radio::{Radio, Request};
use box_types::{Input, InputOf, Instant, Machine, Nothing, OutputOf};

/// 仿真中与投屏共用射频的其他无线电：上方是射频的边界，下方没有边界。
///
/// 它只记录收到的各项要求及其时刻，用例据此核对何时要求了安静、何时要求了恢复。
#[derive(Default)]
pub struct Quietable {
    heard: Vec<(Instant, Request)>,
}

impl Quietable {
    pub fn new() -> Self {
        Quietable::default()
    }

    /// 至今收到的各项要求及其时刻，按先后。
    pub fn heard(&self) -> &[(Instant, Request)] {
        &self.heard
    }

    /// 至今收到的各项要求，按先后。
    pub fn asked(&self) -> Vec<Request> {
        self.heard.iter().map(|(_, request)| *request).collect()
    }
}

impl Machine for Quietable {
    type Down = Nothing;
    type Up = Radio;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(request) => self.heard.push((now, request)),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        None
    }
}
