//! 直接驱动 CarLife 扮演手机的会话状态机：三条声音通道上的声音，以及车机的麦克风。

mod support;

use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_types::Instant;
use bytes::Bytes;
use proto_carlife::message::{car, phone, Feature, Module, Pcm, Sound};
use proto_carlife::sink::Settings;
use proto_carlife::wire::Channel;
use support::{content, notices, only_offer, plan, sealed, settings, Driven, Said, MUSIC, SPEECH};

fn start(lane: Lane, format: Format) -> SinkRequest {
    content(Content::AudioStart { lane, format })
}

fn sound(lane: Lane, data: &[u8]) -> SinkRequest {
    content(Content::Audio(AudioFrame {
        lane,
        data: Bytes::copy_from_slice(data),
        received: Instant::ORIGIN,
    }))
}

fn stop(lane: Lane) -> SinkRequest {
    content(Content::AudioStop { lane })
}

fn declared(format: Format) -> Vec<u8> {
    let pcm = Pcm {
        sample_rate: format.sample_rate,
        channels: u32::from(format.channels),
        bits: 16,
    };
    pcm.encode().to_vec()
}

/// 命令通道上告知车机的模块状态。
fn module(module: u32, status: u32) -> Said {
    let list = Module::encode_list(&[Module { module, status }]);
    (phone::MODULES, list.to_vec())
}

fn ids(channel: Channel) -> Sound {
    Sound::on(channel).expect("该通道承载声音")
}

fn playing() -> Driven {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven
}

fn open(format: Format) -> SinkRequest {
    content(Content::MicrophoneOpen { format })
}

fn close() -> SinkRequest {
    content(Content::MicrophoneClose)
}

#[test]
fn media_starts_with_its_format_goes_as_pcm_and_stops_with_an_empty_message() {
    let mut driven = playing();
    let media = ids(Channel::Media);

    assert!(driven.command(start(Lane::Media, MUSIC)).is_empty());
    assert!(driven.command(sound(Lane::Media, &[1, 2, 3, 4])).is_empty());
    assert!(driven.command(stop(Lane::Media)).is_empty());
    assert_eq!(
        driven.said(Channel::Media),
        [
            (media.start, declared(MUSIC)),
            (media.data, vec![1, 2, 3, 4]),
            (media.stop, vec![]),
        ]
    );
    assert_eq!(
        (media.start, media.data, media.stop),
        (0x0003_0001, 0x0003_0006, 0x0003_0002)
    );
    let format = Pcm {
        sample_rate: 48_000,
        channels: 2,
        bits: 16,
    };
    assert_eq!(Pcm::parse(&declared(MUSIC)), Ok(format));

    // 开始与停止时另在命令通道上告知车机音乐模块的状态。
    assert_eq!(
        driven.said(Channel::Command),
        [module(Module::MUSIC, 1), module(Module::MUSIC, 0)]
    );
    assert!(driven.said_nothing(), "其他通道上没有声音");
}

#[test]
fn guidance_has_a_channel_of_its_own_and_no_module() {
    let mut driven = playing();
    let guidance = ids(Channel::Guidance);
    driven.command(start(Lane::Guidance, SPEECH));
    driven.command(sound(Lane::Guidance, &[5, 6]));
    driven.command(stop(Lane::Guidance));
    assert_eq!(
        driven.said(Channel::Guidance),
        [
            (guidance.start, declared(SPEECH)),
            (guidance.data, vec![5, 6]),
            (guidance.stop, vec![]),
        ]
    );
    assert_eq!(
        (guidance.start, guidance.data, guidance.stop),
        (0x0004_0001, 0x0004_0003, 0x0004_0002)
    );
    assert!(driven.said_nothing(), "播报没有相应的模块");
}

