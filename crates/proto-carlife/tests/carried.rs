//! 扮演手机的会话状态机与虚拟 CarLife 车机在仿真中完成整个过程。

use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoPlan};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::{sweep, Node, Rng, Sim};
use box_types::{Instant, Strict};
use bytes::Bytes;
use proto_carlife::car::{Profile, MICROPHONE};
use proto_carlife::head_unit::{HeadUnit, Manner};
use proto_carlife::message::Version;
use proto_carlife::sink::{Settings, Sink};

type Boxed = Strict<Sink>;
type Vehicle = Strict<HeadUnit>;

const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
const SETTLE: Duration = Duration::from_secs(3);

const MUSIC: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    car: Node<Vehicle>,
}

fn scene(mut sim: Sim, manner: Manner) -> Scene {
    let settings = Settings::new([7; 32]);
    let boxed = sim.add_node("box", Strict::new(Sink::new(settings)));
    let address = sim.address(boxed.id());
    let car = sim.add_node("car", Strict::new(HeadUnit::new(address, manner)));
    Scene { sim, boxed, car }
}

impl Scene {
    fn car(&mut self, command: CarCommand) {
        self.sim.command(self.car, command);
        self.sim.run_for(SETTLE);
    }

    fn sink(&mut self, request: SinkRequest) {
        self.sim.command(self.boxed, request);
        self.sim.run_for(SETTLE);
    }

    fn content(&mut self, content: Content) {
        self.sink(SinkRequest::Content(content));
    }

    fn noticed(&mut self) -> Vec<SinkNotice> {
        self.sim.take_events(self.boxed)
    }

    fn seen(&mut self) -> Vec<CarEvent> {
        self.sim.take_events(self.car)
    }

    /// 车机出现并报到：返回向上层报告的能力。
    fn arrive(&mut self) -> SinkOffer {
        self.car(CarCommand::Arrive);
        match self.noticed().as_slice() {
            [SinkNotice::Offer(offer)] => offer.clone(),
            other => panic!("车机报到之后应当恰好报告一次能力：{other:?}"),
        }
    }

    /// 车机报到，计划下达，车机得知画面的大小并要求开始。
    fn project(&mut self) -> Plan {
        let offer = self.arrive();
        let size = offer.video.expect("车机有屏幕").sizes[0];
        let plan = plan(size);
        self.sink(SinkRequest::Start(plan.clone()));
        assert_eq!(self.seen(), [CarEvent::Began { size }]);
        plan
    }
}

fn plan(size: Size) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size,
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(MUSIC),
            guidance: Some(MICROPHONE),
            voice: Some(MICROPHONE),
            call: Some(MICROPHONE),
        },
        microphone: vec![MICROPHONE],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

fn config() -> Content {
    Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(&SETS),
    })
}

fn frame(keyframe: bool, data: &[u8]) -> Content {
    Content::Video(VideoFrame {
        data: Bytes::copy_from_slice(data),
        keyframe,
        received: Instant::ORIGIN,
    })
}

fn picture(keyframe: bool, data: &[u8]) -> CarEvent {
    CarEvent::Picture {
        keyframe,
        data: data.to_vec(),
    }
}

fn with_sets(picture: &[u8]) -> Vec<u8> {
    [&SETS[..], picture].concat()
}

fn sound(lane: Lane, data: &[u8]) -> Content {
    Content::Audio(AudioFrame {
        lane,
        data: Bytes::copy_from_slice(data),
        received: Instant::ORIGIN,
    })
}

const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

