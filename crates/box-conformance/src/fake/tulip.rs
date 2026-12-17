//! 虚构的内容源：手机连接转接盒，报告它可输出的几种画面尺寸，然后推送画面与播报声音，并定时发送心跳。
//! 它接受按键与旋钮，并能使用车机的麦克风。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::capability::{MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::endpoint::{Content, Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::{Input as Entered, InputKinds, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::{EndReason, Liveness};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Buf, BytesMut};

use super::{get_size, key_code, key_of, put_plan};
use crate::channel::Channel;

/// 转接盒等待手机连接的端口。
pub const PORT: u16 = 7200;
/// 播报声音的格式。
pub const GUIDANCE: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
/// 手机发送心跳的间隔。
pub const PING_EVERY: Duration = Duration::from_secs(1);
/// 达到该时长未收到心跳时，对端可疑。
pub const SUSPECT_AFTER: Duration = Duration::from_secs(2);
/// 达到该时长未收到心跳时，认定对端已不存在。
pub const DEAD_AFTER: Duration = Duration::from_secs(5);
/// 手机接受的麦克风格式。
pub const MICROPHONE: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

const ABILITIES: u8 = 1;
const SETUP: u8 = 2;
const UNIT: u8 = 3;
const SAY_ON: u8 = 4;
const SAY: u8 = 5;
const SAY_OFF: u8 = 6;
const MIC: u8 = 7;
const PING: u8 = 8;
const QUIT: u8 = 9;
const CHOSEN: u8 = 31;
const KEY: u8 = 32;
const REFRESH: u8 = 33;
const HALT: u8 = 34;
const TURN: u8 = 35;
const VOICE: u8 = 36;

/// 转接盒中朝手机的一面。
pub struct Tulip {
    outputs: VecDeque<OutputOf<Tulip>>,
    channel: Channel,
    /// 上一次收到心跳的时刻。手机报到之后才有。
    heard: Option<Instant>,
    suspect: bool,
}

impl Tulip {
    pub fn new() -> Self {
        Tulip {
            outputs: VecDeque::from([Output::Below(Request::Listen { port: PORT })]),
            channel: Channel::new(),
            heard: None,
            suspect: false,
        }
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn content(&mut self, content: Content) {
        self.report(SourceNotice::Content(content));
    }

    fn end(&mut self, reason: EndReason) {
        if let Some(conn) = self.channel.conn() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
        self.channel.detach();
        self.heard = None;
        self.suspect = false;
        self.report(SourceNotice::Ended(reason));
    }

    fn start(&mut self, plan: &Plan) {
        let body = match plan.video {
            Some(video) => put_plan(video.size, video.frame_rate),
            None => [0; 5],
        };
        self.channel.send(CHOSEN, &[&body]);
    }

    fn feedback(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::Input(Entered::Key { key, pressed }) => {
                if let Some(code) = key_code(key) {
                    self.channel.send(KEY, &[&[code, u8::from(pressed)]]);
                }
            }
            Feedback::Input(Entered::Rotary(turn)) => {
                self.channel
                    .send(TURN, &[&[u8::from(turn == Turn::CounterClockwise)]]);
            }
            Feedback::KeyframeNeeded => self.channel.send(REFRESH, &[]),
            Feedback::Microphone(audio) => self.channel.send(VOICE, &[&audio.data]),
            _ => {}
        }
    }

    /// 手机报告的能力：若干种画面大小。
    fn abilities(mut body: BytesMut) -> Option<SourceOffer> {
        let count = body.try_get_u8().ok()?;
        let sizes: Option<Vec<Size>> = (0..count).map(|_| get_size(&mut body)).collect();
        Some(SourceOffer {
            video: Some(VideoOffered {
                codecs: vec![Codec::H264],
                sizes: Sizes::Listed(sizes?),
                max_frame_rate: 30,
            }),
            audio: PerLane {
                guidance: vec![GUIDANCE],
                ..PerLane::default()
            },
            microphone: MicrophoneAccepted::Listed(vec![MICROPHONE]),
            inputs: InputKinds {
                keys: true,
                rotary: true,
                ..InputKinds::default()
            },
        })
    }

    fn message(&mut self, now: Instant, kind: u8, mut body: BytesMut) {
        match kind {
            ABILITIES => match Tulip::abilities(body) {
                Some(offer) => {
                    self.heard = Some(now);
                    self.report(SourceNotice::Offer(offer));
                }
                None => self.end(EndReason::Internal),
            },
            SETUP => self.content(Content::VideoConfig(VideoConfig {
                codec: Codec::H264,
                parameter_sets: body.freeze(),
            })),
            UNIT if !body.is_empty() => {
                let keyframe = body.get_u8() & 1 != 0;
                self.content(Content::Video(VideoFrame {
                    data: body.freeze(),
                    keyframe,
                    received: now,
                }));
            }
            SAY_ON => self.content(Content::AudioStart {
                lane: Lane::Guidance,
                format: GUIDANCE,
            }),
            SAY => self.content(Content::Audio(AudioFrame {
                lane: Lane::Guidance,
                data: body.freeze(),
                received: now,
            })),
            SAY_OFF => self.content(Content::AudioStop {
                lane: Lane::Guidance,
            }),
            MIC if !body.is_empty() => self.content(match body.get_u8() {
                0 => Content::MicrophoneClose,
                _ => Content::MicrophoneOpen { format: MICROPHONE },
            }),
            PING => {
                self.heard = Some(now);
                if self.suspect {
                    self.suspect = false;
                    self.report(SourceNotice::Liveness(Liveness::Alive));
                }
            }
            QUIT => self.end(EndReason::PeerClosed),
            _ => self.end(EndReason::Internal),
        }
    }

