//! 触点：手指分配到哪个槽位，每份报告包含全部触点，哪些报告可以被后一份替换。

use box_model::input::Phase;
use proto_carplay::hid::{touch_report, Contact};
use proto_carplay::touch::{Contacts, Update, HOME_SLACK};

fn at(x: u16, y: u16, down: bool) -> Option<Contact> {
    Some(Contact { x, y, down })
}

/// 一次变化之后的报告，以及处于按下状态的触点。
fn reported(update: Option<Update>) -> Option<([u8; 12], u8)> {
    update.map(|update| (update.report, update.down))
}

fn shows(first: Option<Contact>, second: Option<Contact>, down: u8) -> Option<([u8; 12], u8)> {
    Some((touch_report(&[first, second]), down))
}

#[test]
fn every_report_carries_both_contacts() {
    let mut contacts = Contacts::new();

    assert_eq!(
        reported(contacts.apply(0, 100, 200, Phase::Began, false)),
        shows(at(100, 200, true), None, 0b01)
    );
    assert_eq!(
        reported(contacts.apply(1, 300, 400, Phase::Began, false)),
        shows(at(100, 200, true), at(300, 400, true), 0b11)
    );
    assert_eq!(
        reported(contacts.apply(0, 110, 210, Phase::Moved, false)),
        shows(at(110, 210, true), at(300, 400, true), 0b11)
    );
    // 抬起的手指保留其抬起时的位置。
    assert_eq!(
        reported(contacts.apply(0, 120, 220, Phase::Ended, false)),
        shows(at(120, 220, false), at(300, 400, true), 0b10)
    );
    assert_eq!(
        reported(contacts.apply(1, 310, 410, Phase::Cancelled, false)),
        shows(at(120, 220, false), at(310, 410, false), 0b00)
    );
}

#[test]
fn a_finger_numbered_beyond_the_seats_still_gets_one() {
    let mut contacts = Contacts::new();

    assert_eq!(
        reported(contacts.apply(7, 10, 20, Phase::Began, false)),
        shows(at(10, 20, true), None, 0b01)
    );
    assert_eq!(
        reported(contacts.apply(200, 30, 40, Phase::Began, false)),
        shows(at(10, 20, true), at(30, 40, true), 0b11)
    );
    assert_eq!(
        reported(contacts.apply(7, 11, 21, Phase::Moved, false)),
        shows(at(11, 21, true), at(30, 40, true), 0b11)
    );
}

#[test]
fn fingers_zero_and_one_take_their_own_seats_when_free() {
    let mut contacts = Contacts::new();

    assert_eq!(
        reported(contacts.apply(1, 30, 40, Phase::Began, false)),
        shows(None, at(30, 40, true), 0b10)
    );
    assert_eq!(
        reported(contacts.apply(0, 10, 20, Phase::Began, false)),
        shows(at(10, 20, true), at(30, 40, true), 0b11)
    );

    // 编号对应的槽位被占用时使用序号最小的空闲槽位。
    let mut contacts = Contacts::new();
    contacts.apply(5, 1, 1, Phase::Began, false);
    assert_eq!(
        reported(contacts.apply(0, 10, 20, Phase::Began, false)),
        shows(at(1, 1, true), at(10, 20, true), 0b11)
    );
}

#[test]
fn a_third_finger_is_left_out_until_it_lifts_even_if_a_seat_frees_up() {
    let mut contacts = Contacts::new();
    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(1, 30, 40, Phase::Began, false);

    assert_eq!(contacts.apply(2, 50, 60, Phase::Began, false), None);
    assert_eq!(contacts.apply(2, 51, 61, Phase::Moved, false), None);

    // 出现空闲槽位之后同样不接纳它。
    contacts.apply(0, 10, 20, Phase::Ended, false);
    assert_eq!(contacts.apply(2, 52, 62, Phase::Moved, false), None);
    assert_eq!(contacts.apply(2, 52, 62, Phase::Ended, false), None);

    // 它抬起之后重新按下，有空闲槽位时即占用。
    assert_eq!(
        reported(contacts.apply(2, 53, 63, Phase::Began, false)),
        shows(at(53, 63, true), at(30, 40, true), 0b11)
    );
}

