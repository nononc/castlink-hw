//! 虚拟手机。前一半用例把它与扮演车机的状态机相接，核对命令的执行与事件的上报；
//! 后一半由用例扮演转接盒，逐条消息核对。

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use box_model::audio::{AudioFrame, Lane, MicrophoneAudio};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Job, Machine};
use bytes::Bytes;
use proto_androidauto::message::{
    self, action, audio_focus, audio_wanted, codec, control, input, key, media, sensing, sensor,
    stream, video_focus, Ack, AudioConfig, AudioFocus, Batch, Binding, Choice, Config, Event,
    Keystroke, Microphone, MicrophoneWanted, Offer, Pointer, Report, SensorWanted, Service,
    Services, Start, Status, VideoFocus,
};
use proto_androidauto::phone::{Phone, FOCUS_HOLD};
use proto_androidauto::secure::{Suite, Work};
use proto_androidauto::source::{self, channel, offer, KEYFRAME_SPACING, MEDIA, SPEECH};
use proto_androidauto::wire::CONTROL;
use support::{
    car_identity, phone_settings, plan, seed, services, settings, Driven, End, Paired, BOXED,
};

/// 参数集，以及关键帧与其他帧各一。
const SETS: [u8; 15] = [0, 0, 0, 1, 0x67, 66, 0, 30, 1, 0, 0, 0, 1, 0x68, 1];
const KEY: [u8; 8] = [0, 0, 0, 1, 0x65, 1, 2, 3];
const OTHER: [u8; 8] = [0, 0, 0, 1, 0x41, 4, 5, 6];

fn picture(paired: &Paired, data: &[u8], keyframe: bool) -> Content {
    Content::Video(VideoFrame {
        data: Bytes::copy_from_slice(data),
        keyframe,
        received: paired.now,
    })
}

#[test]
fn the_phone_joins_and_learns_the_picture_from_the_services() {
    let mut paired = Paired::new();
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.reported(), [SourceNotice::Offer(offer())]);
    assert!(paired.seen().is_empty());
    assert_eq!(paired.source.inner().phone().name, "虚拟手机");
    // 已在连接之中时再次接入不做任何处理。
    paired.command(PhoneCommand::Join);
    assert!(paired.reported().is_empty());

    paired.request(SourceRequest::Start(plan()));
    let size = Size {
        width: 1280,
        height: 720,
    };
    let planned = PhoneEvent::Planned {
        size,
        frame_rate: 30,
    };
    assert_eq!(paired.seen(), [planned]);
    assert!(paired.reported().is_empty());

    // 每秒 60 帧的计划；没有画面的计划不上报。
    let mut fast = plan();
    fast.video.as_mut().expect("有画面").frame_rate = 60;
    let mut paired = Paired::new();
    paired.command(PhoneCommand::Join);
    paired.request(SourceRequest::Start(fast));
    let planned = PhoneEvent::Planned {
        size,
        frame_rate: 60,
    };
    assert_eq!(paired.seen(), [planned]);
    let mut blind = plan();
    blind.video = None;
    let mut paired = Paired::new();
    paired.command(PhoneCommand::Join);
    paired.request(SourceRequest::Start(blind));
    assert!(paired.seen().is_empty());
}

#[test]
fn pictures_reach_the_box_in_order_however_fast_they_are_handed_over() {
    let mut paired = Paired::joined(plan());
    paired.command(PhoneCommand::Configure(SETS.to_vec()));
    let config = Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::copy_from_slice(&SETS),
    });
    assert_eq!(paired.contents(), [config]);
    paired.command(PhoneCommand::Picture {
        keyframe: true,
        data: KEY.to_vec(),
    });
    assert_eq!(paired.contents(), [picture(&paired, &KEY, true)]);
    for _ in 0..5 {
        paired.command(PhoneCommand::Picture {
            keyframe: false,
            data: OTHER.to_vec(),
        });
    }
    assert_eq!(paired.contents(), vec![picture(&paired, &OTHER, false); 5]);
}

#[test]
fn sound_goes_out_on_the_media_lane_or_failing_that_on_the_guidance_lane() {
    let mut silent = plan();
    silent.audio.media = None;
    for (plan, lane, format) in [
        (plan(), Lane::Media, MEDIA),
        (silent, Lane::Guidance, SPEECH),
    ] {
        let mut paired = Paired::joined(plan);
        // 开始之前交来的声音无处可去。
        paired.command(PhoneCommand::Sound(vec![9; 64]));
        paired.command(PhoneCommand::SoundStop);
        assert!(paired.reported().is_empty());

        paired.command(PhoneCommand::SoundStart);
        assert_eq!(paired.contents(), [Content::AudioStart { lane, format }]);
        paired.command(PhoneCommand::SoundStart);
        assert!(paired.reported().is_empty(), "已在出声");
        for round in 0..30u8 {
            paired.command(PhoneCommand::Sound(vec![round; 640]));
        }
        let sounds = paired.contents();
        assert_eq!(sounds.len(), 30);
        for (round, sound) in sounds.into_iter().enumerate() {
            let expected = Content::Audio(AudioFrame {
                lane,
                data: Bytes::from(vec![round as u8; 640]),
                received: paired.now,
            });
            assert_eq!(sound, expected);
        }
        paired.command(PhoneCommand::SoundStop);
        assert_eq!(paired.contents(), [Content::AudioStop { lane }]);
        paired.command(PhoneCommand::SoundStop);
        // 压低音量不是手机向车机提出的要求。
        paired.command(PhoneCommand::Quiet(30));
        assert!(paired.reported().is_empty());

        paired.command(PhoneCommand::SoundStart);
        assert_eq!(paired.contents(), [Content::AudioStart { lane, format }]);
    }
}

