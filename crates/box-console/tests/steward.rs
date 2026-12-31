//! 配置页与转接盒其余部分之间的一层：状态交给配置页；配对窗口的开启与各种关闭；提供配对的一层不可用时；
//! 面板的按键开启窗口或使它重新计时，面板的指示灯随窗口与配对的完成而变；
//! 使用者提出的更改稍后向上报告，此后不再办理操作；运行环境给出的运行日志原样交给配置页。

use std::time::Duration;

use box_console::page::{self, Change, Pairing, Summary, View};
use box_console::steward::{Steward, Window, GLOW, MOST_NAME, SETTLE, SHORTEST_WINDOW, WINDOW};
use box_types::bonding;
use box_types::panel::{Light, Pressed};
use box_types::{Either, Input, InputOf, Instant, Machine, Output, Strict};

/// 转接盒的命令与事件：用例自定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    /// 状态有变化：新的状态的编号。
    State(u8),
    /// 与状态无关的事件。
    Other,
}

type Watching = Strict<Steward<Order, Report>>;

fn depict(report: &Report, shown: &mut Summary) {
    match report {
        Report::State(number) => shown.headline = format!("状态 {number}"),
        Report::Other => {}
    }
}

fn at(seconds: u64) -> Instant {
    Instant::from_origin(Duration::from_secs(seconds))
}

/// 交付一项输入之后的各项动作，分开记录。
#[derive(Debug, Default, PartialEq)]
struct Acted {
    /// 交给配置页的内容。
    shown: Vec<View>,
    /// 向提供配对的一层提出的要求。
    asked: Vec<bonding::Request>,
    /// 要求面板的指示灯处于的状态。
    lit: Vec<Light>,
    /// 下达给转接盒的命令。
    ordered: Vec<Order>,
    /// 向上转报的事件。
    reported: Vec<Report>,
    /// 向上报告的更改。
    changes: Vec<Change>,
    /// 交给配置页的运行日志，每次交付的各行为一项。
    noted: Vec<Vec<String>>,
}

fn drain(steward: &mut Watching, now: Instant) -> Acted {
    let mut acted = Acted::default();
    while let Some(output) = steward.poll_output(now) {
        match output {
            Output::Below(Either::Left(order)) => acted.ordered.push(order),
            Output::Below(Either::Right(Either::Left(page::Command::Show(view)))) => {
                acted.shown.push(view);
            }
            Output::Below(Either::Right(Either::Left(page::Command::Note(lines)))) => {
                acted.noted.push(lines);
            }
            Output::Below(Either::Right(Either::Right(Either::Left(request)))) => {
                acted.asked.push(request);
            }
            Output::Below(Either::Right(Either::Right(Either::Right(light)))) => {
                acted.lit.push(light);
            }
            Output::Above(Either::Left(report)) => acted.reported.push(report),
            Output::Above(Either::Right(change)) => acted.changes.push(change),
            Output::Job(never) => match never {},
        }
    }
    acted
}

fn feed(steward: &mut Watching, now: Instant, input: InputOf<Watching>) -> Acted {
    steward.handle(now, input);
    drain(steward, now)
}

fn steward() -> Watching {
    let mut steward = Strict::new(Steward::new("样机", Some("3939"), depict));
    assert_eq!(drain(&mut steward, at(0)), Acted::default());
    steward
}

fn from_box(report: Report) -> InputOf<Watching> {
    Input::Below(Either::Left(report))
}

fn from_page(event: page::Event) -> InputOf<Watching> {
    Input::Below(Either::Right(Either::Left(event)))
}

fn from_radio(notice: bonding::Notice) -> InputOf<Watching> {
    Input::Below(Either::Right(Either::Right(Either::Left(notice))))
}

/// 使用者按了一次面板的按键。
fn press() -> InputOf<Watching> {
    Input::Below(Either::Right(Either::Right(Either::Right(Pressed))))
}

fn bonded(name: &str) -> InputOf<Watching> {
    from_radio(bonding::Notice::Bonded {
        name: name.to_string(),
    })
}

/// 提供配对的一层已报告可用。
fn usable() -> Watching {
    let mut steward = steward();
    feed(
        &mut steward,
        at(0),
        from_radio(bonding::Notice::Usable(true)),
    );
    steward
}

