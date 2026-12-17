//! 车机状态通知中的声音焦点，对照参照实现的取值。

use bytes::Bytes;
use proto_easyconn::command::c2p;
use proto_easyconn::status::{focus, focus_body, run, run_body, Focus, Run};

#[test]
fn the_status_command_is_fixed() {
    assert_eq!(c2p::CAR_STATUS, 0x0001_0460);
}

#[test]
fn the_four_changes_a_car_was_seen_to_report_are_read_as_it_writes_them() {
    let seen: [(&[u8], Focus); 4] = [
        (br#"{"audioFocusChange": 4144}"#, Focus::Gained),
        (br#"{"audioFocusChange": 4145}"#, Focus::LostPermanently),
        (br#"{"audioFocusChange": 4147}"#, Focus::LostTransiently),
        (br#"{"audioFocusChange": 4149}"#, Focus::Ducked),
    ];

    for (body, expected) in seen {
        assert_eq!(
            focus(body),
            Some(expected),
            "{:?}",
            Bytes::copy_from_slice(body)
        );
    }
}

#[test]
fn the_two_other_ways_of_gaining_focus_count_as_gaining_it() {
    assert_eq!(focus(br#"{"audioFocusChange":4146}"#), Some(Focus::Gained));
    assert_eq!(focus(br#"{"audioFocusChange":4148}"#), Some(Focus::Gained));
}

#[test]
fn another_status_an_unknown_number_or_a_broken_body_is_not_a_focus_change() {
    let others: [&[u8]; 8] = [
        br#"{"bluetooth":4128}"#,
        br#"{"runStatus": 4177}"#,
        br#"{"audioFocusChange": 4150}"#,
        br#"{"audioFocusChange": 4143}"#,
        br#"{"audioFocusChange": "4145"}"#,
        b"[4145]",
        b"",
        b"not json",
    ];

    for body in others {
        assert_eq!(focus(body), None, "{:?}", Bytes::copy_from_slice(body));
    }
}

#[test]
fn a_change_is_written_under_its_number_and_reads_back() {
    assert_eq!(
        focus_body(Focus::LostPermanently),
        Bytes::from_static(br#"{"audioFocusChange":4145}"#)
    );
    let numbers = [
        (Focus::Gained, 4144),
        (Focus::LostPermanently, 4145),
        (Focus::LostTransiently, 4147),
        (Focus::Ducked, 4149),
    ];
    for (change, number) in numbers {
        assert_eq!(change.number(), number);
        assert_eq!(focus(&focus_body(change)), Some(change));
    }
}

#[test]
fn the_two_run_statuses_a_car_was_seen_to_report_are_read_as_it_writes_them() {
    assert_eq!(run(br#"{"runStatus": 4177}"#), Some(Run::Background));
    assert_eq!(run(br#"{"runStatus": 4176}"#), Some(Run::Foreground));
}

#[test]
fn another_status_an_unknown_number_or_a_broken_body_is_not_a_run_status() {
    let others: [&[u8]; 8] = [
        br#"{"bluetooth":4128}"#,
        br#"{"runStatus": 4178}"#,
        br#"{"runStatus": 4175}"#,
        br#"{"runStatus": "4177"}"#,
        br#"{"audioFocusChange": 4145}"#,
        b"[4177]",
        b"",
        b"not json",
    ];

    for body in others {
        assert_eq!(run(body), None, "{:?}", Bytes::copy_from_slice(body));
    }
    assert_eq!(focus(&run_body(Run::Background)), None);
}

#[test]
fn a_run_status_is_written_under_its_number_and_reads_back() {
    assert_eq!(
        run_body(Run::Background),
        Bytes::from_static(br#"{"runStatus":4177}"#)
    );
    for (status, number) in [(Run::Foreground, 4176), (Run::Background, 4177)] {
        assert_eq!(status.number(), number);
        assert_eq!(run(&run_body(status)), Some(status));
    }
}
