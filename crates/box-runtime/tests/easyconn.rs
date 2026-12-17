//! 朝车机的一侧单独在仿真中面对虚拟亿连车机：车机掉线之后随即再次邀请它；
//! 车机主动要求停止投屏之后，经过一段时间才再次邀请它。

use std::time::Duration;

use box_conformance::model::endpoint::SinkNotice;
use box_conformance::model::status::EndReason;
use box_runtime::easyconn::{invited, Invited, STAY_AWAY};
use box_sim::{Node, Sim};
use box_types::Strict;
use proto_easyconn::business::Packet;
use proto_easyconn::command::c2p;
use proto_easyconn::head_unit::{Car, Command, Event, Manner};
use proto_easyconn::sink;

struct Scene {
    sim: Sim,
    boxed: Node<Invited>,
    car: Node<Strict<Car>>,
}

impl Scene {
    /// 车机已应邀接入，转接盒已报告它的能力。
    fn joined() -> Scene {
        let mut sim = Sim::new(3);
        let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
        let settings = sink::Settings::default();
        let boxed = sim.add_node("box", invited(car_at, "org.example.box", settings));
        let car = sim.add_node("car", Strict::new(Car::new(box_at, Manner::default())));
        let mut scene = Scene { sim, boxed, car };
        scene.sim.run_for(Duration::from_secs(5));
        assert_eq!(scene.invitations(), 1);
        assert_eq!(scene.seen(), ["能力"]);
        scene
    }

    /// 此前车机应答的邀请的次数。
    fn invitations(&mut self) -> usize {
        let invited = |event: &Event| matches!(event, Event::Invited { comes: true, .. });
        let events = self.sim.take_events(self.car);
        events.into_iter().filter(invited).count()
    }

    /// 此前转接盒一侧向上层报告的能力与结束，按先后顺序。
    fn seen(&mut self) -> Vec<&'static str> {
        let events = self.sim.take_events(self.boxed).into_iter();
        let named = events.filter_map(|event| match event {
            SinkNotice::Offer(_) => Some("能力"),
            SinkNotice::Ended(EndReason::Requested) => Some("对端要求停止"),
            SinkNotice::Ended(_) => Some("其他原因结束"),
            _ => None,
        });
        named.collect()
    }
}

#[test]
fn a_car_that_drops_is_invited_back_at_once() {
    let mut scene = Scene::joined();

    scene.sim.command(scene.car, Command::HangUp);
    scene.sim.run_for(Duration::from_secs(5));

    assert_eq!(scene.seen(), ["其他原因结束", "能力"]);
    assert_eq!(scene.invitations(), 1);
}

#[test]
fn a_car_that_asked_to_stop_is_left_alone_for_a_time_and_then_invited_again() {
    let mut scene = Scene::joined();

    let stop = Packet::command(c2p::REQUEST_APP_STOP);
    scene.sim.command(scene.car, Command::Ask(stop));
    scene.sim.run_for(STAY_AWAY - Duration::from_secs(1));

    // 车机仍在原处等待邀请，转接盒不邀请它。
    assert_eq!(scene.seen(), ["对端要求停止"]);
    assert_eq!(scene.invitations(), 0);

    scene.sim.run_for(Duration::from_secs(5));

    assert_eq!(scene.seen(), ["能力"]);
    assert_eq!(scene.invitations(), 1);
}
