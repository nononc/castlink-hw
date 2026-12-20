//! 直接驱动 CarLife 扮演手机的会话状态机：车机上的触控（三种写法）、按键与旋钮。

mod support;

use box_model::display::Presence;
use box_model::endpoint::{Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch, Turn};
use box_sim::Rng;
use proto_carlife::message::{car, key, Action, Contact, Contacts, Pressed, Spot};
use proto_carlife::wire::Channel;
use support::{closed, notices, plan, Driven};

/// 画面为 `width`×`height` 时，像素 (`x`, `y`) 处的一次触控。
fn touched_in(
    (width, height): (u32, u32),
    pointer: u8,
    phase: Phase,
    x: u32,
    y: u32,
) -> SinkNotice {
    SinkNotice::Feedback(Feedback::Input(Input::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio::of(x, width),
            y: Ratio::of(y, height),
        },
    })))
}

/// 画面为 1280×720 时的一次触控。
fn touched(pointer: u8, phase: Phase, x: u32, y: u32) -> SinkNotice {
    touched_in((1280, 720), pointer, phase, x, y)
}

fn began(pointer: u8, x: u32, y: u32) -> SinkNotice {
    touched(pointer, Phase::Began, x, y)
}

fn moved(pointer: u8, x: u32, y: u32) -> SinkNotice {
    touched(pointer, Phase::Moved, x, y)
}

fn ended(pointer: u8, x: u32, y: u32) -> SinkNotice {
    touched(pointer, Phase::Ended, x, y)
}

fn cancelled(pointer: u8, x: u32, y: u32) -> SinkNotice {
    touched(pointer, Phase::Cancelled, x, y)
}

fn spot((x, y): (i32, i32)) -> Spot {
    Spot { x, y }
}

/// 车机以一个动作码加一至两个触点的写法报告一次触控。
fn acted(
    driven: &mut Driven,
    code: i32,
    first: Option<(i32, i32)>,
    second: Option<(i32, i32)>,
) -> Vec<SinkNotice> {
    let action = Action {
        code,
        first: first.map(spot),
        second: second.map(spot),
    };
    notices(&driven.say(Channel::Touch, car::ACTION, &action.encode()))
}

/// 车机以一个动作码加全部触点的写法报告一次触控。
fn all(driven: &mut Driven, code: i32, contacts: &[(u8, u16, u16)]) -> Vec<SinkNotice> {
    let contacts: Vec<Contact> = contacts
        .iter()
        .map(|(id, x, y)| Contact {
            id: *id,
            x: *x,
            y: *y,
        })
        .collect();
    let body = Contacts::new(code, &contacts).encode();
    notices(&driven.say(Channel::Touch, car::CONTACTS, &body))
}

/// 车机自行辨认出的一个手势。
fn gesture(driven: &mut Driven, id: u32, at: (i32, i32)) -> Vec<SinkNotice> {
    notices(&driven.say(Channel::Touch, id, &spot(at).encode()))
}

fn pressed(driven: &mut Driven, code: u32) -> Vec<SinkNotice> {
    notices(&driven.say(Channel::Touch, car::KEY, &Pressed(code).encode()))
}

fn keyed(key: Key) -> [SinkNotice; 2] {
    [true, false].map(|pressed| SinkNotice::Feedback(Feedback::Input(Input::Key { key, pressed })))
}

fn showing() -> Driven {
    let mut driven = Driven::new();
    driven.projecting(1280, 720);
    driven
}

const ANOTHER: i32 = 1 << 8;

/// 一项报告中的触控。不是触控时 panic。
fn touch_of(notice: &SinkNotice) -> Touch {
    match notice {
        SinkNotice::Feedback(Feedback::Input(Input::Touch(touch))) => *touch,
        other => panic!("应当是一次触控：{other:?}"),
    }
}