/// 配对窗口已在时刻 `opened` 开启。
fn open(opened: Instant) -> Watching {
    let mut steward = usable();
    feed(&mut steward, opened, from_page(page::Event::Pair));
    steward
}

fn pairing(steward: &Watching) -> Pairing {
    steward.inner().view().pairing
}

#[test]
fn at_the_start_the_page_shows_the_name_and_the_pin_no_status_and_no_way_to_pair() {
    let steward = steward();

    let expected = View {
        name: "样机".to_string(),
        status: Summary::default(),
        pairing: Pairing::Unavailable,
        bonded: None,
        pin: Some("3939".to_string()),
        caution: None,
        applying: false,
    };
    assert_eq!(*steward.inner().view(), expected);
    assert_eq!(steward.next_wake(), None);

    // 手机不经口令配对时，页面上没有口令。
    let unpaired: Watching = Strict::new(Steward::new("样机", None, depict));
    assert_eq!(unpaired.inner().view().pin, None);
}

#[test]
fn a_caution_given_at_the_start_is_part_of_what_the_page_shows_from_then_on() {
    let caution = "没有配件身份";
    let cautioned = Steward::new("样机", Some("3939"), depict).cautioned(caution);
    let mut steward: Watching = Strict::new(cautioned);

    // 起初显示的内容中即有该提醒：页面以它构造，无须另行交付。
    assert_eq!(drain(&mut steward, at(0)), Acted::default());
    assert_eq!(steward.inner().view().caution.as_deref(), Some(caution));

    // 此后每次交给配置页的内容中均有它；窗口的开启与关闭不改变它。
    let acted = feed(&mut steward, at(1), becomes(true));
    assert_eq!(acted.shown[0].caution.as_deref(), Some(caution));
    let acted = feed(&mut steward, at(2), press());
    assert_eq!(acted.shown[0].caution.as_deref(), Some(caution));
    assert_eq!(acted.asked, [bonding::Request::Open]);
    let acted = feed(&mut steward, at(3), bonded("某人的手机"));
    assert_eq!(acted.shown[0].caution.as_deref(), Some(caution));
    assert_eq!(acted.asked, [bonding::Request::Close]);

    // 没有给出时没有。
    assert_eq!(self::steward().inner().view().caution, None);
}

#[test]
fn an_event_that_tells_the_status_is_shown_and_every_event_is_passed_up() {
    let mut steward = steward();

    let acted = feed(&mut steward, at(1), from_box(Report::State(4)));
    assert_eq!(acted.reported, [Report::State(4)]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].status.headline, "状态 4");

    // 与状态无关的事件只向上转报；状态没有变化时不重复交给配置页。
    let acted = feed(&mut steward, at(2), from_box(Report::Other));
    assert_eq!(
        (acted.reported, acted.shown.len()),
        (vec![Report::Other], 0)
    );
    let acted = feed(&mut steward, at(3), from_box(Report::State(4)));
    assert_eq!(
        (acted.reported, acted.shown.len()),
        (vec![Report::State(4)], 0)
    );
    let acted = feed(&mut steward, at(4), from_box(Report::State(5)));
    assert_eq!(acted.shown[0].status.headline, "状态 5");
}

#[test]
fn a_command_from_above_goes_down_to_the_box_unchanged() {
    let mut steward = steward();

    let acted = feed(&mut steward, at(1), Input::Above(Either::Left(Order::Hold)));

    let expected = Acted {
        ordered: vec![Order::Hold],
        ..Acted::default()
    };
    assert_eq!(acted, expected);
}

#[test]
fn pairing_is_offered_only_once_the_layer_below_says_it_is_usable() {
    let mut steward = steward();

    // 得知可用之前：使用者的要求不予办理。
    let acted = feed(&mut steward, at(1), from_page(page::Event::Pair));
    assert_eq!(acted, Acted::default());
    assert_eq!(pairing(&steward), Pairing::Unavailable);

    let acted = feed(
        &mut steward,
        at(2),
        from_radio(bonding::Notice::Usable(true)),
    );
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert!(acted.asked.is_empty());
}

