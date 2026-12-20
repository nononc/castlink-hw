//! 扮演车机的状态机：画面、声音、麦克风、输入与传感器。用例扮演手机，逐条消息核对。

mod support;

use std::time::Duration;

use box_model::audio::{AudioFrame, Lane, MicrophoneAudio};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::status::EndReason;
use box_model::video::{Codec, VideoConfig, VideoFrame};
use box_types::stream::Request;
use box_types::Machine;
use bytes::Bytes;
use proto_androidauto::message::{
    action, audio_focus, audio_wanted, codec, control, driving, input, key, media, navigation,
    sensing, sensor, video_focus, Ack, AudioFocus, Batch, Binding, Choice, Config, Event,
    Keystroke, Microphone, MicrophoneWanted, Open, Pointer, Report, SensorWanted, Start, Status,
    VideoFocus, VideoFocusWanted,
};
use proto_androidauto::source::{
    channel, Settings, KEYFRAME_SPACING, MEDIA, MICROPHONE_CHUNK, SPEECH,
};
use proto_androidauto::wire::CONTROL;
use support::{picture, plan, settings, Driven};

/// 参数集：一个序列参数集与一个图像参数集，各以 4 字节起始码开头。`tag` 使各组互不相同。
fn sets(tag: u8) -> Vec<u8> {
    [
        &[0, 0, 0, 1, 0x67, 66, 0, 30, tag][..],
        &[0, 0, 0, 1, 0x68, tag],
    ]
    .concat()
}

/// 关键帧与其他帧的第一个字节。
const KEY: u8 = 0x65;
const OTHER: u8 = 0x41;

fn ended(driven: &mut Driven) -> bool {
    let conn = driven.conn;
    let closed = driven.requested().contains(&Request::Close { conn });
    let reported = driven.reported();
    closed && reported.last() == Some(&SourceNotice::Ended(EndReason::Internal))
}

fn acks(driven: &mut Driven, channel: u8) -> Vec<Ack> {
    let bodies = driven.heard_on(channel, media::ACK);
    let acks = bodies.iter().map(|body| Ack::read(body));
    acks.map(|ack| ack.expect("合乎格式")).collect()
}

fn focuses(driven: &mut Driven) -> Vec<VideoFocus> {
    let bodies = driven.heard_on(channel::VIDEO, media::VIDEO_FOCUS);
    let focuses = bodies.iter().map(|body| VideoFocus::read(body));
    focuses.map(|focus| focus.expect("合乎格式")).collect()
}

/// 一次关键帧请求在手机一侧所见的两条通知。
fn asked() -> [VideoFocus; 2] {
    [video_focus::NATIVE, video_focus::PROJECTED].map(|mode| VideoFocus {
        mode,
        unsolicited: true,
    })
}

fn frame(driven: &Driven, kind: u8, len: usize) -> Content {
    Content::Video(VideoFrame {
        data: Bytes::from(picture(kind, len).split_off(8)),
        keyframe: kind == KEY,
        received: driven.now,
    })
}

#[test]
fn the_phone_prepares_the_picture_channel() {
    for hidden in [false, true] {
        let mut driven = Driven::new();
        driven.greet();
        driven.ask();
        driven.start(plan());
        driven.open(channel::VIDEO);
        if hidden {
            driven.feedback(Feedback::Presence(Presence::Hidden));
        }
        driven.hear();
        driven.say(channel::VIDEO, media::SETUP, &Choice(codec::H264).write());
        let heard = driven.hear();
        assert_eq!(heard.len(), 2);
        assert!(heard
            .iter()
            .all(|message| message.channel == channel::VIDEO && message.sealed));
        assert_eq!(heard[0].id, media::CONFIG);
        let config = Config {
            ready: true,
            unacked: 1,
            indices: vec![0],
        };
        assert_eq!(Config::read(&heard[0].body), Ok(config));
        assert_eq!(heard[1].id, media::VIDEO_FOCUS);
        let mode = if hidden {
            video_focus::NATIVE
        } else {
            video_focus::PROJECTED
        };
        let focus = VideoFocus {
            mode,
            unsolicited: false,
        };
        assert_eq!(VideoFocus::read(&heard[1].body), Ok(focus));
    }
}

#[test]
fn parameter_sets_are_reported_when_complete_and_changed() {
    let mut driven = Driven::under_way();
    // 以 3 字节起始码分隔的参数集：报告时各以 4 字节起始码开头。
    let short = [&[0, 0, 1, 0x67, 66, 0, 30, 1][..], &[0, 0, 1, 0x68, 1]].concat();
    driven.say(channel::VIDEO, media::CODEC, &short);
    let config = |tag| {
        Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: Bytes::from(sets(tag)),
        })
    };
    assert_eq!(driven.contents(), [config(1)]);
    assert_eq!(
        acks(&mut driven, channel::VIDEO),
        [Ack {
            session: 7,
            count: 1
        }]
    );

    // 相同的参数集再次到达：确认，不重复报告。
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    assert!(driven.reported().is_empty());
    assert_eq!(acks(&mut driven, channel::VIDEO).len(), 1);

    // 更换之后再次报告。
    driven.say(channel::VIDEO, media::CODEC, &sets(2));
    assert_eq!(driven.contents(), [config(2)]);

    // 只有其中一种时尚不足以解码：另一种到达之后才报告。
    let mut driven = Driven::under_way();
    driven.say(
        channel::VIDEO,
        media::CODEC,
        &[0, 0, 0, 1, 0x67, 66, 0, 30, 1],
    );
    assert!(driven.reported().is_empty());
    assert_eq!(acks(&mut driven, channel::VIDEO).len(), 1);
    driven.say(channel::VIDEO, media::CODEC, &[0, 0, 0, 1, 0x68, 1]);
    assert_eq!(driven.contents(), [config(1)]);
}

