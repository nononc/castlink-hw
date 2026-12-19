//! 监督器：自上电起要求投屏，结束之后再次要求，失败之后暂缓，使用者要求停止时停止；状态的每一次变化均上报。

use std::time::Duration;

use box_conformance::fake::{maple, orchid, tulip};
use box_conformance::model::capability::{SinkOffer, SourceOffer};
use box_conformance::model::endpoint::{SinkNotice, SourceNotice};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand};
use box_conformance::model::status::{EndReason, Liveness, Progress};
use box_conformance::model::video::Size;
use box_session::{assemble, Origin, Session, Side};
use box_sim::{Rng, Sim};
use box_supervisor::supervisor::{Command, Event, Phase, Status};
use box_supervisor::{supervise, Policy, Supervisor};
use box_types::{Either, Input, InputOf, Instant, Machine, Output, Stack, Strict};

type Asked = box_session::Command;
type Told = box_session::Event;

/// 满 10 秒算稳定；失败之后暂缓 1 秒起，逐次加倍，至多 5 秒。
const POLICY: Policy = Policy {
    settled: Duration::from_secs(10),
    rest: Duration::from_secs(1),
    most_rest: Duration::from_secs(5),
};

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 一种状态。计划中没有画面的投屏自开始起画面即视为在送达。
fn status(phase: Phase, source: bool, sink: bool) -> Status {
    Status {
        phase,
        flowing: phase == Phase::Projecting,
        source,
        sink,
        ended: None,
        failures: 0,
    }
}

fn ready(side: Side, ready: bool) -> Told {
    Told::Ready { side, ready }
}

fn started() -> Told {
    let plan = box_conformance::model::capability::negotiate(
        &SinkOffer::default(),
        &SourceOffer::default(),
    );
    Told::Started(plan.expect("不要求任何内容时总能协商一致"))
}

/// 计划中有画面的一次投屏开始。
fn started_with_a_picture() -> Told {
    use box_conformance::model::capability::VideoPlan;
    use box_conformance::model::video::Codec;
    let Told::Started(mut plan) = started() else {
        panic!("是开始的事件");
    };
    plan.video = Some(VideoPlan {
        codec: Codec::H264,
        size: WIDE,
        frame_rate: 30,
    });
    Told::Started(plan)
}

/// 接收端报告第一帧画面已交给发往车机的通道。
fn first_picture() -> Told {
    Told::Progress(Progress::FirstPicture)
}

fn ended(reason: EndReason, origin: Origin) -> Told {
    Told::Ended { reason, origin }
}

const CAR_LEFT: (EndReason, Origin) = (EndReason::PeerClosed, Origin::Side(Side::Sink));
const NO_MATCH: (EndReason, Origin) = (EndReason::NegotiationFailed, Origin::Session);

/// 一台监督器：每交付一项输入，给出它对会话下达的命令与向上报告的事件。
struct Driven {
    supervisor: Strict<Supervisor>,
}

impl Driven {
    /// 构造，并取走构造时的动作。
    fn new() -> (Driven, Vec<Asked>, Vec<Event>) {
        let mut driven = Driven {
            supervisor: Strict::new(Supervisor::new(POLICY)),
        };
        let (asked, told) = driven.drain(at(0));
        (driven, asked, told)
    }

    fn drain(&mut self, now: Instant) -> (Vec<Asked>, Vec<Event>) {
        let (mut asked, mut told) = (Vec::new(), Vec::new());
        while let Some(output) = self.supervisor.poll_output(now) {
            match output {
                Output::Below(command) => asked.push(command),
                Output::Above(event) => told.push(event),
            }
        }
        (asked, told)
    }

    fn feed(&mut self, now: Instant, input: InputOf<Supervisor>) -> (Vec<Asked>, Vec<Event>) {
        self.supervisor.handle(now, input);
        self.drain(now)
    }

