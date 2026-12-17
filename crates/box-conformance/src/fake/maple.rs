//! 虚构的接收端：车机连接转接盒，报告屏幕的尺寸，然后逐帧请求画面。
//! 它送来触控与麦克风的声音，并报告某一路声音此刻能否播放。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use box_model::audio::{Format, MicrophoneAudio, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoWanted};
use box_model::endpoint::{Content, Feedback, SinkEnd, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Point, Ratio, Touch};
use box_model::peer::{CarCommand, CarEvent};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoFrame};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Buf, Bytes, BytesMut};

use super::{get_format, get_size, lane_code, lane_of, phase_code, phase_of, put_format, put_plan};
use crate::channel::Channel;

/// 转接盒等待车机连接的端口。
pub const PORT: u16 = 7300;
/// 车机未及请求时，为它缓存的帧数上限。
pub const BACKLOG: usize = 3;
pub const MEDIA: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
pub const GUIDANCE: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
pub const MICROPHONE: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

const SCREEN: u8 = 1;
const NEXT: u8 = 2;
const TAP: u8 = 3;
const VOICE: u8 = 4;
const BYE: u8 = 5;
const BUSY: u8 = 6;
const BEGIN: u8 = 41;
const PICTURE: u8 = 42;
const TONE_ON: u8 = 43;
const TONE: u8 = 44;
const TONE_OFF: u8 = 45;
const LISTEN: u8 = 46;
const END: u8 = 47;

/// 转接盒中朝车机的一面。
pub struct Maple {
    outputs: VecDeque<OutputOf<Maple>>,
    channel: Channel,
    /// 车机报告的屏幕大小。
    screen: Option<Size>,
    /// 最近一次的参数集，随每个关键帧一同发送。
    parameter_sets: Bytes,
    /// 已到达、车机尚未请求的帧。
    backlog: VecDeque<VideoFrame>,
    /// 车机已请求、尚未发送的帧数。
    wanted: u32,
    /// 因缓存已满丢弃过帧：在下一个关键帧之前，其他帧均无用。
    awaiting_keyframe: bool,
    /// 本次投屏已有画面发给车机，并已向上层报告。
    delivered: bool,
}