#[test]
fn the_window_opens_when_the_user_asks_and_closes_after_its_time() {
    let mut steward = usable();
    let opened = at(10);
    let until = opened + WINDOW;

    let acted = feed(&mut steward, opened, from_page(page::Event::Pair));
    assert_eq!(acted.asked, [bonding::Request::Open]);
    assert_eq!(acted.shown[0].pairing, Pairing::Open { until });
    assert_eq!(steward.next_wake(), Some(until));

    // 窗口开启期间再次要求开始：不重新开启，也不延长。
    let acted = feed(&mut steward, at(20), from_page(page::Event::Pair));
    assert_eq!(acted, Acted::default());
    assert_eq!(steward.next_wake(), Some(until));

    let before = opened + (WINDOW - Duration::from_millis(1));
    assert_eq!(feed(&mut steward, before, Input::Tick), Acted::default());
    let acted = feed(&mut steward, until, Input::Tick);
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert_eq!(steward.next_wake(), None);

    // 关闭之后可以再次开启，重新计时。
    let acted = feed(&mut steward, at(500), from_page(page::Event::Pair));
    assert_eq!(acted.asked, [bonding::Request::Open]);
    assert_eq!(steward.next_wake(), Some(at(500) + WINDOW));
}

#[test]
fn the_window_lasts_as_long_as_it_is_set_to_within_its_bounds() {
    assert_eq!(WINDOW, Duration::from_secs(180));
    assert_eq!(SHORTEST_WINDOW, Duration::from_secs(60));
    assert_eq!(Window::default().lasts, WINDOW);
    // 给出的时长、实际开启的时长。界限之外的取较近的一端：窗口开启的时长从不超过上限。
    for (given, lasts) in [
        (60, 60),
        (90, 90),
        (180, 180),
        (59, 60),
        (0, 60),
        (181, 180),
        (86_400, 180),
    ] {
        let window = Window {
            lasts: Duration::from_secs(given),
            ..Window::default()
        };
        let steward = Steward::new("样机", Some("3939"), depict).windowed(window);
        let mut steward: Watching = Strict::new(steward);
        assert_eq!(drain(&mut steward, at(0)), Acted::default());
        feed(
            &mut steward,
            at(0),
            from_radio(bonding::Notice::Usable(true)),
        );
        let until = at(10 + lasts);

        let acted = feed(&mut steward, at(10), from_page(page::Event::Pair));
        assert_eq!(acted.shown[0].pairing, Pairing::Open { until }, "{given}");
        assert_eq!(steward.next_wake(), Some(until), "{given}");
        let before = at(10) + (Duration::from_secs(lasts) - Duration::from_millis(1));
        assert_eq!(feed(&mut steward, before, Input::Tick), Acted::default());
        let acted = feed(&mut steward, until, Input::Tick);
        assert_eq!(acted.asked, [bonding::Request::Close], "{given}");
    }
}

/// 设定要求配对窗口自行开启的一层。
fn unprompted() -> Watching {
    let window = Window {
        unprompted: true,
        ..Window::default()
    };
    let steward = Steward::new("样机", Some("3939"), depict).windowed(window);
    let mut steward = Strict::new(steward);
    assert_eq!(drain(&mut steward, at(0)), Acted::default());
    steward
}

fn bonds(count: usize) -> InputOf<Watching> {
    from_radio(bonding::Notice::Bonds(count))
}

fn becomes(usable: bool) -> InputOf<Watching> {
    from_radio(bonding::Notice::Usable(usable))
}

#[test]
fn set_to_the_window_opens_by_itself_when_first_usable_with_no_device_bonded() {
    let mut steward = unprompted();

    // 得知台数本身不引出任何动作。
    assert_eq!(feed(&mut steward, at(1), bonds(0)), Acted::default());
    let acted = feed(&mut steward, at(2), becomes(true));
    let until = at(2) + WINDOW;
    assert_eq!(acted.asked, [bonding::Request::Open]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Open { until });
    assert_eq!(steward.next_wake(), Some(until));

    // 自行开启的窗口与使用者开启的同样关闭：到时。
    let acted = feed(&mut steward, until, Input::Tick);
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(pairing(&steward), Pairing::Closed);

    // 此后再次变为可用时不再自行开启。
    feed(&mut steward, at(300), becomes(false));
    assert_eq!(feed(&mut steward, at(301), bonds(0)), Acted::default());
    let acted = feed(&mut steward, at(302), becomes(true));
    assert_eq!(acted.asked, []);
    assert_eq!(pairing(&steward), Pairing::Closed);

    // 自行开启的窗口在完成一次配对时关闭，使用者也可以结束它。
    for closing in [bonded("手机"), from_page(page::Event::Unpair)] {
        let mut steward = unprompted();
        feed(&mut steward, at(1), bonds(0));
        feed(&mut steward, at(2), becomes(true));
        let acted = feed(&mut steward, at(30), closing);
        assert_eq!(acted.asked, [bonding::Request::Close]);
        assert_eq!(pairing(&steward), Pairing::Closed);
    }
}

