//! 车机实体按键的读取、写出与防抖。

use core::time::Duration;

use box_model::input::{Key, Turn};
use box_sim::Rng;
use box_types::Instant;
use proto_easyconn::button::{
    pressed, Action, Debounce, Event, Pressed, COMMAND, DEBOUNCE, FOCUS_BACKWARD, FOCUS_FORWARD,
    NEXT, PLAY_PAUSE, PREVIOUS,
};

#[test]
fn an_action_of_a_key_is_read_from_its_code_and_its_kind() {
    assert_eq!(COMMAND, 0x10350);
    for (kind, action) in [
        (0, Action::Up),
        (1, Action::Down),
        (2, Action::Click),
        (3, Action::DoubleClick),
        (4, Action::LongPress),
    ] {
        let body = format!(r#"{{"channel":7,"code":4161,"type":{kind}}}"#);
        assert_eq!(
            Event::parse(body.as_bytes()),
            Some(Event { code: 4161, action })
        );
    }
}

#[test]
fn an_action_that_lacks_an_item_or_names_no_known_kind_is_not_read() {
    for body in [
        &br#"{"code":4161}"#[..],
        br#"{"type":2}"#,
        br#"{"code":"4161","type":2}"#,
        br#"{"code":4161,"type":5}"#,
        br#"{"code":4161,"type":-1}"#,
        br#"{"code":4161,"type":2.5}"#,
        b"[4161,2]",
        b"",
    ] {
        assert_eq!(Event::parse(body), None);
    }
}

#[test]
fn an_action_round_trips_through_its_bytes() {
    let event = Event {
        code: 0x1107,
        action: Action::LongPress,
    };

    assert_eq!(event.encode(), r#"{"code":4359,"type":4}"#);
    for action in Action::ALL {
        let event = Event { code: 4160, action };
        assert_eq!(Event::parse(&event.encode()), Some(event));
    }
}

#[test]
fn only_a_click_and_a_long_press_count_as_a_press() {
    let counted: Vec<Action> = Action::ALL
        .into_iter()
        .filter(|action| {
            Event {
                code: 4160,
                action: *action,
            }
            .counts()
        })
        .collect();

    assert_eq!(counted, [Action::Click, Action::LongPress]);
}

#[test]
fn the_codes_name_keys_and_the_two_ways_the_knob_turns() {
    assert_eq!(
        (FOCUS_BACKWARD, FOCUS_FORWARD, NEXT, PREVIOUS, PLAY_PAUSE),
        (4353, 4354, 4161, 4162, 4167)
    );
    assert_eq!(
        pressed(FOCUS_BACKWARD),
        Some(Pressed::Turn(Turn::CounterClockwise))
    );
    assert_eq!(pressed(FOCUS_FORWARD), Some(Pressed::Turn(Turn::Clockwise)));
    for (code, key) in [
        (4355, Key::Left),
        (4356, Key::Right),
        (4357, Key::Up),
        (4358, Key::Down),
        (4359, Key::Select),
        (4144, Key::Voice),
        (4160, Key::Play),
        (4161, Key::Next),
        (4162, Key::Previous),
        (4163, Key::Pause),
        (4164, Key::Stop),
        (4167, Key::PlayPause),
        (4176, Key::VolumeUp),
        (4177, Key::VolumeDown),
        (4224, Key::Back),
        (4608, Key::Menu),
        (4609, Key::Home),
        (4610, Key::Back),
    ] {
        assert_eq!(pressed(code), Some(Pressed::Key(key)), "{code}");
    }
    for code in [0, -1, 4112, 4128, 4208, 4240, 4352, 4360, 4611, i64::MAX] {
        assert_eq!(pressed(code), None, "{code}");
    }
}

#[test]
fn a_guarded_key_is_taken_again_only_half_a_second_after_it_last_counted() {
    let at = |millis: u64| Instant::ORIGIN + Duration::from_millis(millis);
    assert_eq!(DEBOUNCE, Duration::from_millis(500));

    for code in [NEXT, PREVIOUS, PLAY_PAUSE] {
        let mut debounce = Debounce::default();
        assert!(debounce.admits(code, at(0)));
        assert!(!debounce.admits(code, at(1)));
        // 没有计入的一次不推迟下一次。
        assert!(!debounce.admits(code, at(499)));
        assert!(debounce.admits(code, at(500)));
        assert!(!debounce.admits(code, at(999)));
        assert!(debounce.admits(code, at(1000)));
    }
}

#[test]
fn the_guarded_keys_do_not_hold_each_other_back_and_other_keys_are_never_held() {
    let now = Instant::ORIGIN;
    let mut debounce = Debounce::default();

    assert!(debounce.admits(NEXT, now));
    assert!(debounce.admits(PREVIOUS, now));
    assert!(debounce.admits(PLAY_PAUSE, now));
    assert!(!debounce.admits(NEXT, now));
    for code in [4160, 4176, FOCUS_FORWARD, FOCUS_BACKWARD, 0] {
        assert!(debounce.admits(code, now));
        assert!(debounce.admits(code, now));
    }
}

#[test]
fn no_bytes_bring_the_reader_down() {
    let mut rng = Rng::new(23);
    for _ in 0..3000 {
        let len = rng.below(48) as usize;
        let _ = Event::parse(&rng.bytes(len));
    }
}