impl Maple {
    pub fn new() -> Self {
        Maple {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            channel: Channel::new(),
            screen: None,
            parameter_sets: Bytes::new(),
            backlog: VecDeque::new(),
            wanted: 0,
            awaiting_keyframe: false,
            delivered: false,
        }
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn feedback(&mut self, feedback: Feedback) {
        self.report(SinkNotice::Feedback(feedback));
    }

    fn reset(&mut self) {
        self.screen = None;
        self.backlog.clear();
        self.wanted = 0;
        self.awaiting_keyframe = false;
        self.delivered = false;
    }

    fn end(&mut self, reason: EndReason) {
        if let Some(conn) = self.channel.conn() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
        self.channel.detach();
        self.reset();
        self.report(SinkNotice::Ended(reason));
    }

    fn offer(screen: Size, frame_rate: u8) -> SinkOffer {
        SinkOffer {
            video: Some(VideoWanted {
                codecs: vec![Codec::H264],
                sizes: vec![screen],
                max_frame_rate: frame_rate,
            }),
            audio: PerLane {
                media: vec![MEDIA],
                guidance: vec![GUIDANCE],
                ..PerLane::default()
            },
            microphone: vec![MICROPHONE],
            inputs: InputKinds {
                touch: true,
                ..InputKinds::default()
            },
        }
    }

    fn start(&mut self, plan: &Plan) {
        if let Some(video) = plan.video {
            self.channel
                .send(BEGIN, &[&put_plan(video.size, video.frame_rate)]);
        }
        self.backlog.clear();
        self.awaiting_keyframe = false;
    }

    /// 缓存一帧。缓存已满时丢弃已缓存的全部帧，向手机请求一个关键帧，此后只等待关键帧。
    fn queue(&mut self, frame: VideoFrame) {
        if self.awaiting_keyframe && !frame.keyframe {
            return;
        }
        if self.backlog.len() == BACKLOG {
            self.backlog.clear();
            if !frame.keyframe {
                self.awaiting_keyframe = true;
                self.feedback(Feedback::KeyframeNeeded);
                return;
            }
        }
        self.awaiting_keyframe = false;
        self.backlog.push_back(frame);
    }

    /// 车机已请求而尚未发送的帧，此时有可用的帧即发送。
    fn serve(&mut self) {
        while self.wanted > 0 {
            let Some(frame) = self.backlog.pop_front() else {
                return;
            };
            if frame.keyframe {
                self.channel
                    .send(PICTURE, &[&[1], &self.parameter_sets, &frame.data]);
            } else {
                self.channel.send(PICTURE, &[&[0], &frame.data]);
            }
            self.wanted -= 1;
            if !self.delivered {
                self.delivered = true;
                self.report(SinkNotice::Progress(Progress::FirstPicture));
            }
        }
    }

    fn content(&mut self, content: Content) {
        match content {
            Content::VideoConfig(config) => self.parameter_sets = config.parameter_sets,
            Content::Video(frame) => {
                self.queue(frame);
                self.serve();
            }
            Content::AudioStart { lane, format } => {
                self.channel
                    .send(TONE_ON, &[&[lane_code(lane)], &put_format(format)]);
            }
            Content::Audio(audio) => {
                self.channel
                    .send(TONE, &[&[lane_code(audio.lane)], &audio.data]);
            }
            Content::AudioStop { lane } => self.channel.send(TONE_OFF, &[&[lane_code(lane)]]),
            Content::MicrophoneOpen { .. } => self.channel.send(LISTEN, &[&[1]]),
            Content::MicrophoneClose => self.channel.send(LISTEN, &[&[0]]),
            Content::Duck(_) => {}
        }
    }

    fn tap(&self, mut body: BytesMut) -> Option<Touch> {
        let screen = self.screen?;
        Some(Touch {
            pointer: body.try_get_u8().ok()?,
            phase: phase_of(body.try_get_u8().ok()?)?,
            point: Point {
                x: Ratio::of(u32::from(body.try_get_u16().ok()?), u32::from(screen.width)),
                y: Ratio::of(
                    u32::from(body.try_get_u16().ok()?),
                    u32::from(screen.height),
                ),
            },
        })
    }

    fn message(&mut self, now: Instant, kind: u8, mut body: BytesMut) {
        match kind {
            SCREEN => match (get_size(&mut body), body.try_get_u8()) {
                (Some(screen), Ok(frame_rate)) => {
                    self.screen = Some(screen);
                    self.report(SinkNotice::Offer(Maple::offer(screen, frame_rate)));
                }
                _ => self.end(EndReason::Internal),
            },
            NEXT => {
                self.wanted += 1;
                self.serve();
            }
            TAP => match self.tap(body) {
                Some(touch) => self.feedback(Feedback::Input(Entered::Touch(touch))),
                None => self.end(EndReason::Internal),
            },
            VOICE => self.feedback(Feedback::Microphone(MicrophoneAudio {
                data: body.freeze(),
                received: now,
            })),
            BUSY => match (body.try_get_u8().ok().and_then(lane_of), body.try_get_u8()) {
                (Some(lane), Ok(busy)) => self.feedback(Feedback::AudioOutput {
                    lane,
                    available: busy == 0,
                }),
                _ => self.end(EndReason::Internal),
            },
            BYE => self.end(EndReason::PeerClosed),
            _ => self.end(EndReason::Internal),
        }
    }
}

impl Default for Maple {
    fn default() -> Self {
        Maple::new()
    }
}

impl Machine for Maple {
    type Down = Streams;
    type Up = SinkEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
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
                    self.message(now, kind, body);
                }
            }
            Input::Below(Notice::Closed { conn }) if self.channel.is(conn) => {
                self.channel.detach();
                self.end(EndReason::PeerClosed);
            }
            Input::Above(SinkRequest::Start(plan)) => self.start(&plan),
            Input::Above(SinkRequest::Stop(_)) => {
                self.channel.send(END, &[]);
                self.channel.close_when_sent();
                self.reset();
            }
            Input::Above(SinkRequest::Content(content)) => self.content(content),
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

    /// 缓存的帧不超过上限；车机已请求且有可用的帧时必定发送；等待关键帧时不缓存帧。
    fn check(&self) -> Result<(), String> {
        if self.backlog.len() > BACKLOG {
            return Err(format!(
                "为车机缓存了 {} 帧，上限为 {BACKLOG}",
                self.backlog.len()
            ));
        }
        if self.wanted > 0 && !self.backlog.is_empty() {
            return Err(String::from("车机已请求画面，有可用的帧却未发送"));
        }
        if self.awaiting_keyframe && !self.backlog.is_empty() {
            return Err(String::from("正在等待关键帧，却仍缓存有帧"));
        }
        Ok(())
    }
}

/// 虚拟车机。
pub struct Car {
    outputs: VecDeque<OutputOf<Car>>,
    target: SocketAddr,
    screen: Size,
    channel: Channel,
    /// 转接盒已声明开始。
    began: bool,
    /// 暂时不请求画面。
    holding: bool,
}

impl Car {
    /// `target` 是转接盒的地址；`screen` 是该车机的屏幕大小。
    pub fn new(target: IpAddr, screen: Size) -> Self {
        Car {
            outputs: VecDeque::new(),
            target: SocketAddr::new(target, PORT),
            screen,
            channel: Channel::new(),
            began: false,
            holding: false,
        }
    }

