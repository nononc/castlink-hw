//! 射频何时安静：画面开始送达时要求安静，离开投屏时要求恢复；接收的一方更换时不来回切换。

use std::time::Duration;

use box_conformance::model::status::EndReason;
use box_session::{Origin, Side};
use box_supervisor::hush::LINGER;
use box_supervisor::supervisor::{Command, Event, Phase, Status};
use box_supervisor::Hush;
use box_types::radio::Request;
use box_types::{Either, Input, Instant, Machine, Output, Strict};

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 等待两侧到齐，尚未结束过。
fn waiting(source: bool, sink: bool) -> Status {
    Status {
        phase: Phase::Waiting,
        flowing: false,
        source,
        sink,
        ended: None,
        failures: 0,
    }
}

/// 正在投屏，画面是否在送达由 `flowing` 给出。
fn projecting(flowing: bool) -> Status {
    Status {
        phase: Phase::Projecting,
        flowing,
        ..waiting(true, true)
    }
}

/// 一次投屏以 `reason` 结束之后的状态 `then`。
fn after(reason: EndReason, then: Status) -> Status {
    Status {
        ended: Some((reason, Origin::Side(Side::Sink))),
        ..then
    }
}

/// 一台决定射频何时安静的状态机：每交付一项输入，给出它向射频提出的要求。
struct Driven {
    hush: Strict<Hush>,
    /// 向上报告的事件。
    events: Vec<Event>,
    /// 向监督器下达的命令。
    commands: Vec<Command>,
}

impl Driven {
    fn new() -> Driven {
        Driven::with(Hush::new())
    }

    /// 取尽构造时的动作：构造时不提出任何要求。
    fn with(hush: Hush) -> Driven {
        let mut driven = Driven {
            hush: Strict::new(hush),
            events: Vec::new(),
            commands: Vec::new(),
        };
        assert_eq!(driven.drain(at(0)), []);
        driven
    }

    fn drain(&mut self, now: Instant) -> Vec<Request> {
        let mut asked = Vec::new();
        while let Some(output) = self.hush.poll_output(now) {
            match output {
                Output::Below(Either::Right(request)) => asked.push(request),
                Output::Below(Either::Left(command)) => self.commands.push(command),
                Output::Above(event) => self.events.push(event),
            }
        }
        asked
    }

    /// 监督器在时刻 `now` 上报状态 `status`。
    fn told(&mut self, now: Instant, status: Status) -> Vec<Request> {
        let event = Event::Status(status);
        self.hush.handle(now, Input::Below(Either::Left(event)));
        self.drain(now)
    }

    /// 时刻 `now` 已到。
    fn tick(&mut self, now: Instant) -> Vec<Request> {
        self.hush.handle(now, Input::Tick);
        self.drain(now)
    }

    /// 画面在时刻 `now` 开始送达：其前是等待与已开始的投屏。
    fn flowing(now: Instant) -> Driven {
        let mut driven = Driven::new();
        assert_eq!(driven.told(now, waiting(true, true)), []);
        assert_eq!(driven.told(now, projecting(false)), []);
        assert_eq!(driven.told(now, projecting(true)), [Request::Quiet]);
        driven
    }
}

#[test]
fn quiet_is_asked_when_the_picture_starts_to_flow() {
    let mut driven = Driven::new();

    assert_eq!(driven.told(at(0), waiting(false, false)), []);
    assert_eq!(driven.told(at(10), waiting(true, true)), []);
    // 投屏已开始而画面尚未送达：不要求安静。
    assert_eq!(driven.told(at(20), projecting(false)), []);
    assert!(!driven.hush.inner().quiet());
    assert_eq!(driven.told(at(30), projecting(true)), [Request::Quiet]);
    assert!(driven.hush.inner().quiet());
    assert_eq!(driven.hush.next_wake(), None);
}

#[test]
fn quiet_is_asked_once_however_often_the_status_changes_while_the_picture_flows() {
    let mut driven = Driven::flowing(at(0));

    let mut counted = projecting(true);
    counted.failures = 2;
    assert_eq!(driven.told(at(10), counted), []);
    assert_eq!(driven.told(at(20), projecting(true)), []);
}

#[test]
fn nothing_is_asked_while_a_peer_is_awaited_and_may_have_to_be_invited() {
    let mut driven = Driven::new();

    // 内容源一侧的对端来而复去，接收端一侧的对端始终不在：从不要求安静。
    for round in 0..3 {
        let now = at(round * 60_000);
        assert_eq!(driven.told(now, waiting(true, false)), []);
        assert_eq!(driven.told(now, waiting(false, false)), []);
    }
    assert!(!driven.hush.inner().quiet());
}

#[test]
fn restoring_is_asked_when_projecting_ends() {
    let mut driven = Driven::flowing(at(0));

    let left = after(EndReason::PeerClosed, waiting(true, false));
    assert_eq!(driven.told(at(5_000), left), [Request::Restore]);
    assert!(!driven.hush.inner().quiet());
    // 恢复之后再次上报状态：不重复要求。
    assert_eq!(driven.told(at(5_010), left), []);
}

#[test]
fn restoring_is_asked_at_once_when_a_failure_is_followed_by_a_rest() {
    let mut driven = Driven::flowing(at(0));

    let mut resting = after(EndReason::PeerClosed, waiting(true, true));
    resting.phase = Phase::Resting(at(2_000));
    resting.failures = 1;
    assert_eq!(driven.told(at(1_000), resting), [Request::Restore]);
}

#[test]
fn restoring_is_asked_when_the_user_holds_the_box() {
    let mut driven = Driven::flowing(at(0));

    let mut held = waiting(true, true);
    held.phase = Phase::Held;
    assert_eq!(driven.told(at(1_000), held), [Request::Restore]);
}

