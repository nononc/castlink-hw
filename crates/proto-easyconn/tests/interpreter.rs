//! 虚拟亿连车机之上转换共用命令与事件的一层：单独驱动，核对它交给虚拟车机的命令与上报的事件。

use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::video::Size;
use box_types::{Input, InputOf, Instant, Machine, Output, Strict};
use bytes::Bytes;
use proto_easyconn::audio::{Start, Track, FORMAT_S16LE};
use proto_easyconn::business::Packet;
use proto_easyconn::capture::Config;
use proto_easyconn::command::c2p;
use proto_easyconn::head_unit::{Command, Event, Interpreter, Manner};
use proto_easyconn::microphone::Recording;
use proto_easyconn::status::{focus_body, run_body, Focus, Run};
use proto_easyconn::touch;

/// 手机应答的码流尺寸：屏区 1908×672 之内的视图为 1904×672，左右各留 2 像素。
const STREAM: Size = Size {
    width: 1904,
    height: 672,
};

/// 被直接驱动的一层。
struct Driven {
    layer: Strict<Interpreter>,
}

impl Driven {
    fn new(manner: &Manner) -> Self {
        let mut layer = Strict::new(Interpreter::new(manner));
        assert!(layer.poll_output(Instant::ORIGIN).is_none());
        Driven { layer }
    }