#[test]
fn the_car_reports_in_and_what_it_can_take_is_offered() {
    let mut scene = scene(Sim::new(1), Manner::default());
    let offer = scene.arrive();

    let video = offer.video.as_ref().expect("车机有屏幕");
    assert_eq!(video.codecs, [Codec::H264]);
    assert_eq!(video.sizes[0], SCREEN);
    assert_eq!(video.max_frame_rate, 30);
    assert_eq!(offer.audio.media[0], MUSIC);
    let speech = Format {
        sample_rate: 48_000,
        channels: 1,
    };
    assert_eq!(offer.audio.call[0], speech);
    assert!(offer.audio.call.contains(&MICROPHONE));
    assert_eq!(offer.microphone, [MICROPHONE]);
    assert!(offer.inputs.touch && offer.inputs.keys && offer.inputs.rotary);

    // 对车机的了解来自它的各项报告。
    let known = scene.sim.machine(scene.boxed).inner().car();
    assert_eq!(known.version, Some(Version { major: 1, minor: 0 }));
    assert_eq!(known.profile(), Some(Profile::Kept));
    let model = known.device.as_ref().map(|device| device.model.as_str());
    assert_eq!(model, Some("Head Unit"));
    assert!(known.features.listed);
    assert_eq!(known.basis().map(|basis| basis.screen), Some(SCREEN));

    // 车机一侧得知手机的设备信息。
    let phone = scene.sim.machine(scene.car).inner().phone();
    assert_eq!(phone.map(|phone| phone.brand.as_str()), Some("CastLink"));
    assert!(scene.seen().is_empty(), "计划下达之前车机不开始");
}

#[test]
fn the_picture_and_the_sound_reach_the_car_and_its_input_comes_back() {
    let mut scene = scene(Sim::new(2), Manner::default());
    let plan = scene.project();

    // 画面：第一个关键帧连同参数集，其后的帧原样。
    let (key, delta) = (unit(0x65, 3000), unit(0x41, 700));
    scene.content(config());
    scene.content(frame(true, &key));
    scene.content(frame(false, &delta));
    assert_eq!(
        scene.seen(),
        [picture(true, &with_sets(&key)), picture(false, &delta)]
    );
    assert_eq!(
        scene.noticed(),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );

    // 四路声音：媒体、播报各占一条通道，语音助手与通话先后使用语音通道。
    let samples: Vec<u8> = (0..1920u32).map(|index| (index % 251) as u8).collect();
    for lane in Lane::ALL {
        let format = plan.audio.get(lane).expect("计划中有该路");
        scene.content(Content::AudioStart { lane, format });
        scene.content(sound(lane, &samples));
        scene.content(Content::AudioStop { lane });
        let heard = match lane {
            Lane::Call => Lane::Voice,
            other => other,
        };
        assert_eq!(
            scene.seen(),
            [
                CarEvent::SoundStarted {
                    lane: heard,
                    format
                },
                CarEvent::Sound {
                    lane: heard,
                    data: samples.clone()
                },
                CarEvent::SoundStopped { lane: heard },
            ],
            "{lane:?}"
        );
    }
    assert!(scene.noticed().is_empty());

    // 麦克风：手机要求录音，车机的声音交给上层，手机要求停止。
    scene.content(Content::MicrophoneOpen { format: MICROPHONE });
    assert_eq!(scene.seen(), [CarEvent::Listening(true)]);
    scene.car(CarCommand::Speak(vec![9, 8, 7, 6]));
    let noticed = scene.noticed();
    let [SinkNotice::Feedback(Feedback::Microphone(voice))] = noticed.as_slice() else {
        panic!("麦克风的声音应当交付：{noticed:?}");
    };
    assert_eq!(&voice.data[..], [9, 8, 7, 6]);
    scene.content(Content::MicrophoneClose);
    assert_eq!(scene.seen(), [CarEvent::Listening(false)]);

    // 输入：触控按画面内的比例，按键是一次按下与抬起，旋钮转过一格。
    let touched = |phase, x: u32, y: u32| {
        SinkNotice::Feedback(Feedback::Input(Input::Touch(Touch {
            pointer: 0,
            phase,
            point: Point {
                x: Ratio::of(x, 1280),
                y: Ratio::of(y, 720),
            },
        })))
    };
    let tap = |phase, x, y| CarCommand::Tap {
        pointer: 0,
        phase,
        x,
        y,
    };
    scene.car(tap(Phase::Began, 640, 360));
    scene.car(tap(Phase::Moved, 700, 300));
    scene.car(tap(Phase::Ended, 700, 300));
    assert_eq!(
        scene.noticed(),
        [
            touched(Phase::Began, 640, 360),
            touched(Phase::Moved, 700, 300),
            touched(Phase::Ended, 700, 300),
        ]
    );
    for pressed in [true, false] {
        let key = Key::Home;
        scene.car(CarCommand::Press { key, pressed });
    }
    scene.car(CarCommand::Turn(Turn::Clockwise));
    let keyed = |pressed| {
        let key = Key::Home;
        SinkNotice::Feedback(Feedback::Input(Input::Key { key, pressed }))
    };
    assert_eq!(
        scene.noticed(),
        [
            keyed(true),
            keyed(false),
            SinkNotice::Feedback(Feedback::Input(Input::Rotary(Turn::Clockwise))),
        ]
    );
    assert!(scene.seen().is_empty());
}