#[test]
fn pictures_are_delivered_from_a_keyframe_on() {
    let mut driven = Driven::under_way();
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.reported();
    driven.hear();

    // 关键帧之前的画面：确认，不交付，并请求关键帧。
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 40));
    assert!(driven.reported().is_empty());
    let heard = driven.hear();
    assert_eq!(heard.len(), 3);
    assert_eq!(
        Ack::read(&heard[0].body),
        Ok(Ack {
            session: 7,
            count: 1
        })
    );
    assert_eq!(VideoFocus::read(&heard[1].body), Ok(asked()[0]));
    assert_eq!(VideoFocus::read(&heard[2].body), Ok(asked()[1]));

    driven.pass(Duration::from_millis(30));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 3000));
    assert_eq!(driven.contents(), [frame(&driven, KEY, 3000)]);
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 40));
    assert_eq!(driven.contents(), [frame(&driven, OTHER, 40)]);
    assert_eq!(acks(&mut driven, channel::VIDEO).len(), 2);
    assert!(driven.hear().is_empty());
}

#[test]
fn a_fresh_start_or_a_standalone_change_of_the_parameter_sets_needs_a_keyframe_again() {
    let mut driven = Driven::under_way();
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 10));
    assert_eq!(driven.contents().len(), 3);

    // 手机停止之后再次开始发送：确认中带回新的编号，画面自关键帧起交付。
    driven.say(channel::VIDEO, media::STOP, &[]);
    driven.say(
        channel::VIDEO,
        media::START,
        &Start {
            session: 9,
            index: 0,
        }
        .write(),
    );
    driven.hear();
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 10));
    assert!(driven.reported().is_empty());
    assert_eq!(
        acks(&mut driven, channel::VIDEO),
        [Ack {
            session: 9,
            count: 1
        }]
    );
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 10));
    assert_eq!(driven.contents().len(), 2);

    // 参数集单独更换：其后的第一帧须是关键帧。
    driven.say(channel::VIDEO, media::CODEC, &sets(2));
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 10));
    assert_eq!(driven.contents().len(), 1, "只有配置");
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    assert_eq!(driven.contents().len(), 1);

    // 参数集位于一帧画面之前：先报告配置，该帧连同参数集一并交付。
    let mut whole = vec![0; 8];
    whole.extend(sets(3));
    whole.extend([0, 0, 0, 1, KEY, 1, 2, 3]);
    driven.say(channel::VIDEO, media::DATA, &whole);
    let contents = driven.contents();
    assert_eq!(contents.len(), 2);
    assert!(
        matches!(&contents[0], Content::VideoConfig(config) if config.parameter_sets == sets(3))
    );
    assert!(
        matches!(&contents[1], Content::Video(frame) if frame.keyframe && frame.data == whole[8..])
    );
}

#[test]
fn pictures_without_parameter_sets_ask_the_phone_to_start_over() {
    let mut driven = Driven::under_way();
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    assert!(driven.reported().is_empty());
    assert_eq!(focuses(&mut driven), asked());
    // 参数集到达之后，关键帧得以交付。
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    assert_eq!(driven.contents().len(), 2);
}

#[test]
fn nothing_is_adopted_before_the_phone_starts_sending() {
    let mut driven = Driven::new();
    driven.greet();
    driven.ask();
    driven.start(plan());
    driven.open(channel::VIDEO);
    driven.say(channel::VIDEO, media::SETUP, &Choice(codec::H264).write());
    driven.reported();
    driven.hear();
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    assert!(driven.reported().is_empty() && driven.hear().is_empty());

    // 停止之后同样如此。
    driven.say(
        channel::VIDEO,
        media::START,
        &Start {
            session: 1,
            index: 0,
        }
        .write(),
    );
    driven.say(channel::VIDEO, media::STOP, &[]);
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    assert!(driven.reported().is_empty() && driven.hear().is_empty());
    // 不识别的消息不予理会。
    driven.say(channel::VIDEO, 0x80F0, &[1, 2, 3]);
    assert!(
        driven.reported().is_empty() && driven.hear().is_empty() && driven.requested().len() == 1
    );
}

