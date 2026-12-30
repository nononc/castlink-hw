//! 扮演车机的会话状态机与虚拟 CarLife 手机在仿真中完成整个过程。

use std::sync::OnceLock;
use std::time::Duration;

use box_entropy::Entropy;
use box_model::audio::{Lane, MicrophoneAudio, PerLane};
use box_model::capability::{Plan, SourceOffer, VideoPlan};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input, InputKinds, Phase, Point, Ratio, Touch};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::EndReason;
use box_model::video::{Codec, Size};
use box_sim::{DatagramProfile, Node, Sim};
use box_types::{Instant, Strict};
use bytes::Bytes;
use proto_carlife::car::MICROPHONE;
use proto_carlife::key::Private;
use proto_carlife::phone::{Manner, Phone};
use proto_carlife::source::{Settings, Source};

type Boxed = Strict<Source>;
type Handset = Strict<Phone>;

const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
const SETTLE: Duration = Duration::from_secs(3);
/// 可向手机要求的画面的上限。
const LARGEST: Size = Size {
    width: 1920,
    height: 1080,
};
/// 计划中画面的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

/// 内容加密所用的私钥：生成一次，各个用例共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

fn picture(keyframe: bool, data: &[u8]) -> PhoneCommand {
    PhoneCommand::Picture {
        keyframe,
        data: data.to_vec(),
    }
}

/// 计划：画面 1280×720，媒体一路取能力中的第一种格式，使用麦克风。
fn plan_from(offer: &SourceOffer) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: SIZE,
            frame_rate: 30,
        }),
        audio: PerLane {
            media: offer.audio.media.first().copied(),
            ..PerLane::default()
        },
        microphone: vec![MICROPHONE],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    phone: Node<Handset>,
}

fn scene(mut sim: Sim, settings: Settings, manner: Manner) -> Scene {
    let boxed = sim.add_node("box", Strict::new(Source::new(settings, Some(private()))));
    let address = sim.address(boxed.id());
    let phone = sim.add_node("phone", Strict::new(Phone::new(address, manner)));
    Scene { sim, boxed, phone }
}

/// 不要求内容加密的转接盒与通常的手机。
fn plain() -> Scene {
    let settings = Settings {
        encrypts: false,
        ..Settings::new(LARGEST)
    };
    scene(Sim::new(7), settings, Manner::default())
}

impl Scene {
    fn phone(&mut self, command: PhoneCommand) {
        self.sim.command(self.phone, command);
        self.sim.run_for(SETTLE);
    }

    fn source(&mut self, request: SourceRequest) {
        self.sim.command(self.boxed, request);
        self.sim.run_for(SETTLE);
    }

    fn feedback(&mut self, feedback: Feedback) {
        self.source(SourceRequest::Feedback(feedback));
    }

    fn noticed(&mut self) -> Vec<SourceNotice> {
        self.sim.take_events(self.boxed)
    }

    fn seen(&mut self) -> Vec<PhoneEvent> {
        self.sim.take_events(self.phone)
    }

    /// 至今报告的事中恰是一次能力：返回该能力。
    fn offered(&mut self, when: &str) -> SourceOffer {
        match self.noticed().as_slice() {
            [SourceNotice::Offer(offer)] => offer.clone(),
            other => panic!("{when}应当恰好报告一次能力：{other:?}"),
        }
    }

    /// 手机接入，计划下达，手机得知画面并答复同样的大小。
    fn project(&mut self) -> Plan {
        self.phone(PhoneCommand::Join);
        let plan = plan_from(&self.offered("手机接入之后"));
        self.source(SourceRequest::Start(plan.clone()));
        let planned = PhoneEvent::Planned {
            size: SIZE,
            frame_rate: 30,
        };
        assert_eq!(self.seen(), [planned]);
        assert!(self.noticed().is_empty());
        plan
    }

    /// 手机送出参数集与一个关键帧：上层得到参数集与该帧。
    fn show(&mut self) {
        let key = unit(0x65, 300);
        self.sim
            .command(self.phone, PhoneCommand::Configure(SETS.to_vec()));
        self.phone(picture(true, &key));
        let noticed = self.noticed();
        let [SourceNotice::Content(Content::VideoConfig(config)), SourceNotice::Content(Content::Video(frame))] =
            noticed.as_slice()
        else {
            panic!("应当先报告参数集，再报告画面：{noticed:?}");
        };
        assert_eq!(&config.parameter_sets[..], &SETS[..]);
        assert_eq!((frame.keyframe, &frame.data[..]), (true, &key[..]));
    }
}

