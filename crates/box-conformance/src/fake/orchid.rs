//! 虚构的内容源：手机连接转接盒，报到之后等待转接盒给出画面的尺寸，然后推送画面与媒体声音，
//! 并能要求压低媒体的音量。它接受触控，并跟随车机的明暗、是否显示、能否出声。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Duck, Format, Lane, PerLane};
use box_model::capability::{Bounds, MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::{Input as Entered, InputKinds};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Buf, BytesMut};

use super::{get_size, lane_code, lane_of, phase_code, phase_of, put_plan};
use crate::channel::Channel;

/// 转接盒等待手机连接的端口。
pub const PORT: u16 = 7100;
/// 媒体声音的格式。
pub const MEDIA: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
/// 压低音量所用的时间。
pub const RAMP: Duration = Duration::from_millis(200);

const HELLO: u8 = 1;
const CONFIG: u8 = 2;
const FRAME: u8 = 3;
const SOUND_ON: u8 = 4;
const SOUND: u8 = 5;
const SOUND_OFF: u8 = 6;
const BYE: u8 = 7;
const QUIET: u8 = 8;
const PLAN: u8 = 21;
const TOUCH: u8 = 22;
const KEYFRAME: u8 = 23;
const NIGHT: u8 = 24;
const STOP: u8 = 25;
const HIDDEN: u8 = 26;
const OUTPUT: u8 = 27;

/// 转接盒中朝手机的一面。
pub struct Orchid {
    outputs: VecDeque<OutputOf<Orchid>>,
    channel: Channel,
}

impl Orchid {
    pub fn new() -> Self {
        Orchid {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            channel: Channel::new(),
        }
    }

    /// 该种手机可输出的内容。
    pub fn offer() -> SourceOffer {
        SourceOffer {
            video: Some(VideoOffered {
                codecs: vec![Codec::H264],
                sizes: Sizes::Within(Bounds::up_to(Size {
                    width: 1920,
                    height: 1080,
                })),
                max_frame_rate: 60,
            }),
            audio: PerLane {
                media: vec![MEDIA],
                ..PerLane::default()
            },
            microphone: MicrophoneAccepted::default(),
            inputs: InputKinds {
                touch: true,
                ..InputKinds::default()
            },
        }
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn content(&mut self, content: Content) {
        self.report(SourceNotice::Content(content));
    }

    /// 该连接到此结束。
    fn end(&mut self, reason: EndReason) {
        if let Some(conn) = self.channel.conn() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
        self.channel.detach();
        self.report(SourceNotice::Ended(reason));
    }

    fn start(&mut self, plan: &Plan) {
        let body = match plan.video {
            Some(video) => put_plan(video.size, video.frame_rate),
            None => [0; 5],
        };
        self.channel.send(PLAN, &[&body]);
    }

    fn feedback(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::Input(Entered::Touch(touch)) => {
                let [x0, x1] = touch.point.x.0.to_be_bytes();
                let [y0, y1] = touch.point.y.0.to_be_bytes();
                let body = [touch.pointer, phase_code(touch.phase), x0, x1, y0, y1];
                self.channel.send(TOUCH, &[&body]);
            }
            Feedback::KeyframeNeeded => self.channel.send(KEYFRAME, &[]),
            Feedback::Appearance(appearance) => {
                let night = u8::from(appearance == Appearance::Night);
                self.channel.send(NIGHT, &[&[night]]);
            }
            Feedback::Presence(presence) => {
                let hidden = u8::from(presence == Presence::Hidden);
                self.channel.send(HIDDEN, &[&[hidden]]);
            }
            Feedback::AudioOutput { lane, available } => {
                self.channel
                    .send(OUTPUT, &[&[lane_code(lane), u8::from(available)]]);
            }
            _ => {}
        }
    }

    fn message(&mut self, now: Instant, kind: u8, mut body: BytesMut) {
        match kind {
            HELLO => self.report(SourceNotice::Offer(Orchid::offer())),
            CONFIG => self.content(Content::VideoConfig(VideoConfig {
                codec: Codec::H264,
                parameter_sets: body.freeze(),
            })),
            FRAME if !body.is_empty() => {
                let keyframe = body.get_u8() != 0;
                self.content(Content::Video(VideoFrame {
                    data: body.freeze(),
                    keyframe,
                    received: now,
                }));
            }
            SOUND_ON => self.content(Content::AudioStart {
                lane: Lane::Media,
                format: MEDIA,
            }),
            SOUND => self.content(Content::Audio(AudioFrame {
                lane: Lane::Media,
                data: body.freeze(),
                received: now,
            })),
            SOUND_OFF => self.content(Content::AudioStop { lane: Lane::Media }),
            QUIET if !body.is_empty() => self.content(Content::Duck(Duck {
                percent: body.get_u8(),
                ramp: RAMP,
            })),
            BYE => self.end(EndReason::PeerClosed),
            _ => self.end(EndReason::Internal),
        }
    }
}

