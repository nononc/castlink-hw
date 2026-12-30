//! 直接驱动 CarLife 扮演手机的会话状态机：画面的逐帧推送、缓存、关键帧的请求、暂停与恢复，以及心跳。

mod support;

use std::time::Duration;

use box_model::display::Presence;
use box_model::endpoint::{Feedback, SinkNotice, SinkRequest};
use box_model::status::{EndReason, Progress};
use proto_carlife::message::{car, phone, Encoder, Version};
use proto_carlife::sink::{Settings, BACKLOG, BEAT, MOST_WAITING};
use proto_carlife::video::MOST;
use proto_carlife::wire::Channel;
use support::{
    closed, config, delta, frame, key, notices, only_offer, plan, sealed, settings, Driven,
    OTHER_SETS, SETS,
};

const ASKED: SinkNotice = SinkNotice::Feedback(Feedback::KeyframeNeeded);
const FIRST: SinkNotice = SinkNotice::Progress(Progress::FirstPicture);
const HIDDEN: SinkNotice = SinkNotice::Feedback(Feedback::Presence(Presence::Hidden));
const SHOWN: SinkNotice = SinkNotice::Feedback(Feedback::Presence(Presence::Shown));
const MILLISECOND: Duration = Duration::from_millis(1);

/// 画面通道上待发送的各帧的正文。心跳不在其中。
fn pictures(driven: &mut Driven) -> Vec<Vec<u8>> {
    let said = driven.said(Channel::Video);
    let pictures = said.into_iter().filter(|(id, _)| *id == phone::PICTURE);
    pictures.map(|(_, body)| body).collect()
}

/// 画面通道上待发送的心跳的个数。
fn beats(driven: &mut Driven) -> usize {
    let said = driven.said(Channel::Video);
    assert!(said
        .iter()
        .all(|(id, body)| *id == phone::HEARTBEAT && body.is_empty()));
    said.len()
}

fn with_sets(sets: &[u8], picture: &[u8]) -> Vec<u8> {
    [sets, picture].concat()
}

/// 车机已要求开始，第一个关键帧已连同参数集交给车机。
fn shown() -> Driven {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    let outputs = driven.command(frame(true, &key(200)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
    driven
}

/// 计划已下达并告知车机，车机尚未要求开始；参数集已给出。
fn planned() -> Driven {
    let mut driven = Driven::new();
    driven.greet();
    driven.planned_after_greeting(1280, 720);
    driven.command(config(&SETS));
    driven
}

fn start(driven: &mut Driven) -> Vec<SinkNotice> {
    notices(&driven.say(Channel::Command, car::START, &[]))
}

#[test]
fn the_first_keyframe_goes_with_the_sets_and_the_first_picture_is_told_once() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    assert!(driven.command(config(&SETS)).is_empty());
    let outputs = driven.command(frame(true, &key(3000)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(3000))]);

    let outputs = driven.command(frame(false, &delta(700)));
    assert!(outputs.is_empty(), "此后的画面不再报告进展：{outputs:?}");
    assert_eq!(pictures(&mut driven), [delta(700)]);
    assert!(driven.stashed().is_empty());
}

#[test]
fn a_car_that_keeps_the_sets_gets_later_keyframes_from_their_slice_alone() {
    let mut driven = shown();
    // 内容源的关键帧自带定界符与参数集：发往车机的自不依赖此前各帧的片起。
    let later = [&[0, 0, 0, 1, 0x09, 0xF0][..], &SETS, &key(300)].concat();
    assert!(driven.command(frame(true, &later)).is_empty());
    assert_eq!(pictures(&mut driven), [key(300)]);

    // 同一份参数集再次给出时没有任何变化。
    assert!(driven.command(config(&SETS)).is_empty());
    driven.command(frame(true, &key(100)));
    driven.command(frame(false, &delta(50)));
    assert_eq!(pictures(&mut driven), [key(100), delta(50)]);
}