/// 一次投屏自手机接入至会话要求停止：画面、声音、触控与麦克风逐项核对；停止之后手机自行再次接入。
fn whole(mut scene: Scene, sealed: bool) {
    scene.project();
    assert_eq!(scene.sim.machine(scene.boxed).inner().sealed(), sealed);
    assert_eq!(scene.sim.machine(scene.phone).inner().sealed(), sealed);
    scene.show();

    // 其后的一帧不带参数集，逐字节相同。
    let delta = unit(0x41, 5_000);
    scene.phone(picture(false, &delta));
    let noticed = scene.noticed();
    let [SourceNotice::Content(Content::Video(frame))] = noticed.as_slice() else {
        panic!("应当报告一帧画面：{noticed:?}");
    };
    assert_eq!((frame.keyframe, &frame.data[..]), (false, &delta[..]));

    // 声音：开始、一段、停止。
    scene.sim.command(scene.phone, PhoneCommand::SoundStart);
    scene.phone(PhoneCommand::Sound(vec![5; 1_920]));
    scene.phone(PhoneCommand::SoundStop);
    let noticed = scene.noticed();
    let [SourceNotice::Content(Content::AudioStart { lane, format }), SourceNotice::Content(Content::Audio(sound)), SourceNotice::Content(Content::AudioStop { lane: stopped })] =
        noticed.as_slice()
    else {
        panic!("一段声音应当报告为开始、内容、停止：{noticed:?}");
    };
    assert_eq!(
        (*lane, *stopped, sound.lane),
        (Lane::Media, Lane::Media, Lane::Media)
    );
    assert_eq!((format.sample_rate, format.channels), (48_000, 2));
    assert_eq!(&sound.data[..], &[5; 1_920][..]);

    // 触控：画面右下角的一次按下送达手机。
    let corner = Touch {
        pointer: 2,
        phase: Phase::Began,
        point: Point {
            x: Ratio(u16::MAX),
            y: Ratio(u16::MAX),
        },
    };
    scene.feedback(Feedback::Input(Input::Touch(corner)));
    let touched = PhoneEvent::Touched {
        pointer: 2,
        phase: Phase::Began,
        x: u16::MAX,
        y: u16::MAX,
    };
    assert_eq!(scene.seen(), [touched]);

    // 麦克风：手机要求使用，车机的声音送达手机，手机停止使用。
    scene.phone(PhoneCommand::Listen(true));
    let open = Content::MicrophoneOpen { format: MICROPHONE };
    assert_eq!(scene.noticed(), [SourceNotice::Content(open)]);
    let voice = MicrophoneAudio {
        data: Bytes::from_static(&[9, 8, 7, 6]),
        received: Instant::ORIGIN,
    };
    scene.feedback(Feedback::Microphone(voice));
    assert_eq!(scene.seen(), [PhoneEvent::Voice(vec![9, 8, 7, 6])]);
    scene.phone(PhoneCommand::Listen(false));
    assert_eq!(
        scene.noticed(),
        [SourceNotice::Content(Content::MicrophoneClose)]
    );

    // 会话要求停止：手机得知，连接断开；它随后自行再次发出数据报，转接盒重新连接并再次报告能力。
    scene.source(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(scene.seen(), [PhoneEvent::Stopped, PhoneEvent::Gone]);
    scene.offered("停止之后手机再次接入时");
}

#[test]
fn a_whole_projection_runs_from_the_call_of_the_phone_to_the_stop() {
    whole(plain(), false);
}

#[test]
fn a_whole_projection_runs_the_same_with_its_content_sealed() {
    let scene = scene(Sim::new(7), Settings::new(LARGEST), Manner::default());
    whole(scene, true);
}

#[test]
fn a_phone_with_nothing_to_show_stays_for_minutes() {
    let mut scene = plain();
    scene.project();
    // 五分钟之内手机没有送出任何画面：它的心跳使转接盒不放弃它。
    scene.sim.run_for(Duration::from_secs(300));
    assert!(scene.noticed().is_empty());
    assert!(scene.seen().is_empty());
    scene.show();
}

#[test]
fn the_car_turning_away_and_back_is_told_to_the_phone_and_no_picture_comes_meanwhile() {
    let mut scene = plain();
    scene.project();
    scene.show();

    // 车机切换到其他界面：手机得知，其间它不发送画面。
    scene.feedback(Feedback::Presence(Presence::Hidden));
    assert_eq!(scene.seen(), [PhoneEvent::Hidden(true)]);
    scene.phone(picture(false, &unit(0x41, 200)));
    assert!(scene.noticed().is_empty());

    // 车机返回：手机得知，此后的画面再次到达。
    scene.feedback(Feedback::Presence(Presence::Shown));
    assert_eq!(scene.seen(), [PhoneEvent::Hidden(false)]);
    let key = unit(0x65, 200);
    scene.phone(picture(true, &key));
    let noticed = scene.noticed();
    let [SourceNotice::Content(Content::Video(frame))] = noticed.as_slice() else {
        panic!("应当报告一帧画面：{noticed:?}");
    };
    assert_eq!((frame.keyframe, &frame.data[..]), (true, &key[..]));
}

#[test]
fn a_keyframe_request_and_whether_the_media_can_play_reach_the_phone() {
    let mut scene = plain();
    scene.project();
    scene.show();

    scene.feedback(Feedback::KeyframeNeeded);
    assert_eq!(scene.seen(), [PhoneEvent::KeyframeAsked]);

    for available in [false, true] {
        scene.feedback(Feedback::AudioOutput {
            lane: Lane::Media,
            available,
        });
        let output = PhoneEvent::Output {
            lane: Lane::Media,
            available,
        };
        assert_eq!(scene.seen(), [output]);
    }
    // 其余各路能否播放没有对应的消息。
    scene.feedback(Feedback::AudioOutput {
        lane: Lane::Guidance,
        available: false,
    });
    assert!(scene.seen().is_empty());
}

#[test]
fn a_phone_that_answers_another_size_is_dropped_and_offered_again_when_it_calls_again() {
    let settings = Settings {
        encrypts: false,
        ..Settings::new(LARGEST)
    };
    let fixed = Manner {
        size: Some(Size {
            width: 800,
            height: 480,
        }),
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(7), settings, fixed);
    scene.phone(PhoneCommand::Join);
    let plan = plan_from(&scene.offered("手机接入之后"));

    // 手机答复的大小与计划不同：本次投屏以协商失败结束，连接断开；手机随后再次接入，转接盒再次报告能力。
    scene.source(SourceRequest::Start(plan));
    let noticed = scene.noticed();
    let [SourceNotice::Ended(EndReason::NegotiationFailed), SourceNotice::Offer(_)] =
        noticed.as_slice()
    else {
        panic!("应当以协商失败结束，手机再次接入之后再次报告能力：{noticed:?}");
    };
    let planned = PhoneEvent::Planned {
        size: SIZE,
        frame_rate: 30,
    };
    assert_eq!(
        scene.seen(),
        [planned, PhoneEvent::Stopped, PhoneEvent::Gone]
    );

    // 会话没有再次下达计划：此后双方保持连接，不再有往来。
    scene.sim.run_for(Duration::from_secs(30));
    assert!(scene.noticed().is_empty());
    assert!(scene.seen().is_empty());
}

#[test]
fn datagrams_that_are_lost_are_sent_again_until_the_box_connects() {
    let mut scene = plain();
    // 数据报一概丢失：转接盒无从得知手机的地址。
    let lossy = DatagramProfile {
        loss: 1000,
        ..scene.sim.datagram_profile()
    };
    let clear = scene.sim.datagram_profile();
    scene.sim.set_datagram_profile(lossy);
    scene.sim.command(scene.phone, PhoneCommand::Join);
    scene.sim.run_for(Duration::from_secs(7));
    assert!(scene.noticed().is_empty());

    // 数据报不再丢失：手机此后发出的下一个数据报使转接盒连接它。
    scene.sim.set_datagram_profile(clear);
    scene.sim.run_for(SETTLE);
    scene.offered("数据报送达之后");
}
