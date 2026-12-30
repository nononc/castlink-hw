//! 内部条件的核对：投屏经过的各个状态满足这些条件，条件被破坏时能够发现。

use alloc::vec::Vec;

use box_model::audio::PerLane;
use box_model::capability::VideoPlan;
use box_model::input::{InputKinds, Ratio};
use box_model::video::Codec;

use super::*;
use crate::message::Encoder;

fn sink() -> Sink {
    Sink::new(Settings::new([0; 32]))
}

fn broken(change: impl FnOnce(&mut Sink)) -> Result<(), String> {
    let mut sink = sink();
    change(&mut sink);
    sink.check()
}

fn screen(width: u32, height: u32) -> Option<Encoder> {
    Some(Encoder {
        width,
        height,
        frame_rate: 0,
    })
}

/// 车机已报告显示区域的大小，能力已向上层报告。
fn offered(sink: &mut Sink) {
    sink.live.car.screen = screen(1280, 720);
    sink.live.offered = sink.live.car.basis();
}

/// 能力已报告，计划已下达。
fn planned(sink: &mut Sink) {
    offered(sink);
    sink.live.plan = Some(Plan {
        video: None,
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds::default(),
    });
}

const VIEW: Size = Size {
    width: 1280,
    height: 720,
};

const FINGER: Point = Point {
    x: Ratio(7),
    y: Ratio(9),
};

#[test]
fn the_states_a_projection_passes_through_satisfy_the_check() {
    let waiting = sink();
    let mut matched = sink();
    matched.live.matched = true;
    matched.live.beat = Some(Instant::ORIGIN + BEAT);
    let mut sized = sink();
    sized.live.car.screen = screen(1280, 720);
    sized.live.offer_by = Some(Instant::ORIGIN + FEATURES_WITHIN);
    let mut known = sink();
    offered(&mut known);
    let mut showing = sink();
    planned(&mut showing);
    showing.live.view = Some(VIEW);
    showing.live.held[3] = Some(FINGER);
    showing.live.conns[place(Channel::Command)] = Some(Conn::new(ConnId(1), Channel::Command));
    showing.live.recording = true;

    for sound in [waiting, matched, sized, known, showing] {
        assert_eq!(sound.check(), Ok(()));
    }
}

#[test]
fn a_capability_that_differs_from_what_is_known_of_the_car_does_not_pass() {
    assert_eq!(
        broken(|sink| {
            offered(sink);
            sink.live.car.screen = screen(800, 480);
        }),
        Err(String::from("向上层报告的能力与对车机的了解不符"))
    );
    // 车机报告了显示区域的大小，而既没有随之报告能力，也没有记下至迟报告的时刻。
    assert_eq!(
        broken(|sink| sink.live.car.screen = screen(1280, 720)),
        Err(String::from(
            "显示区域的大小已知，却既未报告能力，也未在等待功能表"
        ))
    );
}

#[test]
fn a_time_to_offer_that_nothing_accounts_for_does_not_pass() {
    let by = Some(Instant::ORIGIN + FEATURES_WITHIN);
    assert_eq!(
        broken(|sink| {
            offered(sink);
            sink.live.offer_by = by;
        }),
        Err(String::from("已向上层报告能力，却仍在等待车机的功能表"))
    );
    assert_eq!(
        broken(|sink| sink.live.offer_by = by),
        Err(String::from("显示区域的大小未知，却在等待报告能力的时刻"))
    );
}

#[test]
fn a_plan_a_view_or_fingers_without_what_they_rest_on_do_not_pass() {
    assert_eq!(
        broken(|sink| {
            planned(sink);
            sink.live.car.screen = None;
            sink.live.offered = None;
        }),
        Err(String::from("没有向上层报告过能力，却记录有计划"))
    );
    assert_eq!(
        broken(|sink| {
            offered(sink);
            sink.live.view = Some(VIEW);
        }),
        Err(String::from("没有计划，却已把画面的大小告知车机"))
    );
    assert_eq!(
        broken(|sink| {
            planned(sink);
            sink.live.held[0] = Some(FINGER);
        }),
        Err(String::from(
            "画面的大小尚未告知车机，却记录有处于按下状态的手指"
        ))
    );
}

#[test]
fn a_recording_without_the_command_channel_does_not_pass() {
    assert_eq!(
        broken(|sink| sink.live.recording = true),
        Err(String::from("没有命令通道，却记录有已要求车机开始的录音"))
    );
    // 其他通道的连接不能代替命令通道。
    assert_eq!(
        broken(|sink| {
            sink.live.conns[place(Channel::Voice)] = Some(Conn::new(ConnId(5), Channel::Voice));
            sink.live.recording = true;
        }),
        Err(String::from("没有命令通道，却记录有已要求车机开始的录音"))
    );
}

#[test]
fn a_heartbeat_that_does_not_go_with_the_match_of_versions_does_not_pass() {
    let mismatch = Err(String::from("发出心跳的时刻与协议的版本是否相符不一致"));
    assert_eq!(broken(|sink| sink.live.matched = true), mismatch);
    assert_eq!(
        broken(|sink| sink.live.beat = Some(Instant::ORIGIN + BEAT)),
        mismatch
    );
}

#[test]
fn what_the_picture_and_the_sound_find_wrong_does_not_pass() {
    assert_eq!(
        broken(|sink| sink.settings.backlog = Duration::ZERO),
        Ok(()),
        "没有缓存的帧时，上限为零同样成立"
    );
    // 尚无计划时按向车机声明的帧率上限换算：每秒 30 帧、250 毫秒为 8 帧。
    assert_eq!(
        broken(|sink| sink.live.picture = picture::tests::holding(8)),
        Ok(())
    );
    assert_eq!(
        broken(|sink| sink.live.picture = picture::tests::holding(9)),
        Err(String::from("缓存的帧超过了上限"))
    );
    // 计划中有画面时按它的帧率换算：每秒 60 帧为 15 帧。
    let at_sixty = |frames: usize| {
        broken(|sink| {
            planned(sink);
            let video = VideoPlan {
                codec: Codec::H264,
                size: VIEW,
                frame_rate: 60,
            };
            sink.live.plan.as_mut().expect("计划已下达").video = Some(video);
            sink.live.picture = picture::tests::holding(frames);
        })
    };
    assert_eq!(at_sixty(15), Ok(()));
    assert_eq!(at_sixty(16), Err(String::from("缓存的帧超过了上限")));
    assert!(broken(|sink| sink.live.tracks[2] = sound::tests::overfull(50)).is_err());
    // 三条声音通道逐一核对。
    assert!(broken(|sink| sink.live.tracks[0] = sound::tests::overfull(50)).is_err());
}