impl Default for Orchid {
    fn default() -> Self {
        Orchid::new()
    }
}

impl Machine for Orchid {
    type Down = Streams;
    type Up = SourceEnd;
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
            Input::Above(SourceRequest::Start(plan)) => self.start(&plan),
            Input::Above(SourceRequest::Stop(_)) => {
                self.channel.send(STOP, &[]);
                self.channel.close_when_sent();
            }
            Input::Above(SourceRequest::Feedback(feedback)) => self.feedback(feedback),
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

/// 虚拟手机。
pub struct Phone {
    outputs: VecDeque<OutputOf<Phone>>,
    target: SocketAddr,
    channel: Channel,
}

impl Phone {
    /// `target` 是转接盒的地址。
    pub fn new(target: IpAddr) -> Self {
        Phone {
            outputs: VecDeque::new(),
            target: SocketAddr::new(target, PORT),
            channel: Channel::new(),
        }
    }

    fn report(&mut self, event: PhoneEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    fn command(&mut self, command: PhoneCommand) {
        match command {
            PhoneCommand::Join => self.outputs.push_back(Output::Below(Request::Connect {
                request: ConnectRequest(0),
                to: self.target,
            })),
            PhoneCommand::Configure(sets) => self.channel.send(CONFIG, &[&sets]),
            PhoneCommand::Picture { keyframe, data } => {
                self.channel.send(FRAME, &[&[u8::from(keyframe)], &data]);
            }
            PhoneCommand::SoundStart => self.channel.send(SOUND_ON, &[]),
            PhoneCommand::Sound(data) => self.channel.send(SOUND, &[&data]),
            PhoneCommand::SoundStop => self.channel.send(SOUND_OFF, &[]),
            PhoneCommand::Quiet(percent) => self.channel.send(QUIET, &[&[percent]]),
            PhoneCommand::Listen(_) => {}
            PhoneCommand::Leave => {
                self.channel.send(BYE, &[]);
                self.channel.close_when_sent();
            }
        }
    }

    fn message(&mut self, kind: u8, mut body: BytesMut) -> Option<()> {
        let event = match kind {
            PLAN => PhoneEvent::Planned {
                size: get_size(&mut body)?,
                frame_rate: body.try_get_u8().ok()?,
            },
            TOUCH => PhoneEvent::Touched {
                pointer: body.try_get_u8().ok()?,
                phase: phase_of(body.try_get_u8().ok()?)?,
                x: body.try_get_u16().ok()?,
                y: body.try_get_u16().ok()?,
            },
            KEYFRAME => PhoneEvent::KeyframeAsked,
            NIGHT => PhoneEvent::Night(body.try_get_u8().ok()? != 0),
            HIDDEN => PhoneEvent::Hidden(body.try_get_u8().ok()? != 0),
            OUTPUT => PhoneEvent::Output {
                lane: lane_of(body.try_get_u8().ok()?)?,
                available: body.try_get_u8().ok()? != 0,
            },
            STOP => PhoneEvent::Stopped,
            _ => return None,
        };
        self.report(event);
        Some(())
    }
}

impl Machine for Phone {
    type Down = Streams;
    type Up = Control<PhoneCommand, PhoneEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => self.command(command),
            Input::Below(Notice::Connected { conn, .. }) => {
                self.channel.attach(conn);
                self.channel.send(HELLO, &[]);
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.report(PhoneEvent::Gone),
            Input::Below(Notice::Data { conn, bytes }) if self.channel.is(conn) => {
                self.channel.received(bytes);
                while let Some((kind, body)) = self.channel.next() {
                    self.message(kind, body);
                }
            }
            Input::Below(Notice::Closed { conn }) if self.channel.is(conn) => {
                self.channel.detach();
                self.report(PhoneEvent::Gone);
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
    fn no_short_message_of_any_kind_brings_the_source_down() {
        survives_any_short_message(Orchid::new, &[], Vec::new);
        survives_any_short_message(Orchid::new, &message(HELLO, &[]), || {
            vec![SourceRequest::Start(plan())]
        });
    }
}