#[test]
fn keyframe_requests_are_spaced_and_merged() {
    let mut driven = Driven::under_way();
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    driven.hear();

    driven.pass(Duration::from_millis(300));
    driven.feedback(Feedback::KeyframeNeeded);
    assert_eq!(focuses(&mut driven), asked());
    // 间隔之内的请求合并为一次，到时补发。
    driven.pass(Duration::from_millis(1800));
    driven.feedback(Feedback::KeyframeNeeded);
    driven.feedback(Feedback::KeyframeNeeded);
    assert!(focuses(&mut driven).is_empty());
    let due = driven.now + Duration::from_millis(200);
    assert_eq!(driven.machine.next_wake(), Some(due));
    driven.pass(Duration::from_millis(199));
    assert!(focuses(&mut driven).is_empty());
    driven.pass(Duration::from_millis(1));
    assert_eq!(focuses(&mut driven), asked());
    driven.pass(KEYFRAME_SPACING);
    assert!(focuses(&mut driven).is_empty(), "补发只有一次");

    // 满间隔之后的请求立即发出。
    driven.feedback(Feedback::KeyframeNeeded);
    assert_eq!(focuses(&mut driven), asked());

    // 留待补发期间关键帧已经到达：不再补发。
    driven.pass(Duration::from_millis(100));
    driven.feedback(Feedback::KeyframeNeeded);
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    driven.pass(KEYFRAME_SPACING);
    assert!(focuses(&mut driven).is_empty());

    // 其他画面的到达不取消补发。
    driven.feedback(Feedback::KeyframeNeeded);
    assert_eq!(focuses(&mut driven), asked());
    driven.pass(Duration::from_millis(100));
    driven.feedback(Feedback::KeyframeNeeded);
    driven.say(channel::VIDEO, media::DATA, &picture(OTHER, 100));
    driven.pass(KEYFRAME_SPACING);
    assert_eq!(focuses(&mut driven), asked());
}

#[test]
fn keyframes_are_not_requested_when_there_is_no_one_to_ask() {
    // 手机尚未在画面的通道上声明准备发送。
    let mut driven = Driven::new();
    driven.feedback(Feedback::KeyframeNeeded);
    driven.greet();
    driven.feedback(Feedback::KeyframeNeeded);
    driven.ask();
    driven.start(plan());
    driven.open(channel::VIDEO);
    driven.hear();
    driven.feedback(Feedback::KeyframeNeeded);
    assert!(driven.hear().is_empty());

    // 车机没有在显示投屏：它返回时手机自会重新开始编码。
    let mut driven = Driven::under_way();
    driven.feedback(Feedback::Presence(Presence::Hidden));
    driven.hear();
    driven.feedback(Feedback::KeyframeNeeded);
    driven.pass(KEYFRAME_SPACING);
    assert!(focuses(&mut driven).is_empty());
}

#[test]
fn the_phone_is_told_whether_the_car_shows_the_projection() {
    let mut driven = Driven::under_way();
    let told = |mode| VideoFocus {
        mode,
        unsolicited: true,
    };
    driven.feedback(Feedback::Presence(Presence::Hidden));
    assert_eq!(focuses(&mut driven), [told(video_focus::NATIVE)]);
    driven.feedback(Feedback::Presence(Presence::Hidden));
    assert!(driven.hear().is_empty(), "没有变化时不重复告知");

    // 手机询问时答复当前的焦点，不论它请求的是哪一种。
    for wanted in [video_focus::PROJECTED, video_focus::NATIVE] {
        let wanted = VideoFocusWanted { mode: wanted }.write();
        driven.say(channel::VIDEO, media::VIDEO_FOCUS_WANTED, &wanted);
        let answer = VideoFocus {
            mode: video_focus::NATIVE,
            unsolicited: false,
        };
        assert_eq!(focuses(&mut driven), [answer]);
    }

    driven.pass(Duration::from_secs(5));
    driven.say(CONTROL, control::PONG, &[]);
    driven.feedback(Feedback::Presence(Presence::Shown));
    assert_eq!(focuses(&mut driven), [told(video_focus::PROJECTED)]);
    // 车机返回时手机重新开始编码，与一次关键帧请求无异：随后的请求留待补发，关键帧到达之后不再补发。
    driven.feedback(Feedback::KeyframeNeeded);
    assert!(driven.hear().is_empty());
    driven.say(channel::VIDEO, media::CODEC, &sets(1));
    driven.say(channel::VIDEO, media::DATA, &picture(KEY, 100));
    driven.hear();
    driven.pass(KEYFRAME_SPACING);
    assert!(focuses(&mut driven).is_empty());

    let wanted = VideoFocusWanted {
        mode: video_focus::NATIVE,
    }
    .write();
    driven.say(channel::VIDEO, media::VIDEO_FOCUS_WANTED, &wanted);
    let answer = VideoFocus {
        mode: video_focus::PROJECTED,
        unsolicited: false,
    };
    assert_eq!(focuses(&mut driven), [answer], "投屏仍然继续");

    // 没有投屏时只记住：手机在画面的通道上声明准备发送之前不告知。
    let mut driven = Driven::new();
    driven.feedback(Feedback::Presence(Presence::Hidden));
    driven.greet();
    driven.ask();
    driven.start(plan());
    driven.open(channel::VIDEO);
    driven.hear();
    driven.feedback(Feedback::Presence(Presence::Shown));
    driven.feedback(Feedback::Presence(Presence::Hidden));
    assert!(driven.hear().is_empty());
}