#[test]
fn the_window_does_not_open_by_itself_with_a_device_bonded_or_the_count_unknown() {
    // 已有设备与本机保持配对。
    for count in [1, 2, 9] {
        let mut steward = unprompted();
        feed(&mut steward, at(1), bonds(count));
        let acted = feed(&mut steward, at(2), becomes(true));
        assert_eq!(acted.asked, [], "{count}");
        assert_eq!(pairing(&steward), Pairing::Closed);
        // 第一次可用已经过去：此后台数变为零、再次可用时同样不开启。
        feed(&mut steward, at(3), becomes(false));
        feed(&mut steward, at(4), bonds(0));
        assert_eq!(feed(&mut steward, at(5), becomes(true)).asked, []);
    }

    // 提供配对的一层没有报告过台数。
    let mut steward = unprompted();
    assert_eq!(feed(&mut steward, at(2), becomes(true)).asked, []);
    assert_eq!(pairing(&steward), Pairing::Closed);
    feed(&mut steward, at(3), bonds(0));
    assert_eq!(pairing(&steward), Pairing::Closed);

    // 第一次报告的是不可用：此后变为可用时仍是第一次可用。
    let mut steward = unprompted();
    feed(&mut steward, at(1), bonds(0));
    assert_eq!(feed(&mut steward, at(2), becomes(false)).asked, []);
    let acted = feed(&mut steward, at(3), becomes(true));
    assert_eq!(acted.asked, [bonding::Request::Open]);
}

#[test]
fn the_window_does_not_open_by_itself_unless_set_to_or_while_a_change_is_applied() {
    // 设定没有要求。
    let plain = Steward::new("样机", Some("3939"), depict).windowed(Window::default());
    let mut steward: Watching = Strict::new(plain);
    assert_eq!(drain(&mut steward, at(0)), Acted::default());
    feed(&mut steward, at(1), bonds(0));
    let acted = feed(&mut steward, at(2), becomes(true));
    assert_eq!(acted.asked, []);
    assert_eq!(pairing(&steward), Pairing::Closed);

    // 使用者已提出更改：转接盒即将重新组装，窗口不开启。
    let mut steward = unprompted();
    let change = Change::Name("新的名称".to_string());
    feed(&mut steward, at(1), from_page(page::Event::Change(change)));
    feed(&mut steward, at(1), bonds(0));
    let acted = feed(&mut steward, at(1), becomes(true));
    assert_eq!(acted.asked, []);
    assert_eq!(steward.inner().view().pairing, Pairing::Closed);
}

#[test]
fn the_window_closes_at_its_time_whatever_input_arrives_then() {
    let mut steward = open(at(10));

    let acted = feed(&mut steward, at(10) + WINDOW, from_box(Report::Other));

    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(pairing(&steward), Pairing::Closed);
}

#[test]
fn the_window_closes_when_the_user_asks() {
    let mut steward = open(at(10));

    let acted = feed(&mut steward, at(30), from_page(page::Event::Unpair));
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert_eq!(steward.next_wake(), None);

    // 窗口已关闭时要求结束：不处理。
    assert_eq!(
        feed(&mut steward, at(31), from_page(page::Event::Unpair)),
        Acted::default()
    );
}

#[test]
fn the_window_closes_once_a_device_has_bonded_and_its_name_is_shown() {
    let mut steward = open(at(10));

    let acted = feed(&mut steward, at(40), bonded("某人的手机"));

    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert_eq!(acted.shown[0].bonded.as_deref(), Some("某人的手机"));
    // 此后仅余指示灯常亮结束的时刻。
    assert_eq!(steward.next_wake(), Some(at(40) + GLOW));

    // 窗口关闭期间得知的配对同样显示，不再要求关闭。
    let acted = feed(&mut steward, at(50), bonded("另一部手机"));
    assert!(acted.asked.is_empty());
    assert_eq!(acted.shown[0].bonded.as_deref(), Some("另一部手机"));
}

