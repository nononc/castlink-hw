//! 虚构的接收端：转接盒主动连接车机，连接失败时稍后重试；车机应答它可显示的几种尺寸，画面直接推送。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_model::audio::{Format, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoWanted};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SinkEnd, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Buf, Bytes, BytesMut};

use super::{get_format, get_size, key_code, key_of, lane_code, lane_of, put_format, put_plan};
use crate::channel::Channel;

/// 车机等待转接盒连接的端口。
pub const PORT: u16 = 7400;
/// 连接失败或断开之后，间隔该时长重新连接。
pub const RETRY: Duration = Duration::from_secs(1);
pub const MEDIA: [Format; 2] = [
    Format {
        sample_rate: 44_100,
        channels: 2,
    },
    Format {
        sample_rate: 48_000,
        channels: 2,
    },
];

const WANTS: u8 = 1;
const DARK: u8 = 2;
const HIDDEN: u8 = 3;
const KNOB: u8 = 4;
const BUTTON: u8 = 5;
const GONE: u8 = 6;
const HELLO: u8 = 51;
const GO: u8 = 52;
const VIDEO: u8 = 53;
const SOUND_ON: u8 = 54;
const SOUND: u8 = 55;
const SOUND_OFF: u8 = 56;
const FINISH: u8 = 57;
const QUIETER: u8 = 58;

/// 转接盒中朝车机的一面。
pub struct Cedar {
    outputs: VecDeque<OutputOf<Cedar>>,
    car: SocketAddr,
    channel: Channel,
    /// 最近一次的参数集，随每个关键帧一同发送。
    parameter_sets: Bytes,
    /// 到达该时刻时重新连接车机。
    retry: Option<Instant>,
    /// 本次投屏已有画面发给车机，并已向上层报告。
    delivered: bool,
}

impl Cedar {
    /// `car` 是车机的地址。
    pub fn new(car: IpAddr) -> Self {
        let mut cedar = Cedar {
            outputs: VecDeque::new(),
            car: SocketAddr::new(car, PORT),
            channel: Channel::new(),
            parameter_sets: Bytes::new(),
            retry: None,
            delivered: false,
        };
        cedar.dial();
        cedar
    }