#[test]
fn a_phone_without_any_lane_makes_no_sound() {
    let mut plan = plan();
    plan.audio.media = None;
    plan.audio.guidance = None;
    let mut paired = Paired::joined(plan);
    paired.command(PhoneCommand::SoundStart);
    paired.command(PhoneCommand::Sound(vec![9; 64]));
    paired.command(PhoneCommand::SoundStop);
    assert!(paired.reported().is_empty() && paired.seen().is_empty());
}

#[test]
fn the_cars_microphone_is_heard_piece_by_piece() {
    let mut paired = Paired::joined(plan());
    paired.command(PhoneCommand::Listen(true));
    assert_eq!(
        paired.contents(),
        [Content::MicrophoneOpen { format: SPEECH }]
    );
    let voice: Vec<u8> = (0..20_000).map(|index| (index % 251) as u8).collect();
    for _ in 0..3 {
        paired.feedback(Feedback::Microphone(MicrophoneAudio {
            data: Bytes::from(voice.clone()),
            received: paired.now,
        }));
    }
    // 每一段均得到确认：三次的声音全部送达，分段不超过转接盒规定的长度。
    let heard: Vec<Vec<u8>> = paired
        .seen()
        .into_iter()
        .map(|event| match event {
            PhoneEvent::Voice(data) => data,
            other => panic!("应当是麦克风的声音：{other:?}"),
        })
        .collect();
    assert_eq!(heard.len(), 9);
    assert!(heard.iter().all(|piece| piece.len() <= 8192));
    assert_eq!(heard.concat(), [&voice[..], &voice, &voice].concat());

    paired.command(PhoneCommand::Listen(false));
    assert_eq!(paired.contents(), [Content::MicrophoneClose]);
    paired.feedback(Feedback::Microphone(MicrophoneAudio {
        data: Bytes::from(voice),
        received: paired.now,
    }));
    assert!(paired.seen().is_empty());

    // 计划中没有麦克风时无从使用。
    let mut deaf = plan();
    deaf.microphone.clear();
    let mut paired = Paired::joined(deaf);
    paired.command(PhoneCommand::Listen(true));
    assert!(paired.reported().is_empty());
}

#[test]
fn what_is_entered_on_the_car_is_seen_by_the_phone() {
    let mut paired = Paired::joined(plan());
    let touch = |pointer, phase, x, y| {
        Feedback::Input(Input::Touch(Touch {
            pointer,
            phase,
            point: Point {
                x: Ratio(x),
                y: Ratio(y),
            },
        }))
    };
    let touched = |pointer, phase, x, y| PhoneEvent::Touched {
        pointer,
        phase,
        x,
        y,
    };
    // 位置经像素换算，首尾两端不变。
    paired.feedback(touch(0, Phase::Began, 0, 65535));
    paired.feedback(touch(1, Phase::Began, 65535, 0));
    paired.feedback(touch(1, Phase::Moved, 65535, 65535));
    paired.feedback(touch(0, Phase::Ended, 0, 0));
    paired.feedback(touch(1, Phase::Cancelled, 65535, 65535));
    let expected = [
        touched(0, Phase::Began, 0, 65535),
        touched(1, Phase::Began, 65535, 0),
        touched(1, Phase::Moved, 65535, 65535),
        touched(0, Phase::Ended, 0, 0),
        touched(1, Phase::Ended, 65535, 65535),
    ];
    assert_eq!(paired.seen(), expected);

    let keys = [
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
        Key::Call,
        Key::HangUp,
    ];
    for key in keys {
        for pressed in [true, false] {
            paired.feedback(Feedback::Input(Input::Key { key, pressed }));
            assert_eq!(paired.seen(), [PhoneEvent::Pressed { key, pressed }]);
        }
    }
    for turn in [Turn::Clockwise, Turn::CounterClockwise] {
        paired.feedback(Feedback::Input(Input::Rotary(turn)));
        assert_eq!(paired.seen(), [PhoneEvent::Turned(turn)]);
    }
}

#[test]
fn day_and_night_and_the_audio_output_are_reported_when_they_change() {
    let mut paired = Paired::joined(plan());
    paired.feedback(Feedback::Appearance(Appearance::Night));
    assert_eq!(paired.seen(), [PhoneEvent::Night(true)]);
    paired.feedback(Feedback::Appearance(Appearance::Day));
    assert_eq!(paired.seen(), [PhoneEvent::Night(false)]);

    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    paired.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: false,
    });
    assert_eq!(paired.seen(), [output(false)]);
    // 失去焦点期间出声：请求得到的答复不是转接盒主动的告知，不另上报。
    paired.command(PhoneCommand::SoundStart);
    assert!(paired.seen().is_empty());
    paired.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: true,
    });
    assert_eq!(paired.seen(), [output(true)]);

    // 接入之前已是夜间：订阅之后得知。
    let mut paired = Paired::new();
    paired.feedback(Feedback::Appearance(Appearance::Night));
    paired.command(PhoneCommand::Join);
    paired.request(SourceRequest::Start(plan()));
    assert!(paired.seen().contains(&PhoneEvent::Night(true)));
}

