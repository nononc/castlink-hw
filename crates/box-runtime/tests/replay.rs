//! 回放内容源：码流的读取，以及按帧率循环送出各帧。

use std::time::Duration;

use box_conformance::model::audio::PerLane;
use box_conformance::model::capability::{
    MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered, VideoPlan,
};
use box_conformance::model::display::Appearance;
use box_conformance::model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_conformance::model::input::InputKinds;
use box_conformance::model::status::EndReason;
use box_conformance::model::video::{Codec, Size};
use box_runtime::replay::{Clip, Replay, Unusable};
use box_types::{Input, Instant, Machine, Strict};

const DELIMITER: &[u8] = &[0x09, 0xF0];
const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const EXTRA: &[u8] = &[0x06, 0x05, 0x01];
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

/// 三帧画面：关键帧一帧，其后两帧；其间夹有分隔符、补充信息与重复的参数集。
fn clip() -> Clip {
    let units = [
        DELIMITER, SPS, PPS, EXTRA, KEY, DELIMITER, SECOND, DELIMITER, SPS, PPS, THIRD,
    ];
    Clip::new(SIZE, RATE, &stream(&units)).expect("码流可用")
}

fn plan(codec: Codec, size: Size) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec,
            size,
            frame_rate: RATE,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds::default(),
    }
}

type Playing = Strict<Replay>;

/// 取尽动作。
fn drain(replay: &mut Playing, now: Instant) -> Vec<SourceNotice> {
    let mut seen = Vec::new();
    while let Some(output) = replay.poll_output(now) {
        match output {
            box_types::Output::Above(notice) => seen.push(notice),
            box_types::Output::Below(never) | box_types::Output::Job(never) => match never {},
        }
    }
    seen
}

fn ask(replay: &mut Playing, now: Instant, request: SourceRequest) -> Vec<SourceNotice> {
    replay.handle(now, Input::Above(request));
    drain(replay, now)
}

fn tick(replay: &mut Playing, now: Instant) -> Vec<SourceNotice> {
    replay.handle(now, Input::Tick);
    drain(replay, now)
}

/// 报告中的各帧画面：是否为关键帧、起始码之后的内容、收到的时刻。
fn frames(notices: &[SourceNotice]) -> Vec<(bool, &[u8], Instant)> {
    fn frame(notice: &SourceNotice) -> (bool, &[u8], Instant) {
        match notice {
            SourceNotice::Content(Content::Video(frame)) => {
                assert_eq!(&frame.data[..4], [0, 0, 0, 1]);
                (frame.keyframe, &frame.data[4..], frame.received)
            }
            other => panic!("只应当有画面：{other:?}"),
        }
    }
    notices.iter().map(frame).collect()
}

/// 已报告能力、已按计划在时刻 100 ms 开始的回放。
fn started() -> Playing {
    let mut replay = Strict::new(Replay::new(clip()));
    drain(&mut replay, at(0));
    ask(
        &mut replay,
        at(100),
        SourceRequest::Start(plan(Codec::H264, SIZE)),
    );
    replay
}

#[test]
fn a_stream_is_read_into_its_parameter_sets_and_one_frame_per_slice() {
    let clip = clip();

    assert_eq!((clip.size(), clip.frames()), (SIZE, 3));
}

#[test]
fn a_stream_that_cannot_be_replayed_is_refused_with_the_reason() {
    let read =
        |rate, units: &[&[u8]]| Clip::new(SIZE, rate, &stream(units)).map(|clip| clip.frames());

    assert_eq!(read(0, &[SPS, PPS, KEY]), Err(Unusable::NoFrameRate));
    assert_eq!(read(RATE, &[SPS, PPS]), Err(Unusable::NoPictures));
    assert_eq!(read(RATE, &[KEY, SPS, PPS]), Err(Unusable::NoParameterSets));
    assert_eq!(read(RATE, &[SPS, KEY]), Err(Unusable::NoParameterSets));
    assert_eq!(read(RATE, &[PPS, KEY]), Err(Unusable::NoParameterSets));
    assert_eq!(
        read(RATE, &[SPS, PPS, SECOND]),
        Err(Unusable::NoLeadingKeyframe)
    );
    assert_eq!(
        Clip::new(SIZE, RATE, b"\x12\x34").map(|clip| clip.frames()),
        Err(Unusable::Malformed)
    );
    assert_eq!(read(RATE, &[SPS, PPS, KEY]), Ok(1));
}

#[test]
fn it_offers_only_the_picture_of_the_stream() {
    let mut replay = Strict::new(Replay::new(clip()));

    assert_eq!(
        drain(&mut replay, at(0)),
        [SourceNotice::Offer(SourceOffer {
            video: Some(VideoOffered {
                codecs: vec![Codec::H264],
                sizes: Sizes::Listed(vec![SIZE]),
                max_frame_rate: RATE,
            }),
            audio: PerLane::default(),
            microphone: MicrophoneAccepted::default(),
            inputs: InputKinds::default(),
        })]
    );
    assert_eq!(replay.next_wake(), None);
}