#[test]
fn malformed_messages_on_the_picture_channel_end_the_projection() {
    let huge = [&[0, 0, 0, 1, 0x67][..], &vec![7; 70_000]].concat();
    let cases: [(u16, &[u8]); 4] = [
        (media::START, &[0x08]),
        (media::DATA, &[0, 0, 0, 0, 0, 0, 0]),
        (media::VIDEO_FOCUS_WANTED, &[0x10]),
        // 参数集多得无法记录。
        (media::CODEC, &huge),
    ];
    for (id, body) in cases {
        let mut driven = Driven::under_way();
        driven.say(channel::VIDEO, id, body);
        assert!(ended(&mut driven), "{id:#x}");
    }
}

#[test]
fn a_lane_sounds_from_the_phones_start_to_its_stop() {
    let lanes = [
        (Lane::Media, channel::MEDIA, MEDIA),
        (Lane::Guidance, channel::GUIDANCE, SPEECH),
    ];
    for (lane, channel, format) in lanes {
        let mut driven = Driven::under_way();
        driven.say(channel, media::SETUP, &Choice(codec::PCM).write());
        let config = Config {
            ready: true,
            unacked: 10,
            indices: vec![0],
        };
        assert_eq!(driven.configs(channel), [config]);
        assert!(driven.reported().is_empty());

        // 开始之前的数据不予采用。
        driven.say(channel, media::DATA, &[0; 100]);
        assert!(driven.reported().is_empty() && driven.hear().is_empty());

        driven.say(
            channel,
            media::START,
            &Start {
                session: 4,
                index: 0,
            }
            .write(),
        );
        assert_eq!(driven.contents(), [Content::AudioStart { lane, format }]);
        assert!(driven.hear().is_empty());

        driven.pass(Duration::from_millis(20));
        let mut data = vec![0; 8];
        data.extend((0..4096).map(|index| index as u8));
        driven.say(channel, media::DATA, &data);
        let sound = Content::Audio(AudioFrame {
            lane,
            data: Bytes::copy_from_slice(&data[8..]),
            received: driven.now,
        });
        assert_eq!(driven.contents(), [sound]);
        assert_eq!(
            acks(&mut driven, channel),
            [Ack {
                session: 4,
                count: 1
            }]
        );

        // 已经开始时再次开始：不重复报告，确认中带回新的编号。
        driven.say(
            channel,
            media::START,
            &Start {
                session: 5,
                index: 0,
            }
            .write(),
        );
        assert!(driven.reported().is_empty());
        driven.say(channel, media::DATA, &data);
        assert_eq!(
            acks(&mut driven, channel),
            [Ack {
                session: 5,
                count: 1
            }]
        );
        driven.reported();

        driven.say(channel, media::STOP, &[]);
        assert_eq!(driven.contents(), [Content::AudioStop { lane }]);
        driven.say(channel, media::STOP, &[]);
        driven.say(channel, media::DATA, &data);
        driven.say(channel, 0x80F0, &[]);
        assert!(driven.reported().is_empty() && driven.hear().is_empty());

        for (id, body) in [(media::START, &[0x08][..]), (media::DATA, &[0; 7][..])] {
            let mut driven = Driven::under_way();
            driven.say(channel, id, body);
            assert!(ended(&mut driven), "{id:#x}");
        }
    }
}

#[test]
fn the_phone_gets_the_audio_focus_it_asks_for() {
    let mut driven = Driven::under_way();
    let answer = |driven: &mut Driven, wanted: u32| {
        driven.say(
            CONTROL,
            control::AUDIO_FOCUS_WANTED,
            &Choice(wanted).write(),
        );
        let answers = driven.heard_on(CONTROL, control::AUDIO_FOCUS);
        assert_eq!(answers.len(), 1);
        let focus = AudioFocus::read(&answers[0]).expect("合乎格式");
        assert!(!focus.unsolicited);
        focus.state
    };
    assert_eq!(answer(&mut driven, audio_wanted::GAIN), audio_focus::GAIN);
    assert_eq!(
        answer(&mut driven, audio_wanted::TRANSIENT),
        audio_focus::GAIN_TRANSIENT
    );
    assert_eq!(
        answer(&mut driven, audio_wanted::TRANSIENT_MAY_DUCK),
        audio_focus::GAIN_TRANSIENT
    );
    assert_eq!(
        answer(&mut driven, audio_wanted::RELEASE),
        audio_focus::LOSS
    );

    // 车机无法播放媒体声音期间：主动告知，长期的焦点得到的答复是暂时失去，其余不变。
    let told = |state| AudioFocus {
        state,
        unsolicited: true,
    };
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: false,
    });
    let heard = driven.heard_on(CONTROL, control::AUDIO_FOCUS);
    assert_eq!(heard, [told(audio_focus::LOSS_TRANSIENT).write().to_vec()]);
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: false,
    });
    assert!(driven.hear().is_empty(), "没有变化时不重复告知");
    assert_eq!(
        answer(&mut driven, audio_wanted::GAIN),
        audio_focus::LOSS_TRANSIENT
    );
    assert_eq!(
        answer(&mut driven, audio_wanted::TRANSIENT),
        audio_focus::GAIN_TRANSIENT
    );
    assert_eq!(
        answer(&mut driven, audio_wanted::RELEASE),
        audio_focus::LOSS
    );
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: true,
    });
    let heard = driven.heard_on(CONTROL, control::AUDIO_FOCUS);
    assert_eq!(heard, [told(audio_focus::GAIN).write().to_vec()]);
    assert_eq!(answer(&mut driven, audio_wanted::GAIN), audio_focus::GAIN);

    // 其他各路的状态与手机无关。
    for lane in [Lane::Guidance, Lane::Voice, Lane::Call] {
        driven.feedback(Feedback::AudioOutput {
            lane,
            available: false,
        });
    }
    assert!(driven.hear().is_empty());
    assert_eq!(answer(&mut driven, audio_wanted::GAIN), audio_focus::GAIN);

    // 没有投屏时只记住；计划下达之前的请求同样得到答复。
    let mut driven = Driven::new();
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: false,
    });
    driven.greet();
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: true,
    });
    driven.feedback(Feedback::AudioOutput {
        lane: Lane::Media,
        available: false,
    });
    assert!(driven.hear().is_empty());
    assert_eq!(
        answer(&mut driven, audio_wanted::GAIN),
        audio_focus::LOSS_TRANSIENT
    );

    let mut driven = Driven::under_way();
    driven.say(CONTROL, control::AUDIO_FOCUS_WANTED, &[0x0A]);
    assert!(ended(&mut driven));
}

