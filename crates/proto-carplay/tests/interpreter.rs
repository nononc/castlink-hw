//! 虚拟 iPhone 之上转换共用命令与事件的一层：单独驱动，核对它交给虚拟 iPhone 的命令与上报的事件。

mod support;

use box_model::audio::Lane;
use box_model::capability::Plan;
use box_model::input::{Key, Phase, Ratio, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_types::{Input, InputOf, Instant, Machine, Output, Strict};
use bytes::Bytes;
use proto_carplay::audio;
use proto_carplay::modes;
use proto_carplay::phone::{Command, Event, Interpreter, Sound};
use proto_carplay::plist::Value;
use proto_carplay::streams::Kind;
use support::{
    annex_b, avc_record, capabilities, force_keyframe, length_prefixed, night_mode, plan, report,
    request_siri, sounding_plan, IDR, PPS, SIZE, SPEECH, SPS, STEREO,
};

const TOUCH: &str = "2a2a2a2a";
const KNOB: &str = "2a2a2a2b";
const MEDIA: &str = "2a2a2a2c";
const TELEPHONY: &str = "2a2a2a2d";

/// 被直接驱动的一层。
struct Driven {
    layer: Strict<Interpreter>,
}

impl Driven {
    fn new() -> Self {
        let mut layer = Strict::new(Interpreter::new());
        assert!(layer.poll_output(Instant::ORIGIN).is_none());
        Driven { layer }
    }

    /// 交付一项输入，给出它随即交给虚拟 iPhone 的命令与上报的事件。
    fn feed(&mut self, input: InputOf<Interpreter>) -> (Vec<Command>, Vec<PhoneEvent>) {
        self.layer.handle(Instant::ORIGIN, input);
        let (mut asked, mut seen) = (Vec::new(), Vec::new());
        while let Some(output) = self.layer.poll_output(Instant::ORIGIN) {
            match output {
                Output::Below(command) => asked.push(command),
                Output::Above(event) => seen.push(event),
                Output::Job(never) => match never {},
            }
        }
        (asked, seen)
    }

    /// 下达一条共用的命令，给出它交给虚拟 iPhone 的命令。命令不引起任何事件。
    fn command(&mut self, command: PhoneCommand) -> Vec<Command> {
        let (asked, seen) = self.feed(Input::Above(command));
        assert_eq!(seen, []);
        asked
    }

    /// 虚拟 iPhone 上报一件事，给出它上报的共用事件。该事不引起任何命令。
    fn event(&mut self, event: Event) -> Vec<PhoneEvent> {
        let (asked, seen) = self.feed(Input::Below(event));
        assert_eq!(asked, []);
        seen
    }

    /// 配件在事件连接上发来一条命令。
    fn told(&mut self, command: Value) -> Vec<PhoneEvent> {
        self.event(Event::Commanded(command))
    }
}

/// 已按 `plan` 连通的一层。
fn linked(plan: &Plan) -> Driven {
    let mut driven = Driven::new();
    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    assert_eq!(driven.event(Event::Informed(capabilities(plan))), []);
    // 连通时上报计划，另有用例核对。
    driven.event(Event::Linked);
    driven
}

fn pcm(format: box_model::audio::Format) -> audio::Format {
    audio::Format {
        codec: audio::Codec::Pcm,
        sample_rate: format.sample_rate,
        channels: format.channels,
    }
}

/// 以媒体的用途打开主声音流的请求。
fn music() -> Command {
    Command::OpenSound(Sound {
        kind: Kind::Main,
        purpose: "media".to_string(),
        format: pcm(STEREO),
        connection: 2,
        microphone: false,
    })
}

/// 以通话的用途打开主声音流并请求麦克风声音的请求。
fn call() -> Command {
    Command::OpenSound(Sound {
        kind: Kind::Main,
        purpose: "telephony".to_string(),
        format: pcm(SPEECH),
        connection: 3,
        microphone: true,
    })
}

fn play(samples: &'static [u8], frames: u32) -> Command {
    Command::Play {
        kind: Kind::Main,
        samples: Bytes::from_static(samples),
        frames,
    }
}

fn close() -> Command {
    Command::CloseSound(Kind::Main)
}

fn touched(pointer: u8, phase: Phase, x: u16, y: u16) -> PhoneEvent {
    PhoneEvent::Touched {
        pointer,
        phase,
        x: Ratio::of(u32::from(x), u32::from(SIZE.width)).0,
        y: Ratio::of(u32::from(y), u32::from(SIZE.height)).0,
    }
}

fn pressed(key: Key, pressed: bool) -> PhoneEvent {
    PhoneEvent::Pressed { key, pressed }
}

#[test]
fn joining_dials_and_the_capability_table_is_reported_as_the_plan_once_the_link_is_up() {
    let mut driven = Driven::new();

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    // 能力表到达时尚未连通，交来的内容无法执行：计划留待连通时上报。
    assert_eq!(driven.event(Event::Informed(capabilities(&plan()))), []);
    assert_eq!(
        driven.event(Event::Linked),
        [PhoneEvent::Planned {
            size: SIZE,
            frame_rate: 50
        }]
    );
}

#[test]
fn a_table_without_a_screen_is_not_reported_as_a_plan() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);

    assert_eq!(driven.event(Event::Informed(Value::dict([]))), []);
    assert_eq!(driven.event(Event::Linked), []);
}