#[test]
fn the_focus_tells_a_keyframe_request_from_the_car_going_elsewhere() {
    let mut paired = Paired::joined(plan());
    paired.feedback(Feedback::KeyframeNeeded);
    assert_eq!(paired.seen(), [PhoneEvent::KeyframeAsked]);
    paired.pass(FOCUS_HOLD * 3);
    assert!(paired.seen().is_empty());

    // 车机切换到其他界面：满时限之后上报；返回时上报返回，而不是关键帧请求。
    paired.feedback(Feedback::Presence(Presence::Hidden));
    paired.pass(FOCUS_HOLD - Duration::from_millis(1));
    assert!(paired.seen().is_empty());
    paired.pass(Duration::from_millis(1));
    assert_eq!(paired.seen(), [PhoneEvent::Hidden(true)]);
    paired.pass(FOCUS_HOLD * 2);
    assert!(paired.seen().is_empty(), "只上报一次");
    paired.feedback(Feedback::Presence(Presence::Shown));
    assert_eq!(paired.seen(), [PhoneEvent::Hidden(false)]);

    // 车机离开不足时限即返回：手机看来与一次关键帧请求无异。
    paired.pass(KEYFRAME_SPACING);
    paired.feedback(Feedback::Presence(Presence::Hidden));
    paired.pass(FOCUS_HOLD / 2);
    paired.feedback(Feedback::Presence(Presence::Shown));
    assert_eq!(paired.seen(), [PhoneEvent::KeyframeAsked]);
}

#[test]
fn leaving_says_goodbye_and_the_box_reports_the_end() {
    let mut paired = Paired::joined(plan());
    paired.command(PhoneCommand::Leave);
    assert_eq!(
        paired.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    // 连接由虚拟手机自行断开：不上报断开。
    assert!(paired.seen().is_empty());
    assert_eq!(paired.conn, None);
    // 此后可以再次接入。
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.reported(), [SourceNotice::Offer(offer())]);

    // 握手完成之前离开：无从告别，径自断开。
    let mut paired = Paired::new();
    paired.held = true;
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.jobs.len(), 1, "握手的一步尚未执行");
    paired.command(PhoneCommand::Leave);
    assert_eq!(paired.conn, None);
    assert!(paired.seen().is_empty() && paired.reported().is_empty());
    // 迟到的结果无处可用。
    paired.work();
    assert!(paired.seen().is_empty());
}

#[test]
fn the_box_stopping_or_dropping_the_connection_is_reported() {
    let mut paired = Paired::joined(plan());
    paired.request(SourceRequest::Stop(EndReason::Requested));
    // 转接盒告别，得到答复之后断开连接。
    assert_eq!(paired.seen(), [PhoneEvent::Stopped, PhoneEvent::Gone]);
    assert_eq!(paired.conn, None);

    // 连接建立不了。
    let mut paired = Paired::new();
    paired.unreachable = true;
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.seen(), [PhoneEvent::Gone]);
    paired.unreachable = false;
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.reported(), [SourceNotice::Offer(offer())]);

    // 到达的字节不成帧。
    paired.garbage(&[1, 0x0A, 0, 2, 0, 1]);
    assert_eq!(paired.seen(), [PhoneEvent::Gone]);
    assert_eq!(
        paired.reported(),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
}

#[test]
fn a_handshake_that_fails_is_reported_as_gone() {
    // 双方没有共同的加密方式。
    let source = proto_androidauto::source::Settings {
        suites: vec![Suite::ChaCha20Poly1305],
        ..settings()
    };
    let phone = proto_androidauto::phone::Settings {
        suites: vec![Suite::Aes128Gcm],
        ..phone_settings(BOXED)
    };
    let mut paired = Paired::with(source, phone);
    paired.command(PhoneCommand::Join);
    assert_eq!(paired.seen(), [PhoneEvent::Gone]);
    assert!(paired.reported().is_empty());
    assert!(paired.source.inner().phone().failure.is_some());
}

#[test]
fn commands_without_a_projection_do_nothing() {
    let commands = || {
        [
            PhoneCommand::Configure(SETS.to_vec()),
            PhoneCommand::Picture {
                keyframe: true,
                data: KEY.to_vec(),
            },
            PhoneCommand::SoundStart,
            PhoneCommand::Sound(vec![1; 8]),
            PhoneCommand::SoundStop,
            PhoneCommand::Quiet(10),
            PhoneCommand::Listen(true),
            PhoneCommand::Leave,
        ]
    };
    // 没有连接。
    let mut paired = Paired::new();
    for command in commands() {
        paired.command(command);
    }
    assert!(paired.seen().is_empty() && paired.reported().is_empty());
    // 已接入而计划尚未下达：各项服务未知。离开的命令除外。
    paired.command(PhoneCommand::Join);
    paired.reported();
    for command in commands().into_iter().take(7) {
        paired.command(command);
    }
    assert!(paired.seen().is_empty() && paired.reported().is_empty());
}

/// 转接盒送来的消息使虚拟手机断开并上报。
fn gone(driven: &mut Driven<Phone>) -> bool {
    driven.closed() && driven.reported() == [PhoneEvent::Gone]
}

/// 各条消息的通道与消息号。
fn kinds(heard: &[proto_androidauto::wire::Message]) -> Vec<(u8, u16)> {
    let kinds = heard.iter().map(|message| (message.channel, message.id));
    kinds.collect()
}