#[test]
fn a_car_that_wants_encryption_gets_everything_sealed_both_ways() {
    let manner = Manner {
        encrypts: true,
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(3), manner);
    scene.project();
    assert!(scene.sim.machine(scene.boxed).inner().sealed());
    assert!(scene.sim.machine(scene.car).inner().sealed());

    // 加密之后的内容由车机以它一侧的密钥还原：画面、声音与麦克风的声音均逐字节相同。
    let (key, delta) = (unit(0x65, 3000), unit(0x41, 700));
    scene.content(config());
    scene.content(frame(true, &key));
    scene.content(frame(false, &delta));
    assert_eq!(
        scene.seen(),
        [picture(true, &with_sets(&key)), picture(false, &delta)]
    );

    let lane = Lane::Media;
    scene.content(Content::AudioStart {
        lane,
        format: MUSIC,
    });
    scene.content(sound(lane, &[1, 2, 3, 4, 5, 6, 7, 8]));
    assert_eq!(
        scene.seen(),
        [
            CarEvent::SoundStarted {
                lane,
                format: MUSIC
            },
            CarEvent::Sound {
                lane,
                data: vec![1, 2, 3, 4, 5, 6, 7, 8]
            },
        ]
    );

    scene.noticed();
    scene.content(Content::MicrophoneOpen { format: MICROPHONE });
    scene.car(CarCommand::Speak(vec![5; 320]));
    let noticed = scene.noticed();
    let [SinkNotice::Feedback(Feedback::Microphone(voice))] = noticed.as_slice() else {
        panic!("麦克风的声音应当交付：{noticed:?}");
    };
    assert_eq!(&voice.data[..], [5; 320]);
}

#[test]
fn the_car_stays_for_minutes_with_nothing_to_show() {
    for manner in [
        Manner::default(),
        Manner {
            encrypts: true,
            ..Manner::default()
        },
    ] {
        let mut scene = scene(Sim::new(4), manner);
        scene.arrive();
        // 没有手机：画面通道上只有心跳。
        scene.sim.run_for(Duration::from_secs(180));
        assert!(scene.seen().is_empty(), "车机不应当断开");
        assert!(scene.noticed().is_empty());

        // 投屏开始而画面静止时同样如此。
        scene.sink(SinkRequest::Start(plan(SCREEN)));
        scene.content(config());
        scene.content(frame(true, &unit(0x65, 100)));
        scene.seen();
        scene.sim.run_for(Duration::from_secs(180));
        assert!(scene.seen().is_empty(), "车机不应当断开");
    }
}

#[test]
fn the_car_turns_away_and_back_and_the_picture_resumes_from_a_keyframe() {
    for major in [1, 4] {
        let manner = Manner {
            version: Version { major, minor: 0 },
            ..Manner::default()
        };
        let mut scene = scene(Sim::new(5), manner);
        scene.project();
        let (key, delta) = (unit(0x65, 3000), unit(0x41, 700));
        scene.content(config());
        scene.content(frame(true, &key));
        scene.seen();
        scene.noticed();

        scene.car(CarCommand::Hide(true));
        let hidden = SinkNotice::Feedback(Feedback::Presence(Presence::Hidden));
        assert_eq!(scene.noticed(), [hidden]);
        scene.content(frame(false, &delta));
        assert!(scene.seen().is_empty(), "暂停期间画面不发送");

        scene.car(CarCommand::Hide(false));
        assert_eq!(
            scene.noticed(),
            [
                SinkNotice::Feedback(Feedback::Presence(Presence::Shown)),
                SinkNotice::Feedback(Feedback::KeyframeNeeded),
            ]
        );
        // 关键帧到达之前的帧不发送；关键帧到达之后画面恢复，车机所见的关键帧以参数集开头。
        scene.content(frame(false, &delta));
        assert!(scene.seen().is_empty());
        let again = unit(0x65, 2000);
        scene.content(frame(true, &again));
        scene.content(frame(false, &delta));
        assert_eq!(
            scene.seen(),
            [picture(true, &with_sets(&again)), picture(false, &delta)],
            "主版本 {major}"
        );
    }
}