#[test]
fn the_assistant_and_a_call_share_the_voice_channel_and_the_later_one_takes_over() {
    let mut driven = playing();
    let voice = ids(Channel::Voice);
    let narrow = Format {
        sample_rate: 8_000,
        channels: 1,
    };

    driven.command(start(Lane::Voice, SPEECH));
    driven.command(sound(Lane::Voice, &[1, 1]));
    // 通话开始：语音助手的一路先停止，再声明通话的格式。
    driven.command(start(Lane::Call, narrow));
    driven.command(sound(Lane::Voice, &[2, 2]));
    driven.command(sound(Lane::Call, &[3, 3]));
    driven.command(stop(Lane::Voice));
    driven.command(sound(Lane::Call, &[4, 4]));
    driven.command(stop(Lane::Call));
    assert_eq!(
        driven.said(Channel::Voice),
        [
            (voice.start, declared(SPEECH)),
            (voice.data, vec![1, 1]),
            (voice.stop, vec![]),
            (voice.start, declared(narrow)),
            (voice.data, vec![3, 3]),
            (voice.data, vec![4, 4]),
            (voice.stop, vec![]),
        ],
        "被取代的一路此后的声音与停止均不发送，也不影响取代它的一路"
    );
    assert_eq!(
        (voice.start, voice.data, voice.stop),
        (0x0005_0002, 0x0005_0003, 0x0005_0004)
    );
    // 语音模块的状态只在通道由空闲转为播放、由播放转为空闲时告知。
    assert_eq!(
        driven.said(Channel::Command),
        [module(Module::VOICE, 1), module(Module::VOICE, 0)]
    );

    // 同一路再次开始（例如改用另一种格式）：先停止，再声明。
    driven.command(start(Lane::Call, narrow));
    driven.command(start(Lane::Call, SPEECH));
    assert_eq!(
        driven.said(Channel::Voice),
        [
            (voice.start, declared(narrow)),
            (voice.stop, vec![]),
            (voice.start, declared(SPEECH)),
        ]
    );
    assert_eq!(driven.said(Channel::Command), [module(Module::VOICE, 1)]);
}

#[test]
fn sound_for_a_lane_that_is_not_playing_is_not_sent() {
    let mut driven = playing();
    // 没有开始过的一路。
    assert!(driven.command(sound(Lane::Media, &[1, 2])).is_empty());
    assert!(driven.command(stop(Lane::Media)).is_empty());
    assert!(driven.said_nothing());

    // 已经停止的一路。
    driven.command(start(Lane::Media, MUSIC));
    driven.command(stop(Lane::Media));
    driven.command(sound(Lane::Media, &[3, 4]));
    driven.command(stop(Lane::Media));
    assert_eq!(driven.said(Channel::Media).len(), 2);
    assert_eq!(driven.said(Channel::Command).len(), 2);

    // 长度为零的一段没有可发送的内容。
    driven.command(start(Lane::Guidance, SPEECH));
    driven.command(sound(Lane::Guidance, &[]));
    assert_eq!(driven.said(Channel::Guidance).len(), 1);
}

#[test]
fn a_long_stretch_of_sound_goes_as_several_packets() {
    let mut driven = playing();
    let media = ids(Channel::Media);
    driven.command(start(Lane::Media, MUSIC));
    driven.said(Channel::Media);

    // 一包至多 64 KiB：车机拒绝不小于 100 KiB 的一包。
    let long: Vec<u8> = (0..2 * 65_536 + 10)
        .map(|index| (index % 251) as u8)
        .collect();
    driven.command(sound(Lane::Media, &long));
    let said = driven.said(Channel::Media);
    let lengths: Vec<usize> = said.iter().map(|(_, body)| body.len()).collect();
    assert_eq!(lengths, [65_536, 65_536, 10]);
    assert!(said.iter().all(|(id, _)| *id == media.data));
    let joined: Vec<u8> = said.into_iter().flat_map(|(_, body)| body).collect();
    assert_eq!(joined, long);

    // 恰为上限的一段是一包。
    driven.command(sound(Lane::Media, &long[..65_536]));
    assert_eq!(driven.said(Channel::Media).len(), 1);
}