#[test]
fn a_finger_down_moving_and_up_is_told_in_the_proportions_of_the_picture() {
    let mut driven = showing();
    let one = |x, y| Some((x, y));
    assert_eq!(
        acted(&mut driven, Action::DOWN, one(100, 50), None),
        [began(0, 100, 50)]
    );
    assert_eq!(
        acted(&mut driven, Action::MOVE, one(110, 50), None),
        [moved(0, 110, 50)]
    );
    assert!(
        acted(&mut driven, Action::MOVE, one(110, 50), None).is_empty(),
        "位置没有变化时不报告"
    );
    // 抬起的位置与此前不同时，先移动到该处。
    assert_eq!(
        acted(&mut driven, Action::UP, one(120, 50), None),
        [moved(0, 120, 50), ended(0, 120, 50)]
    );

    assert_eq!(
        acted(&mut driven, Action::DOWN, one(0, 0), None),
        [began(0, 0, 0)]
    );
    assert_eq!(
        acted(&mut driven, Action::UP, one(0, 0), None),
        [ended(0, 0, 0)]
    );

    // 画面的两端分别是比例的两端。
    let corner = acted(&mut driven, Action::DOWN, one(1279, 719), None);
    let Some(SinkNotice::Feedback(Feedback::Input(Input::Touch(touch)))) = corner.first() else {
        panic!("应当报告按下：{corner:?}");
    };
    assert_eq!(
        (touch.point.x, touch.point.y),
        (Ratio(65_535), Ratio(65_535))
    );
    assert!(driven.said_nothing(), "触控不引出发往车机的消息");
}

#[test]
fn coordinates_outside_the_picture_are_taken_at_its_edge() {
    let mut driven = showing();
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((-5, 5000)), None),
        [began(0, 0, 719)]
    );
    assert_eq!(
        acted(&mut driven, Action::MOVE, Some((70_000, -1)), None),
        [moved(0, 1279, 0)]
    );
    assert_eq!(
        acted(&mut driven, Action::UP, Some((i32::MAX, i32::MIN)), None),
        [ended(0, 1279, 0)]
    );
}

#[test]
fn the_proportions_follow_the_picture_that_was_told() {
    let mut driven = Driven::new();
    driven.projecting(800, 480);
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((400, 240)), None),
        [touched_in((800, 480), 0, Phase::Began, 400, 240)]
    );
    assert_ne!(
        touched_in((800, 480), 0, Phase::Began, 400, 240),
        began(0, 400, 240)
    );
}

#[test]
fn a_second_finger_joins_and_leaves_with_the_code_that_names_it() {
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    // 第二根手指按下：消息中是当时的两个触点，第一根没有变化。
    assert_eq!(
        acted(
            &mut driven,
            Action::ANOTHER_DOWN | ANOTHER,
            Some((100, 50)),
            Some((400, 300))
        ),
        [began(1, 400, 300)]
    );
    assert_eq!(
        acted(&mut driven, Action::MOVE, Some((110, 50)), Some((410, 300))),
        [moved(0, 110, 50), moved(1, 410, 300)]
    );
    // 抬起的是动作码中序号所指的触点；另一个触点的位置仍然更新。
    assert_eq!(
        acted(
            &mut driven,
            Action::ANOTHER_UP | ANOTHER,
            Some((120, 50)),
            Some((410, 310))
        ),
        [moved(0, 120, 50), moved(1, 410, 310), ended(1, 410, 310)]
    );
    assert_eq!(
        acted(&mut driven, Action::UP, Some((120, 50)), None),
        [ended(0, 120, 50)]
    );

    // 序号为零时抬起的是第一个触点，第二个仍处于按下状态。
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    acted(
        &mut driven,
        Action::ANOTHER_DOWN | ANOTHER,
        Some((100, 50)),
        Some((400, 300)),
    );
    assert_eq!(
        acted(
            &mut driven,
            Action::ANOTHER_UP,
            Some((100, 50)),
            Some((400, 300))
        ),
        [ended(0, 100, 50)]
    );
    assert_eq!(
        acted(&mut driven, Action::MOVE, None, Some((401, 300))),
        [moved(1, 401, 300)]
    );
    // 序号超出消息中的触点时没有触点抬起，各个触点的位置仍然更新。
    assert_eq!(
        acted(
            &mut driven,
            Action::ANOTHER_UP | 5 << 8,
            None,
            Some((402, 300))
        ),
        [moved(1, 402, 300)]
    );
}

