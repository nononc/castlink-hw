//! 画面在送达期间要求其他无线电安静的转接盒在仿真中：一次投屏恰有一次安静、一次恢复；
//! 车机不在场期间从不要求安静。

use std::time::Duration;

use box_conformance::model::peer::CarCommand;
use box_conformance::model::video::Size;
use box_runtime::easyconn::Invited;
use box_runtime::radio::{hushed, Hushed};
use box_runtime::replay::{Clip, Replay};
use box_runtime::replay_easyconn::player;
use box_runtime::supervisor::{self, supervise, Phase, Policy, Supervised};
use box_sim::{Node, Quietable, Sim};
use box_types::radio::Request;
use box_types::{Missing, Radio, Stack};
use proto_easyconn::head_unit::{Car, Interpreter, Manner};

const SIZE: Size = Size {
    width: 1904,
    height: 672,
};

/// 一段三帧的码流。
fn clip() -> Clip {
    let units: [&[u8]; 5] = [
        &[0x67, 0x64, 0x00, 0x1F, 0xAC],
        &[0x68, 0xEE, 0x3C],
        &[0x65, 0x88, 0x84],
        &[0x41, 0x9A, 0x01],
        &[0x41, 0x9A, 0x02],
    ];
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    let stream: Vec<u8> = framed.flatten().copied().collect();
    Clip::new(SIZE, 25, &stream).expect("码流可用")
}

/// 回放接入、亿连接出的转接盒，其上是监督器；车机是第 1 个节点。
fn supervised() -> Supervised<Replay, Invited> {
    supervise(
        player(clip(), Sim::nth_address(1), "org.example.box"),
        Policy::default(),
    )
}

type Boxed = Hushed<Supervised<Replay, Invited>, Quietable>;

/// 转接盒（第 0 个节点）至今向其他无线电提出的各项要求。
fn asked(sim: &Sim, boxed: Node<Boxed>) -> Vec<Request> {
    sim.machine(boxed).lower().right().asked()
}

/// 转接盒自上一次查看以来上报的各次状态中，画面是否在送达。
fn flowing(sim: &mut Sim, boxed: Node<Boxed>) -> Vec<bool> {
    let statuses = sim
        .take_events(boxed)
        .into_iter()
        .filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status.flowing),
            supervisor::Event::Session(_) => None,
        });
    statuses.collect()
}

fn add_car(
    sim: &mut Sim,
) -> Node<impl box_sim::Hostable<Up: box_types::Boundary<Request = CarCommand>>> {
    let manner = Manner::default();
    let car = Car::new(Sim::nth_address(0), manner.clone());
    sim.add_node("car", Stack::new(car, Interpreter::new(&manner)))
}

#[test]
fn one_projection_is_accompanied_by_exactly_one_quiet_and_one_restoring() {
    let mut sim = Sim::new(31);
    let boxed: Node<Boxed> = sim.add_node("box", hushed(supervised(), Quietable::new()));
    let car = add_car(&mut sim);

    // 车机被邀请并接入，画面开始送达：恰有一次安静。
    sim.run_for(Duration::from_secs(12));
    assert_eq!(flowing(&mut sim, boxed).last(), Some(&true));
    assert_eq!(asked(&sim, boxed), [Request::Quiet]);

    // 车机告别并断开：恰有一次恢复。车机随即被再次邀请，画面重新送达时再次安静。
    sim.command(car, CarCommand::Leave);
    sim.run_for(Duration::from_secs(5));
    let seen = flowing(&mut sim, boxed);
    assert!(seen.contains(&false), "{seen:?}");
    assert_eq!(seen.last(), Some(&true));
    assert_eq!(
        asked(&sim, boxed),
        [Request::Quiet, Request::Restore, Request::Quiet]
    );
    assert!(sim.machine(boxed).upper().quiet());
}

#[test]
fn nothing_is_asked_of_the_radio_while_the_car_is_away() {
    let mut sim = Sim::new(32);
    let boxed: Node<Boxed> = sim.add_node("box", hushed(supervised(), Quietable::new()));

    // 没有车机：转接盒反复邀请，始终等待。
    sim.run_for(Duration::from_secs(90));

    let phases = sim
        .take_events(boxed)
        .into_iter()
        .filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status.phase),
            supervisor::Event::Session(_) => None,
        });
    assert!(phases.into_iter().all(|phase| phase == Phase::Waiting));
    assert_eq!(asked(&sim, boxed), []);
    assert!(!sim.machine(boxed).upper().quiet());
}

#[test]
fn a_box_without_such_a_radio_projects_all_the_same() {
    let mut sim = Sim::new(33);
    let boxed = sim.add_node("box", hushed(supervised(), Missing::<Radio>::new()));
    add_car(&mut sim);

    sim.run_for(Duration::from_secs(12));

    let events = sim.take_events(boxed);
    let flowing = events
        .iter()
        .any(|event| matches!(event, supervisor::Event::Status(status) if status.flowing));
    assert!(flowing, "画面应当送达：{events:?}");
}
