//! 任意的消息与任意的字节：扮演车机的状态机与虚拟手机不越界、不 panic，内部的条件始终成立，
//! 每一次投屏至多报告一次结束。

mod support;

use std::time::Duration;

use box_model::audio::{Lane, MicrophoneAudio};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::EndReason;
use box_sim::Rng;
use bytes::Bytes;
use message_coding::Writer;
use proto_androidauto::message::{
    action, control, input, key, media, sensing, sensor, Ack, AudioFocus, Batch, Binding, Choice,
    Config, Event, Keystroke, Microphone, MicrophoneWanted, Pointer, Report, SensorWanted, Start,
    Status, VideoFocus, VideoFocusWanted,
};
use proto_androidauto::phone::Phone;
use proto_androidauto::source::channel;
use proto_androidauto::wire::CONTROL;
use support::{picture, plan, Driven};

/// 各条通道上有意义的消息号，另有一个不识别的。
const IDS: [u16; 22] = [
    control::VERSION_ANSWER,
    control::HANDSHAKE,
    control::SERVICES_WANTED,
    control::SERVICES,
    control::OPEN,
    control::OPENED,
    control::PING,
    control::NAVIGATION_FOCUS_WANTED,
    control::BYE,
    control::BYE_ANSWER,
    control::AUDIO_FOCUS_WANTED,
    control::AUDIO_FOCUS,
    media::DATA,
    media::CODEC,
    media::SETUP,
    media::START,
    media::STOP,
    media::CONFIG,
    media::ACK,
    media::MICROPHONE_WANTED,
    media::VIDEO_FOCUS_WANTED,
    0x80F0,
];

/// 一段任意的正文：任意的字节，或合乎编码、各字段的编号与取值任意的正文，或一段带有时间戳的码流。
fn body(rng: &mut Rng) -> Vec<u8> {
    const EDGES: [u64; 9] = [0, 1, 2, 3, 5, 127, 128, 1 << 31, u64::MAX];
    match rng.below(4) {
        0 => {
            let len = rng.below(24) as usize;
            rng.bytes(len)
        }
        1 => {
            let kind = [0x67, 0x68, 0x65, 0x41][rng.below(4) as usize];
            let len = rng.below(40) as usize;
            let mut data = vec![0; 8];
            data.extend([0, 0, 0, 1, kind]);
            data.extend(rng.bytes(len));
            data
        }
        _ => {
            let mut writer = Writer::new();
            for _ in 0..rng.below(5) {
                let number = 1 + rng.below(5) as u32;
                writer = if rng.below(4) == 0 {
                    let len = rng.below(10) as usize;
                    writer.bytes(number, &rng.bytes(len))
                } else {
                    writer.number(number, EDGES[rng.below(9) as usize])
                };
            }
            writer.finish().to_vec()
        }
    }
}

/// 一条任意的消息的去处：通道、是否属于各通道共有的一类、是否不加密、消息号。
fn addressed(rng: &mut Rng) -> (u8, bool, bool, u16) {
    let channel = rng.below(8) as u8;
    let id = IDS[rng.below(IDS.len() as u64) as usize];
    // 其余几种消息号在各自的通道上另有含义。
    let id = match rng.below(12) {
        0 => input::REPORT,
        1 => sensor::BATCH,
        2 => rng.below(1 << 16) as u16,
        _ => id,
    };
    (channel, rng.below(8) == 0, rng.below(24) == 0, id)
}

/// 一条去处与正文。
struct Said {
    channel: u8,
    shared: bool,
    plain: bool,
    id: u16,
    body: Vec<u8>,
}

impl Said {
    fn on(channel: u8, id: u16, body: impl AsRef<[u8]>) -> Said {
        Said {
            channel,
            shared: false,
            plain: false,
            id,
            body: body.as_ref().to_vec(),
        }
    }

    /// 任意的去处与任意的正文。
    fn arbitrary(rng: &mut Rng) -> Said {
        let (channel, shared, plain, id) = addressed(rng);
        Said {
            channel,
            shared,
            plain,
            id,
            body: body(rng),
        }
    }