#[test]
fn sounds_that_cannot_be_sent_in_time_are_dropped_oldest_first_and_starts_and_stops_kept() {
    // 器材的设定：一条声音通道上至多排队四包声音。
    let mut driven = playing();
    let media = ids(Channel::Media);
    driven.command(start(Lane::Media, MUSIC));
    for index in 0..6 {
        driven.command(sound(Lane::Media, &[index; 2]));
    }
    // 停止的消息不是声音：它不使排队的声音被丢弃。
    driven.command(stop(Lane::Media));
    assert_eq!(
        driven.said(Channel::Media),
        [
            (media.start, declared(MUSIC)),
            (media.data, vec![2; 2]),
            (media.data, vec![3; 2]),
            (media.data, vec![4; 2]),
            (media.data, vec![5; 2]),
            (media.stop, vec![]),
        ],
        "丢弃的是最早的声音，开始与停止的消息不丢弃"
    );

    // 开始的消息同样如此。
    driven.command(start(Lane::Media, MUSIC));
    for index in 0..4 {
        driven.command(sound(Lane::Media, &[index; 2]));
    }
    driven.command(stop(Lane::Media));
    driven.command(start(Lane::Media, MUSIC));
    assert_eq!(driven.said(Channel::Media).len(), 1 + 4 + 1 + 1);

    // 各条通道各自计数。
    driven.command(start(Lane::Guidance, SPEECH));
    for index in 0..4 {
        driven.command(sound(Lane::Guidance, &[index]));
        driven.command(sound(Lane::Media, &[index]));
    }
    assert_eq!(driven.said(Channel::Guidance).len(), 5);
    assert_eq!(driven.said(Channel::Media).len(), 4);
}

#[test]
fn with_no_room_for_sound_only_the_starts_and_stops_go_out() {
    let mut driven = Driven::with(Settings {
        sound_backlog: 0,
        ..settings()
    });
    driven.projecting(1280, 720);
    let media = ids(Channel::Media);
    driven.command(start(Lane::Media, MUSIC));
    driven.command(sound(Lane::Media, &[1, 2]));
    driven.command(stop(Lane::Media));
    assert_eq!(
        driven.said(Channel::Media),
        [(media.start, declared(MUSIC)), (media.stop, vec![])]
    );
}

#[test]
fn one_message_waits_on_the_connection_and_the_rest_in_the_queue() {
    let mut driven = playing();
    let media = ids(Channel::Media);
    driven.command(start(Lane::Media, MUSIC));
    // 下层只取走开始的消息的前几个字节：该消息留在连接上，其后的声音在队列中受上限约束。
    assert_eq!(driven.take(Channel::Media, 5), 5);
    for index in 0..3 {
        driven.command(sound(Lane::Media, &[index; 2]));
    }
    // 下层又取走一个字节：连接上的消息尚未取尽，队列中的声音不提前交给连接。
    assert_eq!(driven.take(Channel::Media, 1), 1);
    for index in 3..7 {
        driven.command(sound(Lane::Media, &[index; 2]));
    }
    assert_eq!(
        driven.said(Channel::Media),
        [
            (media.start, declared(MUSIC)),
            (media.data, vec![3; 2]),
            (media.data, vec![4; 2]),
            (media.data, vec![5; 2]),
            (media.data, vec![6; 2]),
        ]
    );
}

#[test]
fn the_microphone_of_the_car_is_switched_by_two_messages_and_its_voice_is_handed_up() {
    let mut driven = playing();
    assert!(driven.command(open(SPEECH)).is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::MICROPHONE_START, vec![])]
    );
    driven.command(open(SPEECH));
    assert!(
        driven.said(Channel::Command).is_empty(),
        "已在录音时不重复要求"
    );

    // 车机录到的声音在语音通道上到达：交付时带有到达的时刻。
    driven.advance(Duration::from_millis(30));
    let outputs = driven.say(Channel::Voice, car::MICROPHONE, &[9, 8, 7, 6]);
    let voice = MicrophoneAudio {
        data: Bytes::from_static(&[9, 8, 7, 6]),
        received: driven.now,
    };
    assert_eq!(
        notices(&outputs),
        [SinkNotice::Feedback(Feedback::Microphone(voice))]
    );
    // 空的一包、语音通道上的其他消息不交付。
    assert!(driven.say(Channel::Voice, car::MICROPHONE, &[]).is_empty());
    assert!(driven.say(Channel::Voice, 0x0005_8002, &[1, 2]).is_empty());

    assert!(driven.command(close()).is_empty());
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::MICROPHONE_END, vec![])]
    );
    driven.command(close());
    assert!(
        driven.said(Channel::Command).is_empty(),
        "没有在录音时不要求停止"
    );
    // 停止之后到达的声音不交付。
    assert!(driven
        .say(Channel::Voice, car::MICROPHONE, &[1, 2])
        .is_empty());
}