#[test]
fn other_requests_on_the_control_channel() {
    let mut driven = Driven::under_way();
    driven.say(
        CONTROL,
        control::NAVIGATION_FOCUS_WANTED,
        &Choice(navigation::NATIVE).write(),
    );
    let answers = driven.heard_on(CONTROL, control::NAVIGATION_FOCUS);
    assert_eq!(answers, [Choice(navigation::PROJECTED).write().to_vec()]);
    // 语音助手开始与结束聆听的通知、不识别的消息、迟到的答复：不影响投屏。
    driven.say(CONTROL, control::VOICE_SESSION, &[8, 1]);
    driven.say(CONTROL, 200, &[1, 2, 3]);
    driven.say(CONTROL, control::BYE_ANSWER, &[]);
    driven.say(CONTROL, control::SERVICES_WANTED, &[]);
    driven.say_shared(channel::MEDIA, 200, &[]);
    assert!(
        driven.hear().is_empty() && driven.reported().is_empty() && driven.requested().is_empty()
    );

    // 其他通道上属于各通道共有的一类的询问不是存活的询问：不加密时违反协议。
    driven.say_shared(channel::MEDIA, control::PING, &[8, 1]);
    assert!(driven.hear().is_empty() && driven.requested().is_empty());
    driven
        .peer
        .send_plain(channel::MEDIA, control::PING, &[&[8, 1]]);
    driven.deliver();
    assert!(ended(&mut driven));
}

#[test]
fn the_phone_uses_the_cars_microphone() {
    let mut driven = Driven::under_way();
    driven.say(
        channel::MICROPHONE,
        media::SETUP,
        &Choice(codec::PCM).write(),
    );
    let config = Config {
        ready: true,
        unacked: 10,
        indices: vec![0],
    };
    assert_eq!(driven.configs(channel::MICROPHONE), [config]);

    let voice = |driven: &mut Driven, len: usize| {
        let data: Vec<u8> = (0..len).map(|index| (index % 251) as u8).collect();
        driven.feedback(Feedback::Microphone(MicrophoneAudio {
            data: Bytes::from(data.clone()),
            received: driven.now,
        }));
        (data, driven.heard_on(channel::MICROPHONE, media::DATA))
    };
    // 手机没有在使用麦克风时，车机的声音不发送。
    assert!(voice(&mut driven, 100).1.is_empty());

    let wanted = |open, unacked| MicrophoneWanted { open, unacked }.write();
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted(true, 0),
    );
    assert_eq!(
        driven.contents(),
        [Content::MicrophoneOpen { format: SPEECH }]
    );
    let granted = driven.heard_on(channel::MICROPHONE, media::MICROPHONE);
    assert_eq!(
        granted,
        [Microphone {
            status: 0,
            session: 1
        }
        .write()
        .to_vec()]
    );
    // 已在使用时再次要求：不重复报告。
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted(true, 0),
    );
    assert!(driven.reported().is_empty());
    assert_eq!(
        driven
            .heard_on(channel::MICROPHONE, media::MICROPHONE)
            .len(),
        1
    );

    // 声音分为不超过上限的各段，每段之前是时间戳。
    driven.pass(Duration::from_millis(1500));
    driven.say(CONTROL, control::PONG, &[]);
    let (data, sent) = voice(&mut driven, 2 * MICROPHONE_CHUNK + 100);
    assert_eq!(sent.len(), 3);
    let stamp = 1_500_000u64.to_be_bytes();
    for (sent, chunk) in sent.iter().zip(data.chunks(MICROPHONE_CHUNK)) {
        assert_eq!(sent[..8], stamp);
        assert_eq!(&sent[8..], chunk);
    }
    assert_eq!(MICROPHONE_CHUNK, 8192);

    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted(false, 0),
    );
    assert_eq!(driven.contents(), [Content::MicrophoneClose]);
    assert_eq!(
        driven
            .heard_on(channel::MICROPHONE, media::MICROPHONE)
            .len(),
        1
    );
    assert!(voice(&mut driven, 100).1.is_empty());
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted(false, 0),
    );
    assert!(driven.reported().is_empty());
    driven.hear();

    // 每次使用各有编号。
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted(true, 0),
    );
    let granted = driven.heard_on(channel::MICROPHONE, media::MICROPHONE);
    assert_eq!(
        granted,
        [Microphone {
            status: 0,
            session: 2
        }
        .write()
        .to_vec()]
    );
    driven.say(channel::MICROPHONE, 0x80F0, &[]);
    assert!(driven.hear().is_empty());
}