#[test]
fn an_up_or_a_cancel_lifts_every_finger_that_is_down() {
    for (code, phase) in [
        (Action::UP, Phase::Ended),
        (Action::CANCEL, Phase::Cancelled),
    ] {
        let mut driven = showing();
        acted(&mut driven, Action::DOWN, Some((100, 50)), None);
        acted(
            &mut driven,
            Action::ANOTHER_DOWN | ANOTHER,
            Some((100, 50)),
            Some((400, 300)),
        );
        // 消息中只有第一个触点：第二根手指在它最后的位置离开。
        assert_eq!(
            acted(&mut driven, code, Some((100, 50)), None),
            [touched(0, phase, 100, 50), touched(1, phase, 400, 300)]
        );
        assert!(
            acted(&mut driven, code, Some((100, 50)), None).is_empty(),
            "没有手指按下时不报告"
        );
    }
}

#[test]
fn a_finger_missing_from_what_the_car_lists_is_lifted() {
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    acted(
        &mut driven,
        Action::ANOTHER_DOWN | ANOTHER,
        Some((100, 50)),
        Some((400, 300)),
    );
    // 移动的消息中只剩第一个触点：第二根手指已经离开。
    assert_eq!(
        acted(&mut driven, Action::MOVE, Some((105, 50)), None),
        [ended(1, 400, 300), moved(0, 105, 50)]
    );
    // 按下的消息中没有任何触点：全部离开。
    assert_eq!(
        acted(&mut driven, Action::DOWN, None, None),
        [ended(0, 105, 50)]
    );
}

#[test]
fn a_lift_without_a_press_is_not_told_and_a_second_press_is_a_move() {
    let mut driven = showing();
    assert!(acted(&mut driven, Action::UP, Some((10, 10)), None).is_empty());
    assert!(acted(&mut driven, Action::CANCEL, Some((10, 10)), None).is_empty());
    // 抬起的触点并未按下：其余的触点仍然按下，该触点的抬起不报告。
    assert_eq!(
        acted(
            &mut driven,
            Action::ANOTHER_UP | ANOTHER,
            Some((10, 10)),
            Some((20, 20))
        ),
        [began(0, 10, 10)]
    );
    assert_eq!(
        acted(&mut driven, Action::CANCEL, None, None),
        [cancelled(0, 10, 10)]
    );
    assert!(gesture(&mut driven, car::UP, (10, 10)).is_empty());

    // 已按下的手指再次「按下」：位置有变时是移动，没有变化时不报告。
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((100, 50)), None),
        [began(0, 100, 50)]
    );
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((130, 50)), None),
        [moved(0, 130, 50)]
    );
    assert!(acted(&mut driven, Action::DOWN, Some((130, 50)), None).is_empty());
}

#[test]
fn a_code_that_is_no_touch_is_passed_over() {
    let mut driven = showing();
    for code in [4, 7, 77, 0xFF] {
        assert!(
            acted(&mut driven, code, Some((100, 50)), None).is_empty(),
            "{code}"
        );
        assert!(all(&mut driven, code, &[(0, 100, 50)]).is_empty(), "{code}");
    }
    // 此后的触控不受影响。
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((100, 50)), None),
        [began(0, 100, 50)]
    );
}

#[test]
fn the_form_with_all_contacts_names_each_finger_by_its_own_number() {
    let mut driven = showing();
    assert_eq!(
        all(&mut driven, Action::DOWN, &[(7, 100, 50)]),
        [began(7, 100, 50)]
    );
    assert_eq!(
        all(
            &mut driven,
            Action::ANOTHER_DOWN | ANOTHER,
            &[(7, 100, 50), (2, 400, 300)]
        ),
        [began(2, 400, 300)]
    );
    assert_eq!(
        all(&mut driven, Action::MOVE, &[(7, 101, 50), (2, 401, 300)]),
        [moved(7, 101, 50), moved(2, 401, 300)]
    );
    // 抬起的是消息中序号为零的触点，即 7 号。
    assert_eq!(
        all(
            &mut driven,
            Action::ANOTHER_UP,
            &[(7, 105, 50), (2, 401, 300)]
        ),
        [moved(7, 105, 50), ended(7, 105, 50)]
    );
    assert_eq!(
        all(&mut driven, Action::UP, &[(2, 401, 310)]),
        [moved(2, 401, 310), ended(2, 401, 310)]
    );

    // 十根手指均可同时按下。
    let ten: Vec<(u8, u16, u16)> = (0..10).map(|id| (id, 10 * u16::from(id) + 5, 30)).collect();
    let down = all(&mut driven, Action::DOWN, &ten);
    assert_eq!(down.len(), 10);
    assert_eq!(down[9], began(9, 95, 30));
    let lifted = all(&mut driven, Action::CANCEL, &[]);
    assert_eq!(lifted.len(), 10);
    assert_eq!(lifted[0], cancelled(0, 5, 30));
}

