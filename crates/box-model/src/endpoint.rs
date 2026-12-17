//! 端点：把某个协议接到中间模型上的状态机。内容源朝手机，接收端朝车机，其上是把两者接起来的会话。
//!
//! 内容与回馈各只有一个方向：内容由内容源报告、向接收端下达；回馈由接收端报告、向内容源下达。
//! 两种端点的边界因此不同，方向不符的写法无法通过编译。
//!
//! 端点与会话之间的约定：
//!
//! - 端点得知对端的能力之后报告一次（`Offer`），能力有变时再次报告。
//! - 会话下达计划（`Start`）时，端点把计划告知对端。
//! - 端点如实报告对端送来的内容或回馈。没有投屏时的、计划之外的，由会话丢弃；
//!   会话下达给端点的内容或回馈因此总在计划之内。
//! - 会话要求停止（`Stop`）时，端点告知对端本次投屏结束。会话此后不再保留该端点的能力：
//!   端点仍与对端保持连接、可以再次投屏时，再报告一次能力。
//! - 对端离开、不再应答或不遵守协议时，端点报告一次结束（`Ended`）及其原因；对端返回后重新报告能力。

use core::convert::Infallible;

use box_types::Boundary;

use crate::audio::{AudioFrame, Duck, Format, Lane, MicrophoneAudio};
use crate::capability::{Plan, SinkOffer, SourceOffer};
use crate::display::{Appearance, Presence};
use crate::input::Input;
use crate::status::{EndReason, Liveness, Progress};
use crate::video::{VideoConfig, VideoFrame};

/// 从手机流向车机的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    VideoConfig(VideoConfig),
    Video(VideoFrame),
    /// 该路开始出声，格式如计划所定。
    AudioStart {
        lane: Lane,
        format: Format,
    },
    Audio(AudioFrame),
    /// 该路停止出声。
    AudioStop {
        lane: Lane,
    },
    /// 压低或恢复媒体的音量。
    Duck(Duck),
    /// 手机需要使用车机的麦克风，格式是计划中麦克风的格式之一。
    MicrophoneOpen {
        format: Format,
    },
    /// 手机不再使用车机的麦克风。
    MicrophoneClose,
}

impl Content {
    /// 该项内容是否在计划之内：画面要求计划中有画面，某一路声音要求计划中有该路，
    /// 压低媒体的音量要求计划中有媒体声音，打开麦克风要求所用的格式是计划中麦克风的格式之一，
    /// 关闭麦克风要求计划中有麦克风。
    pub fn fits(&self, plan: &Plan) -> bool {
        match self {
            Content::VideoConfig(_) | Content::Video(_) => plan.video.is_some(),
            Content::AudioStart { lane, .. } | Content::AudioStop { lane } => {
                plan.audio.get(*lane).is_some()
            }
            Content::Audio(audio) => plan.audio.get(audio.lane).is_some(),
            Content::Duck(_) => plan.audio.media.is_some(),
            Content::MicrophoneOpen { format } => plan.microphone.contains(format),
            Content::MicrophoneClose => !plan.microphone.is_empty(),
        }
    }
}

/// 从车机流向手机的回馈。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feedback {
    Input(Input),
    /// 车机需要一个关键帧才能继续解码。
    KeyframeNeeded,
    Appearance(Appearance),
    Presence(Presence),
    Microphone(MicrophoneAudio),
    /// 车机当前能否播放该路声音。
    AudioOutput {
        lane: Lane,
        available: bool,
    },
}

impl Feedback {
    /// 该项回馈是否在计划之内：输入要求计划中有该种输入，关键帧请求要求计划中有画面，
    /// 麦克风的声音要求计划中有麦克风，某一路能否播放要求计划中有该路。明暗与是否显示总在计划之内。
    pub fn fits(&self, plan: &Plan) -> bool {
        match self {
            Feedback::Input(Input::Touch(_)) => plan.inputs.touch,
            Feedback::Input(Input::Key { .. }) => plan.inputs.keys,
            Feedback::Input(Input::Rotary(_)) => plan.inputs.rotary,
            Feedback::KeyframeNeeded => plan.video.is_some(),
            Feedback::Appearance(_) | Feedback::Presence(_) => true,
            Feedback::Microphone(_) => !plan.microphone.is_empty(),
            Feedback::AudioOutput { lane, .. } => plan.audio.get(*lane).is_some(),
        }
    }
}

/// 会话对内容源的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRequest {
    /// 按计划开始：向手机告知计划中的画面、声音与输入。
    ///
    /// 投屏期间再次收到时，按新的计划继续：计划中没有变化的部分不受影响，有变化的部分按新的计划重新开始。
    Start(Plan),
    /// 结束本次投屏。
    Stop(EndReason),
    Feedback(Feedback),
}

/// 内容源向会话报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceNotice {
    /// 内容源可输出的内容。
    Offer(SourceOffer),
    Content(Content),
    Liveness(Liveness),
    /// 该端点已经结束。
    Ended(EndReason),
}

/// 内容源与会话之间的边界。
pub enum SourceEnd {}

impl Boundary for SourceEnd {
    type Request = SourceRequest;
    type Notice = SourceNotice;
    type Lane = Infallible;
}

/// 会话对接收端的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinkRequest {
    /// 按计划开始：向车机告知计划中的画面与声音。
    ///
    /// 投屏期间再次收到时，按新的计划继续：计划中没有变化的部分不受影响——等待车机请求的画面、
    /// 正在播放的声音与正在进行的录音均保留——有变化的部分按新的计划重新开始。
    Start(Plan),
    /// 结束本次投屏。
    Stop(EndReason),
    Content(Content),
}