#[test]
fn before_the_link_is_up_only_joining_and_leaving_are_carried_out() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);
    driven.event(Event::Informed(capabilities(&sounding_plan())));

    for early in [
        PhoneCommand::Configure(annex_b(&[SPS, PPS])),
        PhoneCommand::Picture {
            keyframe: true,
            data: annex_b(&[IDR]),
        },
        PhoneCommand::SoundStart,
        PhoneCommand::Sound(vec![1, 2, 3, 4]),
    ] {
        assert_eq!(driven.command(early.clone()), [], "{early:?}");
    }

    driven.event(Event::Linked);
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [call()],
        "连通之前的出声命令没有占用主声音流"
    );
}

#[test]
fn parameter_sets_go_as_a_configuration_record_and_pictures_with_length_prefixes() {
    let mut driven = linked(&plan());

    assert_eq!(
        driven.command(PhoneCommand::Configure(annex_b(&[SPS, PPS]))),
        [Command::Configure(avc_record(&[SPS], &[PPS]).into())]
    );
    let picture = PhoneCommand::Picture {
        keyframe: true,
        data: annex_b(&[IDR, SPS]),
    };
    assert_eq!(
        driven.command(picture),
        [Command::Picture(length_prefixed(&[IDR, SPS]).into())]
    );
}

#[test]
fn bytes_that_are_not_annex_b_are_not_sent() {
    let mut driven = linked(&plan());

    assert_eq!(driven.command(PhoneCommand::Configure(SPS.to_vec())), []);
    let picture = PhoneCommand::Picture {
        keyframe: true,
        data: IDR.to_vec(),
    };
    assert_eq!(driven.command(picture), []);
}

#[test]
fn sound_opens_the_main_stream_for_media_and_pieces_wait_until_it_is_open() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    let longer = vec![5, 6, 7, 8, 9, 10, 11, 12];
    assert_eq!(driven.command(PhoneCommand::Sound(longer)), []);

    let (asked, seen) = driven.feed(Input::Below(Event::SoundOpened(Kind::Main)));
    assert_eq!(
        asked,
        [
            play(&[2, 1, 4, 3], 1),
            play(&[6, 5, 8, 7, 10, 9, 12, 11], 2)
        ],
        "排队的声音依次发送，每个采样高字节在前"
    );
    assert_eq!(seen, []);

    assert_eq!(
        driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])),
        [play(&[2, 1, 4, 3], 1)],
        "打开之后交来的声音立即发送"
    );
    assert_eq!(driven.command(PhoneCommand::SoundStop), [close()]);
    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), []);
}