#[test]
fn the_phone_answers_the_version_shakes_hands_and_asks_for_the_services() {
    let mut driven = Driven::joining();
    assert!(driven.hear().is_empty(), "虚拟手机等待转接盒报告版本");
    driven.shake_hands();
    assert!(driven.hear().is_empty(), "握手完成的通知到达之前不询问");
    let wanted = driven.authenticate();
    assert_eq!(wanted.name, "虚拟手机");
    // 通知再次到达时不重复询问；此时到达的握手字节不合规则。
    driven.say_plain(CONTROL, control::AUTHENTICATED, &Status::SUCCESS.write());
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
    driven.say_plain(CONTROL, control::HANDSHAKE, &[22, 3, 3, 0, 1, 0]);
    assert!(gone(&mut driven));

    // 连接断开之后再次接入：连接的请求各有编号。
    driven.above(PhoneCommand::Join);
    let to = SocketAddr::new(BOXED, source::PORT);
    let request = box_types::ConnectRequest(2);
    assert_eq!(driven.requested(), [Request::Connect { request, to }]);
    // 连接尚在建立时再次接入不做任何处理。
    driven.above(PhoneCommand::Join);
    assert!(driven.requested().is_empty());
    assert_eq!(FOCUS_HOLD, Duration::from_secs(1));

    // 已在连接之中时，再建立的连接立即关闭。
    let mut driven = Driven::joining();
    let from = SocketAddr::new(BOXED, 9);
    driven.below(Notice::Accepted {
        port: 5,
        conn: ConnId(50),
        from,
    });
    assert_eq!(driven.requested(), [Request::Close { conn: ConnId(50) }]);
    driven.below(Notice::Closed { conn: ConnId(50) });
    assert!(driven.reported().is_empty());
}

/// 虚拟手机对转接盒的第一段握手字节的应答。
fn answer(driven: &mut Driven<Phone>, hello: &[u8]) -> Vec<u8> {
    driven.say_plain(CONTROL, control::VERSION, &source::VERSION.request());
    driven.hear();
    driven.say_plain(CONTROL, control::HANDSHAKE, hello);
    driven.heard_on(CONTROL, control::HANDSHAKE).concat()
}

#[test]
fn every_handshake_draws_fresh_bytes_from_the_phones_seed() {
    let (_, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let first = answer(&mut Driven::joining(), &hello);
    assert!(first.len() > 100);
    // 相同的种子得出相同的字节。
    assert_eq!(answer(&mut Driven::joining(), &hello), first);
    // 同一部手机的下一次握手所用的随机字节不同。
    let mut driven = Driven::joining();
    answer(&mut driven, &hello);
    driven.hang_up();
    driven.above(PhoneCommand::Join);
    let requested = driven.requested();
    let [Request::Connect { request, .. }] = requested[..] else {
        panic!("虚拟手机应当再次连接转接盒：{requested:?}");
    };
    driven.conn = ConnId(2);
    driven.peer = proto_androidauto::tunnel::Tunnel::new();
    driven.below(Notice::Connected {
        request,
        conn: ConnId(2),
    });
    assert_ne!(answer(&mut driven, &hello), first);
}

#[test]
fn handshake_bytes_that_arrive_while_a_step_is_running_are_not_lost() {
    let mut driven = Driven::joining();
    driven.say_plain(CONTROL, control::VERSION, &source::VERSION.request());
    driven.hear();
    let (car, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let (first, second) = hello.split_at(hello.len() / 2);
    driven.held = true;
    driven.say_plain(CONTROL, control::HANDSHAKE, first);
    assert_eq!(driven.jobs.len(), 1, "握手的第一步已交出");
    driven.say_plain(CONTROL, control::HANDSHAKE, second);
    assert_eq!(driven.jobs.len(), 1, "上一步执行期间不交出下一步");
    // 第一步只见到半段字节，没有应答；它完成之后余下的字节随即交出。
    driven.work();
    assert!(driven.hear().is_empty());
    assert_eq!(driven.jobs.len(), 1);
    driven.work();
    let flight = driven.heard_on(CONTROL, control::HANDSHAKE).concat();

    // 握手由此继续，直至完成。
    driven.held = false;
    let End::Going(car) = car else {
        panic!("车机应当等待手机的应答");
    };
    let (car, reply) = End::of(Work::advance(seed(2), car, flight).run());
    driven.say_plain(CONTROL, control::HANDSHAKE, &reply);
    let last = driven.heard_on(CONTROL, control::HANDSHAKE).concat();
    let End::Going(car) = car else {
        panic!("车机应当等待手机的最后一段字节");
    };
    let (car, _) = End::of(Work::advance(seed(3), car, last).run());
    driven.peer.secure(*car.keys());
    assert_eq!(driven.authenticate().name, "虚拟手机");
}

#[test]
fn only_the_services_the_phone_understands_are_opened() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    let audio = AudioConfig {
        rate: 48_000,
        bits: 16,
        channels: 2,
    };
    let unknown = message::VideoConfig {
        tier: 99,
        rate: 1,
        margin_width: 0,
        margin_height: 0,
        density: 160,
    };
    // 没有配置的画面、档位不明的画面、系统的声音、不识别的服务：不打开。
    let offers = [
        Offer::Video(Vec::new()),
        Offer::Video(vec![unknown]),
        Offer::Audio {
            stream: stream::SYSTEM,
            formats: vec![audio],
        },
        Offer::Other,
        Offer::Sensors(Vec::new()),
    ];
    let listed = offers
        .into_iter()
        .zip(1..)
        .map(|(offer, channel)| Service { channel, offer });
    let services = Services {
        services: listed.collect(),
        ..services()
    };
    assert_eq!(driven.serve(&services), [5]);
    assert!(driven.reported().is_empty(), "没有画面时不上报计划");
    // 各项服务再次到达时不予理会。
    driven.say(CONTROL, control::SERVICES, &services.write());
    assert!(driven.hear().is_empty());
}

#[test]
fn each_channel_is_set_up_once_the_box_has_opened_it() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    assert_eq!(driven.serve(&services()), [1, 2, 3, 4, 5, 6]);
    let size = Size {
        width: 1280,
        height: 720,
    };
    let planned = PhoneEvent::Planned {
        size,
        frame_rate: 30,
    };
    assert_eq!(driven.reported(), [planned]);

    // 打开失败的通道上不做声明。
    driven.say_shared(channel::MEDIA, control::OPENED, &Status(1).write());
    assert!(driven.hear().is_empty());
    // 画面与各路声音的通道上声明准备发送，麦克风的通道上声明准备接收。
    let flows = [
        (channel::VIDEO, codec::H264),
        (channel::MEDIA, codec::PCM),
        (channel::GUIDANCE, codec::PCM),
        (channel::MICROPHONE, codec::PCM),
    ];
    for (channel, kind) in flows {
        driven.opened(channel);
        let setups = driven.heard_on(channel, media::SETUP);
        assert_eq!(setups, [Choice(kind).write().to_vec()]);
    }
    // 输入的通道上声明需要全部按键与旋钮。
    driven.opened(channel::INPUT);
    let bindings = driven.heard_on(channel::INPUT, input::BINDING);
    let binding = Binding::read(&bindings[0]).expect("合乎格式");
    let codes = [
        3, 4, 5, 6, 19, 20, 21, 22, 23, 24, 25, 82, 84, 85, 86, 87, 88, 89, 90, 126, 127, 164,
        65_536,
    ];
    assert_eq!(binding.codes, codes);
    // 传感器的通道上订阅行驶状态与昼夜。
    driven.opened(channel::SENSORS);
    let wanted = driven.heard_on(channel::SENSORS, sensor::WANTED);
    let wanted = wanted.iter().map(|body| SensorWanted::read(body));
    let wanted: Vec<SensorWanted> = wanted.map(|wanted| wanted.expect("合乎格式")).collect();
    // 不限定两次报告之间的间隔。
    let each = |kind| SensorWanted { kind, period: 0 };
    assert_eq!(wanted, [each(sensing::DRIVING), each(sensing::NIGHT)]);
    // 各项服务中没有的通道。
    driven.opened(9);
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
}