    /// 交付一项输入，给出它随即交给虚拟车机的命令与上报的事件。
    fn feed(&mut self, input: InputOf<Interpreter>) -> (Vec<Command>, Vec<CarEvent>) {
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

    /// 下达一条共用的命令，给出它交给虚拟车机的命令。命令不引起任何事件。
    fn command(&mut self, command: CarCommand) -> Vec<Command> {
        let (asked, seen) = self.feed(Input::Above(command));
        assert_eq!(seen, []);
        asked
    }

    /// 虚拟车机上报一件事，给出它上报的共用事件。该事不引起任何命令。
    fn event(&mut self, event: Event) -> Vec<CarEvent> {
        let (asked, seen) = self.feed(Input::Below(event));
        assert_eq!(asked, []);
        seen
    }
}

fn negotiated(size: Size) -> Event {
    Event::Negotiated {
        width: size.width,
        height: size.height,
    }
}

/// 已报到、已协商出 [`STREAM`]、四条连接均已建立的一层；连通时提出的第一帧请求已取走。
fn linked() -> Driven {
    let mut driven = Driven::new(&Manner::default());
    assert_eq!(driven.command(CarCommand::Arrive), [Command::Dial]);
    driven.event(negotiated(STREAM));
    let (asked, seen) = driven.feed(Input::Below(Event::Linked));
    assert_eq!((asked, seen), (vec![Command::Pull], vec![]));
    driven
}

/// 请求通道上的一条车机状态通知。
fn status(body: Bytes) -> Command {
    Command::Ask(Packet {
        command: c2p::CAR_STATUS,
        body,
        extra: 0,
    })
}

fn tap(pointer: u8, phase: Phase, x: u16, y: u16) -> CarCommand {
    CarCommand::Tap {
        pointer,
        phase,
        x,
        y,
    }
}

fn entered(phase: touch::Phase, x: i16, y: i16, slot: u16) -> Command {
    Command::Enter(touch::Event::Touch(touch::Touch { phase, x, y, slot }))
}

/// 一帧画面：各单元以 4 字节起始码开头，首字节依次为 `headers`。
fn picture(headers: &[u8]) -> Bytes {
    let mut data = Vec::new();
    for header in headers {
        data.extend([0, 0, 0, 1, *header, 0xAA, 0xBB]);
    }
    Bytes::from(data)
}

/// 虚拟车机收到一帧画面：给出随即提出的请求，以及上报的是否为关键帧。
fn shown(driven: &mut Driven, data: Bytes) -> (Vec<Command>, bool) {
    let (asked, seen) = driven.feed(Input::Below(Event::Picture(data.clone())));
    let [CarEvent::Picture {
        keyframe,
        data: told,
    }] = seen.as_slice()
    else {
        panic!("应当上报一帧画面：{seen:?}");
    };
    assert_eq!(told[..], data[..]);
    (asked, *keyframe)
}

#[test]
fn arriving_dials_and_the_negotiated_size_is_reported_once() {
    let mut driven = Driven::new(&Manner::default());

    assert_eq!(driven.command(CarCommand::Arrive), [Command::Dial]);
    assert_eq!(
        driven.event(negotiated(STREAM)),
        [CarEvent::Began { size: STREAM }]
    );
    assert_eq!(driven.event(negotiated(STREAM)), [], "尺寸未变时不重复上报");

    let smaller = Size {
        width: 1280,
        height: 448,
    };
    assert_eq!(
        driven.event(negotiated(smaller)),
        [CarEvent::Began { size: smaller }]
    );
}

#[test]
fn one_picture_is_kept_asked_for_while_the_link_is_up() {
    let mut driven = linked();

    assert_eq!(
        shown(&mut driven, picture(&[0x41])),
        (vec![Command::Pull], false),
        "收到一帧之后请求下一帧"
    );
    assert_eq!(
        driven.command(CarCommand::Hold(false)),
        [],
        "已有一帧的请求时不重复请求"
    );
}

#[test]
fn held_back_it_asks_for_no_more_pictures_until_released() {
    let mut driven = linked();

    assert_eq!(driven.command(CarCommand::Hold(true)), []);
    assert_eq!(shown(&mut driven, picture(&[0x41])), (vec![], false));
    assert_eq!(driven.command(CarCommand::Hold(false)), [Command::Pull]);
}

#[test]
fn before_the_link_is_up_no_picture_is_asked_for() {
    let mut driven = Driven::new(&Manner::default());
    driven.command(CarCommand::Arrive);
    driven.event(negotiated(STREAM));

    assert_eq!(driven.command(CarCommand::Hold(false)), []);
}

#[test]
fn a_picture_with_a_slice_that_needs_no_other_frame_is_a_keyframe() {
    let mut driven = linked();

    assert!(shown(&mut driven, picture(&[0x67, 0x68, 0x65])).1);
    assert!(shown(&mut driven, picture(&[0x25])).1, "只看单元的类型");
    assert!(!shown(&mut driven, picture(&[0x67, 0x68, 0x41])).1);
    assert!(!shown(&mut driven, Bytes::from_static(&[0x65, 0x88])).1);
    assert!(!shown(&mut driven, Bytes::new()).1);
}

#[test]
fn touches_are_sent_less_the_margin_of_the_view() {
    let mut driven = linked();

    assert_eq!(
        driven.command(tap(1, Phase::Began, 0, 0)),
        [entered(touch::Phase::Down, -2, 0, 1)]
    );
    assert_eq!(
        driven.command(tap(1, Phase::Moved, 100, 50)),
        [entered(touch::Phase::Move, 98, 50, 1)]
    );
    assert_eq!(
        driven.command(tap(1, Phase::Ended, 1903, 671)),
        [entered(touch::Phase::Up, 1901, 671, 1)]
    );
    assert_eq!(
        driven.command(tap(0, Phase::Cancelled, 7, 9)),
        [entered(touch::Phase::Up, 5, 9, 0)]
    );
}

#[test]
fn a_view_shorter_than_the_screen_has_its_margin_above_and_below() {
    let manner = Manner {
        capture: Config::h264(2016, 756),
        ..Manner::default()
    };
    let mut driven = Driven::new(&manner);
    driven.command(CarCommand::Arrive);
    driven.event(negotiated(Size {
        width: 2016,
        height: 752,
    }));

    assert_eq!(
        driven.command(tap(0, Phase::Began, 10, 1)),
        [entered(touch::Phase::Down, 10, -1, 0)]
    );
}

#[test]
fn before_a_size_is_negotiated_touches_are_not_sent() {
    let mut driven = Driven::new(&Manner::default());
    driven.command(CarCommand::Arrive);

    assert_eq!(driven.command(tap(0, Phase::Began, 0, 0)), []);
}

#[test]
fn a_key_is_sent_once_when_pressed_with_the_code_the_phone_side_reads() {
    let mut driven = linked();
    let all = [
        Key::Back,
        Key::Home,
        Key::Menu,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::Select,
        Key::VolumeUp,
        Key::VolumeDown,
        Key::Mute,
        Key::Play,
        Key::Pause,
        Key::PlayPause,
        Key::Stop,
        Key::Next,
        Key::Previous,
        Key::Rewind,
        Key::FastForward,
        Key::Voice,
    ];

    let mut sent = 0;
    for key in all {
        let pressed = driven.command(CarCommand::Press { key, pressed: true });
        match pressed.as_slice() {
            [] => {}
            [Command::Enter(touch::Event::Key(code))] => {
                assert_eq!(touch::key(*code), Some(key), "{key:?}");
                sent += 1;
            }
            other => panic!("{key:?}：{other:?}"),
        }
        let released = driven.command(CarCommand::Press {
            key,
            pressed: false,
        });
        assert_eq!(released, [], "抬起时不发送：{key:?}");
    }
    assert_eq!(sent, 13, "有键码的键均已发送");

    let home = CarCommand::Press {
        key: Key::Home,
        pressed: true,
    };
    assert_eq!(
        driven.command(home),
        [Command::Enter(touch::Event::Key(0x412))]
    );
}

#[test]
fn switching_away_closes_the_picture_and_reports_the_background() {
    let mut driven = linked();

    assert_eq!(
        driven.command(CarCommand::Hide(true)),
        [Command::Leave, status(run_body(Run::Background))]
    );
    assert_eq!(driven.command(CarCommand::Hide(true)), [], "已经切换");
    assert_eq!(
        driven.command(CarCommand::Hold(false)),
        [],
        "切换期间不请求画面"
    );

    assert_eq!(
        driven.command(CarCommand::Hide(false)),
        [status(run_body(Run::Foreground)), Command::Return]
    );
    let (asked, seen) = driven.feed(Input::Below(Event::Linked));
    assert_eq!(
        (asked, seen),
        (vec![Command::Pull], vec![]),
        "切换之前的请求已随连接关闭，重新连通时再次请求"
    );
    assert_eq!(driven.command(CarCommand::Hide(false)), [], "已经返回");
}

#[test]
fn before_the_link_is_up_it_neither_switches_away_nor_returns() {
    let mut driven = Driven::new(&Manner::default());
    driven.command(CarCommand::Arrive);
    driven.event(negotiated(STREAM));

    assert_eq!(driven.command(CarCommand::Hide(true)), []);
    assert_eq!(driven.command(CarCommand::Hide(false)), []);
}

#[test]
fn the_microphone_s_sound_is_sent_only_while_the_phone_records() {
    let mut driven = linked();
    let speak = || CarCommand::Speak(vec![9, 8, 7, 6]);
    let recording = Recording {
        sample_rate: 16_000,
        channels: 1,
        format: FORMAT_S16LE,
    };

    assert_eq!(driven.command(speak()), []);
    assert_eq!(
        driven.event(Event::Recording(recording)),
        [CarEvent::Listening(true)]
    );
    assert_eq!(
        driven.command(speak()),
        [Command::Ask(Packet {
            command: c2p::CAR_RECORD_DATA,
            body: Bytes::from_static(&[9, 8, 7, 6]),
            extra: 0,
        })]
    );
    assert_eq!(
        driven.event(Event::RecordingStopped),
        [CarEvent::Listening(false)]
    );
    assert_eq!(driven.command(speak()), []);
}

#[test]
fn the_media_lane_being_busy_is_reported_as_the_sound_focus() {
    let mut driven = linked();
    let busy = |lane, busy| CarCommand::Busy { lane, busy };

    assert_eq!(
        driven.command(busy(Lane::Media, true)),
        [status(focus_body(Focus::LostPermanently))]
    );
    assert_eq!(
        driven.command(busy(Lane::Media, false)),
        [status(focus_body(Focus::Gained))]
    );
    for lane in [Lane::Guidance, Lane::Voice, Lane::Call] {
        assert_eq!(driven.command(busy(lane, true)), [], "{lane:?}");
    }
}

#[test]
fn day_and_night_are_told_on_the_request_channel() {
    let mut driven = linked();

    for (dark, body) in [(true, r#"{"night":true}"#), (false, r#"{"night":false}"#)] {
        assert_eq!(
            driven.command(CarCommand::Dark(dark)),
            [Command::Ask(Packet {
                command: c2p::NIGHT_MODE,
                body: Bytes::from_static(body.as_bytes()),
                extra: 0,
            })]
        );
    }
}

#[test]
fn each_notch_of_the_knob_is_a_click_of_the_key_that_moves_the_focus() {
    let mut driven = linked();

    for (turn, body) in [
        (Turn::Clockwise, r#"{"code":4354,"type":2}"#),
        (Turn::CounterClockwise, r#"{"code":4353,"type":2}"#),
    ] {
        assert_eq!(
            driven.command(CarCommand::Turn(turn)),
            [Command::Ask(Packet {
                command: 0x0001_0350,
                body: Bytes::from_static(body.as_bytes()),
                extra: 0,
            })]
        );
    }
}

#[test]
fn the_music_and_prompt_tracks_are_reported_as_the_media_and_guidance_lanes() {
    let mut driven = linked();
    let start = |track| Start {
        track,
        sample_rate: 48_000,
        channels: 2,
        format: FORMAT_S16LE,
    };
    let format = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    let data = Bytes::from_static(&[1, 2, 3, 4]);

    for (track, lane) in [(Track::Music, Lane::Media), (Track::Prompt, Lane::Guidance)] {
        assert_eq!(
            driven.event(Event::SoundStarted(start(track))),
            [CarEvent::SoundStarted { lane, format }]
        );
        let sound = Event::Sound {
            track,
            data: data.clone(),
        };
        assert_eq!(
            driven.event(sound),
            [CarEvent::Sound {
                lane,
                data: vec![1, 2, 3, 4]
            }]
        );
        assert_eq!(
            driven.event(Event::SoundStopped(track)),
            [CarEvent::SoundStopped { lane }]
        );
    }
    for track in [Track::Recognition, Track::Talkie] {
        assert_eq!(driven.event(Event::SoundStarted(start(track))), []);
        let sound = Event::Sound {
            track,
            data: data.clone(),
        };
        assert_eq!(driven.event(sound), []);
        assert_eq!(driven.event(Event::SoundStopped(track)), []);
    }
}

#[test]
fn the_box_closing_is_reported_as_ended_then_gone_and_the_next_visit_starts_afresh() {
    let mut driven = linked();
    let recording = Recording {
        sample_rate: 16_000,
        channels: 1,
        format: FORMAT_S16LE,
    };
    driven.event(Event::Recording(recording));
    driven.command(CarCommand::Hold(true));

    assert_eq!(
        driven.event(Event::Ended),
        [CarEvent::Ended, CarEvent::Gone]
    );
    assert_eq!(driven.command(tap(0, Phase::Began, 0, 0)), [], "尺寸已作废");
    assert_eq!(
        driven.command(CarCommand::Speak(vec![1, 2])),
        [],
        "录制已作废"
    );

    assert_eq!(driven.command(CarCommand::Arrive), [Command::Dial]);
    assert_eq!(
        driven.event(negotiated(STREAM)),
        [CarEvent::Began { size: STREAM }],
        "再次接入时重新上报尺寸"
    );
    let (asked, _) = driven.feed(Input::Below(Event::Linked));
    assert_eq!(
        asked,
        [Command::Pull],
        "暂停请求画面的要求不延续到下一次接入"
    );
}

#[test]
fn leaving_hangs_up_and_the_end_that_follows_is_reported_as_gone_only() {
    let mut driven = linked();

    assert_eq!(driven.command(CarCommand::Leave), [Command::HangUp]);
    assert_eq!(driven.event(Event::Ended), [CarEvent::Gone]);
    assert_eq!(
        driven.command(CarCommand::Hold(false)),
        [],
        "已不在连通状态"
    );
}

#[test]
fn what_the_car_reports_about_the_handshake_and_its_own_requests_is_not_passed_on() {
    let mut driven = linked();

    assert_eq!(driven.event(Event::PhoneInfo(Bytes::new())), []);
    let invited = Event::Invited {
        comes: true,
        package: None,
    };
    assert_eq!(driven.event(invited), []);
    assert_eq!(driven.event(Event::Answered(Packet::command(1))), []);
}