#[test]
fn a_replaced_receiver_that_resumes_in_time_causes_neither_restoring_nor_a_second_quiet() {
    let mut driven = Driven::flowing(at(0));

    let replaced = after(EndReason::Superseded, waiting(true, true));
    assert_eq!(driven.told(at(1_000), replaced), []);
    assert_eq!(driven.hush.next_wake(), Some(at(1_000) + LINGER));
    assert!(driven.hush.inner().quiet());
    let restarted = after(EndReason::Superseded, projecting(false));
    assert_eq!(driven.told(at(1_100), restarted), []);
    // 重新开始之后不再计时。
    assert_eq!(driven.hush.next_wake(), None);
    let resumed = after(EndReason::Superseded, projecting(true));
    assert_eq!(driven.told(at(1_500), resumed), []);
    assert_eq!(driven.tick(at(1_000) + LINGER), []);
    assert!(driven.hush.inner().quiet());
}

#[test]
fn a_replaced_receiver_that_does_not_resume_in_time_is_followed_by_restoring() {
    let mut driven = Driven::flowing(at(0));

    let replaced = after(EndReason::Superseded, waiting(true, true));
    assert_eq!(driven.told(at(1_000), replaced), []);
    // 其间状态再次上报：时限不顺延。
    assert_eq!(driven.told(at(3_000), replaced), []);
    assert_eq!(driven.hush.next_wake(), Some(at(1_000) + LINGER));
    assert_eq!(driven.tick(at(999) + LINGER), []);
    assert_eq!(driven.tick(at(1_000) + LINGER), [Request::Restore]);
    assert_eq!(driven.hush.next_wake(), None);
    assert!(!driven.hush.inner().quiet());
}

#[test]
fn both_ends_reporting_anew_while_the_receiver_is_replaced_cause_no_restoring() {
    let mut driven = Driven::flowing(at(0));

    // 更换接收的一方时，两侧的端点各自先报告不可以投屏，再报告可以。
    let replaced = |source, sink| after(EndReason::Superseded, waiting(source, sink));
    assert_eq!(driven.told(at(1_000), replaced(true, true)), []);
    assert_eq!(driven.told(at(1_001), replaced(false, true)), []);
    assert_eq!(driven.told(at(1_002), replaced(false, false)), []);
    assert_eq!(driven.told(at(1_400), replaced(false, true)), []);
    assert_eq!(driven.told(at(1_800), replaced(true, true)), []);
    // 时限自结束之时起算，不因其间的报告顺延。
    assert_eq!(driven.hush.next_wake(), Some(at(1_000) + LINGER));
    let resumed = after(EndReason::Superseded, projecting(true));
    assert_eq!(driven.told(at(2_000), resumed), []);
    assert!(driven.hush.inner().quiet());
}

#[test]
fn a_rest_or_a_hold_while_the_receiver_is_replaced_is_followed_by_restoring_at_once() {
    for phase in [Phase::Held, Phase::Resting(at(9_000))] {
        let mut driven = Driven::flowing(at(0));
        let replaced = after(EndReason::Superseded, waiting(true, true));
        assert_eq!(driven.told(at(1_000), replaced), []);

        let stopped = Status { phase, ..replaced };
        assert_eq!(driven.told(at(1_200), stopped), [Request::Restore]);
        assert_eq!(driven.hush.next_wake(), None);
    }
}

#[test]
fn a_restarted_projection_that_ends_before_its_picture_flows_is_followed_by_restoring() {
    let mut driven = Driven::flowing(at(0));

    let replaced = after(EndReason::Superseded, waiting(true, true));
    assert_eq!(driven.told(at(1_000), replaced), []);
    let restarted = after(EndReason::Superseded, projecting(false));
    assert_eq!(driven.told(at(1_100), restarted), []);
    let failed = after(EndReason::PeerClosed, waiting(true, false));
    assert_eq!(driven.told(at(9_000), failed), [Request::Restore]);
}

#[test]
fn quiet_is_asked_again_for_the_projection_after_a_restoring() {
    let mut driven = Driven::flowing(at(0));

    let left = after(EndReason::PeerClosed, waiting(true, false));
    assert_eq!(driven.told(at(5_000), left), [Request::Restore]);
    let back = after(EndReason::PeerClosed, projecting(true));
    assert_eq!(driven.told(at(9_000), back), [Request::Quiet]);
}

#[test]
fn the_time_a_replaced_receiver_may_take_can_be_set() {
    let linger = Duration::from_millis(300);
    let mut driven = Driven::with(Hush::new().lingering(linger));
    assert_eq!(driven.told(at(0), projecting(true)), [Request::Quiet]);

    let replaced = after(EndReason::Superseded, waiting(true, true));
    assert_eq!(driven.told(at(1_000), replaced), []);

    assert_eq!(driven.hush.next_wake(), Some(at(1_300)));
}

#[test]
fn commands_and_events_pass_through_unchanged_and_in_order() {
    let mut driven = Driven::new();

    let ready = Event::Session(box_session::Event::Ready {
        side: Side::Source,
        ready: true,
    });
    driven
        .hush
        .handle(at(0), Input::Below(Either::Left(ready.clone())));
    assert_eq!(driven.drain(at(0)), []);
    assert_eq!(driven.told(at(1), projecting(true)), [Request::Quiet]);
    driven.hush.handle(at(2), Input::Above(Command::Hold));
    assert_eq!(driven.drain(at(2)), []);
    driven.hush.handle(at(3), Input::Above(Command::Release));
    assert_eq!(driven.drain(at(3)), []);

    assert_eq!(driven.events, [ready, Event::Status(projecting(true))]);
    assert_eq!(driven.commands, [Command::Hold, Command::Release]);
}