#[test]
fn pictures_wait_for_the_configuration_and_for_the_acknowledgements() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    driven.serve(&services());
    driven.opened(channel::VIDEO);
    driven.reported();
    driven.hear();
    let picture = |data: &[u8]| PhoneCommand::Picture {
        keyframe: false,
        data: data.to_vec(),
    };
    // 转接盒答复配置之前交来的内容排队；答复尚未准备好时仍然等待。
    driven.above(PhoneCommand::Configure(SETS.to_vec()));
    driven.above(picture(&KEY));
    let waiting = Config {
        ready: false,
        unacked: 0,
        indices: Vec::new(),
    };
    driven.say(channel::VIDEO, media::CONFIG, &waiting.write());
    assert!(driven.hear().is_empty());

    // 答复之后开始发送，排队的内容随即发出：未确认的段数上限是 2。
    driven.pass(Duration::from_millis(40));
    driven.above(picture(&OTHER));
    driven.configure(channel::VIDEO, 2);
    let heard = driven.hear();
    let expected = [media::START, media::CODEC, media::DATA].map(|id| (channel::VIDEO, id));
    assert_eq!(kinds(&heard), expected);
    assert_eq!(
        Start::read(&heard[0].body),
        Ok(Start {
            session: 1,
            index: 0
        })
    );
    assert_eq!(&heard[1].body[..], SETS);
    // 每一帧之前是交来之时的时间戳。
    assert_eq!(heard[2].body[..8], 0u64.to_be_bytes());
    assert_eq!(heard[2].body[8..], KEY);

    // 达到上限：其后的内容排队，确认到达之后依次发出。
    driven.above(picture(&KEY));
    assert!(driven.hear().is_empty());
    let ack = |count| Ack { session: 1, count }.write();
    driven.say(channel::VIDEO, media::ACK, &ack(1));
    let sent = driven.heard_on(channel::VIDEO, media::DATA);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][..8], 40_000u64.to_be_bytes());
    assert_eq!(sent[0][8..], OTHER);
    driven.say(channel::VIDEO, media::ACK, &ack(2));
    assert_eq!(driven.heard_on(channel::VIDEO, media::DATA).len(), 1);
    driven.say(channel::VIDEO, media::ACK, &ack(1));
    assert!(driven.hear().is_empty(), "没有排队的内容");
    for _ in 0..2 {
        driven.above(picture(&OTHER));
    }
    assert_eq!(driven.heard_on(channel::VIDEO, media::DATA).len(), 2);

    // 上限为零表示没有限制。
    let mut driven = Driven::running();
    driven.configure(channel::VIDEO, 0);
    for _ in 0..20 {
        driven.above(picture(&OTHER));
    }
    assert_eq!(driven.heard_on(channel::VIDEO, media::DATA).len(), 20);
}