#[test]
fn a_bonding_closes_the_window_at_once_and_only_the_light_lingers() {
    let mut steward = open(at(10));

    // 得知配对完成的同一次处理之内：要求关闭在先，页面显示已关闭，窗口的时刻不再保留。
    steward.handle(at(40), bonded("某人的手机"));
    assert_eq!(pairing(&steward), Pairing::Closed);
    let acted = drain(&mut steward, at(40));
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.lit, [Light::Steady]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);

    // 指示灯常亮期间窗口保持关闭，没有任何要求；常亮结束时只有指示灯熄灭。
    let during = at(40) + (GLOW - Duration::from_millis(1));
    assert_eq!(feed(&mut steward, during, Input::Tick), Acted::default());
    assert_eq!(pairing(&steward), Pairing::Closed);
    let acted = feed(&mut steward, at(40) + GLOW, Input::Tick);
    assert_eq!(
        acted,
        Acted {
            lit: vec![Light::Dark],
            ..Acted::default()
        }
    );

    // 原定的关闭时刻到达时窗口早已关闭：没有动作。
    assert_eq!(steward.next_wake(), None);
    assert_eq!(
        feed(&mut steward, at(10) + WINDOW, Input::Tick),
        Acted::default()
    );
}

#[test]
fn a_long_name_is_cut_to_what_the_page_shows() {
    let mut steward = usable();
    let long = "名".repeat(MOST_NAME + 1);

    let acted = feed(&mut steward, at(1), bonded(&long));

    let shown = acted.shown[0].bonded.clone().expect("应当显示名称");
    assert_eq!(shown, "名".repeat(MOST_NAME));

    let exact = "称".repeat(MOST_NAME);
    let acted = feed(&mut steward, at(2), bonded(&exact));
    assert_eq!(acted.shown[0].bonded.as_deref(), Some(exact.as_str()));
}

#[test]
fn when_the_layer_below_is_no_longer_usable_the_window_is_gone_without_asking() {
    let mut steward = open(at(10));

    let acted = feed(
        &mut steward,
        at(20),
        from_radio(bonding::Notice::Usable(false)),
    );

    assert!(acted.asked.is_empty(), "窗口已随之关闭：不再要求");
    assert_eq!(acted.shown[0].pairing, Pairing::Unavailable);
    assert_eq!(steward.next_wake(), None);
    // 不可用期间的要求不予办理；到原定的时刻也没有动作。
    assert_eq!(
        feed(&mut steward, at(21), from_page(page::Event::Pair)),
        Acted::default()
    );
    assert_eq!(
        feed(&mut steward, at(10) + WINDOW, Input::Tick),
        Acted::default()
    );

    // 再次可用时窗口是关闭的。
    let acted = feed(
        &mut steward,
        at(300),
        from_radio(bonding::Notice::Usable(true)),
    );
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert!(acted.asked.is_empty());
}

fn change(change: Change) -> InputOf<Watching> {
    from_page(page::Event::Change(change))
}

#[test]
fn a_change_is_reported_upwards_once_after_the_page_had_time_to_say_so() {
    for asked in [
        Change::Name("后排的屏".to_string()),
        Change::Pin("2468".to_string()),
        Change::Forget,
    ] {
        let mut steward = steward();
        let (asked_at, due) = (at(10), at(10) + SETTLE);

        // 提出之后：页面说明即将重新启动，尚未向上报告。
        let acted = feed(&mut steward, asked_at, change(asked.clone()));
        assert!(acted.changes.is_empty());
        assert_eq!(acted.shown.len(), 1);
        assert!(acted.shown[0].applying);
        // 页面上的名称与口令在重新组装之前不变。
        assert_eq!(
            (acted.shown[0].name.as_str(), acted.shown[0].pin.as_deref()),
            ("样机", Some("3939"))
        );
        assert_eq!(steward.next_wake(), Some(due));

        let before = asked_at + (SETTLE - Duration::from_millis(1));
        assert_eq!(feed(&mut steward, before, Input::Tick), Acted::default());

        let acted = feed(&mut steward, due, Input::Tick);
        let expected = Acted {
            changes: vec![asked],
            ..Acted::default()
        };
        assert_eq!(acted, expected);
        // 只报告一次；页面此后一直说明即将重新启动。
        assert_eq!(steward.next_wake(), None);
        assert_eq!(feed(&mut steward, at(100), Input::Tick), Acted::default());
        assert!(steward.inner().view().applying);
    }
}