#[test]
fn a_finger_left_out_that_presses_again_is_seated_if_there_is_room() {
    let mut contacts = Contacts::new();
    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(1, 30, 40, Phase::Began, false);
    assert_eq!(contacts.apply(2, 50, 60, Phase::Began, false), None);
    contacts.apply(1, 30, 40, Phase::Ended, false);

    // 上一次的抬起未送达，又到达一次按下。
    assert_eq!(
        reported(contacts.apply(2, 55, 65, Phase::Began, false)),
        shows(at(10, 20, true), at(55, 65, true), 0b11)
    );
    assert_eq!(
        reported(contacts.apply(2, 56, 66, Phase::Moved, false)),
        shows(at(10, 20, true), at(56, 66, true), 0b11)
    );
}

#[test]
fn a_finger_first_seen_moving_is_taken_as_pressed_there() {
    let mut contacts = Contacts::new();

    let update = contacts
        .apply(0, 10, 20, Phase::Moved, false)
        .expect("有空闲的槽位");

    assert_eq!(
        (update.report, update.down),
        (touch_report(&[at(10, 20, true), None]), 0b01)
    );
    assert!(!update.pure_move);
}

#[test]
fn a_finger_that_lifts_without_having_been_seen_down_is_still_reported() {
    let mut contacts = Contacts::new();
    contacts.apply(1, 30, 40, Phase::Began, false);

    let update = contacts
        .apply(0, 10, 20, Phase::Ended, false)
        .expect("仍然报告一份");

    assert_eq!(
        (update.report, update.down),
        (touch_report(&[None, at(30, 40, true)]), 0b10)
    );
    assert!(!update.pure_move);
}

#[test]
fn only_a_move_of_a_finger_already_down_is_a_pure_move() {
    let mut contacts = Contacts::new();
    let pure = |update: Option<Update>| update.expect("有空闲的槽位").pure_move;

    assert!(!pure(contacts.apply(0, 10, 20, Phase::Began, false)));
    assert!(pure(contacts.apply(0, 11, 21, Phase::Moved, false)));
    assert!(!pure(contacts.apply(1, 30, 40, Phase::Began, false)));
    assert!(pure(contacts.apply(1, 31, 41, Phase::Moved, false)));
    // 尚未抬起又再次按下：不是移动。
    assert!(!pure(contacts.apply(0, 12, 22, Phase::Began, false)));
    assert!(!pure(contacts.apply(0, 12, 22, Phase::Ended, false)));
    assert!(!pure(contacts.apply(1, 31, 41, Phase::Cancelled, false)));
}

#[test]
fn a_move_back_towards_home_does_not_replace_the_only_report_that_showed_the_finger_away() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);

    // 拖出的一份仍在排队、可以替换；随后的一份离得更远：替换它没有影响。
    assert!(!keeps(contacts.apply(0, 150, 100, Phase::Moved, false)));
    assert!(!keeps(contacts.apply(0, 180, 100, Phase::Moved, true)));
    // 返回按下位置的方向：若替换上一份，手机将见不到它离开过按下位置。上一份予以保留。
    assert!(keeps(contacts.apply(0, 120, 100, Phase::Moved, true)));
    // 上一份已保留，手机视为已见到它离开：此后返回方向的报告可以替换。
    assert!(!keeps(contacts.apply(0, 105, 100, Phase::Moved, true)));
    assert!(!keeps(contacts.apply(0, 100, 100, Phase::Moved, true)));
}

#[test]
fn a_report_that_was_already_sent_counts_as_seen() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);
    contacts.apply(0, 180, 100, Phase::Moved, false);

    // 上一份已经发送（无法替换）：返回方向的本份报告排在其后，没有需要保留的内容。
    assert!(!keeps(contacts.apply(0, 120, 100, Phase::Moved, false)));
    // 此后排队的报告可以互相替换。
    assert!(!keeps(contacts.apply(0, 110, 100, Phase::Moved, true)));
}

#[test]
fn staying_within_the_slack_of_home_is_not_having_left() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);

    // 横向与纵向分别衡量，均未超过抖动的范围：返回方向的报告可以替换上一份。
    contacts.apply(0, 100 + HOME_SLACK, 100 - HOME_SLACK, Phase::Moved, false);
    assert!(!keeps(contacts.apply(0, 101, 100, Phase::Moved, true)));

    // 超出一个像素即视为离开过。
    contacts.apply(0, 100, 100 + HOME_SLACK + 1, Phase::Moved, true);
    assert!(keeps(contacts.apply(0, 100, 101, Phase::Moved, true)));
    assert_eq!(HOME_SLACK, 8);
}

