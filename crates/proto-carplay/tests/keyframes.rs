//! 向手机请求关键帧的时机：合并的请求、推迟的请求、跟踪之后的重试，以及画面迟迟未到时的主动请求。

use std::time::Duration;

use box_types::Instant;
use proto_carplay::keyframes::{Chaser, FIRST_PICTURE_CHECKS, MOST_REQUESTS, RETRY, SPACING};

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 画面连接已建立、已输出过一幅非关键帧画面的实例：没有待触发的定时唤醒。
fn showing() -> Chaser {
    let mut chaser = Chaser::new();
    chaser.video_started(at(0));
    chaser.picture_arrived(at(0), false);
    assert_eq!(chaser.next_wake(), None);
    chaser
}

/// 每到它给出的时刻调用它一次，直到 `until` 为止；给出它要求发送请求的各个时刻（毫秒）。
fn sends(chaser: &mut Chaser, until: Instant) -> Vec<u64> {
    let mut sent = Vec::new();
    for _ in 0..100 {
        let Some(wake) = chaser.next_wake().filter(|wake| *wake <= until) else {
            return sent;
        };
        if chaser.tick(wake) {
            sent.push(wake.since_origin().as_millis() as u64);
        }
        assert_eq!(chaser.check(), Ok(()));
    }
    panic!("已调用一百次，它给出的时刻仍未结束");
}

