//! 使两个接收端同时接收的一层叠在真实的会话之下：以随机的次序交付内容源与两个接收端的报告、
//! 使用者的命令与时间的流逝，逐项核对下达给两个接收端的要求、送往内容源的回馈与会话确定的计划。

use std::collections::BTreeSet;
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::capability::{
    Bounds, MicrophoneAccepted, Plan, SinkOffer, Sizes, SourceOffer, VideoOffered, VideoWanted,
};
use box_model::endpoint::{
    Content, Feedback, SinkNotice, SinkRequest, SourceEnd, SourceNotice, SourceRequest,
};
use box_model::input::{Input as Entered, InputKinds, Key, Phase, Point, Ratio, Touch};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_session::{Command, Event, Session};
use box_sim::Rng;
use box_supervisor::together::{Together, APART};
use box_types::{
    Beside, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Passthrough, Stack, Strict,
};
use bytes::Bytes;

/// 内容源的边界原样通过，与使两个接收端同时接收的一层并排，其上是会话。
type Stacked = Stack<Beside<Passthrough<SourceEnd>, Strict<Together>>, Strict<Session>>;

/// 旁观的接收端可以显示的画面的上限。
const LARGEST: Size = Size {
    width: 1920,
    height: 1080,
};
/// 主接收端要求的画面大小。
const WIDE: Size = Size {
    width: 1904,
    height: 672,
};
/// 旁观的接收端独自接收时要求的画面大小。
const SMALL: Size = Size {
    width: 1280,
    height: 720,
};
const STEREO: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
const MONO: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
/// 主接收端的触点所用的编号。
const ON_MAIN: u8 = 1;
/// 旁观的接收端的触点所用的编号。
const ON_ASIDE: u8 = 2;

/// 一份能力：画面为 `size`，可解码 `codecs`；媒体声音一种格式；有触控，`keys` 为真时另有按键与麦克风。
fn offer(size: Size, codecs: &[Codec], keys: bool) -> SinkOffer {
    SinkOffer {
        video: Some(VideoWanted {
            codecs: codecs.to_vec(),
            sizes: vec![size],
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: vec![STEREO],
            ..PerLane::default()
        },
        microphone: if keys { vec![MONO] } else { Vec::new() },
        inputs: InputKinds {
            touch: true,
            keys,
            rotary: false,
        },
    }
}

/// 内容源的能力：两种编码方式，上限之内的任意大小，媒体声音，麦克风，触控与按键。
fn phone() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264, Codec::H265],
            sizes: Sizes::Within(Bounds::up_to(LARGEST)),
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: vec![STEREO],
            ..PerLane::default()
        },
        microphone: MicrophoneAccepted::Listed(vec![MONO]),
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: false,
        },
    }
}

fn source(notice: SourceNotice) -> InputOf<Stacked> {
    Input::Below(Either::Left(notice))
}

fn main(notice: SinkNotice) -> InputOf<Stacked> {
    Input::Below(Either::Right(Either::Left(notice)))
}

fn aside(notice: SinkNotice) -> InputOf<Stacked> {
    Input::Below(Either::Right(Either::Right(notice)))
}

fn touch(pointer: u8, phase: Phase) -> SinkNotice {
    let middle = Ratio(u16::MAX / 2);
    SinkNotice::Feedback(Feedback::Input(Entered::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: middle,
            y: middle,
        },
    })))
}