#[test]
fn a_new_press_starts_from_a_new_home() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);
    contacts.apply(0, 180, 100, Phase::Moved, false);
    contacts.apply(0, 180, 100, Phase::Ended, false);

    // 重新按下：是否离开从本次按下的位置起算。
    contacts.apply(0, 180, 100, Phase::Began, false);
    contacts.apply(0, 100, 100, Phase::Moved, false);
    assert!(keeps(contacts.apply(0, 170, 100, Phase::Moved, true)));
}

#[test]
fn pressing_again_without_having_lifted_starts_from_a_new_home_too() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);
    contacts.apply(0, 180, 100, Phase::Moved, false);

    // 上一次的抬起未送达，又到达一次按下。
    contacts.apply(0, 180, 100, Phase::Began, false);
    contacts.apply(0, 100, 100, Phase::Moved, false);
    assert!(keeps(contacts.apply(0, 170, 100, Phase::Moved, true)));
}

#[test]
fn a_finger_that_was_left_out_is_an_ordinary_finger_once_it_has_lifted_or_been_seated() {
    // 抬起之后首次见到它时它在移动：视为在该位置按下。
    let mut contacts = Contacts::new();
    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(1, 30, 40, Phase::Began, false);
    assert_eq!(contacts.apply(2, 50, 60, Phase::Began, false), None);
    assert_eq!(contacts.apply(2, 50, 60, Phase::Ended, false), None);
    contacts.apply(1, 30, 40, Phase::Ended, false);
    assert_eq!(
        reported(contacts.apply(2, 51, 61, Phase::Moved, false)),
        shows(at(10, 20, true), at(51, 61, true), 0b11)
    );

    // 尚未抬起即重新按下并占用槽位：此后抬起、再移动时同样如此。
    let mut contacts = Contacts::new();
    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(1, 30, 40, Phase::Began, false);
    assert_eq!(contacts.apply(2, 50, 60, Phase::Began, false), None);
    contacts.apply(1, 30, 40, Phase::Ended, false);
    contacts.apply(2, 50, 60, Phase::Began, false);
    contacts.apply(2, 50, 60, Phase::Ended, false);
    assert_eq!(
        reported(contacts.apply(2, 52, 62, Phase::Moved, false)),
        shows(at(10, 20, true), at(52, 62, true), 0b11)
    );
}

#[test]
fn the_other_finger_s_report_makes_the_earlier_one_stay() {
    let mut contacts = Contacts::new();
    let keeps = |update: Option<Update>| update.expect("有空闲的槽位").keeps_previous;
    contacts.apply(0, 100, 100, Phase::Began, false);
    contacts.apply(0, 180, 100, Phase::Moved, false);

    // 另一根手指按下的报告排在其后：包含第一根手指离开按下位置的报告从此无法替换。
    contacts.apply(1, 300, 300, Phase::Began, true);

    assert!(!keeps(contacts.apply(0, 120, 100, Phase::Moved, true)));
}

#[test]
fn cancelling_lifts_every_finger_and_ignores_them_until_they_press_again() {
    let mut contacts = Contacts::new();
    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(1, 30, 40, Phase::Began, false);

    assert_eq!(contacts.cancel_all(), Some(touch_report(&[None, None])));

    // 作废之后继续移动或抬起的均被忽略：否则手机会看到一根在移动途中突然按下的手指。
    assert_eq!(contacts.apply(0, 11, 21, Phase::Moved, false), None);
    assert_eq!(contacts.apply(1, 31, 41, Phase::Ended, false), None);
    assert_eq!(contacts.apply(0, 11, 21, Phase::Ended, false), None);

    assert_eq!(
        reported(contacts.apply(0, 12, 22, Phase::Began, false)),
        shows(at(12, 22, true), None, 0b01)
    );
}

#[test]
fn cancelling_with_no_finger_down_says_nothing() {
    let mut contacts = Contacts::new();
    assert_eq!(contacts.cancel_all(), None);

    contacts.apply(0, 10, 20, Phase::Began, false);
    contacts.apply(0, 10, 20, Phase::Ended, false);
    assert_eq!(contacts.cancel_all(), None);

    // 抬起时保留的位置同样清除。
    assert_eq!(
        reported(contacts.apply(1, 30, 40, Phase::Began, false)),
        shows(None, at(30, 40, true), 0b10)
    );
}