    /// 会话上报一项事件：给出对会话下达的命令，以及由此上报的状态（转报的事件本身不在其内）。
    fn told(&mut self, now: Instant, event: Told) -> (Vec<Asked>, Vec<Status>) {
        let (asked, mut events) = self.feed(now, Input::Below(event.clone()));
        assert_eq!(
            events.first(),
            Some(&Event::Session(event)),
            "会话的事件先于它引起的状态变化转报"
        );
        let statuses = events.split_off(1).into_iter().map(|event| match event {
            Event::Status(status) => status,
            other => panic!("此后只应当有状态：{other:?}"),
        });
        (asked, statuses.collect())
    }

    /// 使用者下达一条命令，或时刻到达：给出对会话下达的命令与上报的状态。
    fn poked(&mut self, now: Instant, input: InputOf<Supervisor>) -> (Vec<Asked>, Vec<Status>) {
        let (asked, events) = self.feed(now, input);
        let statuses = events.into_iter().map(|event| match event {
            Event::Status(status) => status,
            other => panic!("只应当有状态：{other:?}"),
        });
        (asked, statuses.collect())
    }

    fn tick(&mut self, now: Instant) -> (Vec<Asked>, Vec<Status>) {
        self.poked(now, Input::Tick)
    }

    fn command(&mut self, now: Instant, command: Command) -> (Vec<Asked>, Vec<Status>) {
        self.poked(now, Input::Above(command))
    }

    /// 两侧到齐、投屏在 `now` 开始的一台。
    fn projecting(now: Instant) -> Driven {
        let (mut driven, _, _) = Driven::new();
        driven.told(now, ready(Side::Sink, true));
        driven.told(now, ready(Side::Source, true));
        driven.told(now, started());
        driven
    }

    /// 会话报告一次投屏结束，随后两侧不再可以投屏。给出结束本身引起的命令与状态。
    fn ends(
        &mut self,
        now: Instant,
        (reason, origin): (EndReason, Origin),
    ) -> (Vec<Asked>, Vec<Status>) {
        let caused = self.told(now, ended(reason, origin));
        self.told(now, ready(Side::Source, false));
        self.told(now, ready(Side::Sink, false));
        caused
    }

    fn next_wake(&self) -> Option<Instant> {
        self.supervisor.next_wake()
    }
}