    fn to<M>(self, driven: &mut Driven<M>)
    where
        M: box_types::Machine<Down = box_types::Streams, Job = proto_androidauto::source::Task>,
        box_types::Top: box_types::machine::Supply<box_types::machine::LaneOf<M::Up>>,
    {
        match (self.shared, self.plain) {
            (_, true) => driven.say_plain(self.channel, self.id, &self.body),
            (true, _) => driven.say_shared(self.channel, self.id, &self.body),
            _ => driven.say(self.channel, self.id, &self.body),
        }
    }
}

/// 手机在投屏期间合乎规则的一条消息，其中的取值任意。
fn from_a_phone(rng: &mut Rng) -> Said {
    let sounding = [channel::MEDIA, channel::GUIDANCE][rng.below(2) as usize];
    let session = rng.below(4) as i32;
    let start = Start { session, index: 0 }.write();
    let sets = [
        &[0, 0, 0, 1, 0x67, 66, 0, 30, 1][..],
        &[0, 0, 0, 1, 0x68, 1],
    ]
    .concat();
    match rng.below(21) {
        // 对转接盒的告别所作的答复。
        20 => Said::on(CONTROL, control::BYE_ANSWER, []),
        0 => Said::on(channel::VIDEO, media::CODEC, sets),
        1 | 2 => Said::on(channel::VIDEO, media::DATA, picture(0x65, 300)),
        3..=5 => Said::on(channel::VIDEO, media::DATA, picture(0x41, 90)),
        6 => Said::on(channel::VIDEO, media::START, start),
        7 => Said::on(channel::VIDEO, media::STOP, []),
        8 => {
            let wanted = VideoFocusWanted {
                mode: 1 + rng.below(3) as u32,
            };
            Said::on(channel::VIDEO, media::VIDEO_FOCUS_WANTED, wanted.write())
        }
        9 => Said::on(sounding, media::SETUP, Choice(1).write()),
        10 => Said::on(sounding, media::START, start),
        11 | 12 => Said::on(sounding, media::DATA, rng.bytes(200)),
        13 => Said::on(sounding, media::STOP, []),
        14 => {
            let wanted = MicrophoneWanted {
                open: rng.below(3) > 0,
                unacked: rng.below(3) as u32,
            };
            Said::on(
                channel::MICROPHONE,
                media::MICROPHONE_WANTED,
                wanted.write(),
            )
        }
        15 => {
            let ack = Ack {
                session,
                count: rng.below(3) as u32,
            };
            Said::on(channel::MICROPHONE, media::ACK, ack.write())
        }
        16 => {
            let kind = [sensing::NIGHT, sensing::DRIVING, 1][rng.below(3) as usize];
            let wanted = SensorWanted { kind, period: 0 };
            Said::on(channel::SENSORS, sensor::WANTED, wanted.write())
        }
        17 => {
            let binding = Binding {
                codes: vec![key::HOME, key::BACK],
            };
            Said::on(channel::INPUT, input::BINDING, binding.write())
        }
        18 => {
            let wanted = Choice(1 + rng.below(4) as u32).write();
            Said::on(CONTROL, control::AUDIO_FOCUS_WANTED, wanted)
        }
        _ => Said::on(CONTROL, control::PING, [8, 1]),
    }
}