#[test]
fn contacts_beyond_the_ten_fingers_or_given_twice_are_passed_over() {
    let mut driven = showing();
    // 编号不小于 10 的触点、重复的编号：前者略去，后者取第一次给出的位置。
    assert_eq!(
        all(
            &mut driven,
            Action::DOWN,
            &[(3, 100, 50), (3, 200, 60), (10, 300, 70), (255, 1, 1)]
        ),
        [began(3, 100, 50)]
    );
    // 序号按消息中保留下来的触点计。
    assert_eq!(
        all(&mut driven, Action::ANOTHER_UP, &[(10, 0, 0), (3, 100, 50)]),
        [ended(3, 100, 50)]
    );
}

#[test]
fn the_gestures_the_car_recognises_are_a_press_a_move_and_a_lift() {
    let mut driven = showing();
    assert_eq!(
        gesture(&mut driven, car::DOWN, (100, 50)),
        [began(0, 100, 50)]
    );
    assert_eq!(
        gesture(&mut driven, car::MOVE, (110, 55)),
        [moved(0, 110, 55)]
    );
    // 长按的消息在手指停留时发出：手指已按下，位置没有变化时不报告。
    assert!(gesture(&mut driven, car::LONG_PRESS, (110, 55)).is_empty());
    assert_eq!(
        gesture(&mut driven, car::UP, (120, 55)),
        [moved(0, 120, 55), ended(0, 120, 55)]
    );
    assert_eq!(
        (car::DOWN, car::UP, car::MOVE),
        (0x0006_8002, 0x0006_8003, 0x0006_8004)
    );

    // 没有按下的消息在前时，移动与长按均视为按下。
    assert_eq!(
        gesture(&mut driven, car::MOVE, (10, 10)),
        [began(0, 10, 10)]
    );
    assert_eq!(gesture(&mut driven, car::UP, (10, 10)), [ended(0, 10, 10)]);
    assert_eq!(
        gesture(&mut driven, car::LONG_PRESS, (20, 20)),
        [began(0, 20, 20)]
    );
    assert_eq!(gesture(&mut driven, car::UP, (20, 20)), [ended(0, 20, 20)]);
}

#[test]
fn a_click_is_a_press_and_a_lift_at_once() {
    let mut driven = showing();
    for id in [car::CLICK, car::DOUBLE_CLICK] {
        assert_eq!(
            gesture(&mut driven, id, (640, 360)),
            [began(0, 640, 360), ended(0, 640, 360)],
            "{id:#x}"
        );
    }
    assert_eq!((car::CLICK, car::DOUBLE_CLICK), (0x0006_8005, 0x0006_8006));

    // 手指已处于按下状态时，点击是在该处抬起。
    gesture(&mut driven, car::DOWN, (100, 50));
    assert_eq!(
        gesture(&mut driven, car::CLICK, (100, 50)),
        [ended(0, 100, 50)]
    );
    gesture(&mut driven, car::DOWN, (100, 50));
    assert_eq!(
        gesture(&mut driven, car::CLICK, (300, 50)),
        [moved(0, 300, 50), ended(0, 300, 50)]
    );
}

#[test]
fn the_beginning_of_a_gesture_and_messages_that_do_not_read_are_passed_over() {
    let mut driven = showing();
    assert!(gesture(&mut driven, car::BEGIN, (100, 50)).is_empty());
    assert!(gesture(&mut driven, 0x0006_8009, (100, 50)).is_empty());

    // 正文不合格式的消息被略过，连接不受影响。
    let unreadable: [(u32, &[u8]); 8] = [
        (car::ACTION, &[0x0B]),
        (car::ACTION, &[]),
        (car::CONTACTS, &[0, 0, 0]),
        (car::CONTACTS, &[0, 0, 0, 0, 1, 2]),
        (car::DOWN, &[0x0B]),
        (car::UP, &[0x0B]),
        (car::CLICK, &[0x0B]),
        (car::KEY, &[0x0B]),
    ];
    for (id, body) in unreadable {
        let outputs = driven.say(Channel::Touch, id, body);
        assert!(outputs.is_empty(), "{id:#x} {body:?}：{outputs:?}");
    }
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((100, 50)), None),
        [began(0, 100, 50)]
    );
}