#[test]
fn a_car_that_loses_the_audio_focus_is_told_as_unable_to_play_media_until_it_regains_it() {
    let mut scene = scene(Sim::new(12), Manner::default());
    scene.project();
    let lane = Lane::Media;
    for busy in [true, false] {
        scene.car(CarCommand::Busy { lane, busy });
        let available = !busy;
        let output = Feedback::AudioOutput { lane, available };
        assert_eq!(scene.noticed(), [SinkNotice::Feedback(output)]);
    }
    assert!(scene.seen().is_empty());
}

#[test]
fn a_car_of_a_version_the_phone_does_not_speak_is_turned_away_each_time() {
    let manner = Manner {
        version: Version { major: 2, minor: 0 },
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(6), manner);
    for _ in 0..3 {
        // 手机答复版本不相符，车机随即断开；它再次出现时同样如此。
        scene.car(CarCommand::Arrive);
        assert_eq!(scene.seen(), [CarEvent::Gone]);
        assert!(scene.noticed().is_empty(), "没有能力可以报告");
    }
}

#[test]
fn a_car_that_fails_the_phone_on_the_challenge_is_not_offered() {
    // 挑战不是手机所能应答的一种：本次连接结束，没有报告过能力，不报告结束。
    let manner = Manner {
        challenge: Some("1.0;q1w2e3".into()),
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(7), manner);
    scene.car(CarCommand::Arrive);
    assert_eq!(scene.seen(), [CarEvent::Gone]);
    assert!(scene.noticed().is_empty());
}

#[test]
fn a_stop_is_told_to_the_car_which_leaves_and_may_come_again() {
    let mut scene = scene(Sim::new(8), Manner::default());
    scene.project();
    scene.content(config());
    scene.content(frame(true, &unit(0x65, 500)));
    scene.seen();
    scene.noticed();

    scene.sink(SinkRequest::Stop(EndReason::Requested));
    assert_eq!(scene.seen(), [CarEvent::Ended, CarEvent::Gone]);
    assert!(scene.noticed().is_empty(), "被要求停止时不报告结束");

    // 车机再次出现：能力重新报告，投屏重新开始，第一个关键帧再次带有参数集。
    let plan = scene.project();
    assert_eq!(plan.video.map(|video| video.size), Some(SCREEN));
    let key = unit(0x65, 800);
    scene.content(config());
    scene.content(frame(true, &key));
    assert_eq!(scene.seen(), [picture(true, &with_sets(&key))]);
    assert_eq!(
        scene.noticed(),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );
}

#[test]
fn the_car_leaving_ends_the_projection_once() {
    let mut scene = scene(Sim::new(9), Manner::default());
    scene.project();
    scene.noticed();

    scene.car(CarCommand::Leave);
    assert_eq!(scene.seen(), [CarEvent::Gone]);
    assert_eq!(scene.noticed(), [SinkNotice::Ended(EndReason::PeerClosed)]);

    // 没有车机时下达的内容无处可去。
    scene.content(frame(true, &unit(0x65, 100)));
    assert!(scene.noticed().is_empty());
    assert!(scene.seen().is_empty());
}