#[test]
fn microphone_audio_waits_for_the_phones_acknowledgements() {
    let mut driven = Driven::under_way();
    let wanted = MicrophoneWanted {
        open: true,
        unacked: 2,
    };
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted.write(),
    );
    driven.hear();
    let voice = |driven: &mut Driven, len: usize| {
        driven.feedback(Feedback::Microphone(MicrophoneAudio {
            data: Bytes::from(vec![1; len]),
            received: driven.now,
        }));
        driven.heard_on(channel::MICROPHONE, media::DATA).len()
    };
    // 未确认的段数达到上限：其后的声音不发送。
    assert_eq!(voice(&mut driven, 3 * MICROPHONE_CHUNK), 2);
    assert_eq!(voice(&mut driven, 10), 0);
    // 确认一段（段数省略时为一）之后可以再发送一段。
    driven.say(channel::MICROPHONE, media::ACK, &[0x08, 0x01]);
    assert_eq!(voice(&mut driven, 3 * MICROPHONE_CHUNK), 1);
    driven.say(
        channel::MICROPHONE,
        media::ACK,
        &Ack {
            session: 1,
            count: 2,
        }
        .write(),
    );
    assert_eq!(voice(&mut driven, 10), 1);
    assert_eq!(voice(&mut driven, 10), 1);
    assert_eq!(voice(&mut driven, 10), 0);
    // 确认的段数多于已发出的：按全部确认计。
    driven.say(
        channel::MICROPHONE,
        media::ACK,
        &Ack {
            session: 1,
            count: 50,
        }
        .write(),
    );
    assert_eq!(voice(&mut driven, 5 * MICROPHONE_CHUNK), 2);

    // 再次开始使用时重新计数。
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &MicrophoneWanted {
            open: false,
            unacked: 0,
        }
        .write(),
    );
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted.write(),
    );
    driven.hear();
    assert_eq!(voice(&mut driven, 3 * MICROPHONE_CHUNK), 2);

    for (id, body) in [
        (media::MICROPHONE_WANTED, &[0x20, 0x01][..]),
        (media::ACK, &[0x10, 0x01][..]),
    ] {
        let mut driven = Driven::under_way();
        driven.say(channel::MICROPHONE, id, body);
        assert!(ended(&mut driven), "{id:#x}");
    }
}

#[test]
fn the_end_of_the_connection_closes_the_microphone_first() {
    let open = MicrophoneWanted {
        open: true,
        unacked: 0,
    };
    let closing = [SourceNotice::Content(Content::MicrophoneClose)];
    let both = |reason| [closing[0].clone(), SourceNotice::Ended(reason)];

    let mut driven = Driven::under_way();
    driven.say(channel::MICROPHONE, media::MICROPHONE_WANTED, &open.write());
    driven.reported();
    driven.hang_up();
    assert_eq!(driven.reported(), both(EndReason::PeerClosed));

    let mut driven = Driven::under_way();
    driven.say(channel::MICROPHONE, media::MICROPHONE_WANTED, &open.write());
    driven.reported();
    driven.say(CONTROL, control::BYE, &Choice(1).write());
    assert_eq!(driven.reported(), both(EndReason::PeerClosed));

    let mut driven = Driven::under_way();
    driven.say(channel::MICROPHONE, media::MICROPHONE_WANTED, &open.write());
    driven.reported();
    driven.say(channel::VIDEO, media::START, &[0x08]);
    assert_eq!(driven.reported(), both(EndReason::Internal));

    let mut driven = Driven::under_way();
    driven.say(channel::MICROPHONE, media::MICROPHONE_WANTED, &open.write());
    driven.reported();
    driven.above(SourceRequest::Stop(EndReason::Requested));
    assert_eq!(driven.reported(), closing);
    driven.hang_up();
    assert!(driven.reported().is_empty());
}

fn touch(pointer: u8, phase: Phase, x: u16, y: u16) -> Feedback {
    Feedback::Input(Input::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio(x),
            y: Ratio(y),
        },
    }))
}

fn reports(driven: &mut Driven) -> Vec<Report> {
    let bodies = driven.heard_on(channel::INPUT, input::REPORT);
    let reports = bodies.iter().map(|body| Report::read(body));
    reports.map(|report| report.expect("合乎格式")).collect()
}