#[test]
fn started_it_reports_the_parameter_sets_and_the_first_frame_at_once() {
    let mut replay = Strict::new(Replay::new(clip()));
    drain(&mut replay, at(0));

    let notices = ask(
        &mut replay,
        at(100),
        SourceRequest::Start(plan(Codec::H264, SIZE)),
    );

    let [SourceNotice::Content(Content::VideoConfig(config)), first] = notices.as_slice() else {
        panic!("应当依次报告参数集与第一帧：{notices:?}");
    };
    assert_eq!(config.codec, Codec::H264);
    assert_eq!(config.parameter_sets, stream(&[SPS, PPS]));
    assert_eq!(frames(std::slice::from_ref(first)), [(true, KEY, at(100))]);
    assert_eq!(replay.next_wake(), Some(at(120)));
}

#[test]
fn the_frames_follow_at_the_frame_rate_and_start_over_after_the_last() {
    let mut replay = started();

    assert_eq!(tick(&mut replay, at(119)), [], "时刻未到");
    let mut sent = Vec::new();
    for millis in [120, 140, 160, 180] {
        sent.extend(tick(&mut replay, at(millis)));
        assert_eq!(replay.next_wake(), Some(at(millis + 20)));
    }

    assert_eq!(
        frames(&sent),
        [
            (false, SECOND, at(120)),
            (false, THIRD, at(140)),
            (true, KEY, at(160)),
            (false, SECOND, at(180)),
        ]
    );
}

#[test]
fn a_frame_sent_late_delays_the_ones_after_it_instead_of_being_made_up_for() {
    let mut replay = started();

    // 第二帧应当在 120 ms 送出，实际在 500 ms 才被唤醒。
    let late = tick(&mut replay, at(500));

    assert_eq!(frames(&late), [(false, SECOND, at(500))]);
    assert_eq!(replay.next_wake(), Some(at(500)), "下一帧立即送出");
    assert_eq!(
        frames(&tick(&mut replay, at(500))),
        [(false, THIRD, at(500))]
    );
    assert_eq!(replay.next_wake(), Some(at(520)), "此后恢复原有的间隔");
}

#[test]
fn asked_for_a_keyframe_it_starts_over_at_once() {
    let mut replay = started();
    tick(&mut replay, at(120));
    let wanted = SourceRequest::Feedback(Feedback::KeyframeNeeded);

    let again = ask(&mut replay, at(125), wanted.clone());

    assert_eq!(frames(&again), [(true, KEY, at(125))]);
    assert_eq!(
        frames(&tick(&mut replay, at(145))),
        [(false, SECOND, at(145))]
    );

    // 没有在回放时不作处理。
    let mut idle = Strict::new(Replay::new(clip()));
    drain(&mut idle, at(0));
    assert_eq!(ask(&mut idle, at(1), wanted), []);
    assert_eq!(idle.next_wake(), None);
}

#[test]
fn stopped_it_sends_nothing_more_offers_again_and_can_be_started_again() {
    let mut replay = started();
    tick(&mut replay, at(120));

    let stopped = ask(
        &mut replay,
        at(130),
        SourceRequest::Stop(EndReason::Requested),
    );

    assert!(matches!(stopped.as_slice(), [SourceNotice::Offer(_)]));
    assert_eq!(replay.next_wake(), None);
    assert_eq!(tick(&mut replay, at(200)), []);

    let again = ask(
        &mut replay,
        at(300),
        SourceRequest::Start(plan(Codec::H264, SIZE)),
    );
    assert_eq!(frames(&again[1..]), [(true, KEY, at(300))], "从第一帧开始");
}

#[test]
fn a_plan_that_is_not_the_picture_of_the_stream_ends_as_a_failed_negotiation() {
    let other = Size {
        width: 1280,
        height: 720,
    };
    let without_picture = Plan {
        video: None,
        ..plan(Codec::H264, SIZE)
    };
    for unfit in [
        plan(Codec::H264, other),
        plan(Codec::H265, SIZE),
        without_picture,
    ] {
        let mut replay = started();

        let notices = ask(&mut replay, at(110), SourceRequest::Start(unfit));

        assert_eq!(notices, [SourceNotice::Ended(EndReason::NegotiationFailed)]);
        assert_eq!(replay.next_wake(), None, "不再回放");
    }
}

#[test]
fn other_feedback_changes_nothing() {
    let mut replay = started();
    let night = SourceRequest::Feedback(Feedback::Appearance(Appearance::Night));

    assert_eq!(ask(&mut replay, at(110), night), []);
    assert_eq!(replay.next_wake(), Some(at(120)));
}
