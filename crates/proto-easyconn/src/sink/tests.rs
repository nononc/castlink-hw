//! 内部条件的核对：投屏经过的各个状态满足这些条件，条件被破坏时能够发现。

use super::*;
use crate::capture::Config;

fn sink() -> Sink {
    Sink::new(Settings::default())
}

fn conn(id: u32) -> Conn {
    conn_from(id, 1)
}

/// 来自地址 `192.0.2.<host>` 的一条连接。
fn conn_from(id: u32, host: u8) -> Conn {
    let from = core::net::Ipv4Addr::new(192, 0, 2, host);
    Conn::new(ConnId(id), from.into(), Kind::Control)
}

fn frame() -> VideoFrame {
    VideoFrame {
        data: Bytes::from_static(b"frame"),
        keyframe: true,
        received: Instant::ORIGIN,
    }
}

fn kept() -> Waiting {
    Waiting::with(frame(), &Bytes::new())
}

fn broken(change: impl FnOnce(&mut Sink)) -> Result<(), String> {
    let mut sink = sink();
    change(&mut sink);
    sink.check()
}

#[test]
fn the_states_a_projection_passes_through_satisfy_the_check() {
    let waiting = sink();
    let mut showing = sink();
    showing.live.car.configure(Config::h264(1280, 720));
    showing.live.offered = showing.live.car.basis(showing.settings.max_frame_rate);
    showing.live.video = Some(conn(4));
    showing.live.backlog.push_back(kept());
    showing.live.wanted = 2;
    showing.live.hold = Some(Instant::ORIGIN + PULL_HOLD);
    let mut away = sink();
    away.live.picture = Picture::Away;
    away.live.hidden = true;

    for sound in [waiting, showing, away] {
        assert_eq!(sound.check(), Ok(()));
    }
}

#[test]
fn more_silent_connections_or_more_frames_than_allowed_do_not_pass() {
    assert_eq!(
        broken(|sink| sink.fresh = (0..=FRESH).map(|id| conn(id as u32)).collect()),
        Err(String::from("业务端口上保留的新连接超过了上限"))
    );
    assert_eq!(
        broken(|sink| {
            for _ in 0..=sink.most_frames() {
                sink.live.backlog.push_back(kept());
            }
        }),
        Err(String::from("缓存的帧超过了上限"))
    );
    let large = || {
        let data = Bytes::from(alloc::vec![0; MOST_WAITING / 2 + 1]);
        Waiting::with(VideoFrame { data, ..frame() }, &Bytes::new())
    };
    assert_eq!(
        broken(|sink| sink.live.backlog.extend([large(), large()])),
        Err(String::from("缓存的帧的字节数超过了上限"))
    );
    assert_eq!(broken(|sink| sink.live.backlog.push_back(large())), Ok(()));
}

#[test]
fn frames_kept_while_only_a_keyframe_will_do_or_while_nothing_shows_do_not_pass() {
    assert_eq!(
        broken(|sink| {
            sink.live.awaiting_keyframe = true;
            sink.live.backlog.push_back(kept());
        }),
        Err(String::from("等待关键帧期间仍缓存有帧"))
    );
    assert_eq!(
        broken(|sink| {
            sink.live.picture = Picture::Away;
            sink.live.backlog.push_back(kept());
        }),
        Err(String::from("画面不在显示，却缓存有帧"))
    );
}

#[test]
fn a_capability_that_differs_from_what_is_known_of_the_car_does_not_pass() {
    let mismatch = Err(String::from("向上层报告的能力与对车机的了解不符"));
    assert_eq!(
        broken(|broken| {
            let mut other = Car::default();
            other.configure(Config::h264(800, 480));
            broken.live.offered = other.basis(30);
        }),
        mismatch
    );
    // 车机给出了视频配置而没有随之报告。
    assert_eq!(
        broken(|sink| sink.live.car.configure(Config::h264(1280, 720))),
        mismatch
    );
}

#[test]
fn fingers_held_without_a_view_do_not_pass() {
    assert_eq!(
        broken(|sink| {
            sink.live.held[0] = Some(Point {
                x: Ratio::of(0, 2),
                y: Ratio::of(0, 2),
            });
        }),
        Err(String::from("没有视图，却记录有处于按下状态的手指"))
    );
}

#[test]
fn frames_owed_without_a_video_connection_or_a_picture_shown_but_reported_hidden_do_not_pass() {
    assert_eq!(
        broken(|sink| sink.live.wanted = 1),
        Err(String::from("没有视频连接，却记录有车机请求过的帧"))
    );
    assert_eq!(
        broken(|sink| sink.live.hidden = true),
        Err(String::from("画面在显示，向上层报告的却是不显示"))
    );
}

#[test]
fn a_time_for_an_empty_answer_that_no_unanswered_request_accounts_for_does_not_pass() {
    let mismatch = Err(String::from("应答空帧的时刻与车机有无尚未应答的请求不符"));
    // 有请求尚未应答，却没有应答空帧的时刻：车机将一直得不到应答。
    assert_eq!(
        broken(|sink| {
            sink.live.video = Some(conn(4));
            sink.live.wanted = 1;
        }),
        mismatch
    );
    // 没有尚未应答的请求，却记有应答空帧的时刻。
    assert_eq!(
        broken(|sink| sink.live.hold = Some(Instant::ORIGIN + PULL_HOLD)),
        mismatch
    );
}

#[test]
fn a_request_to_stop_without_the_request_channel_it_came_on_does_not_pass() {
    assert_eq!(
        broken(|sink| sink.live.leaving_by = Some(Instant::ORIGIN + LEAVE_WITHIN)),
        Err(String::from("没有车机的请求通道，却记录有它停止投屏的要求"))
    );
}

#[test]
fn a_recording_asked_for_without_a_downlink_does_not_pass() {
    assert_eq!(
        broken(|sink| sink.live.recording = Some(crate::audio::formats()[0])),
        Err(String::from("没有下行通道，却记录有已请求车机开始的录音"))
    );
}

#[test]
fn connections_of_one_projection_from_more_than_one_address_do_not_pass() {
    let scattered = Err(String::from("本次投屏的各条连接来自不止一个地址"));
    assert_eq!(
        broken(|sink| {
            sink.live.c2p = Some(conn(1));
            sink.live.p2c = Some(conn_from(2, 2));
        }),
        scattered
    );
    assert_eq!(
        broken(|sink| {
            sink.live.c2p = Some(conn(1));
            sink.live.p2c = Some(conn(2));
            sink.live.control = Some(conn(3));
            sink.live.video = Some(conn_from(4, 2));
        }),
        scattered
    );
    // 尚无请求通道时，控制端口与视频端口上的连接可以来自不同的地址。
    assert_eq!(
        broken(|sink| {
            sink.live.control = Some(conn(3));
            sink.live.video = Some(conn_from(4, 2));
        }),
        Ok(())
    );
}