#[test]
fn a_microphone_the_car_cannot_give_is_not_asked_for() {
    // 车机的麦克风只提供 16 kHz 单声道。
    let mut driven = playing();
    let others = [
        Format {
            sample_rate: 48_000,
            channels: 1,
        },
        Format {
            sample_rate: 16_000,
            channels: 2,
        },
        MUSIC,
    ];
    for format in others {
        assert!(driven.command(open(format)).is_empty());
        assert!(driven.said(Channel::Command).is_empty(), "{format:?}");
    }
    assert!(driven
        .say(Channel::Voice, car::MICROPHONE, &[1, 2])
        .is_empty());

    // 车机声明使用手机的麦克风。
    let mut driven = Driven::new();
    driven.greet();
    driven.list(&[(Feature::MICROPHONE, 1)]);
    let offer = only_offer(&driven.screen(1280, 720));
    assert!(offer.microphone.is_empty());
    driven.command(SinkRequest::Start(plan(1280, 720)));
    driven.said(Channel::Command);
    driven.command(open(SPEECH));
    assert!(driven.said(Channel::Command).is_empty());

    // 没有车机接入时无从要求。
    let mut driven = Driven::new();
    assert!(driven.command(open(SPEECH)).is_empty());
    assert!(driven.command(close()).is_empty());
}

#[test]
fn a_new_plan_stops_the_lanes_it_changes_and_the_microphone_it_drops() {
    let mut driven = playing();
    driven.command(start(Lane::Media, MUSIC));
    driven.command(start(Lane::Guidance, SPEECH));
    driven.command(open(SPEECH));
    driven.said(Channel::Media);
    driven.said(Channel::Guidance);
    driven.said(Channel::Command);

    // 新的计划：媒体改用另一种格式，不再有麦克风；播报不变。
    let mut changed = plan(1280, 720);
    changed.audio.media = Some(Format {
        sample_rate: 44_100,
        channels: 2,
    });
    changed.microphone = Vec::new();
    assert!(driven.command(SinkRequest::Start(changed)).is_empty());

    assert_eq!(
        driven.said(Channel::Media),
        [(ids(Channel::Media).stop, vec![])]
    );
    assert!(
        driven.said(Channel::Guidance).is_empty(),
        "没有变化的一路不受影响"
    );
    assert_eq!(
        driven.said(Channel::Command),
        [module(Module::MUSIC, 0), (phone::MICROPHONE_END, vec![])]
    );
    // 画面没有变化：不再告知车机。
    driven.command(sound(Lane::Guidance, &[1, 2]));
    assert_eq!(driven.said(Channel::Guidance).len(), 1);
}

#[test]
fn a_new_plan_that_keeps_the_microphone_leaves_the_recording_alone() {
    let mut driven = playing();
    driven.command(open(SPEECH));
    driven.said(Channel::Command);
    let mut changed = plan(1280, 720);
    changed.audio.guidance = None;
    assert!(driven.command(SinkRequest::Start(changed)).is_empty());
    assert!(driven.said(Channel::Command).is_empty());
    let outputs = driven.say(Channel::Voice, car::MICROPHONE, &[1, 2]);
    assert_eq!(notices(&outputs).len(), 1, "录音仍在进行");
}