    /// 到达唤醒时刻：检查心跳是否已超时。
    fn check(&mut self, now: Instant) {
        let Some(heard) = self.heard else {
            return;
        };
        if now >= heard + DEAD_AFTER {
            self.end(EndReason::Timeout);
        } else if now >= heard + SUSPECT_AFTER && !self.suspect {
            self.suspect = true;
            self.report(SourceNotice::Liveness(Liveness::Suspect));
        }
    }
}

impl Default for Tulip {
    fn default() -> Self {
        Tulip::new()
    }
}

impl Machine for Tulip {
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
                self.channel.send(HALT, &[]);
                self.channel.close_when_sent();
                self.heard = None;
                self.suspect = false;
            }
            Input::Above(SourceRequest::Feedback(feedback)) => self.feedback(feedback),
            Input::Tick => self.check(now),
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
        let heard = self.heard?;
        Some(
            heard
                + if self.suspect {
                    DEAD_AFTER
                } else {
                    SUSPECT_AFTER
                },
        )
    }
}

/// 虚拟手机。
pub struct Phone {
    outputs: VecDeque<OutputOf<Phone>>,
    target: SocketAddr,
    sizes: Vec<Size>,
    channel: Channel,
    /// 下一次发送心跳的时刻。
    ping: Option<Instant>,
}

impl Phone {
    /// `target` 是转接盒的地址；`sizes` 是该手机可输出的画面大小。
    pub fn new(target: IpAddr, sizes: Vec<Size>) -> Self {
        Phone {
            outputs: VecDeque::new(),
            target: SocketAddr::new(target, PORT),
            sizes,
            channel: Channel::new(),
            ping: None,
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
            PhoneCommand::Configure(sets) => self.channel.send(SETUP, &[&sets]),
            PhoneCommand::Picture { keyframe, data } => {
                self.channel.send(UNIT, &[&[u8::from(keyframe)], &data]);
            }
            PhoneCommand::SoundStart => self.channel.send(SAY_ON, &[]),
            PhoneCommand::Sound(data) => self.channel.send(SAY, &[&data]),
            PhoneCommand::SoundStop => self.channel.send(SAY_OFF, &[]),
            PhoneCommand::Listen(on) => self.channel.send(MIC, &[&[u8::from(on)]]),
            PhoneCommand::Quiet(_) => {}
            PhoneCommand::Leave => {
                self.channel.send(QUIT, &[]);
                self.channel.close_when_sent();
                self.ping = None;
            }
        }
    }

    fn message(&mut self, kind: u8, mut body: BytesMut) -> Option<()> {
        let event = match kind {
            CHOSEN => PhoneEvent::Planned {
                size: get_size(&mut body)?,
                frame_rate: body.try_get_u8().ok()?,
            },
            KEY => PhoneEvent::Pressed {
                key: key_of(body.try_get_u8().ok()?)?,
                pressed: body.try_get_u8().ok()? != 0,
            },
            REFRESH => PhoneEvent::KeyframeAsked,
            HALT => PhoneEvent::Stopped,
            TURN => PhoneEvent::Turned(match body.try_get_u8().ok()? {
                0 => Turn::Clockwise,
                _ => Turn::CounterClockwise,
            }),
            VOICE => PhoneEvent::Voice(body.to_vec()),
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

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => self.command(command),
            Input::Below(Notice::Connected { conn, .. }) => {
                self.channel.attach(conn);
                let mut body = vec![self.sizes.len() as u8];
                for size in &self.sizes {
                    body.extend_from_slice(&size.width.to_be_bytes());
                    body.extend_from_slice(&size.height.to_be_bytes());
                }
                self.channel.send(ABILITIES, &[&body]);
                self.ping = Some(now + PING_EVERY);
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
                self.ping = None;
                self.report(PhoneEvent::Gone);
            }
            Input::Tick => {
                if self.ping.is_some_and(|at| now >= at) {
                    self.channel.send(PING, &[]);
                    self.ping = Some(now + PING_EVERY);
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
        self.ping
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{message, plan, survives_any_short_message};
    use super::*;

    #[test]
    fn no_short_message_of_any_kind_brings_the_source_down() {
        let abilities = message(ABILITIES, &[1, 5, 0, 2, 208]);

        survives_any_short_message(Tulip::new, &[], Vec::new);
        survives_any_short_message(Tulip::new, &abilities, || {
            vec![SourceRequest::Start(plan())]
        });
    }
}
