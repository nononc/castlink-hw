//! 会话下达的计划与内容：画面、各路声音，以及按计划请求车机录音。

use box_model::audio::{Format, Lane};
use box_model::capability::Plan;
use box_model::display::Appearance;
use box_model::endpoint::{Content, Feedback};
use box_model::video::VideoConfig;
use box_types::Instant;
use bytes::Bytes;

use crate::audio::{track_for, Track};
use crate::business::{Kind, Packet};
use crate::command::p2c;
use crate::microphone::Recording;

use super::{Picture, Sink};

impl Sink {
    pub(super) fn content(&mut self, now: Instant, content: Content) {
        match content {
            Content::VideoConfig(VideoConfig { parameter_sets, .. }) => {
                self.live.parameter_sets = parameter_sets;
            }
            Content::Video(frame) => {
                self.queue(frame);
                self.serve(now);
            }
            Content::AudioStart { lane, format } => {
                self.live.sound.start(lane, format);
                if track_for(lane) == Track::Music {
                    self.audible();
                }
            }
            Content::Audio(frame) => self.live.sound.sound(frame),
            Content::AudioStop { lane } => self.live.sound.stop(lane),
            Content::MicrophoneOpen { format } => self.record(format),
            Content::MicrophoneClose => self.stop_recording(),
            Content::Duck(_) => {}
        }
    }

    /// 在下行通道上发送一个请求。
    fn ask(&mut self, command: u32, body: Bytes) {
        if let Some(conn) = self.live.p2c.as_mut() {
            conn.send(
                Kind::Business,
                &Packet {
                    command,
                    body,
                    extra: 0,
                },
            );
        }
    }

    /// 手机需要使用车机的麦克风：请求车机按该格式开始录音。车机的麦克风无法提供的格式不请求；尚无下行通道时
    /// 无法请求。已在录音时，先请求停止，再按新的格式开始。
    fn record(&mut self, format: Format) {
        if !self.live.car.microphone().contains(&format) || self.live.p2c.is_none() {
            return;
        }
        self.stop_recording();
        self.ask(p2c::CAR_RECORD_START, Recording::pcm(format).encode());
        self.live.recording = Some(format);
    }

    /// 手机不再使用车机的麦克风：正在录音时，请求车机停止。
    fn stop_recording(&mut self) {
        if self.live.recording.take().is_some() {
            self.ask(p2c::CAR_RECORD_STOP, Bytes::new());
        }
    }

    /// 按计划开始，或在投屏期间按新的计划继续。
    ///
    /// 第一次被要求开始时，此前留下的画面、声音与录音一概作废，并向上层报告一次车机的明暗。
    /// 此后再次被要求时，只有计划中有变化的部分重新开始，其余不受影响：
    ///
    /// - 画面有变化：已缓存的帧作废，画面在显示时向上层请求一个关键帧；
    /// - 某一路声音的格式有变化：该路停止，待内容源按新的格式重新开始；
    /// - 正在使用的麦克风格式不在新的计划之内：请求车机停止录音。
    ///
    /// 只有输入的种类有变化时，画面、声音与录音均不受影响。
    pub(super) fn start(&mut self, plan: Plan) {
        let Some(before) = self.live.plan.replace(plan.clone()) else {
            self.live.backlog.clear();
            self.live.awaiting_keyframe = false;
            self.live.sound.hush();
            self.stop_recording();
            // 车机在投屏开始之前报告的明暗没有送达内容源，此时再报告一次；车机没有报告过时按日间
            // 报告，内容源因此不沿用此前另一台车机的明暗。
            let appearance = self.live.appearance.unwrap_or(Appearance::Day);
            return self.feedback(Feedback::Appearance(appearance));
        };
        if before.video != plan.video {
            self.live.backlog.clear();
            self.live.awaiting_keyframe = false;
            if plan.video.is_some() && self.live.picture == Picture::Showing {
                self.await_keyframe();
            }
        }
        for lane in Lane::ALL {
            if before.audio.get(lane) != plan.audio.get(lane) {
                self.live.sound.stop(lane);
            }
        }
        let recording = self.live.recording;
        if recording.is_some_and(|format| !plan.microphone.contains(&format)) {
            self.stop_recording();
        }
    }
}