#[test]
fn sound_asks_for_the_focus_and_is_sent_between_a_start_and_a_stop() {
    let mut driven = Driven::running();
    driven.above(PhoneCommand::SoundStart);
    let heard = driven.hear();
    let expected = [
        (CONTROL, control::AUDIO_FOCUS_WANTED),
        (channel::MEDIA, media::START),
    ];
    assert_eq!(kinds(&heard), expected);
    assert_eq!(&heard[0].body[..], &Choice(audio_wanted::GAIN).write()[..]);
    assert_eq!(
        Start::read(&heard[1].body),
        Ok(Start {
            session: 1,
            index: 0
        })
    );

    driven.pass(Duration::from_millis(7));
    driven.above(PhoneCommand::Sound(vec![5; 320]));
    let sent = driven.heard_on(channel::MEDIA, media::DATA);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][..8], 7_000u64.to_be_bytes());
    assert_eq!(sent[0][8..], [5; 320]);

    driven.above(PhoneCommand::SoundStop);
    assert_eq!(kinds(&driven.hear()), [(channel::MEDIA, media::STOP)]);
    // 每次出声各有编号。
    driven.above(PhoneCommand::SoundStart);
    let starts = driven.heard_on(channel::MEDIA, media::START);
    assert_eq!(
        starts,
        [Start {
            session: 2,
            index: 0
        }
        .write()
        .to_vec()]
    );
}

#[test]
fn sound_waits_for_the_configuration_and_the_stop_waits_for_the_sound() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    driven.serve(&services());
    driven.opened(channel::MEDIA);
    driven.reported();
    driven.hear();
    // 转接盒尚未答复配置时出声：焦点的请求随即发出，开始发送留待答复到达。
    driven.above(PhoneCommand::SoundStart);
    assert_eq!(
        kinds(&driven.hear()),
        [(CONTROL, control::AUDIO_FOCUS_WANTED)]
    );
    driven.above(PhoneCommand::Sound(vec![1; 8]));
    assert!(driven.hear().is_empty());
    driven.configure(channel::MEDIA, 1);
    let on_media = |ids: &[u16]| -> Vec<(u8, u16)> {
        let kinds = ids.iter().map(|id| (channel::MEDIA, *id));
        kinds.collect()
    };
    assert_eq!(
        kinds(&driven.hear()),
        on_media(&[media::START, media::DATA])
    );

    // 未确认的段数已达上限：其后的声音排队；停止出声时，排队的声音发完之后才停止发送。
    driven.above(PhoneCommand::Sound(vec![2; 8]));
    driven.above(PhoneCommand::Sound(vec![3; 8]));
    driven.above(PhoneCommand::SoundStop);
    assert!(driven.hear().is_empty());
    let ack = Ack {
        session: 1,
        count: 1,
    };
    driven.say(channel::MEDIA, media::ACK, &ack.write());
    let heard = driven.hear();
    assert_eq!(kinds(&heard), on_media(&[media::DATA]));
    assert_eq!(heard[0].body[8..], [2; 8]);
    driven.say(channel::MEDIA, media::ACK, &ack.write());
    let heard = driven.hear();
    assert_eq!(kinds(&heard), on_media(&[media::DATA, media::STOP]));
    assert_eq!(heard[0].body[8..], [3; 8]);
    driven.say(channel::MEDIA, media::ACK, &ack.write());
    assert!(driven.hear().is_empty());

    // 没有出声时交来的声音不发送，再次出声时也不补发。
    driven.above(PhoneCommand::Sound(vec![4; 8]));
    driven.above(PhoneCommand::SoundStart);
    let heard = driven.hear();
    let expected = [
        (CONTROL, control::AUDIO_FOCUS_WANTED),
        (channel::MEDIA, media::START),
    ];
    assert_eq!(kinds(&heard), expected);
    // 排队的声音尚未发完时再次出声：先停止，再以新的编号开始。
    driven.above(PhoneCommand::Sound(vec![5; 8]));
    driven.above(PhoneCommand::Sound(vec![6; 8]));
    driven.above(PhoneCommand::SoundStop);
    driven.above(PhoneCommand::SoundStart);
    driven.above(PhoneCommand::Sound(vec![7; 8]));
    // 已发出第一段，另有两段排队；其间只有焦点的请求发出。
    let heard = driven.hear();
    let expected = [
        (channel::MEDIA, media::DATA),
        (CONTROL, control::AUDIO_FOCUS_WANTED),
    ];
    assert_eq!(kinds(&heard), expected);
    let ack = Ack {
        session: 2,
        count: 1,
    };
    driven.say(channel::MEDIA, media::ACK, &ack.write());
    assert_eq!(kinds(&driven.hear()), on_media(&[media::DATA]));
    driven.say(channel::MEDIA, media::ACK, &ack.write());
    let heard = driven.hear();
    assert_eq!(kinds(&heard), on_media(&[media::DATA]));
    assert_eq!(heard[0].body[8..], [7; 8]);
}

#[test]
fn the_microphone_is_asked_for_once_the_box_has_answered_its_configuration() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    driven.serve(&services());
    driven.opened(channel::MICROPHONE);
    driven.reported();
    driven.hear();
    // 答复之前交来的要求留待答复之后发出；答复尚未准备好时仍然等待。
    driven.above(PhoneCommand::Listen(true));
    let waiting = Config {
        ready: false,
        unacked: 0,
        indices: Vec::new(),
    };
    driven.say(channel::MICROPHONE, media::CONFIG, &waiting.write());
    assert!(driven.hear().is_empty());
    driven.configure(channel::MICROPHONE, 10);
    let wanted = |open| MicrophoneWanted { open, unacked: 8 }.write().to_vec();
    let asked = driven.heard_on(channel::MICROPHONE, media::MICROPHONE_WANTED);
    assert_eq!(asked, [wanted(true)]);

    // 麦克风的声音逐段确认并上报：确认中的编号取自转接盒的答复。
    let granted = Microphone {
        status: 0,
        session: 5,
    };
    driven.say(channel::MICROPHONE, media::MICROPHONE, &granted.write());
    let voice = [&[0; 8][..], b"voice"].concat();
    driven.say(channel::MICROPHONE, media::DATA, &voice);
    assert_eq!(driven.reported(), [PhoneEvent::Voice(b"voice".to_vec())]);
    let acks = driven.heard_on(channel::MICROPHONE, media::ACK);
    assert_eq!(
        acks,
        [Ack {
            session: 5,
            count: 1
        }
        .write()
        .to_vec()]
    );

    driven.above(PhoneCommand::Listen(false));
    let asked = driven.heard_on(channel::MICROPHONE, media::MICROPHONE_WANTED);
    assert_eq!(asked, [wanted(false)]);
    driven.say(channel::MICROPHONE, 0x80F0, &[]);
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
}