/// 转接盒在投屏期间合乎规则的一条消息，其中的取值任意。
fn from_a_box(rng: &mut Rng) -> Said {
    let flowing = [channel::VIDEO, channel::MEDIA, channel::GUIDANCE][rng.below(3) as usize];
    let session = rng.below(3) as i32;
    let spot = |rng: &mut Rng| Pointer {
        x: rng.below(2_000) as u32,
        y: rng.below(1_000) as u32,
        id: rng.below(3) as u32,
    };
    let report = |event| {
        let report = Report {
            timestamp: 1,
            event,
        };
        Said::on(channel::INPUT, input::REPORT, report.write())
    };
    match rng.below(18) {
        // 告别，以及对手机的告别所作的答复。
        16 => Said::on(CONTROL, control::BYE, Choice(1).write()),
        17 => Said::on(CONTROL, control::BYE_ANSWER, []),
        0 | 1 => {
            let config = Config {
                ready: rng.below(4) > 0,
                unacked: rng.below(4) as u32,
                indices: vec![0],
            };
            let channels = [flowing, channel::MICROPHONE];
            Said::on(
                channels[rng.below(2) as usize],
                media::CONFIG,
                config.write(),
            )
        }
        2..=4 => {
            let ack = Ack {
                session,
                count: rng.below(4) as u32,
            };
            Said::on(flowing, media::ACK, ack.write())
        }
        5 | 6 => {
            let focus = VideoFocus {
                mode: 1 + rng.below(3) as u32,
                unsolicited: rng.below(4) > 0,
            };
            Said::on(channel::VIDEO, media::VIDEO_FOCUS, focus.write())
        }
        7 => {
            let granted = Microphone { status: 0, session };
            Said::on(channel::MICROPHONE, media::MICROPHONE, granted.write())
        }
        8 => {
            let voice = [&[0; 8][..], &rng.bytes(100)].concat();
            Said::on(channel::MICROPHONE, media::DATA, voice)
        }
        9 => {
            let pointers = (0..rng.below(4)).map(|_| spot(rng)).collect();
            let actions = [
                action::DOWN,
                action::UP,
                action::MOVED,
                action::POINTER_DOWN,
                9,
            ];
            report(Event::Touch {
                action: actions[rng.below(5) as usize],
                index: rng.below(4) as u32,
                pointers,
            })
        }
        10 => {
            let code = [key::HOME, key::VOICE, 999][rng.below(3) as usize];
            let down = rng.below(2) == 0;
            report(Event::Keys(vec![Keystroke { code, down }]))
        }
        11 => report(Event::Relative(vec![(
            key::ROTARY,
            rng.below(5) as i32 - 2,
        )])),
        12 => {
            let batch = Batch {
                driving: None,
                night: Some(rng.below(2) == 0),
            };
            Said::on(channel::SENSORS, sensor::BATCH, batch.write())
        }
        13 => {
            let focus = AudioFocus {
                state: 1 + rng.below(5) as u32,
                unsolicited: rng.below(2) == 0,
            };
            Said::on(CONTROL, control::AUDIO_FOCUS, focus.write())
        }
        14 => {
            let channel = rng.below(8) as u8;
            let mut opened = Said::on(channel, control::OPENED, Status::SUCCESS.write());
            opened.shared = true;
            opened
        }
        _ => Said::on(CONTROL, control::PING, [8, 1]),
    }
}

fn feedback(rng: &mut Rng, now: box_types::Instant) -> Feedback {
    let ratio = |rng: &mut Rng| Ratio(rng.below(1 << 16) as u16);
    match rng.below(9) {
        0 | 1 => Feedback::Input(Input::Touch(Touch {
            pointer: rng.below(3) as u8,
            phase: [Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled]
                [rng.below(4) as usize],
            point: Point {
                x: ratio(rng),
                y: ratio(rng),
            },
        })),
        2 => Feedback::Input(Input::Key {
            key: [Key::Home, Key::Back, Key::Voice][rng.below(3) as usize],
            pressed: rng.below(2) == 0,
        }),
        3 => Feedback::Input(Input::Rotary(Turn::Clockwise)),
        4 => Feedback::KeyframeNeeded,
        5 => Feedback::Appearance([Appearance::Day, Appearance::Night][rng.below(2) as usize]),
        6 => Feedback::Presence([Presence::Shown, Presence::Hidden][rng.below(2) as usize]),
        7 => Feedback::AudioOutput {
            lane: Lane::Media,
            available: rng.below(2) == 0,
        },
        _ => {
            let len = rng.below(20_000) as usize;
            Feedback::Microphone(MicrophoneAudio {
                data: Bytes::from(rng.bytes(len)),
                received: now,
            })
        }
    }
}