/// 会话下达的任意一项要求。
fn request(rng: &mut Rng, size: Size) -> SinkRequest {
    let lane = Lane::Media;
    let content = match rng.below(12) {
        0 => return SinkRequest::Start(plan(size)),
        1 => return SinkRequest::Stop(EndReason::Requested),
        2 => config(),
        3..=6 => {
            let keyframe = rng.below(4) == 0;
            let kind = if keyframe { 0x65 } else { 0x41 };
            let length = rng.below(2000) as usize + 1;
            frame(keyframe, &unit(kind, length))
        }
        7 => Content::AudioStart {
            lane,
            format: MUSIC,
        },
        8 => {
            let length = rng.below(4000) as usize;
            sound(lane, &rng.bytes(length))
        }
        9 => Content::AudioStop { lane },
        10 => Content::MicrophoneOpen { format: MICROPHONE },
        _ => Content::MicrophoneClose,
    };
    SinkRequest::Content(content)
}

/// 车机上发生的任意一件事。
fn happening(rng: &mut Rng) -> CarCommand {
    match rng.below(12) {
        0 => CarCommand::Arrive,
        1 => CarCommand::Leave,
        2 => CarCommand::Hide(true),
        3 => CarCommand::Hide(false),
        4 => CarCommand::Speak(rng.bytes(320)),
        5 => CarCommand::Press {
            key: Key::Home,
            pressed: true,
        },
        6 => CarCommand::Turn(Turn::CounterClockwise),
        7 => CarCommand::Busy {
            lane: Lane::Media,
            busy: rng.below(2) == 0,
        },
        _ => {
            let phases = [Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled];
            CarCommand::Tap {
                pointer: rng.below(2) as u8,
                phase: phases[rng.below(4) as usize],
                x: rng.below(1280) as u16,
                y: rng.below(720) as u16,
            }
        }
    }
}

#[test]
fn whatever_the_session_and_the_car_do_the_inner_conditions_hold_and_the_car_can_come_again() {
    sweep(0..24, |seed| {
        let mut rng = Rng::new(seed ^ 0x00C0_FFEE);
        let manner = Manner {
            version: Version {
                major: [1, 3, 4][rng.below(3) as usize],
                minor: 0,
            },
            encrypts: rng.below(2) == 0,
            contacts: rng.below(2) == 0,
            ..Manner::default()
        };
        // 链路、时钟与时延均随种子而定；两台状态机各自核对内部的条件。
        let mut scene = scene(Sim::harsh(seed), manner);
        scene.sim.command(scene.car, CarCommand::Arrive);
        for _ in 0..300 {
            match rng.below(3) {
                0 => scene.sim.command(scene.boxed, request(&mut rng, SCREEN)),
                1 => scene.sim.command(scene.car, happening(&mut rng)),
                _ => {}
            }
            let pause = rng.below(400);
            scene.sim.run_for(Duration::from_millis(pause));
        }

        // 此后双方安定下来，车机离开并再次出现：能力仍然报告，投屏仍然开始，画面送达车机。
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.command(scene.car, CarCommand::Leave);
        scene.sim.run_for(Duration::from_secs(10));
        scene.noticed();
        scene.seen();
        scene.sim.command(scene.car, CarCommand::Arrive);
        let mut offer = None;
        for _ in 0..40 {
            scene.sim.run_for(Duration::from_millis(500));
            let offered = scene.noticed().into_iter().find_map(|notice| match notice {
                SinkNotice::Offer(offer) => Some(offer),
                _ => None,
            });
            if offered.is_some() {
                offer = offered;
                break;
            }
        }
        let offer = offer.expect("车机再次出现之后应当报告能力");
        let size = offer.video.expect("车机有屏幕").sizes[0];
        scene
            .sim
            .command(scene.boxed, SinkRequest::Start(plan(size)));
        scene
            .sim
            .command(scene.boxed, SinkRequest::Content(config()));
        let key = unit(0x65, 500);
        let shown = (0..40).any(|_| {
            let keyframe = SinkRequest::Content(frame(true, &key));
            scene.sim.command(scene.boxed, keyframe);
            scene.sim.run_for(Duration::from_millis(500));
            let arrived = picture(true, &with_sets(&key));
            scene.seen().contains(&arrived)
        });
        assert!(shown, "车机再次出现之后画面应当送达");
    });
}