#[test]
fn the_microphone_is_asked_for_on_a_call_stream_and_its_sound_is_reported_low_byte_first() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
    assert_eq!(driven.event(Event::SoundOpened(Kind::Main)), []);
    let packet = audio::Packet {
        timestamp: 0,
        payload: vec![0x12, 0x34, 0xAB, 0xCD],
    };
    assert_eq!(
        driven.event(Event::Voice(packet)),
        [PhoneEvent::Voice(vec![0x34, 0x12, 0xCD, 0xAB])]
    );
    assert_eq!(driven.command(PhoneCommand::Listen(false)), [close()]);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), []);
}

#[test]
fn the_main_stream_serves_one_purpose_at_a_time() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), [close()]);

    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), []);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), [close()]);
}

#[test]
fn a_refused_stream_leaves_the_main_stream_free() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::SoundStart);

    assert_eq!(driven.event(Event::SoundRefused(Kind::Main)), []);

    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn without_sound_in_the_table_no_stream_is_asked_for() {
    let mut driven = linked(&plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
}

#[test]
fn lowering_the_media_volume_is_not_something_this_phone_asks_for() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::Quiet(30)), []);
}

/// 触控屏的一份报告：两个触点各自的像素位置与是否按下。
fn touches(contacts: [(u16, u16, bool); 2]) -> Value {
    let mut bytes = Vec::new();
    for (slot, (x, y, down)) in (0..).zip(contacts) {
        bytes.extend([slot, u8::from(down)]);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    report(TOUCH, &bytes)
}

#[test]
fn touch_reports_become_presses_moves_and_lifts_in_proportion_to_the_picture() {
    let mut driven = linked(&plan());
    let (right, bottom) = (SIZE.width - 1, SIZE.height - 1);

    assert_eq!(
        driven.told(touches([(0, 0, true), (0, 0, false)])),
        [touched(0, Phase::Began, 0, 0)]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, true), (640, 360, true)])),
        [
            PhoneEvent::Touched {
                pointer: 0,
                phase: Phase::Moved,
                x: u16::MAX,
                y: u16::MAX
            },
            touched(1, Phase::Began, 640, 360)
        ]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, true), (640, 360, true)])),
        [],
        "与上一份相同的报告中没有变化"
    );
    assert_eq!(
        driven.told(touches([(right, bottom, false), (640, 361, true)])),
        [
            touched(0, Phase::Ended, right, bottom),
            touched(1, Phase::Moved, 640, 361)
        ]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, false), (640, 361, false)])),
        [touched(1, Phase::Ended, 640, 361)]
    );
}

#[test]
fn a_touch_report_before_the_table_is_known_is_not_reported() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);

    assert_eq!(driven.told(touches([(0, 0, true), (0, 0, false)])), []);
}

#[test]
fn knob_reports_become_key_presses_releases_and_turns() {
    let mut driven = linked(&plan());
    let mut knob = |bytes: [u8; 4]| driven.told(report(KNOB, &bytes));

    assert_eq!(knob([2, 0, 0, 0]), [pressed(Key::Home, true)]);
    assert_eq!(knob([0, 0, 0, 0]), [pressed(Key::Home, false)]);
    assert_eq!(
        knob([5, 0, 0, 0]),
        [pressed(Key::Select, true), pressed(Key::Back, true)]
    );
    assert_eq!(knob([4, 0, 0, 0]), [pressed(Key::Select, false)]);
    assert_eq!(knob([4, 0, 0, 1]), [PhoneEvent::Turned(Turn::Clockwise)]);
    let back = PhoneEvent::Turned(Turn::CounterClockwise);
    assert_eq!(knob([4, 0, 0, 0xFE]), [back.clone(), back]);
    assert_eq!(knob([0, 0, 0, 0]), [pressed(Key::Back, false)]);
}