#[test]
fn reports_the_phone_cannot_place_are_passed_over() {
    let mut driven = Driven::running();
    let mut report = |event: Event| {
        let report = Report {
            timestamp: 1,
            event,
        };
        driven.say(channel::INPUT, input::REPORT, &report.write());
        driven.reported()
    };
    let spot = Pointer {
        x: 1279,
        y: 0,
        id: 2,
    };
    let touch = |action, index| Event::Touch {
        action,
        index,
        pointers: vec![spot],
    };
    let touched = PhoneEvent::Touched {
        pointer: 2,
        phase: Phase::Began,
        x: 65535,
        y: 0,
    };
    assert_eq!(report(touch(action::DOWN, 0)), [touched]);
    // 序号之外的触点；不识别的动作。
    assert!(report(touch(action::DOWN, 1)).is_empty());
    assert!(report(touch(9, 0)).is_empty());

    // 不识别的键码略过，其余仍然上报。
    let strokes = [999, key::HOME].map(|code| Keystroke { code, down: true });
    let pressed = PhoneEvent::Pressed {
        key: Key::Home,
        pressed: true,
    };
    assert_eq!(report(Event::Keys(strokes.to_vec())), [pressed]);

    // 旋钮转过几格上报几次，至多 64 次；其他键码的相对量略过。
    let turned = report(Event::Relative(vec![
        (key::ROTARY, 3),
        (5, 2),
        (key::ROTARY, -2),
    ]));
    let clockwise = PhoneEvent::Turned(Turn::Clockwise);
    let counter = PhoneEvent::Turned(Turn::CounterClockwise);
    assert_eq!(
        turned,
        [
            clockwise.clone(),
            clockwise.clone(),
            clockwise,
            counter.clone(),
            counter
        ]
    );
    assert_eq!(
        report(Event::Relative(vec![(key::ROTARY, 1_000)])).len(),
        64
    );

    // 输入通道上的其他消息不予理会。
    driven.say(channel::INPUT, input::BOUND, &Status::SUCCESS.write());
    assert!(driven.reported().is_empty() && driven.hear().is_empty());
}

#[test]
fn a_touch_cannot_be_placed_without_a_picture() {
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    let mut blind = services();
    blind
        .services
        .retain(|service| service.channel != channel::VIDEO);
    for channel in driven.serve(&blind) {
        driven.opened(channel);
    }
    driven.hear();
    let report = Report {
        timestamp: 1,
        event: Event::Touch {
            action: action::DOWN,
            index: 0,
            pointers: vec![Pointer { x: 1, y: 1, id: 0 }],
        },
    };
    driven.say(channel::INPUT, input::REPORT, &report.write());
    assert!(driven.reported().is_empty());
}

#[test]
fn only_what_the_box_says_unasked_about_the_focus_counts() {
    let mut driven = Driven::running();
    let focus = |driven: &mut Driven<Phone>, mode, unsolicited| {
        let focus = VideoFocus { mode, unsolicited };
        driven.say(channel::VIDEO, media::VIDEO_FOCUS, &focus.write());
        driven.reported()
    };
    // 对手机请求的答复不是转接盒主动的告知。
    assert!(focus(&mut driven, video_focus::NATIVE, false).is_empty());
    assert!(focus(&mut driven, video_focus::PROJECTED, false).is_empty());
    // 此前没有「车机显示自身的界面」时，「车机显示投屏」不引起任何事。
    assert!(focus(&mut driven, video_focus::PROJECTED, true).is_empty());
    // 接连几次「车机显示自身的界面」只算一次，自第一次起计时。
    assert!(focus(&mut driven, video_focus::NATIVE, true).is_empty());
    driven.pass(FOCUS_HOLD / 2);
    assert!(focus(&mut driven, video_focus::NATIVE_TRANSIENT, true).is_empty());
    assert_eq!(
        driven.machine.next_wake(),
        Some(driven.now + FOCUS_HOLD / 2)
    );
    driven.pass(FOCUS_HOLD / 2);
    assert_eq!(driven.reported(), [PhoneEvent::Hidden(true)]);
    assert_eq!(driven.machine.next_wake(), None);
    let back = focus(&mut driven, video_focus::PROJECTED, true);
    assert_eq!(back, [PhoneEvent::Hidden(false)]);

    let asked = [
        focus(&mut driven, video_focus::NATIVE, true),
        focus(&mut driven, video_focus::PROJECTED, true),
    ];
    assert_eq!(asked.concat(), [PhoneEvent::KeyframeAsked]);
    driven.say(channel::VIDEO, 0x80F0, &[]);
    assert!(driven.reported().is_empty());
}