#[test]
fn touches_become_the_actions_of_the_protocol() {
    let mut driven = Driven::under_way();
    driven.pass(Duration::from_millis(250));
    let spot = |x, y, id| Pointer { x, y, id };
    let act = |driven: &mut Driven, feedback: Feedback| {
        driven.feedback(feedback);
        let mut reports = reports(driven);
        assert_eq!(reports.len(), 1);
        let report = reports.remove(0);
        assert_eq!(report.timestamp, 250_000);
        match report.event {
            Event::Touch {
                action,
                index,
                pointers,
            } => (action, index, pointers),
            other => panic!("应当是触控：{other:?}"),
        }
    };
    // 位置按画面的大小换算为像素：1280×720。
    let first = act(&mut driven, touch(0, Phase::Began, 0, 65535));
    assert_eq!(first, (action::DOWN, 0, vec![spot(0, 719, 0)]));
    let moved = act(&mut driven, touch(0, Phase::Moved, 32768, 32768));
    assert_eq!(moved, (action::MOVED, 0, vec![spot(640, 360, 0)]));
    // 第二个触点按下与抬起。
    let second = act(&mut driven, touch(3, Phase::Began, 65535, 0));
    let both = vec![spot(640, 360, 0), spot(1279, 0, 3)];
    assert_eq!(second, (action::POINTER_DOWN, 1, both.clone()));
    let moved = act(&mut driven, touch(3, Phase::Moved, 65535, 65535));
    assert_eq!(
        moved,
        (
            action::MOVED,
            1,
            vec![spot(640, 360, 0), spot(1279, 719, 3)]
        )
    );
    // 先按下的触点先抬起：抬起时它仍在各个触点之列，位置取抬起时的位置。
    let lifted = act(&mut driven, touch(0, Phase::Ended, 0, 0));
    assert_eq!(
        lifted,
        (
            action::POINTER_UP,
            0,
            vec![spot(0, 0, 0), spot(1279, 719, 3)]
        )
    );
    let last = act(&mut driven, touch(3, Phase::Cancelled, 65535, 65535));
    assert_eq!(last, (action::UP, 0, vec![spot(1279, 719, 3)]));

    // 已按下的触点再次按下按移动计；没有按下的触点的移动与抬起无从表示。
    let down = act(&mut driven, touch(1, Phase::Began, 0, 0));
    assert_eq!(down.0, action::DOWN);
    let again = act(&mut driven, touch(1, Phase::Began, 65535, 0));
    assert_eq!(again, (action::MOVED, 0, vec![spot(1279, 0, 1)]));
    for phase in [Phase::Moved, Phase::Ended, Phase::Cancelled] {
        driven.feedback(touch(2, phase, 0, 0));
    }
    assert!(driven.hear().is_empty());
}

#[test]
fn input_needs_a_projection_and_touch_needs_a_picture() {
    let press = Feedback::Input(Input::Key {
        key: Key::Home,
        pressed: true,
    });
    let turn = Feedback::Input(Input::Rotary(Turn::Clockwise));
    // 没有连接；计划尚未下达。
    let mut driven = Driven::new();
    for feedback in [touch(0, Phase::Began, 0, 0), press.clone(), turn.clone()] {
        driven.feedback(feedback);
    }
    driven.greet();
    driven.ask();
    for feedback in [touch(0, Phase::Began, 0, 0), press.clone(), turn.clone()] {
        driven.feedback(feedback);
    }
    assert!(driven.hear().is_empty());

    // 计划中没有画面：触控的位置无从换算。
    let mut plan = plan();
    plan.video = None;
    plan.inputs = InputKinds {
        touch: true,
        keys: true,
        rotary: true,
    };
    driven.start(plan);
    driven.open(channel::INPUT);
    driven.hear();
    driven.feedback(touch(0, Phase::Began, 0, 0));
    assert!(driven.hear().is_empty());
    driven.feedback(press);
    assert_eq!(reports(&mut driven).len(), 1);
}

#[test]
fn keys_and_the_rotary_knob() {
    let mut driven = Driven::under_way();
    driven.pass(Duration::from_millis(40));
    let table = [
        (Key::Back, 4),
        (Key::Home, 3),
        (Key::Menu, 82),
        (Key::Up, 19),
        (Key::Down, 20),
        (Key::Left, 21),
        (Key::Right, 22),
        (Key::Select, 23),
        (Key::VolumeUp, 24),
        (Key::VolumeDown, 25),
        (Key::Mute, 164),
        (Key::Play, 126),
        (Key::Pause, 127),
        (Key::PlayPause, 85),
        (Key::Stop, 86),
        (Key::Next, 87),
        (Key::Previous, 88),
        (Key::Rewind, 89),
        (Key::FastForward, 90),
        (Key::Voice, 84),
        (Key::Call, 5),
        (Key::HangUp, 6),
    ];
    for (key, code) in table {
        for pressed in [true, false] {
            driven.feedback(Feedback::Input(Input::Key { key, pressed }));
            let report = Report {
                timestamp: 40_000,
                event: Event::Keys(vec![Keystroke {
                    code,
                    down: pressed,
                }]),
            };
            assert_eq!(reports(&mut driven), [report], "{key:?}");
        }
    }
    for (turn, delta) in [(Turn::Clockwise, 1), (Turn::CounterClockwise, -1)] {
        driven.feedback(Feedback::Input(Input::Rotary(turn)));
        let report = Report {
            timestamp: 40_000,
            event: Event::Relative(vec![(key::ROTARY, delta)]),
        };
        assert_eq!(reports(&mut driven), [report]);
    }
    assert_eq!(key::ROTARY, 65_536);
}