/// 随机的一项输入。
fn pick(rng: &mut Rng, now: Instant) -> InputOf<Stacked> {
    let phases = [Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled];
    let phase = phases[rng.below(4) as usize];
    let reasons = [
        EndReason::PeerClosed,
        EndReason::Timeout,
        EndReason::Requested,
    ];
    let reason = reasons[rng.below(3) as usize];
    match rng.below(40) {
        // 主接收端的能力：三份之中有一份只可解码旁观的接收端无法显示的编码方式。
        0..=2 => {
            let codecs: &[Codec] = match rng.below(3) {
                0 => &[Codec::H265],
                1 => &[Codec::H264],
                _ => &[Codec::H264, Codec::H265],
            };
            main(SinkNotice::Offer(offer(WIDE, codecs, true)))
        }
        3 => main(SinkNotice::Ended(reason)),
        4..=7 => aside(SinkNotice::Offer(offer(SMALL, &[Codec::H264], false))),
        8 => aside(SinkNotice::Ended(reason)),
        9..=12 => source(SourceNotice::Offer(phone())),
        13 => source(SourceNotice::Ended(reason)),
        14 | 15 => {
            let mark = rng.below(4) as u8;
            source(SourceNotice::Content(Content::VideoConfig(VideoConfig {
                codec: Codec::H264,
                parameter_sets: Bytes::copy_from_slice(&[0, 0, 0, 1, mark]),
            })))
        }
        16..=23 => source(SourceNotice::Content(Content::Video(VideoFrame {
            data: Bytes::from_static(&[0, 0, 0, 1, 0x41]),
            keyframe: false,
            received: now,
        }))),
        24 | 25 => source(SourceNotice::Content(Content::Audio(AudioFrame {
            lane: Lane::Media,
            data: Bytes::from_static(&[0; 4]),
            received: now,
        }))),
        26 => main(touch(ON_MAIN, phase)),
        27 => main(SinkNotice::Feedback(Feedback::Input(Entered::Key {
            key: Key::Home,
            pressed: true,
        }))),
        28 | 29 => aside(touch(ON_ASIDE, phase)),
        30 => aside(SinkNotice::Feedback(Feedback::KeyframeNeeded)),
        31 => aside(SinkNotice::Progress(Progress::FirstPicture)),
        32..=35 => Input::Above(Command::Start),
        36 => Input::Above(Command::Stop),
        _ => Input::Tick,
    }
}

/// 用例对一个接收端的了解，由交付给它的报告与下达给它的要求得出。
#[derive(Default)]
struct Seen {
    /// 它已报告能力，此后既没有报告结束，也没有被要求停止。
    present: bool,
    /// 它最近一次被要求开始时的计划。
    plan: Option<Plan>,
    /// 该计划的画面之下它得到的最近一份配置。
    config: Option<VideoConfig>,
}

impl Seen {
    /// 它报告了结束，或被要求停止。
    fn leaves(&mut self) {
        *self = Seen::default();
    }

    /// 记下下达给它的一项要求，并核对该项要求可以下达给它。
    fn asked(&mut self, request: &SinkRequest, context: &str) {
        assert!(self.present, "对端不在场的接收端不应当得到要求。{context}");
        match request {
            SinkRequest::Start(plan) => {
                // 画面有变化时，此前的配置作废。
                if self.plan.as_ref().map(|before| before.video) != Some(plan.video) {
                    self.config = None;
                }
                self.plan = Some(plan.clone());
            }
            SinkRequest::Content(content) => {
                let Some(plan) = &self.plan else {
                    panic!("内容只应当交给已开始的接收端。{context}");
                };
                assert!(content.fits(plan), "内容应当在计划之内。{context}");
                if let Content::VideoConfig(config) = content {
                    self.config = Some(config.clone());
                }
            }
            SinkRequest::Stop(_) => self.leaves(),
        }
    }
}

/// 一项动作写成的文字：动作之间以此比较。
fn written(output: &OutputOf<Stacked>) -> String {
    format!("{output:?}")
}

