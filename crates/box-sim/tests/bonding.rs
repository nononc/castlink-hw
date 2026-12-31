//! 把仿真中的连接作为配对所用的无线电：窗口开启期间前来配对的设备完成配对，关闭期间无法配对。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, End, Node, Outcome, Pairable, Proposal, Sim, Suitor};
use box_types::bonding::{Bonding, Notice, Request};
use box_types::{
    Boundary, Control, Input, InputOf, Instant, Machine, NoticeOf, Output, OutputOf, RequestOf,
    Stack, Strict,
};

const PORT: u16 = 19;
const SETTLE: Duration = Duration::from_millis(100);

/// 把一道没有通道的边界原样交给用例：命令即为要求，事件即为报告。
struct Bare<B: Boundary<Lane = Infallible>>(VecDeque<OutputOf<Self>>);

impl<B: Boundary<Lane = Infallible>> Machine for Bare<B> {
    type Down = B;
    type Up = Control<RequestOf<B>, NoticeOf<B>>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(request) => self.0.push_back(Output::Below(request)),
            Input::Below(notice) => self.0.push_back(Output::Above(notice)),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.0.pop_front()
    }
}

/// 转接盒一端的无线电，配对的边界原样交给用例。
type Radio = Stack<Strict<Pairable>, Bare<Bonding>>;

/// 一台无线电，以及它在配对窗口开启期间等待对方接入的地址。它加入时报告的可用已取走。
fn radio(sim: &mut Sim) -> (Node<Radio>, SocketAddr) {
    let radio = sim.add_node(
        "box",
        Stack::new(Strict::new(Pairable::new(PORT)), Bare(VecDeque::new())),
    );
    assert_eq!(sim.take_events(radio), [Notice::Usable(true)]);
    let at = SocketAddr::new(sim.address(radio.id()), PORT);
    (radio, at)
}

fn suitor(sim: &mut Sim, name: &str) -> Node<Strict<Suitor>> {
    sim.add_node(name, Strict::new(Suitor::new()))
}

fn propose(to: SocketAddr, name: &str) -> Proposal {
    Proposal::Pair {
        to,
        name: name.to_string(),
    }
}

fn bonded(name: &str) -> Notice {
    Notice::Bonded {
        name: name.to_string(),
    }
}

#[test]
fn a_radio_that_knows_how_many_devices_are_bonded_reports_it_before_it_is_usable() {
    let mut sim = Sim::new(7);
    let kept = Stack::new(
        Strict::new(Pairable::keeping(PORT, 2)),
        Bare(VecDeque::new()),
    );
    let radio: Node<Radio> = sim.add_node("box", kept);

    assert_eq!(
        sim.take_events(radio),
        [Notice::Bonds(2), Notice::Usable(true)]
    );
    // 此外与不报告台数的无线电相同：窗口开启期间可以配对。
    let at = SocketAddr::new(sim.address(radio.id()), PORT);
    let phone = suitor(&mut sim, "phone");
    sim.command(radio, Request::Open);
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(radio), [bonded("某人的手机")]);
}

#[test]
fn a_device_that_proposes_while_the_window_is_open_is_bonded() {
    let mut sim = Sim::new(1);
    let (radio, at) = radio(&mut sim);
    let phone = suitor(&mut sim, "phone");

    sim.command(radio, Request::Open);
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(sim.take_events(radio), [bonded("某人的手机")]);
    assert_eq!(sim.take_events(phone), [Outcome::Paired]);
    // 窗口仍然开启：何时关闭由上层决定。连接已全部关闭。
    let census = sim.census();
    assert_eq!((census.listeners, census.links), (1, 0));

    // 同一窗口内可以再有设备完成配对。
    let other = suitor(&mut sim, "other");
    sim.command(other, propose(at, "另一部手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(radio), [bonded("另一部手机")]);
    assert_eq!(sim.take_events(other), [Outcome::Paired]);
}

#[test]
fn while_the_window_is_closed_nobody_can_bond() {
    let mut sim = Sim::new(2);
    let (radio, at) = radio(&mut sim);
    let phone = suitor(&mut sim, "phone");

    // 从未开启。
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(phone), [Outcome::Refused]);

    // 开启之后关闭。
    sim.command(radio, Request::Open);
    sim.run_for(SETTLE);
    sim.command(radio, Request::Close);
    sim.run_for(SETTLE);
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(phone), [Outcome::Refused]);

    assert!(sim.take_events(radio).is_empty());
    assert_eq!(sim.census(), Default::default());
}