#[test]
fn a_change_is_reported_at_its_time_whatever_input_arrives_then() {
    let mut steward = steward();
    feed(&mut steward, at(10), change(Change::Forget));

    let acted = feed(&mut steward, at(10) + SETTLE, from_box(Report::Other));

    assert_eq!(acted.changes, [Change::Forget]);
    assert_eq!(acted.reported, [Report::Other]);
}

#[test]
fn once_a_change_is_asked_no_further_operation_is_attended_to() {
    let mut steward = usable();
    feed(
        &mut steward,
        at(10),
        change(Change::Pin("2468".to_string())),
    );

    // 尚未向上报告期间与报告之后：其后的更改、开始与结束配对一概不予办理。
    for now in [at(10), at(10) + SETTLE, at(60)] {
        let acted = feed(&mut steward, now, change(Change::Forget));
        assert!(acted.asked.is_empty() && acted.shown.is_empty());
        let reported = acted.changes;
        let acted = feed(&mut steward, now, from_page(page::Event::Pair));
        assert_eq!(acted, Acted::default());
        let acted = feed(&mut steward, now, from_page(page::Event::Unpair));
        assert_eq!(acted, Acted::default());
        // 到时向上报告的是最先提出的一项。
        let due = now == at(10) + SETTLE;
        let expected = Vec::from_iter(due.then(|| Change::Pin("2468".to_string())));
        assert_eq!(reported, expected);
    }
    assert_eq!(pairing(&steward), Pairing::Closed);

    // 转接盒的命令与事件仍然原样通过，状态仍然记下。
    let acted = feed(
        &mut steward,
        at(61),
        Input::Above(Either::Left(Order::Hold)),
    );
    assert_eq!(acted.ordered, [Order::Hold]);
    let acted = feed(&mut steward, at(62), from_box(Report::State(7)));
    assert_eq!(acted.reported, [Report::State(7)]);
    assert_eq!(acted.shown[0].status.headline, "状态 7");
}

#[test]
fn a_change_closes_the_pairing_window() {
    let mut steward = open(at(10));

    let acted = feed(&mut steward, at(20), change(Change::Forget));

    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Closed);
    assert!(acted.shown[0].applying);
    // 此后唤醒的时刻是向上报告的时刻，不是窗口原定关闭的时刻。
    assert_eq!(steward.next_wake(), Some(at(20) + SETTLE));
    assert_eq!(feed(&mut steward, at(10) + WINDOW, Input::Tick).asked, []);
}

#[test]
fn what_the_environment_notes_goes_to_the_page_unchanged_whatever_else_is_going_on() {
    let lines = |lines: &[&str]| {
        lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
    };
    let note = |lines: Vec<String>| Input::Above(Either::Right(lines));
    let mut steward = usable();

    let first = lines(&["状态：等待车机", "车机尚未给出视频配置"]);
    let acted = feed(&mut steward, at(1), note(first.clone()));
    let expected = Acted {
        noted: vec![first],
        ..Acted::default()
    };
    assert_eq!(acted, expected);

    // 有更改在办理、已向上报告之后同样如此。
    feed(&mut steward, at(2), change(Change::Forget));
    let second = lines(&["配置页：忘记已配对的手机；重新启动"]);
    let acted = feed(&mut steward, at(2), note(second.clone()));
    assert_eq!(acted.noted, std::slice::from_ref(&second));
    let acted = feed(&mut steward, at(2) + SETTLE, note(second.clone()));
    assert_eq!(
        (acted.noted, acted.changes),
        (vec![second], vec![Change::Forget])
    );
}