/// 接收端向会话报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinkNotice {
    /// 车机可接收的内容。车机中途改变要求时再次报告。
    Offer(SinkOffer),
    Feedback(Feedback),
    Liveness(Liveness),
    /// 内容送达车机的进展。每一种进展在一次投屏中报告一次。
    Progress(Progress),
    /// 该端点已经结束。
    Ended(EndReason),
}

/// 接收端与会话之间的边界。
pub enum SinkEnd {}

impl Boundary for SinkEnd {
    type Request = SinkRequest;
    type Notice = SinkNotice;
    type Lane = Infallible;
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::audio::{Duck, PerLane};
    use crate::capability::VideoPlan;
    use crate::input::{InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
    use crate::video::{Codec, Size};
    use box_types::Instant;
    use core::time::Duration;

    const SPEECH: Format = Format {
        sample_rate: 16_000,
        channels: 1,
    };

    fn nothing() -> Plan {
        Plan {
            video: None,
            audio: PerLane::default(),
            microphone: alloc::vec::Vec::new(),
            inputs: InputKinds::default(),
        }
    }

    fn with(change: impl FnOnce(&mut Plan)) -> Plan {
        let mut plan = nothing();
        change(&mut plan);
        plan
    }

    fn picture() -> Plan {
        with(|plan| {
            plan.video = Some(VideoPlan {
                codec: Codec::H264,
                size: Size {
                    width: 1280,
                    height: 720,
                },
                frame_rate: 30,
            });
        })
    }

    fn lane(lane: Lane) -> Plan {
        with(|plan| *plan.audio.get_mut(lane) = Some(SPEECH))
    }

    fn microphone() -> Plan {
        with(|plan| plan.microphone = alloc::vec![SPEECH])
    }

    fn sound(lane: Lane) -> Content {
        Content::Audio(AudioFrame {
            lane,
            data: Bytes::new(),
            received: Instant::ORIGIN,
        })
    }

    /// `item` 只在计划 `needed` 之内：换成其他任何一份计划都不在其内。
    fn only_within<T>(item: &T, fits: impl Fn(&T, &Plan) -> bool, needed: &Plan) -> bool {
        let others = [
            nothing(),
            picture(),
            lane(Lane::Media),
            lane(Lane::Guidance),
            microphone(),
            with(|plan| plan.inputs.touch = true),
            with(|plan| plan.inputs.keys = true),
            with(|plan| plan.inputs.rotary = true),
        ];
        fits(item, needed)
            && others
                .iter()
                .filter(|other| *other != needed)
                .all(|other| !fits(item, other))
    }

    #[test]
    fn each_kind_of_content_needs_its_own_part_of_the_plan() {
        let frame = Content::Video(VideoFrame {
            data: Bytes::new(),
            keyframe: true,
            received: Instant::ORIGIN,
        });
        let config = Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: Bytes::new(),
        });
        let duck = Content::Duck(Duck {
            percent: 30,
            ramp: Duration::ZERO,
        });
        let cases = [
            (frame, picture()),
            (config, picture()),
            (
                Content::AudioStart {
                    lane: Lane::Guidance,
                    format: SPEECH,
                },
                lane(Lane::Guidance),
            ),
            (sound(Lane::Guidance), lane(Lane::Guidance)),
            (
                Content::AudioStop {
                    lane: Lane::Guidance,
                },
                lane(Lane::Guidance),
            ),
            (sound(Lane::Media), lane(Lane::Media)),
            (duck, lane(Lane::Media)),
            (Content::MicrophoneOpen { format: SPEECH }, microphone()),
            (Content::MicrophoneClose, microphone()),
        ];

        for (content, needed) in cases {
            assert!(only_within(&content, Content::fits, &needed), "{content:?}");
        }
    }

    #[test]
    fn each_kind_of_feedback_needs_its_own_part_of_the_plan() {
        let touch = Feedback::Input(Input::Touch(Touch {
            pointer: 0,
            phase: Phase::Began,
            point: Point {
                x: Ratio(0),
                y: Ratio(0),
            },
        }));
        let key = Feedback::Input(Input::Key {
            key: Key::Home,
            pressed: true,
        });
        let knob = Feedback::Input(Input::Rotary(Turn::Clockwise));
        let voice = Feedback::Microphone(MicrophoneAudio {
            data: Bytes::new(),
            received: Instant::ORIGIN,
        });
        let output = Feedback::AudioOutput {
            lane: Lane::Media,
            available: false,
        };
        let cases = [
            (touch, with(|plan| plan.inputs.touch = true)),
            (key, with(|plan| plan.inputs.keys = true)),
            (knob, with(|plan| plan.inputs.rotary = true)),
            (Feedback::KeyframeNeeded, picture()),
            (voice, microphone()),
            (output, lane(Lane::Media)),
        ];

        for (feedback, needed) in cases {
            assert!(
                only_within(&feedback, Feedback::fits, &needed),
                "{feedback:?}"
            );
        }
    }

    #[test]
    fn the_microphone_is_opened_only_in_one_of_the_formats_of_the_plan() {
        let wide = Format {
            sample_rate: 24_000,
            channels: 1,
        };
        let narrow = Format {
            sample_rate: 8_000,
            channels: 1,
        };
        let plan = with(|plan| plan.microphone = alloc::vec![SPEECH, wide]);

        assert!(Content::MicrophoneOpen { format: SPEECH }.fits(&plan));
        assert!(Content::MicrophoneOpen { format: wide }.fits(&plan));
        assert!(!Content::MicrophoneOpen { format: narrow }.fits(&plan));
    }

    #[test]
    fn appearance_and_presence_fit_any_plan() {
        for feedback in [
            Feedback::Appearance(Appearance::Night),
            Feedback::Presence(Presence::Hidden),
        ] {
            assert!(feedback.fits(&nothing()), "{feedback:?}");
        }
    }
}