#[test]
fn from_the_start_it_asks_the_session_to_begin_and_reports_that_it_waits_for_both_sides() {
    let (driven, asked, told) = Driven::new();

    assert_eq!(asked, [Asked::Start]);
    assert_eq!(told, [Event::Status(status(Phase::Waiting, false, false))]);
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn the_status_follows_each_side_becoming_ready_and_the_projection_starting() {
    let (mut driven, _, _) = Driven::new();

    // 车机先到：此刻在等手机。
    assert_eq!(
        driven.told(at(100), ready(Side::Sink, true)),
        (vec![], vec![status(Phase::Waiting, false, true)])
    );
    assert_eq!(
        driven.told(at(200), ready(Side::Source, true)),
        (vec![], vec![status(Phase::Waiting, true, true)])
    );
    assert_eq!(
        driven.told(at(200), started()),
        (vec![], vec![status(Phase::Projecting, true, true)])
    );
    // 存活的报告只转报，状态不变。
    let doubted = Told::Liveness {
        side: Side::Sink,
        liveness: Liveness::Suspect,
    };
    assert_eq!(driven.told(at(300), doubted), (vec![], vec![]));
    assert_eq!(driven.told(at(400), started()), (vec![], vec![]));
}

/// 两侧到齐、计划中有画面的投屏在 `now` 开始的一台：画面尚未送达。
fn awaiting_the_picture(now: Instant) -> Driven {
    let (mut driven, _, _) = Driven::new();
    driven.told(now, ready(Side::Sink, true));
    driven.told(now, ready(Side::Source, true));
    let (asked, statuses) = driven.told(now, started_with_a_picture());
    let begun = Status {
        flowing: false,
        ..status(Phase::Projecting, true, true)
    };
    assert_eq!((asked, statuses), (vec![], vec![begun]));
    driven
}

#[test]
fn a_projection_with_a_picture_flows_only_once_the_first_picture_is_on_its_way() {
    let mut driven = awaiting_the_picture(at(1_000));

    // 接收端报告第一帧画面已交给发往车机的通道：画面在送达。
    let (asked, statuses) = driven.told(at(4_000), first_picture());
    assert_eq!(asked, []);
    assert_eq!(statuses, [status(Phase::Projecting, true, true)]);
    // 再次报告时状态不变。
    assert_eq!(driven.told(at(4_500), first_picture()), (vec![], vec![]));

    // 稳定的时长自画面送达起计：自开始起已满、自画面送达起不足时结束，仍计为失败。
    let (asked, statuses) = driven.ends(at(4_000 + 9_999), CAR_LEFT);
    assert_eq!(asked, []);
    let [rested] = statuses.as_slice() else {
        panic!("应当只有一次状态变化：{statuses:?}");
    };
    assert_eq!((rested.failures, rested.flowing), (1, false));
    assert_eq!(rested.phase, Phase::Resting(at(4_000 + 9_999 + 1_000)));
}

#[test]
fn a_picture_that_has_flowed_long_enough_makes_the_projection_settled() {
    let mut driven = awaiting_the_picture(at(1_000));
    driven.told(at(4_000), first_picture());
    // 再次报告不重新起算。
    driven.told(at(9_000), first_picture());

    let (asked, statuses) = driven.ends(at(4_000 + 10_000), CAR_LEFT);

    assert_eq!(asked, [Asked::Start]);
    assert_eq!(
        statuses
            .last()
            .map(|status| (status.phase, status.failures)),
        Some((Phase::Waiting, 0))
    );
}

#[test]
fn a_projection_that_ends_before_any_picture_was_on_its_way_is_a_failure() {
    let mut driven = awaiting_the_picture(at(1_000));

    // 计划已下达很久，画面始终没有送达。
    let (asked, statuses) = driven.ends(at(1_000 + 60_000), CAR_LEFT);

    assert_eq!(asked, []);
    let [rested] = statuses.as_slice() else {
        panic!("应当只有一次状态变化：{statuses:?}");
    };
    assert_eq!((rested.failures, rested.flowing), (1, false));
    assert_eq!(rested.phase, Phase::Resting(at(61_000 + 1_000)));
}

#[test]
fn a_first_picture_reported_while_nothing_is_projected_changes_nothing() {
    let (mut driven, _, _) = Driven::new();

    assert_eq!(driven.told(at(1_000), first_picture()), (vec![], vec![]));
    // 使用者要求停止之后同样如此；停止时画面不再视为在送达。
    let mut driven = awaiting_the_picture(at(1_000));
    driven.told(at(2_000), first_picture());
    let (_, statuses) = driven.command(at(3_000), Command::Hold);
    assert_eq!(
        statuses.last().map(|status| (status.phase, status.flowing)),
        Some((Phase::Held, false))
    );
    assert_eq!(driven.told(at(3_500), first_picture()), (vec![], vec![]));
}

#[test]
fn after_a_projection_that_had_settled_ends_it_asks_again_at_once() {
    let mut driven = Driven::projecting(at(0));

    // 恰好满 10 秒：不计为失败。
    let (asked, statuses) = driven.ends(at(10_000), CAR_LEFT);

    assert_eq!(asked, [Asked::Start]);
    let waiting = Status {
        ended: Some(CAR_LEFT),
        ..status(Phase::Waiting, true, true)
    };
    assert_eq!(statuses, [waiting]);
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn a_projection_that_ends_too_soon_is_a_failure_and_it_rests_before_asking_again() {
    let mut driven = Driven::projecting(at(1_000));

    // 开始之后 9.999 秒结束：计为失败，暂缓 1 秒。
    let (asked, statuses) = driven.ends(at(10_999), CAR_LEFT);
    assert_eq!(asked, []);
    let resting = Status {
        ended: Some(CAR_LEFT),
        failures: 1,
        ..status(Phase::Resting(at(11_999)), true, true)
    };
    assert_eq!(statuses, [resting]);
    assert_eq!(driven.next_wake(), Some(at(11_999)));

    // 尚未到时刻。
    assert_eq!(driven.tick(at(11_998)), (vec![], vec![]));
    assert_eq!(driven.next_wake(), Some(at(11_999)));

    let (asked, statuses) = driven.tick(at(11_999));
    assert_eq!(asked, [Asked::Start]);
    let waiting = Status {
        ended: Some(CAR_LEFT),
        failures: 1,
        ..status(Phase::Waiting, false, false)
    };
    assert_eq!(statuses, [waiting]);
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn rests_double_with_each_failure_in_a_row_up_to_the_longest() {
    let (mut driven, _, _) = Driven::new();
    let mut now = 0;
    let mut rests = Vec::new();

    for failures in 1..=6 {
        // 两侧到齐即因无法协商一致而结束，没有开始过投屏。
        driven.told(at(now), ready(Side::Sink, true));
        driven.told(at(now), ready(Side::Source, true));
        let (asked, statuses) = driven.ends(at(now), NO_MATCH);
        assert_eq!(asked, []);
        let [resting] = statuses.as_slice() else {
            panic!("应当暂缓：{statuses:?}");
        };
        assert_eq!(resting.failures, failures);
        let until = driven.next_wake().expect("暂缓期间要求唤醒");
        assert_eq!(resting.phase, Phase::Resting(until));
        rests.push(until.saturating_duration_since(at(now)).as_millis());

        now = until.saturating_duration_since(at(0)).as_millis() as u64;
        assert_eq!(driven.tick(at(now)).0, [Asked::Start]);
    }

    assert_eq!(rests, [1_000, 2_000, 4_000, 5_000, 5_000, 5_000]);
}

#[test]
fn a_side_leaving_before_any_projection_started_neither_counts_nor_clears_the_failures() {
    let (mut driven, _, _) = Driven::new();
    driven.told(at(0), ready(Side::Sink, true));
    driven.told(at(0), ready(Side::Source, true));
    driven.ends(at(0), NO_MATCH);
    driven.tick(at(1_000));

    // 手机到来后又离开，车机一直不在：立即再次要求开始，连续失败的次数不变。
    driven.told(at(2_000), ready(Side::Source, true));
    let phone_left = (EndReason::PeerClosed, Origin::Side(Side::Source));
    let (asked, statuses) = driven.told(at(3_000), ended(phone_left.0, phone_left.1));
    assert_eq!(asked, [Asked::Start]);
    let waiting = Status {
        ended: Some(phone_left),
        failures: 1,
        ..status(Phase::Waiting, true, false)
    };
    assert_eq!(statuses, [waiting]);

    // 下一次失败在此前的次数之上累计：暂缓 2 秒。
    driven.told(at(3_000), ready(Side::Source, false));
    driven.told(at(4_000), ready(Side::Sink, true));
    driven.told(at(4_000), ready(Side::Source, true));
    driven.told(at(4_000), started());
    driven.ends(at(5_000), CAR_LEFT);
    assert_eq!(driven.next_wake(), Some(at(7_000)));
}

#[test]
fn a_projection_that_settles_clears_the_failures() {
    let mut driven = Driven::projecting(at(0));
    driven.ends(at(100), CAR_LEFT);
    driven.tick(at(1_100));
    driven.told(at(1_200), ready(Side::Sink, true));
    driven.told(at(1_200), ready(Side::Source, true));
    driven.told(at(1_200), started());

    let (asked, statuses) = driven.ends(at(60_000), CAR_LEFT);

    assert_eq!(asked, [Asked::Start]);
    assert_eq!(statuses.last().map(|status| status.failures), Some(0));

    // 此后的第一次失败重新自 1 秒起暂缓。
    driven.told(at(61_000), ready(Side::Sink, true));
    driven.told(at(61_000), ready(Side::Source, true));
    driven.told(at(61_000), started());
    driven.ends(at(62_000), CAR_LEFT);
    assert_eq!(driven.next_wake(), Some(at(63_000)));
}

/// 车机主动要求停止。
const CAR_ASKED: (EndReason, Origin) = (EndReason::Requested, Origin::Side(Side::Sink));
/// 另一个接收端取代了正在接收的一方。
const TAKEN_OVER: (EndReason, Origin) = (EndReason::Superseded, Origin::Side(Side::Sink));

#[test]
fn a_peer_that_asks_to_stop_or_a_sink_that_is_superseded_is_no_failure_however_soon() {
    for ending in [CAR_ASKED, TAKEN_OVER] {
        // 画面送达不足 10 秒。
        let mut driven = Driven::projecting(at(1_000));
        let (asked, statuses) = driven.ends(at(2_000), ending);
        assert_eq!(asked, [Asked::Start]);
        let waiting = Status {
            ended: Some(ending),
            ..status(Phase::Waiting, true, true)
        };
        assert_eq!(statuses, [waiting]);
        assert_eq!(driven.next_wake(), None);

        // 画面始终没有送达。
        let mut driven = awaiting_the_picture(at(1_000));
        let (asked, statuses) = driven.ends(at(2_000), ending);
        assert_eq!(asked, [Asked::Start]);
        assert_eq!(statuses, [waiting]);
    }
}

#[test]
fn an_ending_that_is_no_failure_clears_the_failures_only_after_a_settled_projection() {
    for ending in [CAR_ASKED, TAKEN_OVER] {
        let failed_once = |until: u64| {
            let mut driven = Driven::projecting(at(0));
            driven.ends(at(100), CAR_LEFT);
            driven.tick(at(1_100));
            driven.told(at(1_200), ready(Side::Sink, true));
            driven.told(at(1_200), ready(Side::Source, true));
            driven.told(at(1_200), started());
            let (asked, statuses) = driven.ends(at(until), ending);
            assert_eq!(asked, [Asked::Start]);
            statuses.last().map(|status| status.failures)
        };

        // 开始之后 9.999 秒：既不计为失败，也不清零。
        assert_eq!(failed_once(11_199), Some(1));
        // 恰好满 10 秒。
        assert_eq!(failed_once(11_200), Some(0));
    }
}

#[test]
fn held_it_stops_the_session_and_asks_for_nothing_until_released() {
    let mut driven = Driven::projecting(at(0));

    let (asked, statuses) = driven.command(at(20_000), Command::Hold);
    assert_eq!(asked, [Asked::Stop]);
    assert_eq!(statuses, [status(Phase::Held, true, true)]);

    // 会话随之报告结束：记下原因，不再要求开始，也不计为失败。
    let requested = (EndReason::Requested, Origin::Session);
    let (asked, statuses) = driven.ends(at(20_000), requested);
    assert_eq!(asked, []);
    let held = Status {
        ended: Some(requested),
        ..status(Phase::Held, true, true)
    };
    assert_eq!(statuses, [held]);
    assert_eq!(driven.next_wake(), None);

    // 已停止时再次要求停止：不处理。
    assert_eq!(driven.command(at(21_000), Command::Hold), (vec![], vec![]));
    // 两侧在此期间重新可以投屏：不开始。
    assert_eq!(driven.told(at(22_000), ready(Side::Sink, true)).0, []);
    assert_eq!(driven.tick(at(30_000)), (vec![], vec![]));

    let (asked, statuses) = driven.command(at(40_000), Command::Release);
    assert_eq!(asked, [Asked::Start]);
    assert_eq!(
        statuses.last().map(|status| status.phase),
        Some(Phase::Waiting)
    );
    // 未停止时撤回：不处理。
    assert_eq!(
        driven.command(at(41_000), Command::Release),
        (vec![], vec![])
    );
}

#[test]
fn held_while_waiting_it_stops_the_session_and_held_while_resting_it_only_gives_up_the_rest() {
    // 等待两侧到齐时被要求停止：会话已被要求开始，须要求它停止。
    let (mut driven, _, _) = Driven::new();
    let (asked, statuses) = driven.command(at(500), Command::Hold);
    assert_eq!(asked, [Asked::Stop]);
    assert_eq!(statuses, [status(Phase::Held, false, false)]);

    // 暂缓期间被要求停止：会话此刻没有被要求开始，不必要求它停止；到原定的时刻也不再开始。
    let mut driven = Driven::projecting(at(0));
    driven.ends(at(100), CAR_LEFT);
    let (asked, statuses) = driven.command(at(500), Command::Hold);
    assert_eq!(asked, []);
    assert_eq!(
        statuses.last().map(|status| status.phase),
        Some(Phase::Held)
    );
    assert_eq!(driven.next_wake(), None);
    assert_eq!(driven.tick(at(1_100)), (vec![], vec![]));

    // 撤回之后立即要求开始，不补足余下的暂缓。
    assert_eq!(
        driven.command(at(1_200), Command::Release).0,
        [Asked::Start]
    );
}

/// 会话与监督器叠在一起，下方是两个端点的边界。
type Stacked = Strict<Stack<Session, Supervisor>>;

fn offering(side: Side) -> InputOf<Stack<Session, Supervisor>> {
    match side {
        Side::Source => Input::Below(Either::Left(SourceNotice::Offer(SourceOffer::default()))),
        Side::Sink => Input::Below(Either::Right(SinkNotice::Offer(SinkOffer::default()))),
    }
}

fn leaving(side: Side, reason: EndReason) -> InputOf<Stack<Session, Supervisor>> {
    match side {
        Side::Source => Input::Below(Either::Left(SourceNotice::Ended(reason))),
        Side::Sink => Input::Below(Either::Right(SinkNotice::Ended(reason))),
    }
}

/// 取尽动作，只留下向上报告的事件。
fn reported(stacked: &mut Stacked, now: Instant) -> Vec<Event> {
    let outputs = std::iter::from_fn(|| stacked.poll_output(now));
    outputs
        .filter_map(|output| match output {
            Output::Above(event) => Some(event),
            Output::Below(_) => None,
        })
        .collect()
}

/// 交付一项输入，给出由此向上报告的事件。
fn fed(
    stacked: &mut Stacked,
    now: Instant,
    input: InputOf<Stack<Session, Supervisor>>,
) -> Vec<Event> {
    stacked.handle(now, input);
    reported(stacked, now)
}

#[test]
fn over_a_real_session_the_projection_comes_back_by_itself_after_the_car_returns() {
    let mut stacked: Stacked = Strict::new(Stack::new(Session::new(), Supervisor::new(POLICY)));
    reported(&mut stacked, at(0));

    fed(&mut stacked, at(100), offering(Side::Sink));
    let events = fed(&mut stacked, at(200), offering(Side::Source));
    assert_eq!(
        events.last(),
        Some(&Event::Status(status(Phase::Projecting, true, true)))
    );

    // 车机在投屏满 10 秒之后离开：会话结束，监督器立即再次要求开始；手机一侧被要求停止后重新报告能力。
    fed(
        &mut stacked,
        at(20_000),
        leaving(Side::Sink, EndReason::PeerClosed),
    );
    let events = fed(&mut stacked, at(20_000), offering(Side::Source));
    let waiting = Status {
        ended: Some(CAR_LEFT),
        ..status(Phase::Waiting, true, false)
    };
    assert_eq!(events.last(), Some(&Event::Status(waiting)));

    // 车机返回：没有任何人下达命令，投屏重新开始。
    let events = fed(&mut stacked, at(25_000), offering(Side::Sink));
    let projecting = Status {
        ended: Some(CAR_LEFT),
        ..status(Phase::Projecting, true, true)
    };
    assert_eq!(events.last(), Some(&Event::Status(projecting)));
    assert!(events.contains(&Event::Session(started())));
}

#[test]
fn whatever_the_two_sides_and_the_user_do_in_whatever_order_the_supervisor_holds_together() {
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let mut stacked: Stacked = Strict::new(Stack::new(Session::new(), Supervisor::new(POLICY)));
        let mut now = at(0);
        // 最近一次上报的状态：构造之后上报的是等待两侧到齐。
        let initial = reported(&mut stacked, now);
        assert_eq!(statuses(&initial), [status(Phase::Waiting, false, false)]);
        let mut last = Some(status(Phase::Waiting, false, false));
        let mut held = false;
        let mut depth = 0_u32;

        for step in 0..400 {
            now = now + Duration::from_millis(rng.below(4_000));
            let side = [Side::Source, Side::Sink][rng.below(2) as usize];
            let reasons = [
                EndReason::PeerClosed,
                EndReason::Timeout,
                EndReason::AuthenticationFailed,
                EndReason::Internal,
            ];
            let input = match rng.below(8) {
                0..=2 => offering(side),
                3 => leaving(side, reasons[rng.below(4) as usize]),
                4 => Input::Above(Command::Hold),
                5 => Input::Above(Command::Release),
                _ => Input::Tick,
            };
            match input {
                Input::Above(Command::Hold) => held = true,
                Input::Above(Command::Release) => held = false,
                _ => {}
            }
            for event in fed(&mut stacked, now, input) {
                let context = format!("种子 {seed} 第 {step} 步：{event:?}");
                match event {
                    Event::Session(Told::Started(_)) => {
                        depth += 1;
                        assert!(!held, "使用者要求停止之后不应当开始投屏。{context}");
                    }
                    Event::Session(Told::Ended { .. }) => depth = depth.saturating_sub(1),
                    Event::Session(_) => {}
                    Event::Status(status) => {
                        assert_ne!(Some(status), last, "状态没有变化时不应当上报。{context}");
                        assert_eq!(status.phase == Phase::Held, held, "{context}");
                        // 使用者要求停止时状态先行改变，会话随后才报告结束。
                        let projecting = status.phase == Phase::Projecting;
                        assert_eq!(projecting, depth == 1 && !held, "{context}");
                        // 刚开始暂缓时：时长由连续失败的次数决定。此后状态的其他变化不改变到期的时刻。
                        let entered = last.map(|last| last.phase) != Some(status.phase);
                        if let (Phase::Resting(until), true) = (status.phase, entered) {
                            let doubled = POLICY.rest * (1 << (status.failures - 1).min(8));
                            let rest = until.saturating_duration_since(now);
                            assert_eq!(rest, doubled.min(POLICY.most_rest), "{context}");
                        }
                        last = Some(status);
                    }
                }
                assert!(depth <= 1, "一次投屏尚未结束，不应当再开始一次。{context}");
            }
            // 暂缓期间要求在到期时唤醒，其余时候不要求。
            let resting = matches!(last, Some(status) if matches!(status.phase, Phase::Resting(_)));
            assert_eq!(
                stacked.next_wake().is_some(),
                resting,
                "种子 {seed} 第 {step} 步"
            );
        }
    }
}

const WIDE: Size = Size {
    width: 1908,
    height: 672,
};

/// 监督器上报的事件中的各次状态。
fn statuses(events: &[Event]) -> Vec<Status> {
    let statuses = events.iter().filter_map(|event| match event {
        Event::Status(status) => Some(*status),
        Event::Session(_) => None,
    });
    statuses.collect()
}

#[test]
fn in_the_simulation_a_car_that_leaves_and_returns_is_projected_to_again_without_any_command() {
    let mut sim = Sim::new(8);
    let at_box = Sim::nth_address(2);
    let phone = sim.add_node("phone", orchid::Phone::new(at_box));
    let car = sim.add_node("car", maple::Car::new(at_box, WIDE));
    let assembled = assemble(orchid::Orchid::new(), maple::Maple::new());
    let boxed = sim.add_node("box", supervise(assembled, POLICY));

    // 没有任何人向转接盒下达命令：车机与手机各自到来，投屏开始。
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_secs(1));
    let seen = statuses(&sim.take_events(boxed));
    assert_eq!(seen.first(), Some(&status(Phase::Waiting, false, false)));
    // 计划已下达，手机尚未给出画面：画面不视为在送达。
    let begun = Status {
        flowing: false,
        ..status(Phase::Projecting, true, true)
    };
    assert_eq!(seen.last(), Some(&begun));
    assert_eq!(
        sim.take_events(car).first(),
        Some(&CarEvent::Began { size: WIDE })
    );
    // 手机给出参数集与一帧关键帧，车机收到之后，画面在送达。
    sim.command(phone, PhoneCommand::Configure(vec![0, 0, 0, 1, 0x67, 0x42]));
    let picture = PhoneCommand::Picture {
        keyframe: true,
        data: vec![0, 0, 0, 1, 0x65, 0x88],
    };
    sim.command(phone, picture);
    sim.run_for(Duration::from_secs(11));
    let seen = statuses(&sim.take_events(boxed));
    assert_eq!(seen, [status(Phase::Projecting, true, true)]);
    let shown = |event: &CarEvent| matches!(event, CarEvent::Picture { .. });
    assert!(sim.take_events(car).iter().any(shown));

    // 车机离开：监督器立即回到等待，手机仍在。
    sim.command(car, CarCommand::Leave);
    sim.run_for(Duration::from_secs(1));
    let seen = statuses(&sim.take_events(boxed));
    let last = seen.last().expect("状态有变化");
    assert_eq!(
        (last.phase, last.sink, last.failures),
        (Phase::Waiting, false, 0)
    );
    assert_eq!(last.ended, Some(CAR_LEFT));

    // 手机被告知停止之后重新接入（真实的手机自行如此），车机返回：投屏重新开始。
    sim.take_events(car);
    sim.command(phone, PhoneCommand::Join);
    sim.command(car, CarCommand::Arrive);
    sim.run_for(Duration::from_secs(1));
    let seen = statuses(&sim.take_events(boxed));
    assert_eq!(
        seen.last().map(|status| status.phase),
        Some(Phase::Projecting)
    );
    assert_eq!(
        sim.take_events(car).first(),
        Some(&CarEvent::Began { size: WIDE })
    );
}

#[test]
fn in_the_simulation_two_sides_that_cannot_agree_are_tried_again_ever_more_slowly() {
    let small = Size {
        width: 800,
        height: 480,
    };
    let hd = Size {
        width: 1280,
        height: 720,
    };
    let mut sim = Sim::new(9);
    let at_box = Sim::nth_address(2);
    // 手机只能给出一种尺寸，车机只接受另一种。
    let phone = sim.add_node("phone", tulip::Phone::new(at_box, vec![small]));
    let car = sim.add_node("car", maple::Car::new(at_box, hd));
    let assembled = assemble(tulip::Tulip::new(), maple::Maple::new());
    let boxed = sim.add_node("box", supervise(assembled, POLICY));

    // 两侧每次离开之后都立即返回。
    let mut tries = Vec::new();
    for second in 0..40 {
        sim.command(car, CarCommand::Arrive);
        sim.command(phone, PhoneCommand::Join);
        sim.run_for(Duration::from_secs(1));
        let events = sim.take_events(boxed);
        let failed = |event: &&Event| {
            matches!(
                event,
                Event::Session(Told::Ended {
                    reason: EndReason::NegotiationFailed,
                    ..
                })
            )
        };
        tries.extend(events.iter().filter(failed).map(|_| second));
        assert!(!events.contains(&Event::Session(started())));
    }

    // 没有一次投屏开始；尝试的间隔逐次拉长，40 秒之内只有寥寥数次。
    assert!(tries.len() >= 4 && tries.len() <= 12, "{tries:?}");
    let gaps: Vec<i32> = tries.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps.first() < gaps.last(), "{tries:?}");
}