#[test]
fn a_press_of_the_button_opens_the_window_like_the_page_does() {
    let mut steward = usable();
    let until = at(10) + WINDOW;

    let acted = feed(&mut steward, at(10), press());
    assert_eq!(acted.asked, [bonding::Request::Open]);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Open { until });
    assert_eq!(acted.lit, [Light::Blinking]);
    assert_eq!(steward.next_wake(), Some(until));

    // 按键开启的窗口同样到时关闭，指示灯随之熄灭。
    let before = at(10) + (WINDOW - Duration::from_millis(1));
    assert_eq!(feed(&mut steward, before, Input::Tick), Acted::default());
    let acted = feed(&mut steward, until, Input::Tick);
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.lit, [Light::Dark]);
    assert_eq!(pairing(&steward), Pairing::Closed);
    assert_eq!(steward.next_wake(), None);

    // 使用者在页面上结束按键开启的窗口。
    feed(&mut steward, at(500), press());
    let acted = feed(&mut steward, at(510), from_page(page::Event::Unpair));
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.lit, [Light::Dark]);
}

#[test]
fn a_press_while_the_window_is_open_starts_its_time_again() {
    let mut steward = open(at(10));

    // 不向提供配对的一层重复要求，指示灯已在闪烁；页面上的时刻随之更新。
    let acted = feed(&mut steward, at(100), press());
    let until = at(100) + WINDOW;
    assert_eq!(acted.asked, []);
    assert_eq!(acted.lit, []);
    assert_eq!(acted.shown.len(), 1);
    assert_eq!(acted.shown[0].pairing, Pairing::Open { until });
    assert_eq!(steward.next_wake(), Some(until));

    // 原先的时刻到达时窗口不关闭；自最近一次按键起经过窗口的时长才关闭。
    assert_eq!(
        feed(&mut steward, at(10) + WINDOW, Input::Tick),
        Acted::default()
    );
    let acted = feed(&mut steward, until, Input::Tick);
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.lit, [Light::Dark]);

    // 重新计时所用的是设定的时长。
    let window = Window {
        lasts: SHORTEST_WINDOW,
        ..Window::default()
    };
    let brief = Steward::new("样机", Some("3939"), depict).windowed(window);
    let mut steward: Watching = Strict::new(brief);
    assert_eq!(drain(&mut steward, at(0)), Acted::default());
    feed(&mut steward, at(0), becomes(true));
    feed(&mut steward, at(10), press());
    feed(&mut steward, at(40), press());
    assert_eq!(steward.next_wake(), Some(at(40) + SHORTEST_WINDOW));
}

#[test]
fn a_press_does_nothing_while_pairing_is_unusable_or_a_change_is_applied() {
    // 提供配对的一层从未报告可用。
    let mut steward = steward();
    assert_eq!(feed(&mut steward, at(1), press()), Acted::default());

    // 变为不可用之后。
    let mut steward = usable();
    feed(&mut steward, at(1), becomes(false));
    assert_eq!(feed(&mut steward, at(2), press()), Acted::default());
    assert_eq!(pairing(&steward), Pairing::Unavailable);

    // 使用者已提出更改：提出之后、向上报告之后均不开启。
    let mut steward = usable();
    let change = Change::Name("新的名称".to_string());
    feed(&mut steward, at(1), from_page(page::Event::Change(change)));
    assert_eq!(feed(&mut steward, at(1), press()), Acted::default());
    let acted = feed(&mut steward, at(1) + SETTLE, press());
    assert_eq!((acted.asked, acted.lit), (Vec::new(), Vec::new()));
    assert_eq!(acted.changes.len(), 1);
    assert_eq!(feed(&mut steward, at(5), press()), Acted::default());
}

#[test]
fn the_light_blinks_while_the_window_is_open_whoever_opened_it() {
    // 页面上开启。
    let mut steward = usable();
    let acted = feed(&mut steward, at(10), from_page(page::Event::Pair));
    assert_eq!(acted.lit, [Light::Blinking]);

    // 自行开启。
    let mut steward = unprompted();
    feed(&mut steward, at(1), bonds(0));
    let acted = feed(&mut steward, at(2), becomes(true));
    assert_eq!(acted.lit, [Light::Blinking]);

    // 提供配对的一层不再可用：窗口随之关闭，指示灯熄灭。
    let acted = feed(&mut steward, at(3), becomes(false));
    assert_eq!(acted.lit, [Light::Dark]);
    assert_eq!(acted.asked, []);

    // 使用者提出更改：窗口关闭，指示灯熄灭。
    let mut steward = open(at(10));
    let change = Change::Forget;
    let acted = feed(&mut steward, at(20), from_page(page::Event::Change(change)));
    assert_eq!(acted.lit, [Light::Dark]);

    // 窗口没有开启期间从不要求：起初即是熄灭。
    let mut steward = usable();
    assert_eq!(feed(&mut steward, at(1), Input::Tick).lit, []);
    assert_eq!(
        feed(&mut steward, at(2), from_box(Report::State(1))).lit,
        []
    );
}