#[test]
fn sound_and_the_voice_from_the_car_are_sealed_once_the_content_is_encrypted() {
    let mut driven = sealed();
    driven.projecting_after_greeting(1280, 720);
    let media = ids(Channel::Media);
    driven.command(start(Lane::Media, MUSIC));
    driven.command(sound(Lane::Media, &[1, 2, 3, 4]));
    driven.command(stop(Lane::Media));

    // 器材以车机一侧的密钥还原：开始与数据经过加密，停止没有正文。
    assert_eq!(
        driven.said(Channel::Media),
        [
            (media.start, declared(MUSIC)),
            (media.data, vec![1, 2, 3, 4]),
            (media.stop, vec![]),
        ]
    );
    // 包头中的是密文的长度：整块的倍数。
    driven.command(start(Lane::Media, MUSIC));
    let bytes = driven.pull(Channel::Media, usize::MAX);
    let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    assert_eq!((length, bytes.len()), (16, 12 + 16));

    driven.command(open(SPEECH));
    let outputs = driven.say(Channel::Voice, car::MICROPHONE, &[9, 8, 7, 6]);
    let noticed = notices(&outputs);
    let [SinkNotice::Feedback(Feedback::Microphone(voice))] = noticed.as_slice() else {
        panic!("麦克风的声音应当交付：{outputs:?}");
    };
    assert_eq!(&voice.data[..], [9, 8, 7, 6]);
}

#[test]
fn a_duck_has_no_message_of_its_own() {
    let mut driven = playing();
    let duck = box_model::audio::Duck {
        percent: 30,
        ramp: Duration::from_millis(200),
    };
    assert!(driven.command(content(Content::Duck(duck))).is_empty());
    assert!(driven.said_nothing());
}

const REFUSED: SinkNotice = SinkNotice::Feedback(Feedback::AudioOutput {
    lane: Lane::Media,
    available: false,
});
const ALLOWED: SinkNotice = SinkNotice::Feedback(Feedback::AudioOutput {
    lane: Lane::Media,
    available: true,
});

/// 车机告知音乐模块的状态。
fn music(driven: &mut Driven, status: u32) -> Vec<SinkNotice> {
    let module = Module {
        module: Module::MUSIC,
        status,
    };
    notices(&driven.say(Channel::Command, car::MODULE, &module.encode()))
}

#[test]
fn the_car_losing_and_regaining_the_audio_focus_is_told_once_each_time() {
    let mut driven = playing();
    assert_eq!(music(&mut driven, Module::IDLE), [REFUSED]);
    assert!(
        music(&mut driven, Module::IDLE).is_empty(),
        "重复的要求不再报告"
    );
    assert_eq!(music(&mut driven, Module::RUNNING), [ALLOWED]);
    assert!(music(&mut driven, Module::RUNNING).is_empty());

    // 音乐模块的其他状态、其他模块的状态均与媒体的声音能否播放无关。
    assert!(music(&mut driven, 2).is_empty());
    let others = [
        Module::PHONE,
        Module::NAVIGATION,
        Module::VOICE,
        Module::CONNECTION,
    ];
    for module in others {
        let body = Module { module, status: 0 }.encode();
        assert!(driven.say(Channel::Command, car::MODULE, &body).is_empty());
    }
    assert!(driven.said_nothing());
}

#[test]
fn a_car_without_the_audio_focus_is_told_again_with_each_plan_that_has_media() {
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    // 计划下达之前的报告由会话丢弃：随计划再报告一次。
    assert_eq!(music(&mut driven, Module::IDLE), [REFUSED]);
    let outputs = driven.command(SinkRequest::Start(plan(1280, 720)));
    assert_eq!(notices(&outputs), [REFUSED]);

    let mut without_media = plan(1280, 720);
    without_media.audio.media = None;
    assert!(driven.command(SinkRequest::Start(without_media)).is_empty());

    assert_eq!(music(&mut driven, Module::RUNNING), [ALLOWED]);
    assert!(driven
        .command(SinkRequest::Start(plan(1280, 720)))
        .is_empty());
}

#[test]
fn the_next_car_starts_with_the_audio_focus() {
    let mut driven = playing();
    assert_eq!(music(&mut driven, Module::IDLE), [REFUSED]);
    driven.close(Channel::Media);

    driven.offered(1280, 720);
    assert!(driven
        .command(SinkRequest::Start(plan(1280, 720)))
        .is_empty());
    assert_eq!(music(&mut driven, Module::IDLE), [REFUSED]);
}