    fn dial(&mut self) {
        self.retry = None;
        self.outputs.push_back(Output::Below(Request::Connect {
            request: ConnectRequest(0),
            to: self.car,
        }));
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn feedback(&mut self, feedback: Feedback) {
        self.report(SinkNotice::Feedback(feedback));
    }

    /// 与车机的连接到此结束，稍后重新连接。
    fn end(&mut self, now: Instant, reason: EndReason) {
        if let Some(conn) = self.channel.conn() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
        self.channel.detach();
        self.retry = Some(now + RETRY);
        self.delivered = false;
        self.report(SinkNotice::Ended(reason));
    }

    fn start(&mut self, plan: &Plan) {
        if let Some(video) = plan.video {
            self.channel
                .send(GO, &[&put_plan(video.size, video.frame_rate)]);
        }
    }

    fn content(&mut self, content: Content) {
        match content {
            Content::VideoConfig(config) => self.parameter_sets = config.parameter_sets,
            Content::Video(frame) => {
                if frame.keyframe {
                    self.channel
                        .send(VIDEO, &[&[1], &self.parameter_sets, &frame.data]);
                } else {
                    self.channel.send(VIDEO, &[&[0], &frame.data]);
                }
                if !self.delivered {
                    self.delivered = true;
                    self.report(SinkNotice::Progress(Progress::FirstPicture));
                }
            }
            Content::AudioStart { lane, format } => {
                self.channel
                    .send(SOUND_ON, &[&[lane_code(lane)], &put_format(format)]);
            }
            Content::Audio(audio) => {
                self.channel
                    .send(SOUND, &[&[lane_code(audio.lane)], &audio.data]);
            }
            Content::AudioStop { lane } => self.channel.send(SOUND_OFF, &[&[lane_code(lane)]]),
            Content::Duck(duck) => self.channel.send(QUIETER, &[&[duck.percent]]),
            Content::MicrophoneOpen { .. } | Content::MicrophoneClose => {}
        }
    }

    fn wants(mut body: BytesMut) -> Option<SinkOffer> {
        let count = body.try_get_u8().ok()?;
        let sizes: Option<Vec<Size>> = (0..count).map(|_| get_size(&mut body)).collect();
        Some(SinkOffer {
            video: Some(VideoWanted {
                codecs: vec![Codec::H264],
                sizes: sizes?,
                max_frame_rate: 30,
            }),
            audio: PerLane {
                media: MEDIA.to_vec(),
                ..PerLane::default()
            },
            microphone: Vec::new(),
            inputs: InputKinds {
                keys: true,
                rotary: true,
                ..InputKinds::default()
            },
        })
    }

    fn message(&mut self, now: Instant, kind: u8, mut body: BytesMut) -> Option<()> {
        match kind {
            WANTS => {
                let offer = Cedar::wants(body)?;
                self.report(SinkNotice::Offer(offer));
            }
            DARK => {
                let appearance = match body.try_get_u8().ok()? {
                    0 => Appearance::Day,
                    _ => Appearance::Night,
                };
                self.feedback(Feedback::Appearance(appearance));
            }
            HIDDEN => {
                let presence = match body.try_get_u8().ok()? {
                    0 => Presence::Shown,
                    _ => Presence::Hidden,
                };
                self.feedback(Feedback::Presence(presence));
            }
            KNOB => {
                let turn = match body.try_get_u8().ok()? {
                    0 => Turn::Clockwise,
                    _ => Turn::CounterClockwise,
                };
                self.feedback(Feedback::Input(Entered::Rotary(turn)));
            }
            BUTTON => {
                let key = key_of(body.try_get_u8().ok()?)?;
                let pressed = body.try_get_u8().ok()? != 0;
                self.feedback(Feedback::Input(Entered::Key { key, pressed }));
            }
            GONE => self.end(now, EndReason::PeerClosed),
            _ => return None,
        }
        Some(())
    }
}

impl Machine for Cedar {
    type Down = Streams;
    type Up = SinkEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Connected { conn, .. }) => {
                self.channel.attach(conn);
                self.channel.send(HELLO, &[]);
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.retry = Some(now + RETRY),
            Input::Below(Notice::Data { conn, bytes }) if self.channel.is(conn) => {
                self.channel.received(bytes);
                while let Some((kind, body)) = self.channel.next() {
                    if self.message(now, kind, body).is_none() {
                        self.end(now, EndReason::Internal);
                    }
                }
            }
            Input::Below(Notice::Closed { conn }) if self.channel.is(conn) => {
                self.channel.detach();
                self.end(now, EndReason::PeerClosed);
            }
            Input::Above(SinkRequest::Start(plan)) => self.start(&plan),
            Input::Above(SinkRequest::Stop(_)) => {
                self.delivered = false;
                self.channel.send(FINISH, &[]);
            }
            Input::Above(SinkRequest::Content(content)) => self.content(content),
            Input::Tick => {
                if self.retry.is_some_and(|at| now >= at) {
                    self.dial();
                }
            }
            Input::Below(_) => {}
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
        if let Some(close) = self.channel.transmit(lane, budget, out) {
            self.outputs.push_back(Output::Below(close));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.retry
    }
}

/// 虚拟车机。
pub struct Car {
    outputs: VecDeque<OutputOf<Car>>,
    sizes: Vec<Size>,
    channel: Channel,
    /// 车机已出现，可以投屏。
    present: bool,
    /// 转接盒已发送问候。
    greeted: bool,
}

impl Car {
    /// `sizes` 是该车机可显示的画面大小，按优先顺序排列。
    pub fn new(sizes: Vec<Size>) -> Self {
        Car {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            sizes,
            channel: Channel::new(),
            present: false,
            greeted: false,
        }
    }