#[test]
fn opening_or_closing_twice_changes_nothing_and_the_window_can_be_opened_again() {
    let mut sim = Sim::new(3);
    let (radio, at) = radio(&mut sim);
    let phone = suitor(&mut sim, "phone");

    sim.command(radio, Request::Close);
    sim.command(radio, Request::Open);
    sim.command(radio, Request::Open);
    sim.run_for(SETTLE);
    assert_eq!(sim.census().listeners, 1);
    sim.command(radio, Request::Close);
    sim.command(radio, Request::Close);
    sim.run_for(SETTLE);
    assert_eq!(sim.census().listeners, 0);

    sim.command(radio, Request::Open);
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(phone), [Outcome::Paired]);
}

#[test]
fn a_device_that_has_not_given_its_name_when_the_window_closes_is_refused() {
    let mut sim = Sim::new(4);
    let (radio, at) = radio(&mut sim);
    let phone = suitor(&mut sim, "phone");
    sim.command(radio, Request::Open);
    sim.command(phone, propose(at, "某人的手机"));
    while sim.links().is_empty() {
        sim.run_for(Duration::from_micros(100));
    }
    // 名称停在途中。
    sim.stall(sim.links()[0].id, End::Acceptor);
    sim.run_for(SETTLE);

    sim.command(radio, Request::Close);
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(sim.take_events(phone), [Outcome::Refused]);
    assert!(sim.take_events(radio).is_empty());
    assert_eq!(sim.census(), Default::default());
}

#[test]
fn a_name_longer_than_the_radio_allows_is_refused() {
    let mut sim = Sim::new(5);
    let (radio, at) = radio(&mut sim);
    sim.command(radio, Request::Open);
    let longest = "n".repeat(248);
    let fits = suitor(&mut sim, "fits");
    let over = suitor(&mut sim, "over");

    sim.command(fits, propose(at, &longest));
    sim.command(over, propose(at, &format!("{longest}n")));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(sim.take_events(fits), [Outcome::Paired]);
    assert_eq!(sim.take_events(over), [Outcome::Refused]);
    assert_eq!(sim.take_events(radio), [bonded(&longest)]);
}

#[test]
fn a_connection_that_goes_away_before_the_name_is_complete_leaves_nothing_behind() {
    let mut sim = Sim::new(6);
    let (radio, at) = radio(&mut sim);
    let phone = suitor(&mut sim, "phone");
    sim.command(radio, Request::Open);
    sim.command(phone, propose(at, "某人的手机"));
    while sim.links().is_empty() {
        sim.run_for(Duration::from_micros(100));
    }

    sim.reset_link(sim.links()[0].id);
    assert!(sim.run_until_quiet(Duration::from_secs(5)));

    assert_eq!(sim.take_events(phone), [Outcome::Refused]);
    assert!(sim.take_events(radio).is_empty());
    // 此后同一台设备可以再次提出配对。
    sim.command(phone, propose(at, "某人的手机"));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(phone), [Outcome::Paired]);
    assert_eq!(sim.take_events(radio), [bonded("某人的手机")]);
}

#[test]
fn on_a_harsh_network_the_name_arrives_whole_however_it_is_cut() {
    sweep(0..40, |seed| {
        let mut sim = Sim::harsh(seed);
        let (radio, at) = radio(&mut sim);
        let phone = suitor(&mut sim, "phone");
        let name = format!("第 {seed} 部手机：{}", "名".repeat(seed as usize));

        sim.command(radio, Request::Open);
        sim.command(phone, propose(at, &name));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));

        assert_eq!(sim.take_events(radio), [bonded(&name)]);
        assert_eq!(sim.take_events(phone), [Outcome::Paired]);
    });
}