/// 主接收端在场时下达给旁观的接收端的一项要求：它只是观看。`before` 是此前的一项动作。
fn watches(main: &Seen, aside: &Seen, request: &SinkRequest, before: Option<&str>, context: &str) {
    match request {
        SinkRequest::Start(plan) => {
            let Some(led) = &main.plan else {
                panic!("主接收端开始之后，旁观的接收端才开始。{context}");
            };
            let video = plan.video.expect("观看的计划中有画面");
            assert_eq!(Some(video), led.video, "{context}");
            let within = video.size.width <= LARGEST.width && video.size.height <= LARGEST.height;
            assert!(
                video.codec == Codec::H264 && within,
                "画面应当在它可以显示的范围之内。{context}"
            );
            let only_touch = InputKinds {
                touch: led.inputs.touch,
                keys: false,
                rotary: false,
            };
            let rest = (&plan.audio, &plan.microphone, plan.inputs);
            assert_eq!(
                rest,
                (&PerLane::default(), &Vec::new(), only_touch),
                "观看的计划中只有画面与触控。{context}"
            );
        }
        SinkRequest::Content(Content::Video(_)) => {
            let to_main = Output::Below(Either::Right(Either::Left(request.clone())));
            let to_main = written(&to_main);
            assert_eq!(
                before,
                Some(to_main.as_str()),
                "同一帧先交给主接收端。{context}"
            );
            assert_eq!(aside.config, main.config, "{context}");
        }
        // 与主接收端同时得到，或开始观看时补上：二者的配置此后相同。
        SinkRequest::Content(Content::VideoConfig(_)) => {
            assert_eq!(aside.config, main.config, "{context}");
        }
        SinkRequest::Content(_) => panic!("旁观的接收端只得到画面。{context}"),
        SinkRequest::Stop(_) => {}
    }
}

/// 会话确定的计划：主接收端在场时按它的能力确定，否则按旁观的接收端的能力确定。
fn planned(main: &Seen, aside: &Seen, plan: &Plan, context: &str) {
    let size = plan.video.map(|video| video.size);
    if main.present {
        assert_eq!(size, Some(WIDE), "{context}");
    } else {
        assert!(aside.present, "{context}");
        assert_eq!(size, Some(SMALL), "{context}");
    }
}

/// 内容源所知的各个触点，由送往它的触控得出。一次投屏结束时作废。
#[derive(Default)]
struct Fingers {
    /// 主接收端的手指处于按下状态。
    pressed: bool,
    /// 出自旁观的接收端而处于按下状态的各个触点的编号。
    held: BTreeSet<u8>,
}

impl Fingers {
    /// 记下送往内容源的一次触控，并核对触控以主接收端为先：主接收端的手指按下之前，旁观的接收端的手指
    /// 已被取消；其间旁观的接收端的手指不按下、不移动；没有按下过的手指不报告抬起。
    fn touched(&mut self, touch: &Touch, context: &str) {
        let down = matches!(touch.phase, Phase::Began | Phase::Moved);
        if touch.pointer == ON_MAIN {
            self.pressed = down;
            assert!(!down || self.held.is_empty(), "{context}");
        } else if touch.pointer == ON_ASIDE + APART {
            if down {
                assert!(!self.pressed, "{context}");
                self.held.insert(touch.pointer);
            } else {
                assert!(self.held.remove(&touch.pointer), "{context}");
            }
        }
    }
}

/// 送往内容源的一项回馈出自在场的接收端：触点的编号说明它出自哪一方、该方是否在观看。
fn relayed(main: &Seen, aside: &Seen, feedback: &Feedback, context: &str) {
    match feedback {
        Feedback::Input(Entered::Touch(touch)) if touch.pointer == ON_MAIN => {
            assert!(main.present, "{context}");
        }
        // 编号不变：旁观的接收端独自接收。
        Feedback::Input(Entered::Touch(touch)) if touch.pointer == ON_ASIDE => {
            assert!(!main.present && aside.present, "{context}");
        }
        // 编号加上了 `APART`：它在观看，或它不再观看时尚未抬起的手指被取消。
        Feedback::Input(Entered::Touch(touch)) => {
            assert_eq!(touch.pointer, ON_ASIDE + APART, "{context}");
            assert!(main.plan.is_some(), "{context}");
            assert!(
                aside.plan.is_some() || touch.phase == Phase::Cancelled,
                "{context}"
            );
        }
        // 只有主接收端有按键。
        Feedback::Input(_) => assert!(main.present, "{context}"),
        Feedback::KeyframeNeeded => {
            assert!(main.plan.is_some() || aside.plan.is_some(), "{context}");
        }
        other => panic!("用例没有交付过该项回馈：{other:?}。{context}"),
    }
}

