//! 放映：接入、按转接盒给出的画面开始、逐帧与逐段送出、关键帧请求、停止、断开之后重新接入。

use std::time::Duration;

use box_conformance::model::input::Phase;
use box_conformance::model::peer::{PhoneCommand, PhoneEvent};
use box_conformance::model::video::Size;
use box_runtime::presenter::{Presenter, Soundtrack, REJOIN};
use box_runtime::replay::Clip;
use box_types::{Input, Instant, Machine, Output, Strict};

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

const SIZE: Size = Size {
    width: 1904,
    height: 672,
};
/// 每秒 50 帧：相邻两帧间隔 20 毫秒。
const RATE: u8 = 50;

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 三帧画面：关键帧一帧，其后两帧。
fn clip() -> Clip {
    Clip::new(SIZE, RATE, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用")
}

/// 两段声音，相邻两段间隔 30 毫秒。
fn soundtrack() -> Soundtrack {
    Soundtrack {
        pieces: vec![vec![1, 2, 3, 4], vec![5, 6, 7, 8]],
        interval: Duration::from_millis(30),
    }
}

fn planned(size: Size) -> PhoneEvent {
    PhoneEvent::Planned {
        size,
        frame_rate: RATE,
    }
}

fn picture(keyframe: bool, unit: &[u8]) -> PhoneCommand {
    PhoneCommand::Picture {
        keyframe,
        data: stream(&[unit]),
    }
}

fn configure() -> PhoneCommand {
    PhoneCommand::Configure(stream(&[SPS, PPS]))
}

/// 一台放映的状态机，以及它迄今转报的事件。
struct Showing {
    presenter: Strict<Presenter>,
    passed_up: Vec<PhoneEvent>,
}

impl Showing {
    /// 构造，并取走构造时下达的命令。
    fn new(sound: Option<Soundtrack>) -> (Showing, Vec<PhoneCommand>) {
        let mut showing = Showing {
            presenter: Strict::new(Presenter::new(clip(), sound)),
            passed_up: Vec::new(),
        };
        let told = showing.drain(at(0));
        (showing, told)
    }

    /// 取尽动作：下达给虚拟手机的命令作为结果，转报的事件记入 `passed_up`。
    fn drain(&mut self, now: Instant) -> Vec<PhoneCommand> {
        let mut told = Vec::new();
        while let Some(output) = self.presenter.poll_output(now) {
            match output {
                Output::Below(command) => told.push(command),
                Output::Above(event) => self.passed_up.push(event),
            }
        }
        told
    }

    /// 虚拟手机上报一件事。
    fn sees(&mut self, now: Instant, event: PhoneEvent) -> Vec<PhoneCommand> {
        self.presenter.handle(now, Input::Below(event));
        self.drain(now)
    }

    fn tick(&mut self, now: Instant) -> Vec<PhoneCommand> {
        self.presenter.handle(now, Input::Tick);
        self.drain(now)
    }

    fn next_wake(&self) -> Option<Instant> {
        self.presenter.next_wake()
    }
}

#[test]
fn it_joins_at_once_and_then_waits_for_the_box_to_give_a_picture() {
    let (showing, told) = Showing::new(None);

    assert_eq!(told, [PhoneCommand::Join]);
    assert_eq!(showing.next_wake(), None);
}

#[test]
fn given_a_picture_of_the_size_of_the_clip_it_sends_the_frames_at_the_frame_rate_over_and_over() {
    let (mut showing, _) = Showing::new(None);

    // 没有声音：不要求出声。
    let told = showing.sees(at(100), planned(SIZE));
    assert_eq!(told, [configure(), picture(true, KEY)]);
    assert_eq!(showing.next_wake(), Some(at(120)));

    // 尚未到下一帧的时刻。
    assert_eq!(showing.tick(at(119)), []);
    assert_eq!(showing.tick(at(120)), [picture(false, SECOND)]);
    assert_eq!(showing.tick(at(140)), [picture(false, THIRD)]);
    // 放完之后从头循环，参数集不再重发。
    assert_eq!(showing.tick(at(160)), [picture(true, KEY)]);
    assert_eq!(showing.tick(at(180)), [picture(false, SECOND)]);
    assert_eq!(showing.next_wake(), Some(at(200)));
}

#[test]
fn a_frame_sent_late_delays_those_after_it_and_none_is_made_up_for() {
    let (mut showing, _) = Showing::new(None);
    showing.sees(at(0), planned(SIZE));

    // 第二帧应当在 20 毫秒时送出，此时才轮到：只送出一帧，下一帧在一个间隔之内。
    assert_eq!(showing.tick(at(95)), [picture(false, SECOND)]);
    assert_eq!(showing.next_wake(), Some(at(95)));
    assert_eq!(showing.tick(at(95)), [picture(false, THIRD)]);
    assert_eq!(showing.next_wake(), Some(at(115)));
}

#[test]
fn with_a_soundtrack_it_starts_the_sound_and_sends_the_pieces_at_their_own_interval() {
    let (mut showing, _) = Showing::new(Some(soundtrack()));

    let told = showing.sees(at(0), planned(SIZE));
    assert_eq!(
        told,
        [
            configure(),
            PhoneCommand::SoundStart,
            picture(true, KEY),
            PhoneCommand::Sound(vec![1, 2, 3, 4]),
        ]
    );

    // 画面每 20 毫秒一帧，声音每 30 毫秒一段，各按各的间隔。
    assert_eq!(showing.next_wake(), Some(at(20)));
    assert_eq!(showing.tick(at(20)), [picture(false, SECOND)]);
    assert_eq!(showing.next_wake(), Some(at(30)));
    assert_eq!(
        showing.tick(at(30)),
        [PhoneCommand::Sound(vec![5, 6, 7, 8])]
    );
    assert_eq!(showing.tick(at(40)), [picture(false, THIRD)]);
    // 两者同时到期：声音放完之后从头循环。
    assert_eq!(
        showing.tick(at(60)),
        [picture(true, KEY), PhoneCommand::Sound(vec![1, 2, 3, 4])]
    );
}

#[test]
fn a_call_asks_for_the_microphone_where_a_soundtrack_would_start_the_sound() {
    let calling = |voice: Soundtrack| {
        let mut showing = Showing {
            presenter: Strict::new(Presenter::calling(clip(), voice)),
            passed_up: Vec::new(),
        };
        assert_eq!(showing.drain(at(0)), [PhoneCommand::Join]);
        showing
    };
    let mut showing = calling(soundtrack());

    // 转接盒给出画面：请求使用车机的麦克风，对方的声音按间隔逐段送出。
    let told = showing.sees(at(0), planned(SIZE));
    assert_eq!(
        told,
        [
            configure(),
            PhoneCommand::Listen(true),
            picture(true, KEY),
            PhoneCommand::Sound(vec![1, 2, 3, 4]),
        ]
    );
    assert_eq!(showing.tick(at(20)), [picture(false, SECOND)]);
    assert_eq!(
        showing.tick(at(30)),
        [PhoneCommand::Sound(vec![5, 6, 7, 8])]
    );
    // 车机麦克风的声音如实转报。
    let voice = PhoneEvent::Voice(vec![9, 9]);
    assert_eq!(showing.sees(at(35), voice.clone()), []);
    assert_eq!(showing.passed_up.last(), Some(&voice));
    // 转接盒要求停止：停止使用麦克风；再次给出画面时重新请求。
    assert_eq!(
        showing.sees(at(36), PhoneEvent::Stopped),
        [PhoneCommand::Listen(false)]
    );
    let told = showing.sees(at(500), planned(SIZE));
    assert_eq!(told[..2], [configure(), PhoneCommand::Listen(true)]);

    // 对方的声音中没有任何一段：不请求麦克风。
    let silent = Soundtrack {
        pieces: Vec::new(),
        interval: Duration::from_millis(30),
    };
    let mut quiet = calling(silent);
    assert_eq!(
        quiet.sees(at(0), planned(SIZE)),
        [configure(), picture(true, KEY)]
    );
    assert_eq!(quiet.sees(at(5), PhoneEvent::Stopped), []);
}

#[test]
fn a_soundtrack_without_pieces_is_no_sound() {
    let silent = Soundtrack {
        pieces: Vec::new(),
        interval: Duration::from_millis(30),
    };
    let (mut showing, _) = Showing::new(Some(silent));

    assert_eq!(
        showing.sees(at(0), planned(SIZE)),
        [configure(), picture(true, KEY)]
    );
    assert_eq!(showing.sees(at(5), PhoneEvent::Stopped), []);
}

#[test]
fn given_a_picture_of_another_size_it_sends_nothing() {
    let (mut showing, _) = Showing::new(Some(soundtrack()));
    let other = Size {
        width: 1280,
        height: 720,
    };

    assert_eq!(showing.sees(at(0), planned(other)), []);
    assert_eq!(showing.next_wake(), None);

    // 正在放映时转接盒改为给出另一个大小的画面：停止送出。
    showing.sees(at(10), planned(SIZE));
    assert_eq!(showing.sees(at(15), planned(other)), []);
    assert_eq!(showing.next_wake(), None);
}

#[test]
fn asked_for_a_keyframe_it_starts_the_clip_over_at_once() {
    let (mut showing, _) = Showing::new(Some(soundtrack()));
    showing.sees(at(0), planned(SIZE));
    showing.tick(at(20));

    // 画面从关键帧重新开始，声音不受影响。
    assert_eq!(
        showing.sees(at(25), PhoneEvent::KeyframeAsked),
        [picture(true, KEY)]
    );
    assert_eq!(
        showing.tick(at(30)),
        [PhoneCommand::Sound(vec![5, 6, 7, 8])]
    );
    assert_eq!(showing.tick(at(45)), [picture(false, SECOND)]);

    // 没有放映时的请求不处理。
    let (mut waiting, _) = Showing::new(None);
    assert_eq!(waiting.sees(at(0), PhoneEvent::KeyframeAsked), []);
    assert_eq!(waiting.next_wake(), None);
}

#[test]
fn told_to_stop_it_stops_the_sound_stays_and_shows_again_when_given_a_picture() {
    let (mut showing, _) = Showing::new(Some(soundtrack()));
    showing.sees(at(0), planned(SIZE));

    assert_eq!(
        showing.sees(at(10), PhoneEvent::Stopped),
        [PhoneCommand::SoundStop]
    );
    assert_eq!(showing.next_wake(), None);
    // 已经停止时再次被要求停止：没有可停止的声音。
    assert_eq!(showing.sees(at(11), PhoneEvent::Stopped), []);

    // 再次给出画面时从头放映。
    let told = showing.sees(at(500), planned(SIZE));
    assert_eq!(
        told,
        [
            configure(),
            PhoneCommand::SoundStart,
            picture(true, KEY),
            PhoneCommand::Sound(vec![1, 2, 3, 4]),
        ]
    );
}

#[test]
fn when_the_connection_is_gone_it_stops_and_joins_again_after_a_while() {
    let (mut showing, _) = Showing::new(Some(soundtrack()));
    showing.sees(at(0), planned(SIZE));

    assert_eq!(showing.sees(at(10), PhoneEvent::Gone), []);
    let rejoin = at(10) + REJOIN;
    assert_eq!(showing.next_wake(), Some(rejoin));

    // 尚未到重新接入的时刻。
    assert_eq!(showing.tick(at(20)), []);
    assert_eq!(showing.next_wake(), Some(rejoin));

    assert_eq!(showing.tick(rejoin), [PhoneCommand::Join]);
    assert_eq!(showing.next_wake(), None);
    // 重新接入之后，转接盒给出画面时从头放映。
    let told = showing.sees(rejoin + Duration::from_millis(50), planned(SIZE));
    assert_eq!(told[..2], [configure(), PhoneCommand::SoundStart]);
}

#[test]
fn everything_the_phone_observes_is_passed_up_as_it_is() {
    let (mut showing, _) = Showing::new(None);
    let touched = PhoneEvent::Touched {
        pointer: 0,
        phase: Phase::Began,
        x: 100,
        y: 200,
    };
    let observed = [
        planned(SIZE),
        touched,
        PhoneEvent::Night(true),
        PhoneEvent::KeyframeAsked,
        PhoneEvent::Voice(vec![9, 9]),
        PhoneEvent::Stopped,
        PhoneEvent::Gone,
    ];

    for (index, event) in observed.iter().enumerate() {
        showing.sees(at(index as u64), event.clone());
    }

    assert_eq!(showing.passed_up, observed);
}