#[test]
fn media_reports_become_key_presses_and_releases() {
    let mut driven = linked(&plan());
    let mut media = |value: u8| driven.told(report(MEDIA, &[value]));

    assert_eq!(media(4), [pressed(Key::Next, true)]);
    assert_eq!(media(4), [], "同一个键仍处于按下状态");
    assert_eq!(
        media(5),
        [pressed(Key::Next, false), pressed(Key::Previous, true)]
    );
    assert_eq!(media(0), [pressed(Key::Previous, false)]);
    for (value, key) in [(1, Key::Play), (2, Key::Pause), (3, Key::PlayPause)] {
        assert_eq!(media(value), [pressed(key, true)]);
        assert_eq!(media(0), [pressed(key, false)]);
    }
    assert_eq!(media(6), [], "该取值表示的键不在共用的事件之内");
    assert_eq!(media(0), []);
}

#[test]
fn reports_of_other_devices_and_malformed_reports_are_not_reported() {
    let mut driven = linked(&plan());

    assert_eq!(driven.told(report(TELEPHONY, &[1])), []);
    assert_eq!(driven.told(report("2a2a2a2e", &[2, 0, 0, 0])), []);
    assert_eq!(driven.told(report(KNOB, &[2, 0, 0])), []);
    assert_eq!(driven.told(report(MEDIA, &[])), []);
    assert_eq!(driven.told(report(TOUCH, &[2, 1, 0, 0, 0, 0])), []);
    assert_eq!(driven.told(Value::dict([])), []);
}

#[test]
fn the_other_commands_of_the_accessory_are_reported_in_the_shared_events() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.told(force_keyframe()), [PhoneEvent::KeyframeAsked]);
    assert_eq!(driven.told(night_mode(false)), [], "原本即为白天");
    assert_eq!(driven.told(night_mode(true)), [PhoneEvent::Night(true)]);
    assert_eq!(driven.told(night_mode(true)), []);
    assert_eq!(driven.told(night_mode(false)), [PhoneEvent::Night(false)]);
    assert_eq!(driven.told(request_siri(2)), [pressed(Key::Voice, true)]);
    assert_eq!(driven.told(request_siri(3)), [pressed(Key::Voice, false)]);
    assert_eq!(driven.told(request_siri(1)), []);
    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    assert_eq!(driven.told(modes::take_main_audio()), [output(false)]);
    assert_eq!(driven.told(modes::untake_main_audio()), [output(true)]);
    let other = Value::dict([("type", Value::string("changeModes"))]);
    assert_eq!(driven.told(other), []);
}

#[test]
fn the_box_closing_is_reported_as_stopped_then_gone_and_the_next_visit_starts_afresh() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::SoundStart);
    driven.told(night_mode(true));
    driven.told(touches([(0, 0, true), (0, 0, false)]));

    assert_eq!(
        driven.event(Event::Ended),
        [PhoneEvent::Stopped, PhoneEvent::Gone]
    );
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [],
        "已不在连通状态"
    );

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    driven.event(Event::Informed(capabilities(&sounding_plan())));
    driven.event(Event::Linked);
    assert_eq!(driven.told(night_mode(true)), [PhoneEvent::Night(true)]);
    assert_eq!(
        driven.told(touches([(0, 0, true), (0, 0, false)])),
        [touched(0, Phase::Began, 0, 0)]
    );
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn leaving_hangs_up_and_the_end_that_follows_is_reported_as_gone_only() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::Listen(true));

    assert_eq!(driven.command(PhoneCommand::Leave), [Command::HangUp]);
    assert_eq!(driven.event(Event::Ended), [PhoneEvent::Gone]);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    driven.event(Event::Informed(capabilities(&sounding_plan())));
    driven.event(Event::Linked);
    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
}

#[test]
fn what_the_phone_reports_about_pairing_and_its_own_questions_is_not_passed_on() {
    let mut driven = linked(&plan());

    assert_eq!(driven.event(Event::Paired([7; 32])), []);
    assert_eq!(driven.event(Event::Heard(None)), []);
}