#[test]
fn what_the_box_says_on_the_control_channel() {
    let mut driven = Driven::running();
    // 是否仍在的询问：原样答复，不加密。
    driven.say_plain(CONTROL, control::PING, &[8, 9]);
    let heard = driven.hear();
    assert_eq!(kinds(&heard), [(CONTROL, control::PONG)]);
    assert!(!heard[0].sealed && heard[0].body[..] == [8, 9]);

    // 声音的焦点：只有转接盒主动的告知上报。
    let mut focus = |state, unsolicited| {
        let focus = AudioFocus { state, unsolicited };
        driven.say(CONTROL, control::AUDIO_FOCUS, &focus.write());
        driven.reported()
    };
    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    assert!(focus(audio_focus::LOSS, false).is_empty());
    assert_eq!(focus(audio_focus::LOSS, true), [output(false)]);
    assert_eq!(focus(audio_focus::LOSS_TRANSIENT, true), [output(false)]);
    assert_eq!(focus(audio_focus::LOSS_CAN_DUCK, true), [output(false)]);
    assert_eq!(focus(audio_focus::GAIN_TRANSIENT, true), [output(true)]);
    assert_eq!(focus(audio_focus::GAIN, true), [output(true)]);

    // 昼夜：与此前不同时上报；不含昼夜的取值不予理会。
    let mut batch = |batch: Batch| {
        driven.say(channel::SENSORS, sensor::BATCH, &batch.write());
        driven.reported()
    };
    let night = |night| Batch {
        driving: None,
        night: Some(night),
    };
    let driving = Batch {
        driving: Some(0),
        night: None,
    };
    assert!(batch(night(false)).is_empty());
    assert!(batch(driving).is_empty());
    assert_eq!(batch(night(true)), [PhoneEvent::Night(true)]);
    assert!(batch(night(true)).is_empty());
    driven.say(channel::SENSORS, sensor::STARTED, &Status::SUCCESS.write());

    // 没有告别时到达的答复、不识别的消息：不予理会。
    driven.say(CONTROL, control::BYE_ANSWER, &[]);
    driven.say(CONTROL, 200, &[1]);
    assert!(driven.reported().is_empty() && driven.hear().is_empty());
    assert!(driven.requested().is_empty());

    // 转接盒告别：答复并上报；连接由转接盒断开。
    driven.say(CONTROL, control::BYE, &Choice(1).write());
    assert_eq!(kinds(&driven.hear()), [(CONTROL, control::BYE_ANSWER)]);
    assert_eq!(driven.reported(), [PhoneEvent::Stopped]);
    driven.hang_up();
    assert_eq!(driven.reported(), [PhoneEvent::Gone]);
}

#[test]
fn leaving_waits_for_the_answer_before_it_disconnects() {
    let mut driven = Driven::running();
    driven.above(PhoneCommand::Leave);
    let heard = driven.hear();
    assert_eq!(kinds(&heard), [(CONTROL, control::BYE)]);
    assert!(driven.requested().is_empty());
    driven.say(CONTROL, control::BYE_ANSWER, &[]);
    assert!(driven.closed());
    assert!(driven.reported().is_empty(), "由离开的命令引起的断开不上报");
}

#[test]
fn a_message_that_cannot_be_read_disconnects_the_phone() {
    let cases: [(u8, bool, u16, &[u8]); 11] = [
        (CONTROL, false, control::AUDIO_FOCUS, &[0x10, 0x01]),
        (channel::VIDEO, true, control::OPENED, &[0x10, 0x01]),
        (channel::VIDEO, false, media::CONFIG, &[0x10, 0x01]),
        (channel::VIDEO, false, media::ACK, &[0x10, 0x01]),
        (channel::VIDEO, false, media::VIDEO_FOCUS, &[0x10, 0x01]),
        (channel::MEDIA, false, media::CONFIG, &[0x10, 0x01]),
        (channel::MICROPHONE, false, media::CONFIG, &[0x10, 0x01]),
        (channel::MICROPHONE, false, media::MICROPHONE, &[0x10, 0x01]),
        (channel::MICROPHONE, false, media::DATA, &[0; 7]),
        (channel::INPUT, false, input::REPORT, &[0x08, 0x01]),
        (channel::SENSORS, false, sensor::BATCH, &[0x52, 0x05]),
    ];
    for (channel, shared, id, body) in cases {
        let mut driven = Driven::running();
        if shared {
            driven.say_shared(channel, id, body);
        } else {
            driven.say(channel, id, body);
        }
        assert!(gone(&mut driven), "{channel} {id:#x}");
    }

    // 版本过短，无法读出；各项服务无法读出。
    let mut driven = Driven::joining();
    driven.say_plain(CONTROL, control::VERSION, &[0, 1, 0]);
    assert!(gone(&mut driven));
    let mut driven = Driven::joining();
    driven.shake_hands();
    driven.authenticate();
    driven.say(CONTROL, control::SERVICES, &[0x0A, 0x05, 1]);
    assert!(gone(&mut driven));
}

#[test]
fn a_handshake_that_fails_ends_once_the_alert_has_been_taken() {
    let mut driven = Driven::joining();
    driven.say_plain(CONTROL, control::VERSION, &source::VERSION.request());
    driven.hear();
    driven.say_plain(CONTROL, control::HANDSHAKE, &[9; 40]);
    // 告警已被取走：随即断开并上报。
    let alert = driven.heard_on(CONTROL, control::HANDSHAKE).concat();
    assert_eq!(alert.first(), Some(&21), "{alert:?}");
    assert!(gone(&mut driven));
}