    fn report(&mut self, event: CarEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    fn ask(&mut self) {
        if self.began && !self.holding {
            self.channel.send(NEXT, &[]);
        }
    }

    fn command(&mut self, command: CarCommand) {
        match command {
            CarCommand::Arrive => self.outputs.push_back(Output::Below(Request::Connect {
                request: ConnectRequest(0),
                to: self.target,
            })),
            CarCommand::Tap {
                pointer,
                phase,
                x,
                y,
            } => {
                let [x0, x1] = x.to_be_bytes();
                let [y0, y1] = y.to_be_bytes();
                self.channel
                    .send(TAP, &[&[pointer, phase_code(phase), x0, x1, y0, y1]]);
            }
            CarCommand::Hold(holding) => {
                let resumed = self.holding && !holding;
                self.holding = holding;
                if resumed {
                    self.ask();
                }
            }
            CarCommand::Speak(data) => self.channel.send(VOICE, &[&data]),
            CarCommand::Busy { lane, busy } => {
                self.channel
                    .send(BUSY, &[&[lane_code(lane), u8::from(busy)]]);
            }
            CarCommand::Leave => {
                self.channel.send(BYE, &[]);
                self.channel.close_when_sent();
                self.began = false;
            }
            CarCommand::Press { .. }
            | CarCommand::Turn(_)
            | CarCommand::Dark(_)
            | CarCommand::Hide(_) => {}
        }
    }

    fn message(&mut self, kind: u8, mut body: BytesMut) -> Option<()> {
        match kind {
            BEGIN => {
                let size = get_size(&mut body)?;
                self.began = true;
                self.report(CarEvent::Began { size });
                self.ask();
            }
            PICTURE => {
                let keyframe = body.try_get_u8().ok()? != 0;
                self.report(CarEvent::Picture {
                    keyframe,
                    data: body.to_vec(),
                });
                self.ask();
            }
            TONE_ON => self.report(CarEvent::SoundStarted {
                lane: lane_of(body.try_get_u8().ok()?)?,
                format: get_format(&mut body)?,
            }),
            TONE => self.report(CarEvent::Sound {
                lane: lane_of(body.try_get_u8().ok()?)?,
                data: body.to_vec(),
            }),
            TONE_OFF => self.report(CarEvent::SoundStopped {
                lane: lane_of(body.try_get_u8().ok()?)?,
            }),
            LISTEN => self.report(CarEvent::Listening(body.try_get_u8().ok()? != 0)),
            END => {
                self.began = false;
                self.report(CarEvent::Ended);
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
            Input::Below(Notice::Connected { conn, .. }) => {
                self.channel.attach(conn);
                self.channel.send(SCREEN, &[&put_plan(self.screen, 30)]);
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.report(CarEvent::Gone),
            Input::Below(Notice::Data { conn, bytes }) if self.channel.is(conn) => {
                self.channel.received(bytes);
                while let Some((kind, body)) = self.channel.next() {
                    self.message(kind, body);
                }
            }
            Input::Below(Notice::Closed { conn }) if self.channel.is(conn) => {
                self.channel.detach();
                self.began = false;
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
    use super::super::testing::{message, plan, survives_any_short_message};
    use super::*;

    #[test]
    fn no_short_message_of_any_kind_brings_the_sink_down() {
        let screen = message(SCREEN, &[5, 0, 2, 208, 30]);

        survives_any_short_message(Maple::new, &[], Vec::new);
        survives_any_short_message(Maple::new, &screen, || vec![SinkRequest::Start(plan())]);
    }

    fn frame() -> VideoFrame {
        VideoFrame {
            data: Bytes::new(),
            keyframe: false,
            received: Instant::ORIGIN,
        }
    }

    fn holding(frames: usize) -> Maple {
        let mut maple = Maple::new();
        maple.backlog.extend((0..frames).map(|_| frame()));
        maple
    }

    #[test]
    fn a_sink_holding_frames_the_car_has_not_asked_for_passes_the_check() {
        assert_eq!(holding(0).check(), Ok(()));
        assert_eq!(holding(BACKLOG).check(), Ok(()));
    }

    #[test]
    fn holding_more_frames_than_the_limit_does_not_pass() {
        assert_eq!(
            holding(BACKLOG + 1).check(),
            Err(String::from("为车机缓存了 4 帧，上限为 3"))
        );
    }

    #[test]
    fn holding_a_frame_the_car_has_asked_for_does_not_pass() {
        let mut maple = holding(1);
        maple.wanted = 1;

        assert_eq!(
            maple.check(),
            Err(String::from("车机已请求画面，有可用的帧却未发送"))
        );
    }

    #[test]
    fn holding_a_frame_while_waiting_for_a_keyframe_does_not_pass() {
        let mut maple = holding(1);
        maple.awaiting_keyframe = true;

        assert_eq!(
            maple.check(),
            Err(String::from("正在等待关键帧，却仍缓存有帧"))
        );
    }
}