#[test]
fn whatever_both_sinks_the_source_and_the_user_do_each_sink_is_asked_only_what_it_can_do() {
    // 各个种子合计：旁观的接收端观看时得到的帧数、独自接收时得到的帧数，以及接收的一方更换的次数。
    let (mut watched, mut alone, mut superseded) = (0_u32, 0_u32, 0_u32);
    for seed in 0..400 {
        let mut rng = Rng::new(seed);
        let sinks = Strict::new(Together::new(LARGEST));
        let below = Beside::new(Passthrough::new(), sinks);
        let mut stacked: Stacked = Stack::new(below, Strict::new(Session::new()));
        let mut now = Instant::ORIGIN;
        assert!(stacked.poll_output(now).is_none());
        let (mut main, mut aside) = (Seen::default(), Seen::default());
        let mut fingers = Fingers::default();

        for step in 0..300 {
            now = now + Duration::from_millis(rng.below(2_500));
            let input = pick(&mut rng, now);
            match &input {
                Input::Below(Either::Right(Either::Left(notice))) => match notice {
                    SinkNotice::Offer(_) => main.present = true,
                    SinkNotice::Ended(_) => main.leaves(),
                    _ => {}
                },
                Input::Below(Either::Right(Either::Right(notice))) => match notice {
                    SinkNotice::Offer(_) => aside.present = true,
                    SinkNotice::Ended(_) => aside.leaves(),
                    _ => {}
                },
                _ => {}
            }
            stacked.handle(now, input);

            let mut before: Option<String> = None;
            while let Some(output) = stacked.poll_output(now) {
                let context = format!("种子 {seed} 第 {step} 步：{output:?}");
                match &output {
                    Output::Below(Either::Right(Either::Left(request))) => {
                        main.asked(request, &context);
                    }
                    Output::Below(Either::Right(Either::Right(request))) => {
                        // 主接收端在场时它只是观看；不在场时由它决定计划，得到会话的全部要求。
                        let watching = main.present;
                        aside.asked(request, &context);
                        if watching {
                            watches(&main, &aside, request, before.as_deref(), &context);
                        }
                        if matches!(request, SinkRequest::Content(Content::Video(_))) {
                            *(if watching { &mut watched } else { &mut alone }) += 1;
                        }
                    }
                    Output::Below(Either::Left(SourceRequest::Feedback(feedback))) => {
                        relayed(&main, &aside, feedback, &context);
                        if let Feedback::Input(Entered::Touch(touch)) = feedback {
                            fingers.touched(touch, &context);
                        }
                    }
                    Output::Above(Event::Started(plan)) => {
                        fingers = Fingers::default();
                        planned(&main, &aside, plan, &context);
                    }
                    Output::Above(Event::Replanned(plan)) => {
                        planned(&main, &aside, plan, &context);
                    }
                    Output::Above(Event::Ended { reason, .. }) => {
                        fingers = Fingers::default();
                        let taken_over = *reason == EndReason::Superseded;
                        assert!(!taken_over || main.present, "{context}");
                        superseded += u32::from(taken_over);
                    }
                    _ => {}
                }
                before = Some(written(&output));
            }
            // 旁观的接收端不在观看时，内容源一侧没有它按下而不再抬起的手指。
            let watching = main.present && aside.plan.is_some();
            assert!(
                watching || fingers.held.is_empty(),
                "种子 {seed} 第 {step} 步：内容源一侧留有旁观的接收端按下的手指"
            );
        }
    }
    // 各种情形均出现过足够多次。
    assert!(watched > 1_500, "观看时只得到 {watched} 帧");
    assert!(alone > 800, "独自接收时只得到 {alone} 帧");
    assert!(superseded > 300, "接收的一方只更换了 {superseded} 次");
}