#[test]
fn a_car_of_the_later_kind_gets_the_sets_with_every_keyframe() {
    for major in [3, 4] {
        let mut driven = Driven::new();
        driven.greet_as(major);
        driven.projecting_after_greeting(1280, 720);
        driven.command(config(&SETS));
        driven.command(frame(true, &key(200)));
        driven.command(frame(false, &delta(50)));
        driven.command(frame(true, &key(300)));
        assert_eq!(
            pictures(&mut driven),
            [
                with_sets(&SETS, &key(200)),
                delta(50),
                with_sets(&SETS, &key(300))
            ],
            "主版本 {major}"
        );

        // 这样的车机可以在投屏期间改用另一份参数集。
        assert!(driven.command(config(&OTHER_SETS)).is_empty());
        driven.command(frame(true, &key(200)));
        assert_eq!(pictures(&mut driven), [with_sets(&OTHER_SETS, &key(200))]);
    }
}

#[test]
fn frames_that_come_before_the_car_asks_to_start_wait_and_then_go_in_order() {
    let mut driven = planned();
    assert!(driven.command(frame(true, &key(200))).is_empty());
    assert!(driven.command(frame(false, &delta(50))).is_empty());
    assert!(pictures(&mut driven).is_empty(), "车机尚未要求开始");

    assert_eq!(start(&mut driven), [FIRST], "没有丢弃过帧：不必请求关键帧");
    assert_eq!(
        pictures(&mut driven),
        [with_sets(&SETS, &key(200)), delta(50)]
    );
}