#[test]
fn after_a_bonding_the_light_is_steady_for_a_while_and_then_dark() {
    assert_eq!(GLOW, Duration::from_secs(5));
    let mut steward = open(at(10));

    let acted = feed(&mut steward, at(30), bonded("某人的手机"));
    assert_eq!(acted.asked, [bonding::Request::Close]);
    assert_eq!(acted.lit, [Light::Steady]);
    assert_eq!(steward.next_wake(), Some(at(30) + GLOW));

    let before = at(30) + (GLOW - Duration::from_millis(1));
    assert_eq!(feed(&mut steward, before, Input::Tick), Acted::default());
    let acted = feed(&mut steward, at(30) + GLOW, Input::Tick);
    assert_eq!(acted.lit, [Light::Dark]);
    assert_eq!(acted.asked, []);
    assert_eq!(steward.next_wake(), None);
    assert_eq!(feed(&mut steward, at(100), Input::Tick), Acted::default());

    // 常亮期间窗口再次开启：改为闪烁。窗口到时关闭之后熄灭，常亮的时刻早已过去。
    let mut steward = open(at(10));
    feed(&mut steward, at(30), bonded("某人的手机"));
    let acted = feed(&mut steward, at(32), press());
    assert_eq!(acted.asked, [bonding::Request::Open]);
    assert_eq!(acted.lit, [Light::Blinking]);
    // 两个时刻之中较早的一个先到：常亮的时刻到达时指示灯仍然闪烁。
    assert_eq!(steward.next_wake(), Some(at(30) + GLOW));
    assert_eq!(
        feed(&mut steward, at(30) + GLOW, Input::Tick),
        Acted::default()
    );
    assert_eq!(steward.next_wake(), Some(at(32) + WINDOW));
    let acted = feed(&mut steward, at(32) + WINDOW, Input::Tick);
    assert_eq!(acted.lit, [Light::Dark]);

    // 常亮期间使用者结束再次开启的窗口：回到常亮，到时熄灭。
    let mut steward = open(at(10));
    feed(&mut steward, at(30), bonded("某人的手机"));
    feed(&mut steward, at(31), press());
    let acted = feed(&mut steward, at(32), from_page(page::Event::Unpair));
    assert_eq!(acted.lit, [Light::Steady]);
    let acted = feed(&mut steward, at(30) + GLOW, Input::Tick);
    assert_eq!(acted.lit, [Light::Dark]);

    // 再次完成配对时常亮的时长重新起算。
    let mut steward = open(at(10));
    feed(&mut steward, at(30), bonded("某人的手机"));
    feed(&mut steward, at(31), press());
    let acted = feed(&mut steward, at(33), bonded("另一部手机"));
    assert_eq!(acted.lit, [Light::Steady]);
    assert_eq!(steward.next_wake(), Some(at(33) + GLOW));

    // 更改待报告期间的常亮到时熄灭，更改按原定的时刻向上报告。
    let mut steward = open(at(10));
    feed(&mut steward, at(30), bonded("某人的手机"));
    let change = Change::Name("新的名称".to_string());
    feed(&mut steward, at(31), from_page(page::Event::Change(change)));
    assert_eq!(steward.next_wake(), Some(at(31) + SETTLE));
    let acted = feed(&mut steward, at(31) + SETTLE, Input::Tick);
    assert_eq!((acted.changes.len(), acted.lit), (1, Vec::new()));
    assert_eq!(steward.next_wake(), Some(at(30) + GLOW));
    let acted = feed(&mut steward, at(30) + GLOW, Input::Tick);
    assert_eq!(acted.lit, [Light::Dark]);
}
