//! 把仿真中的连接作为面板：使用者接入之后得知指示灯的状态，每按一次按键转接盒一端报告一次。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Faceplate, Finger, Node, Sim, Touch};
use box_types::panel::{Light, Panel, Pressed};
use box_types::stream::{ConnId, ConnectRequest, Notice};
use box_types::{
    Boundary, Control, Input, InputOf, Instant, Machine, NoticeOf, Output, OutputOf, RequestOf,
    Segments, Stack, Strict, Top,
};
use bytes::BytesMut;

const PORT: u16 = 23;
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

/// 转接盒一端的面板，面板的边界原样交给用例。
type Fascia = Stack<Strict<Faceplate>, Bare<Panel>>;

/// 一块面板，以及它等待使用者接入的地址。
fn fascia(sim: &mut Sim) -> (Node<Fascia>, SocketAddr) {
    let fascia = sim.add_node(
        "box",
        Stack::new(Strict::new(Faceplate::new(PORT)), Bare(VecDeque::new())),
    );
    let at = SocketAddr::new(sim.address(fascia.id()), PORT);
    (fascia, at)
}

/// 一位已接入面板的使用者。看到的指示灯的状态留待用例核对。
fn user(sim: &mut Sim, name: &str, to: SocketAddr) -> Node<Strict<Finger>> {
    let user = sim.add_node(name, Strict::new(Finger::new()));
    sim.command(user, Touch::Reach { to });
    sim.run_for(SETTLE);
    user
}

#[test]
fn each_press_is_reported_once_and_the_light_is_seen_as_it_changes() {
    let mut sim = Sim::new(1);
    let (fascia, at) = fascia(&mut sim);
    let user = user(&mut sim, "user", at);
    // 接入时得知指示灯此刻的状态：起初熄灭。
    assert_eq!(sim.take_events(user), [Light::Dark]);
    assert_eq!(sim.take_events(fascia), []);

    sim.command(user, Touch::Press);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), [Pressed]);
    sim.command(user, Touch::Press);
    sim.command(user, Touch::Press);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), [Pressed, Pressed]);

    for light in [Light::Blinking, Light::Steady, Light::Dark] {
        sim.command(fascia, light);
        sim.run_for(SETTLE);
        assert_eq!(sim.take_events(user), [light]);
    }
    // 接连的几次改变按先后看到。
    sim.command(fascia, Light::Blinking);
    sim.command(fascia, Light::Steady);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(user), [Light::Blinking, Light::Steady]);
    assert_eq!(sim.take_events(fascia), []);
}

#[test]
fn a_press_made_before_reaching_the_panel_is_delivered_once_reached() {
    let mut sim = Sim::new(2);
    let (fascia, at) = fascia(&mut sim);
    let user = sim.add_node("user", Strict::new(Finger::new()));

    sim.command(user, Touch::Press);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), []);
    sim.command(user, Touch::Reach { to: at });
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), [Pressed]);
    assert_eq!(sim.take_events(user), [Light::Dark]);
}

#[test]
fn every_user_sees_the_light_and_one_who_arrives_later_sees_its_state_then() {
    let mut sim = Sim::new(3);
    let (fascia, at) = fascia(&mut sim);
    let first = user(&mut sim, "first", at);
    sim.command(fascia, Light::Blinking);
    sim.run_for(SETTLE);
    let second = user(&mut sim, "second", at);

    assert_eq!(sim.take_events(first), [Light::Dark, Light::Blinking]);
    assert_eq!(sim.take_events(second), [Light::Blinking]);
    sim.command(second, Touch::Press);
    sim.command(fascia, Light::Steady);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), [Pressed]);
    assert_eq!(sim.take_events(first), [Light::Steady]);
    assert_eq!(sim.take_events(second), [Light::Steady]);
}

#[test]
fn a_user_whose_connection_is_gone_no_longer_presses_or_sees_and_nothing_is_left_behind() {
    let mut sim = Sim::new(4);
    let (fascia, at) = fascia(&mut sim);
    let user = user(&mut sim, "user", at);
    assert_eq!(sim.take_events(user), [Light::Dark]);

    sim.reset_link(sim.links()[0].id);
    sim.run_for(SETTLE);
    sim.command(user, Touch::Press);
    sim.command(fascia, Light::Blinking);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), []);
    assert_eq!(sim.take_events(user), []);
    let census = sim.census();
    assert_eq!((census.listeners, census.links), (1, 0));

    // 无人等待的地址：接入不成，此后的按键无处可去。
    let nowhere = SocketAddr::new(at.ip(), PORT + 1);
    sim.command(user, Touch::Reach { to: nowhere });
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(fascia), []);
    assert_eq!(sim.take_events(user), []);
}

/// 某条连接上此刻待发出的字节。
fn unsent<M>(machine: &mut M, conn: ConnId) -> Vec<u8>
where
    M: Machine<Down = box_types::stream::Streams, Job = Infallible>,
    Top: box_types::Supply<box_types::LaneOf<M::Up>>,
{
    let mut out = Segments::new();
    machine.poll_transmit(Instant::ORIGIN, conn, 16, &mut out, &mut Top);
    out.parts().concat()
}

#[test]
fn neither_end_acts_on_a_connection_that_is_not_its_own() {
    let now = Instant::ORIGIN;
    let (own, other) = (ConnId(1), ConnId(2));
    let data = |conn, bytes: &[u8]| {
        let bytes = BytesMut::from(bytes);
        Notice::Data { conn, bytes }
    };

    // 使用者一端：只处理所接入的连接，其他连接上的字节与关闭不作处理；没有可发出的内容时不发出。
    let mut finger = Finger::new();
    let request = ConnectRequest(0);
    finger.handle(now, Input::Above(Touch::Press));
    assert_eq!(unsent(&mut finger, own), []);
    finger.handle(now, Input::Below(Notice::Connected { request, conn: own }));
    finger.handle(now, Input::Below(data(other, b"b")));
    finger.handle(now, Input::Below(Notice::Closed { conn: other }));
    finger.handle(now, Input::Tick);
    assert!(finger.poll_output(now).is_none());
    assert_eq!(unsent(&mut finger, other), []);
    assert_eq!(unsent(&mut finger, own), [b'p']);
    assert_eq!(unsent(&mut finger, own), []);
    finger.handle(now, Input::Below(data(own, b"s?")));
    assert_eq!(finger.poll_output(now), Some(Output::Above(Light::Steady)));
    assert!(finger.poll_output(now).is_none());

    // 转接盒一端：没有接入的连接上没有待发出的内容；与按键无关的字节不计为按键。
    let mut faceplate = Faceplate::new(PORT);
    assert!(faceplate.poll_output(now).is_some());
    faceplate.handle(now, Input::Tick);
    faceplate.handle(now, Input::Above(Light::Blinking));
    assert_eq!(unsent(&mut faceplate, own), []);
    faceplate.handle(now, Input::Below(data(own, b"?")));
    assert!(faceplate.poll_output(now).is_none());
}