#[test]
fn frames_lost_before_the_start_are_made_up_for_by_asking_for_a_keyframe() {
    // 关键帧之前到达的帧无从发送：车机要求开始时才请求关键帧。
    let mut driven = planned();
    assert!(driven.command(frame(false, &delta(50))).is_empty());
    assert_eq!(start(&mut driven), [ASKED]);
    assert!(pictures(&mut driven).is_empty());
    let outputs = driven.command(frame(true, &key(200)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);

    // 等待期间缓存已满：已缓存的各帧作废，同样在车机要求开始时请求。
    let mut driven = planned();
    driven.command(frame(true, &key(200)));
    for index in 0..3 {
        assert!(driven.command(frame(false, &delta(50 + index))).is_empty());
    }
    assert_eq!(start(&mut driven), [ASKED]);
    assert!(pictures(&mut driven).is_empty(), "缓存的各帧已作废");
}

#[test]
fn a_keyframe_that_comes_in_time_spares_the_request_at_the_start() {
    let mut driven = planned();
    driven.command(frame(false, &delta(50)));
    driven.command(frame(true, &key(200)));
    assert_eq!(start(&mut driven), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
}

#[test]
fn a_frame_that_is_no_keyframe_cannot_begin_the_picture() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    let outputs = driven.command(frame(false, &delta(50)));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(
        driven.command(frame(false, &delta(60))).is_empty(),
        "已请求过关键帧时不重复请求"
    );
    assert!(pictures(&mut driven).is_empty());

    let outputs = driven.command(frame(true, &key(200)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
}

#[test]
fn a_keyframe_cannot_begin_the_picture_before_the_sets_are_given() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    let outputs = driven.command(frame(true, &key(200)));
    assert_eq!(notices(&outputs), [ASKED], "尚无参数集的关键帧无从发送");
    assert!(pictures(&mut driven).is_empty());

    driven.command(config(&SETS));
    let outputs = driven.command(frame(true, &key(300)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(300))]);
}

#[test]
fn one_frame_waits_on_the_connection_at_a_time_and_the_rest_in_a_bounded_backlog() {
    let mut driven = shown();
    // 下层受阻：第一帧交给连接，其后的三帧留在缓存之中。
    for index in 10..14 {
        assert!(driven.command(frame(false, &delta(index))).is_empty());
    }
    // 连接上待发送的只有第一帧：下层取走其中的几个字节时，其余的帧仍在缓存之中。
    assert_eq!(driven.pull(Channel::Video, 5).len(), 5);

    // 缓存已满时再来一帧：已缓存的各帧作废，向上层请求一个关键帧。
    let outputs = driven.command(frame(false, &delta(14)));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(
        driven.command(frame(false, &delta(15))).is_empty(),
        "此后只等待关键帧"
    );
    // 已在连接上的一帧仍然完整发出。
    let rest = driven.pull(Channel::Video, usize::MAX);
    assert_eq!(rest.len(), 12 + delta(10).len() - 5);
    assert_eq!(&rest[7..], &delta(10)[..]);

    driven.command(frame(true, &key(100)));
    assert_eq!(pictures(&mut driven), [key(100)]);
}

#[test]
fn one_pull_takes_as_many_frames_as_its_budget_allows() {
    let mut driven = shown();
    for index in 10..13 {
        driven.command(frame(false, &delta(index)));
    }
    // 连接上的一帧被取尽之后，缓存中的各帧在同一次取走之内接着交出。
    let whole = 3 * 12 + delta(10).len() + delta(11).len() + delta(12).len();
    assert_eq!(driven.pull(Channel::Video, usize::MAX).len(), whole);

    // 上限落在第二帧中间时，取走的恰为上限。
    for index in 10..13 {
        driven.command(frame(false, &delta(index)));
    }
    let first = 12 + delta(10).len();
    assert_eq!(driven.pull(Channel::Video, first + 7).len(), first + 7);
    assert_eq!(
        driven.pull(Channel::Video, usize::MAX).len(),
        whole - first - 7
    );
}

#[test]
fn a_keyframe_that_finds_the_backlog_full_takes_the_place_of_what_waited() {
    let mut driven = shown();
    for index in 10..14 {
        driven.command(frame(false, &delta(index)));
    }
    let outputs = driven.command(frame(true, &key(100)));
    assert!(outputs.is_empty(), "关键帧自身即可继续：不必请求");
    driven.command(frame(false, &delta(20)));
    assert_eq!(pictures(&mut driven), [delta(10), key(100), delta(20)]);
}

/// 一帧在连接上、下层不取走数据时，接连到达而不致请求关键帧的非关键帧的帧数。
fn held(settings: Settings, frame_rate: u8, data: &[u8]) -> usize {
    let mut driven = Driven::with(settings);
    driven.greet();
    driven.offered_after_greeting(1280, 720);
    let mut plan = plan(1280, 720);
    plan.video.as_mut().expect("计划中有画面").frame_rate = frame_rate;
    driven.command(SinkRequest::Start(plan));
    driven.said(Channel::Command);
    driven.say(Channel::Command, car::START, &[]);
    driven.command(config(&SETS));
    assert_eq!(notices(&driven.command(frame(true, &key(200)))), [FIRST]);
    let mut count = 0;
    loop {
        let outputs = driven.command(frame(false, data));
        if notices(&outputs) == [ASKED] {
            assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
            return count;
        }
        assert!(outputs.is_empty(), "第 {count} 帧");
        count += 1;
    }
}

#[test]
fn the_backlog_is_a_length_of_time_counted_in_frames_at_the_planned_rate() {
    assert_eq!(Settings::new([0; 32]).backlog, BACKLOG);
    assert_eq!(BACKLOG, Duration::from_millis(250));

    for (millis, frame_rate, frames) in [
        (250, 60, 15),
        (250, 30, 8),
        (200, 60, 12),
        (200, 30, 6),
        (150, 60, 9),
        // 不足一帧的部分计为一帧。
        (200, 24, 5),
        (101, 30, 4),
        (100, 30, 3),
        // 待发送的一帧须先经过缓存：至少一帧。
        (10, 30, 1),
        (0, 60, 1),
        (200, 0, 1),
        (200, 255, 51),
    ] {
        let settings = Settings {
            backlog: Duration::from_millis(millis),
            max_frame_rate: 60,
            ..settings()
        };
        assert_eq!(
            held(settings, frame_rate, &delta(50)),
            frames,
            "{millis} 毫秒，每秒 {frame_rate} 帧"
        );
    }
}

#[test]
fn the_backlog_never_holds_more_bytes_than_its_limit_unless_in_a_single_frame() {
    assert_eq!(MOST_WAITING, 2 * 1024 * 1024);
    let long = Settings {
        backlog: Duration::from_secs(1),
        ..settings()
    };
    let sized = |len: usize| delta(len - 5);

    // 恰为上限时仍可容纳，多一个字节时不可。
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 2)), 2);
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 2 + 1)), 1);
    assert_eq!(held(long.clone(), 30, &sized(MOST_WAITING / 8)), 8);
    // 单独一帧不受该上限约束：它在缓存之中等待下层取尽上一帧，其后的一帧到达时作废。
    assert_eq!(held(long, 30, &sized(MOST_WAITING + 1)), 1);
}