    fn report(&mut self, event: CarEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    /// 转接盒已发送问候且车机可以投屏时，报告可显示的大小。
    fn announce(&mut self) {
        if !(self.present && self.greeted) {
            return;
        }
        let mut body = vec![self.sizes.len() as u8];
        for size in &self.sizes {
            body.extend_from_slice(&size.width.to_be_bytes());
            body.extend_from_slice(&size.height.to_be_bytes());
        }
        self.channel.send(WANTS, &[&body]);
    }

    fn command(&mut self, command: CarCommand) {
        match command {
            CarCommand::Arrive => {
                self.present = true;
                self.announce();
            }
            CarCommand::Press { key, pressed } => {
                if let Some(code) = key_code(key) {
                    self.channel.send(BUTTON, &[&[code, u8::from(pressed)]]);
                }
            }
            CarCommand::Turn(turn) => {
                self.channel
                    .send(KNOB, &[&[u8::from(turn == Turn::CounterClockwise)]]);
            }
            CarCommand::Dark(dark) => self.channel.send(DARK, &[&[u8::from(dark)]]),
            CarCommand::Hide(hidden) => self.channel.send(HIDDEN, &[&[u8::from(hidden)]]),
            CarCommand::Leave => {
                self.channel.send(GONE, &[]);
                self.channel.close_when_sent();
                self.present = false;
                self.greeted = false;
            }
            CarCommand::Tap { .. }
            | CarCommand::Hold(_)
            | CarCommand::Speak(_)
            | CarCommand::Busy { .. } => {}
        }
    }

    fn message(&mut self, kind: u8, mut body: BytesMut) -> Option<()> {
        match kind {
            HELLO => {
                self.greeted = true;
                self.announce();
            }
            GO => self.report(CarEvent::Began {
                size: get_size(&mut body)?,
            }),
            VIDEO => self.report(CarEvent::Picture {
                keyframe: body.try_get_u8().ok()? != 0,
                data: body.to_vec(),
            }),
            SOUND_ON => self.report(CarEvent::SoundStarted {
                lane: lane_of(body.try_get_u8().ok()?)?,
                format: get_format(&mut body)?,
            }),
            SOUND => self.report(CarEvent::Sound {
                lane: lane_of(body.try_get_u8().ok()?)?,
                data: body.to_vec(),
            }),
            SOUND_OFF => self.report(CarEvent::SoundStopped {
                lane: lane_of(body.try_get_u8().ok()?)?,
            }),
            QUIETER => self.report(CarEvent::Quieted(body.try_get_u8().ok()?)),
            FINISH => {
                self.report(CarEvent::Ended);
                self.announce();
            }
            _ => return None,
        }
        Some(())
    }
}

impl Machine for Car {
    type Down = Streams;
    type Up = Control<CarCommand, CarEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => self.command(command),
            Input::Below(Notice::Accepted { conn, .. }) => {
                if self.channel.conn().is_some() {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                } else {
                    self.channel.attach(conn);
                }
            }
            Input::Below(Notice::Data { conn, bytes }) if self.channel.is(conn) => {
                self.channel.received(bytes);
                while let Some((kind, body)) = self.channel.next() {
                    self.message(kind, body);
                }
            }
            Input::Below(Notice::Closed { conn }) if self.channel.is(conn) => {
                self.channel.detach();
                self.greeted = false;
                self.report(CarEvent::Gone);
            }
            Input::Below(_) | Input::Tick => {}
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
        if let Some(close) = self.channel.transmit(lane, budget, out) {
            self.outputs.push_back(Output::Below(close));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::super::testing::{message, plan, survives_any_short_message};
    use super::*;

    #[test]
    fn no_short_message_of_any_kind_brings_the_sink_down() {
        let fresh = || Cedar::new(Ipv4Addr::new(192, 0, 2, 1).into());
        let wants = message(WANTS, &[1, 5, 0, 2, 208]);

        survives_any_short_message(fresh, &[], Vec::new);
        survives_any_short_message(fresh, &wants, || vec![SinkRequest::Start(plan())]);
    }
}