#[test]
fn the_first_request_goes_out_at_once() {
    let mut chaser = Chaser::new();

    assert!(chaser.request(at(500)));
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn an_unanswered_request_is_repeated_every_second_eight_times_in_all() {
    let mut chaser = showing();

    assert!(chaser.request(at(10_000)));
    assert_eq!(chaser.next_wake(), Some(at(11_000)));

    assert_eq!(
        sends(&mut chaser, at(60_000)),
        [11_000, 12_000, 13_000, 14_000, 15_000, 16_000, 17_000]
    );
    assert_eq!(chaser.next_wake(), None, "各次请求均未等到关键帧，不再请求");
    assert_eq!((MOST_REQUESTS, RETRY), (8, Duration::from_secs(1)));

    // 下一次有新的请求时重新开始。
    assert!(chaser.request(at(60_000)));
    assert_eq!(chaser.next_wake(), Some(at(61_000)));
}

#[test]
fn the_wait_before_asking_again_counts_from_the_moment_it_was_asked() {
    let mut chaser = showing();
    chaser.request(at(10_000));

    // 调用延迟了 300 毫秒：下一次自此时起算一秒。
    assert!(!chaser.tick(at(10_999)));
    assert!(chaser.tick(at(11_300)));
    assert_eq!(chaser.next_wake(), Some(at(12_300)));
}

#[test]
fn a_request_while_the_last_one_is_being_chased_is_merged_into_it() {
    let mut chaser = showing();
    chaser.request(at(10_000));

    for later in [10_001, 10_999, 11_000, 13_500] {
        assert!(!chaser.request(at(later)), "{later}");
    }
    assert_eq!(
        chaser.next_wake(),
        Some(at(11_000)),
        "正在进行的一轮跟踪不重新开始"
    );
}

#[test]
fn a_keyframe_ends_the_chase() {
    let mut chaser = showing();
    chaser.request(at(10_000));
    assert_eq!(sends(&mut chaser, at(12_000)), [11_000, 12_000]);

    chaser.picture_arrived(at(12_400), false);
    assert_eq!(chaser.next_wake(), Some(at(13_000)), "非关键帧不计入");

    chaser.picture_arrived(at(12_500), true);
    assert_eq!(chaser.next_wake(), None);
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn the_keyframe_that_answers_a_chased_request_postpones_the_next_one_too() {
    let mut chaser = showing();
    chaser.request(at(10_000));
    assert_eq!(sends(&mut chaser, at(11_000)), [11_000]);
    chaser.picture_arrived(at(11_500), true);

    // 距上一次发送已超过一秒，距该关键帧尚不足一秒。
    assert!(!chaser.request(at(12_200)));
    assert_eq!(chaser.next_wake(), Some(at(12_500)));
}

#[test]
fn a_request_right_after_a_keyframe_waits_until_a_second_after_it() {
    let mut chaser = showing();
    chaser.picture_arrived(at(5_000), true);

    assert!(!chaser.request(at(5_300)));
    assert_eq!(chaser.next_wake(), Some(at(6_000)));
    // 其间到来的请求并入该次补发。
    assert!(!chaser.request(at(5_999)));
    assert_eq!(chaser.next_wake(), Some(at(6_000)));

    assert!(!chaser.tick(at(5_999)));
    assert!(chaser.tick(at(6_000)));
    assert_eq!(chaser.next_wake(), Some(at(7_000)), "补发的请求同样被跟踪");
    assert_eq!(SPACING, Duration::from_secs(1));
}

#[test]
fn a_request_a_full_second_after_a_keyframe_goes_out_at_once() {
    let mut chaser = showing();
    chaser.picture_arrived(at(5_000), true);

    assert!(chaser.request(at(6_000)));
    assert_eq!(chaser.next_wake(), Some(at(7_000)));
}

#[test]
fn a_keyframe_or_a_new_screen_connection_makes_the_postponed_request_unnecessary() {
    let mut chaser = showing();
    chaser.picture_arrived(at(5_000), true);
    chaser.request(at(5_300));
    chaser.picture_arrived(at(5_600), true);
    assert_eq!(chaser.next_wake(), None, "请求方已得到关键帧");

    chaser.request(at(5_700));
    assert_eq!(chaser.next_wake(), Some(at(6_600)));
    chaser.video_started(at(5_800));
    assert_eq!(
        chaser.next_wake(),
        Some(at(7_800)),
        "新建立的连接的第一帧本身就是关键帧；只剩等待第一幅画面"
    );
}

#[test]
fn a_request_sent_meanwhile_takes_the_postponed_one_with_it() {
    let mut chaser = showing();
    chaser.picture_arrived(at(5_000), true);
    chaser.request(at(5_300));

    // 定时唤醒延迟到达，先到达的是又一次请求：发送本次请求，被推迟的请求不再另行发送。
    assert!(chaser.request(at(6_200)));
    assert_eq!(chaser.next_wake(), Some(at(7_200)));
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn without_a_screen_connection_requests_go_out_but_are_not_chased() {
    let mut chaser = Chaser::new();

    assert!(chaser.request(at(1_000)));
    assert_eq!(chaser.next_wake(), None);
    assert!(!chaser.request(at(1_999)), "刚刚请求过");
    assert!(
        chaser.request(at(2_000)),
        "没有跟踪时，超过一秒之后的再次请求予以发送"
    );
    assert_eq!(chaser.next_wake(), None);
}

#[test]
fn a_request_made_without_a_screen_is_chased_once_the_screen_is_there_and_someone_asks_again() {
    let mut chaser = Chaser::new();
    chaser.request(at(1_000));
    chaser.video_started(at(1_100));
    chaser.picture_arrived(at(1_200), false);
    assert_eq!(chaser.next_wake(), None);

    assert!(!chaser.request(at(1_500)), "刚刚请求过：不再发送");
    assert_eq!(chaser.next_wake(), Some(at(2_500)), "但自此开始跟踪");
    assert_eq!(sends(&mut chaser, at(3_500)), [2_500, 3_500]);
}

#[test]
fn the_screen_going_away_stops_the_chase_but_keeps_what_was_postponed() {
    let mut chaser = showing();
    chaser.request(at(10_000));
    chaser.video_stopped();
    assert_eq!(chaser.next_wake(), None);
    assert_eq!(chaser.check(), Ok(()));

    let mut chaser = showing();
    chaser.picture_arrived(at(5_000), true);
    chaser.request(at(5_300));
    chaser.video_stopped();
    assert_eq!(chaser.next_wake(), Some(at(6_000)));
    assert!(chaser.tick(at(6_000)));
    assert_eq!(chaser.next_wake(), None, "没有画面连接时，发送之后也不跟踪");
}

#[test]
fn a_new_screen_connection_drops_the_chase() {
    let mut chaser = showing();
    chaser.request(at(10_000));

    chaser.video_started(at(10_400));

    assert_eq!(chaser.next_wake(), Some(at(12_400)), "只剩等待第一幅画面");
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn a_screen_that_shows_no_picture_is_asked_for_one_after_two_and_after_five_seconds() {
    let mut chaser = Chaser::new();
    chaser.video_started(at(1_000));

    assert_eq!(chaser.next_wake(), Some(at(3_000)));
    assert_eq!(sends(&mut chaser, at(60_000)), [3_000, 6_000]);
    assert_eq!(chaser.next_wake(), None);
    assert_eq!(
        FIRST_PICTURE_CHECKS,
        [Duration::from_secs(2), Duration::from_secs(3)]
    );
}

#[test]
fn the_second_look_for_a_picture_comes_three_seconds_after_the_first_was_made() {
    let mut chaser = Chaser::new();
    chaser.video_started(at(1_000));

    assert!(!chaser.tick(at(2_999)));
    assert!(chaser.tick(at(3_250)));
    assert_eq!(chaser.next_wake(), Some(at(6_250)));
}

#[test]
fn the_screen_going_away_ends_the_wait_for_its_first_picture() {
    let mut chaser = Chaser::new();
    chaser.video_started(at(1_000));

    chaser.video_stopped();

    assert_eq!(chaser.next_wake(), None);
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn any_picture_ends_the_wait_for_the_first_one() {
    for keyframe in [false, true] {
        let mut chaser = Chaser::new();
        chaser.video_started(at(1_000));

        chaser.picture_arrived(at(1_500), keyframe);

        assert_eq!(chaser.next_wake(), None, "{keyframe}");
    }
}

#[test]
fn a_request_while_waiting_for_the_first_picture_is_not_sent_twice() {
    let mut chaser = Chaser::new();
    chaser.video_started(at(1_000));
    assert!(chaser.tick(at(3_000)));

    // 没有画面时主动发出的请求刚发送不久：有新的请求时并入其中，并自此开始跟踪。
    assert!(!chaser.request(at(3_400)));
    assert_eq!(chaser.next_wake(), Some(at(4_400)));
    assert_eq!(chaser.check(), Ok(()));
}

#[test]
fn pictures_that_arrive_while_no_screen_is_connected_do_not_count() {
    let mut chaser = Chaser::new();
    chaser.request(at(1_000));

    chaser.picture_arrived(at(1_500), true);

    assert!(chaser.request(at(2_000)), "该关键帧不计入：按未等到处理");
    assert_eq!(chaser.next_wake(), None, "也不因它而推迟发送");
}

#[test]
fn the_earliest_of_the_pending_moments_is_the_next_wake() {
    let mut chaser = Chaser::new();
    chaser.video_started(at(1_000));
    assert_eq!(chaser.next_wake(), Some(at(3_000)));

    // 等待第一幅画面期间有新的请求：立即发送并跟踪，两个时刻中取较早的一个。
    assert!(chaser.request(at(1_500)));
    assert_eq!(chaser.next_wake(), Some(at(2_500)));
    assert_eq!(sends(&mut chaser, at(3_000)), [2_500, 3_000]);
}