#[test]
fn a_whole_backlog_goes_out_in_order_and_leaves_room_for_as_many_frames_again() {
    let mut driven = shown();
    for round in 0..2 {
        // 一帧在连接上，其后的三帧在缓存之中。
        for index in 10..14 {
            let outputs = driven.command(frame(false, &delta(index)));
            assert!(outputs.is_empty(), "第 {round} 轮，第 {index} 帧");
        }
        let all: Vec<_> = (10..14).map(delta).collect();
        assert_eq!(pictures(&mut driven), all, "第 {round} 轮");
    }
}

#[test]
fn pausing_hides_the_picture_and_starting_again_asks_for_a_new_keyframe() {
    let mut driven = shown();
    let pause = |driven: &mut Driven| notices(&driven.say(Channel::Command, car::PAUSE, &[]));
    assert_eq!(pause(&mut driven), [HIDDEN]);
    assert!(pause(&mut driven).is_empty(), "已暂停时不重复报告");

    // 暂停期间到达的帧不接收，也不请求关键帧。
    assert!(driven.command(frame(false, &delta(50))).is_empty());
    assert!(driven.command(frame(true, &key(100))).is_empty());
    assert!(pictures(&mut driven).is_empty());

    // 车机返回：它的解码器已经重建，画面从一个新的关键帧恢复。
    assert_eq!(start(&mut driven), [SHOWN, ASKED]);
    assert!(
        driven.command(frame(false, &delta(50))).is_empty(),
        "只等待关键帧"
    );
    driven.command(frame(true, &key(300)));
    driven.command(frame(false, &delta(60)));
    assert_eq!(pictures(&mut driven), [key(300), delta(60)]);
}

#[test]
fn frames_waiting_when_the_car_pauses_are_dropped() {
    let mut driven = shown();
    driven.command(frame(false, &delta(10)));
    driven.command(frame(false, &delta(11)));
    driven.command(frame(false, &delta(12)));
    driven.say(Channel::Command, car::PAUSE, &[]);
    // 已在连接上的一帧仍然发出，缓存中的各帧作废。
    assert_eq!(pictures(&mut driven), [delta(10)]);
}