#[test]
fn the_phone_binds_the_keys_it_needs() {
    let mut driven = Driven::under_way();
    let binding = Binding {
        codes: vec![3, 4, 84],
    };
    driven.say(channel::INPUT, input::BINDING, &binding.write());
    let heard = driven.heard_on(channel::INPUT, input::BOUND);
    assert_eq!(heard, [Status::SUCCESS.write().to_vec()]);
    driven.say(channel::INPUT, 0x80F0, &[]);
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
}

fn batches(driven: &mut Driven) -> Vec<Batch> {
    let bodies = driven.heard_on(channel::SENSORS, sensor::BATCH);
    let batches = bodies.iter().map(|body| Batch::read(body));
    batches.map(|batch| batch.expect("合乎格式")).collect()
}

fn subscribe(driven: &mut Driven, kind: u32) -> Vec<Batch> {
    let wanted = SensorWanted { kind, period: 0 };
    driven.say(channel::SENSORS, sensor::WANTED, &wanted.write());
    let heard = driven.hear();
    assert_eq!(heard[0].id, sensor::STARTED);
    assert_eq!(&heard[0].body[..], &Status::SUCCESS.write()[..]);
    let batches = heard[1..].iter().map(|message| {
        assert_eq!(message.id, sensor::BATCH);
        Batch::read(&message.body).expect("合乎格式")
    });
    batches.collect()
}

#[test]
fn the_driving_status_follows_the_settings() {
    for (parked, status) in [(false, 27), (true, 0)] {
        let mut driven = Driven::with(Settings {
            parked,
            ..settings()
        });
        driven.greet();
        driven.ask();
        driven.start(plan());
        driven.open(channel::SENSORS);
        driven.hear();
        let batch = Batch {
            driving: Some(status),
            night: None,
        };
        assert_eq!(subscribe(&mut driven, sensing::DRIVING), [batch]);
    }
    assert_eq!((driving::MOVING, driving::UNRESTRICTED), (27, 0));
}

#[test]
fn day_and_night_reach_a_phone_that_subscribed() {
    let night = |night| Batch {
        driving: None,
        night: Some(night),
    };
    let mut driven = Driven::under_way();
    // 订阅之前的变化只记住。
    driven.feedback(Feedback::Appearance(Appearance::Night));
    assert!(driven.hear().is_empty());
    assert_eq!(subscribe(&mut driven, sensing::NIGHT), [night(true)]);
    driven.feedback(Feedback::Appearance(Appearance::Night));
    assert!(driven.hear().is_empty(), "没有变化时不重复发送");
    driven.feedback(Feedback::Appearance(Appearance::Day));
    assert_eq!(batches(&mut driven), [night(false)]);
    driven.feedback(Feedback::Appearance(Appearance::Night));
    assert_eq!(batches(&mut driven), [night(true)]);

    // 只订阅了行驶状态的手机得不到昼夜。
    let mut driven = Driven::under_way();
    subscribe(&mut driven, sensing::DRIVING);
    driven.feedback(Feedback::Appearance(Appearance::Night));
    assert!(driven.hear().is_empty());
    assert_eq!(subscribe(&mut driven, sensing::NIGHT), [night(true)]);

    // 此处不提供的传感器：答复成功，没有取值。其他消息不予理会；不合格式的请求违反协议。
    assert!(subscribe(&mut driven, 1).is_empty());
    driven.say(channel::SENSORS, 0x80F0, &[]);
    assert!(driven.hear().is_empty() && driven.reported().is_empty());
    driven.say(channel::SENSORS, sensor::WANTED, &[0x10, 0x01]);
    assert!(ended(&mut driven));

    // 没有连接时的昼夜同样记住。
    let mut driven = Driven::new();
    driven.feedback(Feedback::Appearance(Appearance::Night));
    driven.greet();
    driven.ask();
    driven.start(plan());
    driven.open(channel::SENSORS);
    driven.hear();
    assert_eq!(subscribe(&mut driven, sensing::NIGHT), [night(true)]);
}

#[test]
fn a_channel_that_the_plan_left_out_cannot_be_used() {
    type Change = fn(&mut box_model::capability::Plan);
    let cases: [(Change, u8); 5] = [
        (|plan| plan.audio.guidance = None, channel::GUIDANCE),
        (|plan| plan.audio.media = None, channel::MEDIA),
        (|plan| plan.microphone.clear(), channel::MICROPHONE),
        (|plan| plan.inputs = InputKinds::default(), channel::INPUT),
        (|plan| plan.video = None, channel::VIDEO),
    ];
    for (change, channel) in cases {
        for open in [true, false] {
            let mut driven = Driven::new();
            driven.greet();
            driven.ask();
            let mut plan = plan();
            change(&mut plan);
            driven.start(plan);
            driven.reported();
            driven.requested();
            if open {
                driven.say_shared(
                    channel,
                    control::OPEN,
                    &Open {
                        priority: 0,
                        channel,
                    }
                    .write(),
                );
            } else {
                driven.say(channel, media::SETUP, &Choice(codec::PCM).write());
            }
            assert!(ended(&mut driven), "{channel} {open}");
        }
    }
    // 传感器的通道始终可用；没有的通道号同样不可用。
    let mut driven = Driven::under_way();
    driven.say_shared(
        9,
        control::OPEN,
        &Open {
            priority: 0,
            channel: 9,
        }
        .write(),
    );
    assert!(ended(&mut driven));
}