#[test]
fn touches_are_not_heeded_before_the_picture_is_told_but_keys_are() {
    let mut driven = Driven::new();
    driven.offered(1280, 720);
    assert!(acted(&mut driven, Action::DOWN, Some((100, 50)), None).is_empty());
    assert!(all(&mut driven, Action::DOWN, &[(0, 100, 50)]).is_empty());
    assert!(gesture(&mut driven, car::CLICK, (100, 50)).is_empty());
    // 按键不需要换算坐标。
    assert_eq!(pressed(&mut driven, key::HOME), keyed(Key::Home));

    // 画面的大小告知车机之后，此前的触控没有留下痕迹。
    driven.command(SinkRequest::Start(plan(1280, 720)));
    assert!(acted(&mut driven, Action::UP, Some((100, 50)), None).is_empty());
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((100, 50)), None),
        [began(0, 100, 50)]
    );
}

#[test]
fn each_key_of_the_car_is_a_press_and_a_release() {
    let mut driven = showing();
    let keys = [
        (key::HOME, Key::Home),
        (key::BACK, Key::Back),
        (key::SELECT, Key::Select),
        (key::LEFT, Key::Left),
        (key::RIGHT, Key::Right),
        (key::UP, Key::Up),
        (key::DOWN, Key::Down),
        (key::VOLUME_UP, Key::VolumeUp),
        (key::VOLUME_DOWN, Key::VolumeDown),
        (key::MUTE, Key::Mute),
        (key::PLAY, Key::Play),
        (key::STOP, Key::Stop),
        (key::NEXT_TRACK, Key::Next),
        (key::PREVIOUS_TRACK, Key::Previous),
        (key::VOICE, Key::Voice),
        (key::CALL, Key::Call),
        (key::HANG_UP, Key::HangUp),
    ];
    for (code, key) in keys {
        assert_eq!(pressed(&mut driven, code), keyed(key), "{code:#x}");
    }
    // 未知的键码被略过。
    for code in [0, 0x22, 0x99, u32::MAX] {
        assert!(pressed(&mut driven, code).is_empty(), "{code:#x}");
    }
    assert!(driven.said_nothing());
}

#[test]
fn the_two_focus_keys_are_one_step_of_the_knob() {
    let mut driven = showing();
    let turned = |turn| [SinkNotice::Feedback(Feedback::Input(Input::Rotary(turn)))];
    assert_eq!(
        pressed(&mut driven, key::NEXT_ITEM),
        turned(Turn::Clockwise)
    );
    assert_eq!(
        pressed(&mut driven, key::PREVIOUS_ITEM),
        turned(Turn::CounterClockwise)
    );
}

#[test]
fn fingers_still_down_are_let_go_when_the_car_pauses() {
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    acted(
        &mut driven,
        Action::ANOTHER_DOWN | ANOTHER,
        Some((100, 50)),
        Some((400, 300)),
    );
    let outputs = notices(&driven.say(Channel::Command, car::PAUSE, &[]));
    let hidden = SinkNotice::Feedback(Feedback::Presence(Presence::Hidden));
    assert_eq!(
        outputs,
        [cancelled(0, 100, 50), cancelled(1, 400, 300), hidden]
    );
    // 已被放开的手指此后的抬起不再报告。
    assert!(acted(&mut driven, Action::UP, Some((100, 50)), None).is_empty());
}