#[test]
fn a_start_a_pause_or_a_reset_before_the_picture_is_told_is_not_heeded() {
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    for id in [car::START, car::PAUSE, car::RESET] {
        assert!(driven.say(Channel::Command, id, &[]).is_empty(), "{id:#x}");
    }

    // 画面的大小告知车机之前的要求不予保留：车机须在此后再次要求开始。
    driven.command(SinkRequest::Start(plan(1280, 720)));
    driven.said(Channel::Command);
    driven.command(config(&SETS));
    driven.command(frame(true, &key(200)));
    assert!(pictures(&mut driven).is_empty(), "车机尚未要求开始");
    // 车机尚未要求开始时，要求重新开始没有可作废的画面。
    assert!(driven.say(Channel::Command, car::RESET, &[]).is_empty());
    assert_eq!(start(&mut driven), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
}

#[test]
fn a_reset_or_a_second_start_while_sending_asks_for_a_keyframe() {
    for id in [car::RESET, car::START] {
        let mut driven = shown();
        driven.command(frame(false, &delta(10)));
        driven.command(frame(false, &delta(11)));
        let outputs = driven.say(Channel::Command, id, &[]);
        assert_eq!(notices(&outputs), [ASKED], "{id:#x}");
        assert_eq!(pictures(&mut driven), [delta(10)], "缓存中的帧作废");

        assert!(driven.command(frame(false, &delta(12))).is_empty());
        driven.command(frame(true, &key(100)));
        assert_eq!(pictures(&mut driven), [key(100)]);

        // 关键帧到达之后，此前的请求已经了结：再有帧被丢弃时重新请求。
        for index in 0..4 {
            driven.command(frame(false, &delta(20 + index)));
        }
        let outputs = driven.command(frame(false, &delta(30)));
        assert_eq!(notices(&outputs), [ASKED], "{id:#x}");
    }
}

#[test]
fn other_sets_end_the_projection_for_a_car_that_keeps_them() {
    let mut driven = shown();
    let outputs = driven.command(config(&OTHER_SETS));
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
    assert_eq!(closed(&outputs).len(), 6);

    // 尚未有画面交给车机时，参数集可以更换：发出的是最近一份。
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    assert!(driven.command(config(&OTHER_SETS)).is_empty());
    driven.command(frame(true, &key(200)));
    assert_eq!(pictures(&mut driven), [with_sets(&OTHER_SETS, &key(200))]);
}

#[test]
fn a_frame_that_is_not_annex_b_asks_for_a_keyframe() {
    let mut driven = shown();
    let outputs = driven.command(frame(false, &[0x41, 1, 2, 3]));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(pictures(&mut driven).is_empty());
    assert!(
        driven.command(frame(false, &delta(50))).is_empty(),
        "只等待关键帧"
    );

    driven.command(frame(true, &key(300)));
    assert_eq!(pictures(&mut driven), [key(300)]);
}

#[test]
fn a_keyframe_with_no_slice_of_its_own_is_not_sent_and_a_real_one_is_asked_for() {
    let mut driven = shown();
    // 标为关键帧，其中却只有依赖此前各帧的片。
    let outputs = driven.command(frame(true, &delta(50)));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(pictures(&mut driven).is_empty());
    assert!(
        driven.command(frame(false, &delta(60))).is_empty(),
        "只等待关键帧"
    );
    driven.command(frame(true, &key(100)));
    assert_eq!(pictures(&mut driven), [key(100)]);

    // 作为本次投屏的第一帧到达时同样如此：没有画面交给车机，不报告第一帧画面。
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    let outputs = driven.command(frame(true, &delta(50)));
    assert_eq!(notices(&outputs), [ASKED]);
    let outputs = driven.command(frame(true, &key(200)));
    assert_eq!(notices(&outputs), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
}

#[test]
fn a_frame_with_nothing_but_a_delimiter_is_passed_over() {
    let mut driven = shown();
    let delimiter = [0, 0, 0, 1, 0x09, 0xF0];
    assert!(driven.command(frame(false, &delimiter)).is_empty());
    driven.command(frame(false, &delta(60)));
    assert_eq!(pictures(&mut driven), [delta(60)], "其后的帧仍然发送");
}

#[test]
fn a_plan_with_another_picture_is_told_anew_before_any_picture_is_sent() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    driven.command(frame(false, &delta(50)));

    // 尚未有画面交给车机：新的大小告知车机，等待它再次要求开始。
    let outputs = driven.command(SinkRequest::Start(plan(800, 480)));
    assert!(outputs.is_empty(), "{outputs:?}");
    let told = Encoder {
        width: 800,
        height: 480,
        frame_rate: 30,
    };
    assert_eq!(
        driven.said(Channel::Command),
        [(phone::ENCODER_READY, told.encode().to_vec())]
    );
    driven.command(frame(true, &key(200)));
    assert!(pictures(&mut driven).is_empty(), "车机尚未再次要求开始");
    assert_eq!(start(&mut driven), [FIRST]);
    assert_eq!(pictures(&mut driven), [with_sets(&SETS, &key(200))]);
}

#[test]
fn a_plan_with_another_picture_forgets_what_waited_for_the_old_one() {
    let other = || SinkRequest::Start(plan(800, 480));

    // 为原先的大小准备的帧作废，此后须自关键帧起：其间丢弃的帧在车机要求开始时补请求。
    let mut driven = planned();
    driven.command(frame(true, &key(200)));
    driven.command(other());
    driven.said(Channel::Command);
    assert!(driven.command(frame(false, &delta(50))).is_empty());
    assert_eq!(start(&mut driven), [ASKED]);
    assert!(pictures(&mut driven).is_empty());

    // 原先的计划之下丢弃过帧：新的计划之下不为此请求关键帧。
    let mut driven = planned();
    driven.command(frame(false, &delta(50)));
    driven.command(other());
    driven.said(Channel::Command);
    assert!(start(&mut driven).is_empty());

    // 原先的计划之下请求过关键帧：新的计划之下再有帧被丢弃时重新请求。
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    assert_eq!(notices(&driven.command(frame(false, &delta(50)))), [ASKED]);
    driven.command(other());
    driven.said(Channel::Command);
    assert!(start(&mut driven).is_empty());
    assert_eq!(notices(&driven.command(frame(false, &delta(50)))), [ASKED]);
}

#[test]
fn a_plan_with_another_picture_ends_the_projection_once_a_picture_was_sent() {
    let mut driven = shown();
    let outputs = driven.command(SinkRequest::Start(plan(800, 480)));
    assert_eq!(notices(&outputs), [SinkNotice::Ended(EndReason::Internal)]);
    assert_eq!(closed(&outputs).len(), 6);

    // 画面没有变化的新计划不影响正在发送的画面。
    let mut driven = shown();
    let mut same = plan(1280, 720);
    same.inputs.rotary = false;
    assert!(driven.command(SinkRequest::Start(same)).is_empty());
    assert!(driven.said(Channel::Command).is_empty());
    driven.command(frame(false, &delta(50)));
    assert_eq!(pictures(&mut driven), [delta(50)]);
}

#[test]
fn a_heartbeat_goes_out_on_the_picture_channel_after_a_second_of_silence() {
    assert_eq!(BEAT, Duration::from_secs(1));
    let mut driven = Driven::new();
    driven.greet();
    assert!(driven.advance(BEAT - MILLISECOND).is_empty());
    assert_eq!(beats(&mut driven), 0);
    assert!(driven.advance(MILLISECOND).is_empty());
    assert_eq!(beats(&mut driven), 1);

    // 此后每秒一个；其他通道上没有心跳。
    for _ in 0..3 {
        driven.advance(BEAT - MILLISECOND);
        assert_eq!(beats(&mut driven), 0);
        driven.advance(MILLISECOND);
        assert_eq!(beats(&mut driven), 1);
    }
    assert!(driven.said_nothing());
}

#[test]
fn a_picture_puts_the_next_heartbeat_off_by_a_second() {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven.command(config(&SETS));
    driven.advance(Duration::from_millis(600));
    driven.command(frame(true, &key(200)));
    assert_eq!(pictures(&mut driven).len(), 1);

    driven.advance(BEAT - MILLISECOND);
    assert_eq!(beats(&mut driven), 0, "画面发出之后一秒之内不必心跳");
    driven.advance(MILLISECOND);
    assert_eq!(beats(&mut driven), 1);
}

#[test]
fn heartbeats_do_not_pile_up_behind_a_connection_that_is_not_drained() {
    let mut driven = Driven::new();
    driven.greet();
    driven.advance(Duration::from_secs(10));
    assert_eq!(beats(&mut driven), 1);

    // 连接上有画面待发送时同样不追加心跳。
    let mut driven = shown();
    driven.command(frame(false, &delta(50)));
    driven.advance(Duration::from_secs(10));
    assert_eq!(driven.said(Channel::Video), [(phone::PICTURE, delta(50))]);
}

#[test]
fn the_stamp_in_the_header_counts_milliseconds_since_the_car_connected() {
    let mut driven = Driven::new();
    // 车机接入之前经过的时间不计；时间戳自第一条连接建立起计，其余各条建立的时刻与它无关。
    driven.advance(Duration::from_secs(5));
    for channel in Channel::ALL {
        assert!(driven.connect(channel).is_empty());
        driven.advance(Duration::from_millis(10));
    }
    let version = Version { major: 1, minor: 0 };
    driven.say(Channel::Command, car::VERSION, &version.encode());
    driven.said(Channel::Command);
    driven.projecting_after_greeting(1280, 720);
    driven.command(config(&SETS));
    driven.advance(Duration::from_millis(190));
    driven.command(frame(true, &key(200)));
    driven.advance(Duration::from_millis(40));
    driven.command(frame(false, &delta(50)));

    let stamped = driven.stamped(Channel::Video);
    let stamps: Vec<u32> = stamped.iter().map(|(_, stamp, _)| *stamp).collect();
    assert_eq!(stamps, [250, 290]);
}

#[test]
fn pictures_are_sealed_whole_once_the_content_is_encrypted() {
    let mut driven = sealed();
    driven.projecting_after_greeting(1280, 720);
    driven.command(config(&SETS));
    driven.command(frame(true, &key(200)));
    driven.command(frame(false, &delta(50)));

    // 包头为明文，其中的长度是密文的长度：整块的倍数。
    let bytes = driven.pull(Channel::Video, 12);
    let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let plain = with_sets(&SETS, &key(200)).len();
    assert_eq!(length, (plain / 16 + 1) * 16);
    assert_eq!(bytes[8..], phone::PICTURE.to_be_bytes());

    // 其余的字节与下一帧由器材以车机一侧的密钥还原。
    let rest = driven.pull(Channel::Video, length);
    let mut first = bytes::BytesMut::from(&rest[..]);
    driven
        .cipher
        .as_ref()
        .expect("已加密")
        .open(&mut first)
        .expect("可以还原");
    assert_eq!(&first[..], &with_sets(&SETS, &key(200))[..]);
    assert_eq!(pictures(&mut driven), [delta(50)]);

    // 心跳没有正文，不加密。
    driven.advance(BEAT);
    assert_eq!(driven.pull(Channel::Video, usize::MAX).len(), 12);
}

#[test]
fn a_new_offer_leaves_the_frames_waiting_for_the_next_plan() {
    let mut driven = shown();
    // 车机报告另一种显示区域：能力改变，画面的大小须重新告知。
    only_offer(&driven.screen(800, 480));
    assert!(driven.command(frame(false, &delta(50))).is_empty());
    assert!(
        pictures(&mut driven).is_empty(),
        "画面的大小尚未重新告知车机"
    );

    // 会话按原有的画面再次下达计划：大小重新告知车机，此后的帧仍然发送。
    assert!(driven
        .command(SinkRequest::Start(plan(1280, 720)))
        .is_empty());
    assert_eq!(driven.said(Channel::Command).len(), 1);
    driven.command(frame(false, &delta(60)));
    assert_eq!(pictures(&mut driven), [delta(60)]);
}

#[test]
fn a_frame_beyond_the_buffer_of_the_car_is_not_sent_and_a_keyframe_is_asked_for() {
    let mut driven = shown();
    // 恰好容纳于车机为一帧准备的缓冲之内的一帧可以发送。
    let fits = delta(MOST - 5);
    assert_eq!(fits.len(), MOST);
    assert!(driven.command(frame(false, &fits)).is_empty());
    assert_eq!(pictures(&mut driven), [fits]);

    let outputs = driven.command(frame(false, &delta(MOST - 4)));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(pictures(&mut driven).is_empty());
    assert!(
        driven.command(frame(false, &delta(50))).is_empty(),
        "只等待关键帧"
    );
}

#[test]
fn a_sealed_frame_is_measured_by_the_length_that_goes_into_the_header() {
    let mut driven = sealed();
    driven.projecting_after_greeting(1280, 720);
    driven.command(config(&SETS));
    driven.command(frame(true, &key(200)));
    assert_eq!(pictures(&mut driven).len(), 1);

    // 明文比缓冲少一个字节：加密之后恰好是缓冲的大小。
    let fits = delta(MOST - 6);
    assert!(driven.command(frame(false, &fits)).is_empty());
    assert_eq!(pictures(&mut driven), [fits]);

    // 明文恰为缓冲的大小：加密之后多出一块。
    let outputs = driven.command(frame(false, &delta(MOST - 5)));
    assert_eq!(notices(&outputs), [ASKED]);
    assert!(pictures(&mut driven).is_empty());
}