#[test]
fn the_source_survives_whatever_a_phone_sends_and_ends_each_projection_once() {
    // 已报告的能力、结束与内容的次数。
    let (mut offers, mut ends, mut contents) = (0, 0, 0);
    for seed in 0..40 {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::under_way();
        offers += 1;
        let mut connected = true;
        for _ in 0..160 {
            match rng.below(48) {
                // 合乎规则的消息居多：任意的消息与任意的字节多半立即使投屏结束。
                0..=29 => from_a_phone(&mut rng).to(&mut driven),
                30 | 31 => Said::arbitrary(&mut rng).to(&mut driven),
                32..=39 => {
                    let feedback = feedback(&mut rng, driven.now);
                    driven.feedback(feedback);
                }
                40..=45 => driven.pass(Duration::from_millis(rng.below(3_000))),
                46 => {
                    let mut plan = plan();
                    match rng.below(4) {
                        0 => plan.audio.guidance = None,
                        1 => plan.microphone.clear(),
                        2 => plan.video.as_mut().expect("有画面").frame_rate = 60,
                        _ => {}
                    }
                    let request = match rng.below(5) {
                        0 => SourceRequest::Stop(EndReason::Requested),
                        _ => SourceRequest::Start(plan),
                    };
                    driven.above(request);
                }
                _ => {
                    let len = rng.below(60) as usize;
                    driven.raw(&rng.bytes(len));
                }
            }
            for notice in driven.reported() {
                match notice {
                    SourceNotice::Offer(_) => offers += 1,
                    SourceNotice::Ended(_) => ends += 1,
                    SourceNotice::Content(_) => contents += 1,
                    _ => {}
                }
                // 每报告一次能力，其后至多报告一次结束。
                assert!(ends <= offers, "第 {seed} 轮：结束多于能力");
            }
            driven.hear();
            connected &= !driven.closed();
            // 连接被关闭之后，手机稍后再来：各项时限其间一一到期。
            if !connected && rng.below(3) == 0 {
                driven.pass(Duration::from_millis(rng.below(20_000)));
                driven.greet();
                driven.ask();
                for service in driven.start(plan()).services {
                    driven.open(service.channel);
                }
                let session = rng.below(4) as i32;
                driven.begin(channel::VIDEO, 3, session);
                connected = true;
            }
        }
    }
    // 各轮确有深入：投屏多次重新开始，内容大量送达。
    assert!(
        offers > 60 && ends > 20 && contents > 200,
        "{offers} {ends} {contents}"
    );
}

#[test]
fn the_virtual_phone_survives_whatever_a_box_sends() {
    let commands = |rng: &mut Rng| match rng.below(8) {
        0 => PhoneCommand::Configure(rng.bytes(20)),
        1 => PhoneCommand::Picture {
            keyframe: false,
            data: rng.bytes(200),
        },
        2 => PhoneCommand::SoundStart,
        3 => PhoneCommand::Sound(rng.bytes(64)),
        4 => PhoneCommand::SoundStop,
        5 => PhoneCommand::Listen(rng.below(2) == 0),
        6 => PhoneCommand::Quiet(50),
        _ => PhoneCommand::Leave,
    };
    let (mut events, mut connections) = (0, 0);
    for seed in 0..40 {
        let mut rng = Rng::new(1_000 + seed);
        let mut driven: Driven<Phone> = Driven::running();
        let mut connected = true;
        for _ in 0..160 {
            match rng.below(48) {
                0..=29 => from_a_box(&mut rng).to(&mut driven),
                30 | 31 => Said::arbitrary(&mut rng).to(&mut driven),
                32..=39 => {
                    let command = commands(&mut rng);
                    driven.above(command);
                }
                40..=46 => driven.pass(Duration::from_millis(rng.below(3_000))),
                _ => {
                    let len = rng.below(60) as usize;
                    driven.raw(&rng.bytes(len));
                }
            }
            for event in driven.reported() {
                // 一条连接至多断开一次：此后没有连接，也不再上报。
                assert!(connected, "第 {seed} 轮：断开之后仍有上报 {event:?}");
                connected = event != PhoneEvent::Gone;
                events += 1;
            }
            driven.hear();
            // 由离开的命令引起的断开不上报：连接已被要求关闭。
            connected &= !driven.closed();
            if !connected && rng.below(3) == 0 {
                driven = Driven::running();
                connected = true;
                connections += 1;
            }
        }
    }
    assert!(connections > 20 && events > 200, "{connections} {events}");
}