#[test]
fn fingers_still_down_are_let_go_when_the_picture_is_told_anew() {
    // 车机再次报告显示区域：画面的大小重新告知，此前按下的手指被放开。
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    let outputs = notices(&driven.screen(1280, 720));
    assert_eq!(outputs, [cancelled(0, 100, 50)]);
    assert_eq!(driven.said(Channel::Command).len(), 1);
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((100, 50)), None),
        [began(0, 100, 50)]
    );

    // 车机报告另一种显示区域：先放开手指，再报告能力。
    let outputs = notices(&driven.screen(800, 480));
    assert_eq!(outputs[0], cancelled(0, 100, 50));
    assert!(matches!(outputs[1], SinkNotice::Offer(_)));
    assert_eq!(outputs.len(), 2);

    // 会话下达画面不同的计划（尚未有画面交给车机）：同样放开。
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    let outputs = notices(&driven.command(SinkRequest::Start(plan(800, 480))));
    assert_eq!(outputs, [cancelled(0, 100, 50)]);
    assert_eq!(
        acted(&mut driven, Action::DOWN, Some((400, 240)), None),
        [touched_in((800, 480), 0, Phase::Began, 400, 240)]
    );
}

#[test]
fn a_car_that_leaves_with_fingers_down_leaves_nothing_behind() {
    let mut driven = showing();
    acted(&mut driven, Action::DOWN, Some((100, 50)), None);
    let outputs = driven.close(Channel::Touch);
    assert_eq!(closed(&outputs).len(), 5);
    // 下一次连接中的第一次触控是一次按下。
    driven.projecting(1280, 720);
    assert_eq!(
        acted(&mut driven, Action::MOVE, Some((100, 50)), None),
        [began(0, 100, 50)]
    );
}

#[test]
fn whatever_the_car_sends_each_finger_goes_down_before_it_moves_and_up_once() {
    let mut rng = Rng::new(31);
    for _ in 0..200 {
        let mut driven = showing();
        let mut down = [false; 10];
        for _ in 0..200 {
            let at = |rng: &mut Rng| (rng.below(1400) as i32 - 60, rng.below(800) as i32 - 40);
            let codes = [0, 1, 2, 3, 5, 6, 0x105, 0x106, 0x206, 9];
            let code = codes[rng.below(10) as usize];
            let noticed = match rng.below(8) {
                0..=2 => {
                    let first = (rng.below(4) > 0).then(|| at(&mut rng));
                    let second = (rng.below(2) > 0).then(|| at(&mut rng));
                    acted(&mut driven, code, first, second)
                }
                3 | 4 => {
                    let contacts: Vec<(u8, u16, u16)> = (0..rng.below(4))
                        .map(|_| {
                            let id = rng.below(12) as u8;
                            (id, rng.below(1300) as u16, rng.below(730) as u16)
                        })
                        .collect();
                    all(&mut driven, code, &contacts)
                }
                5 | 6 => {
                    let ids = [
                        car::DOWN,
                        car::UP,
                        car::MOVE,
                        car::CLICK,
                        car::DOUBLE_CLICK,
                        car::LONG_PRESS,
                    ];
                    let id = ids[rng.below(6) as usize];
                    let spot = at(&mut rng);
                    gesture(&mut driven, id, spot)
                }
                _ => {
                    let id = [car::PAUSE, car::START, car::RESET][rng.below(3) as usize];
                    notices(&driven.say(Channel::Command, id, &[]))
                }
            };
            for notice in noticed {
                let SinkNotice::Feedback(Feedback::Input(Input::Touch(touch))) = notice else {
                    continue;
                };
                let finger = &mut down[usize::from(touch.pointer)];
                match touch.phase {
                    Phase::Began => assert!(!std::mem::replace(finger, true), "按下两次"),
                    Phase::Moved => assert!(*finger, "没有按下的手指在移动"),
                    Phase::Ended | Phase::Cancelled => {
                        assert!(std::mem::replace(finger, false), "没有按下的手指离开");
                    }
                }
            }
        }
        // 能力改变时，仍按下的手指全部被放开，然后才报告能力。
        let outputs = notices(&driven.screen(800, 480));
        let released = down.iter().filter(|down| **down).count();
        assert_eq!(outputs.len(), released + 1);
        let cancelled = |notice: &SinkNotice| {
            let input = SinkNotice::Feedback(Feedback::Input(Input::Touch(Touch {
                phase: Phase::Cancelled,
                ..touch_of(notice)
            })));
            input == *notice
        };
        assert!(outputs[..released].iter().all(cancelled));
        assert!(matches!(outputs[released], SinkNotice::Offer(_)));
    }
}
