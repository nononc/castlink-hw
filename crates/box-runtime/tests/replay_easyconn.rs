//! 回放接入、亿连接出的转接盒在仿真中邀请虚拟亿连车机并投屏：车机被邀请后接入，收到的画面即码流的各帧，循环不断；
//! 其上叠有监督器时，车机离开之后被再次邀请，投屏重新开始。

use std::time::Duration;

use box_conformance::model::peer::{CarCommand, CarEvent};
use box_conformance::model::video::Size;
use box_conformance::suite::session_events;
use box_runtime::replay::Clip;
use box_runtime::replay_easyconn::player;
use box_runtime::supervisor::{self, supervise, Phase, Policy};
use box_session::{Command, Event};
use box_sim::{Sim, Step};
use box_types::Stack;
use proto_easyconn::head_unit::{Car, Interpreter, Manner};
use proto_easyconn::invite;

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 车机的屏区为 1908×672 时亿连采用的码流尺寸。
const SIZE: Size = Size {
    width: 1904,
    height: 672,
};

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

#[test]
fn the_car_is_invited_comes_and_is_shown_the_stream_over_and_over() {
    let mut sim = Sim::new(5);
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let manner = Manner::default();
    let car_at = Sim::nth_address(1);
    let boxed = sim.add_node("box", player(clip, car_at, "org.example.box"));
    let car = sim.add_node(
        "car",
        Stack::new(
            Car::new(Sim::nth_address(0), manner.clone()),
            Interpreter::new(&manner),
        ),
    );

    // 车机未被告知接入：它只等待邀请。
    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_secs(3));

    let started = session_events(&mut sim, boxed);
    let [Event::Started(plan)] = started.as_slice() else {
        panic!("车机被邀请并接入之后应当开始一次投屏：{started:?}");
    };
    assert_eq!(plan.video.map(|video| video.size), Some(SIZE));
    let seen = sim.take_events(car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    let pictures: Vec<(bool, &[u8])> = seen[1..]
        .iter()
        .map(|event| match event {
            CarEvent::Picture { keyframe, data } => (*keyframe, &data[..]),
            other => panic!("此后只应当有画面：{other:?}"),
        })
        .collect();
    assert!(
        pictures.len() >= 9,
        "三帧的码流应当循环多次：{}",
        pictures.len()
    );
    let with_sets = stream(&[SPS, PPS, KEY]);
    let cycle = [
        (true, &with_sets[..]),
        (false, &stream(&[SECOND])[..]),
        (false, &stream(&[THIRD])[..]),
    ];
    for (index, picture) in pictures.iter().enumerate() {
        assert_eq!(*picture, cycle[index % 3], "第 {index} 帧");
    }
    // 车机接入之后不再邀请：转接盒只向邀请端口发起过一次连接。
    let invitations = sim.trace().of(boxed.id()).filter(
        |entry| matches!(entry.step, Step::Connect { to, .. } if to.port() == invite::PORT),
    );
    assert_eq!(invitations.count(), 1);
}

#[test]
fn under_the_supervisor_a_car_that_leaves_is_invited_again_and_shown_the_stream_again() {
    let mut sim = Sim::new(6);
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let manner = Manner::default();
    let car_at = Sim::nth_address(1);
    let supervised = supervise(player(clip, car_at, "org.example.box"), Policy::default());
    let boxed = sim.add_node("box", supervised);
    let car = sim.add_node(
        "car",
        Stack::new(
            Car::new(Sim::nth_address(0), manner.clone()),
            Interpreter::new(&manner),
        ),
    );
    let phases = |events: &[supervisor::Event]| -> Vec<Phase> {
        let statuses = events.iter().filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status.phase),
            supervisor::Event::Session(_) => None,
        });
        statuses.collect()
    };

    // 未曾下达开始的命令：监督器自行要求开始，车机被邀请并接入之后投屏开始。
    sim.run_for(Duration::from_secs(12));
    let seen = phases(&sim.take_events(boxed));
    assert_eq!(seen.first(), Some(&Phase::Waiting));
    assert_eq!(seen.last(), Some(&Phase::Projecting));
    assert_eq!(
        sim.take_events(car).first(),
        Some(&CarEvent::Began { size: SIZE })
    );

    // 车机告别并断开。投屏此前已持续 10 秒以上，不计为失败：立即重新等待，车机被再次邀请，
    // 接入之后投屏重新开始，画面仍自附带参数集的关键帧起。
    sim.command(car, CarCommand::Leave);
    sim.run_for(Duration::from_secs(5));
    let events = sim.take_events(boxed);
    assert!(!phases(&events)
        .iter()
        .any(|phase| matches!(phase, Phase::Resting(_))));
    assert_eq!(phases(&events).last(), Some(&Phase::Projecting));
    let seen = sim.take_events(car);
    let again = seen
        .iter()
        .position(|event| *event == CarEvent::Began { size: SIZE });
    let again = again.expect("车机应当再次得知画面的大小");
    let with_sets = stream(&[SPS, PPS, KEY]);
    assert_eq!(
        seen.get(again + 1),
        Some(&CarEvent::Picture {
            keyframe: true,
            data: with_sets,
        })
    );
    // 两次投屏各邀请一次。
    let invitations = sim.trace().of(boxed.id()).filter(
        |entry| matches!(entry.step, Step::Connect { to, .. } if to.port() == invite::PORT),
    );
    assert_eq!(invitations.count(), 2);
}

#[test]
fn the_invitation_names_the_package_the_box_was_given() {
    let mut sim = Sim::new(6);
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let car_at = Sim::nth_address(1);
    let boxed = sim.add_node("box", player(clip, car_at, "org.example.box"));
    // 车机不经转换，直接上报它自身的事件。
    let car = sim.add_node("car", Car::new(Sim::nth_address(0), Manner::default()));

    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_secs(3));

    let invited = proto_easyconn::head_unit::Event::Invited {
        comes: true,
        package: Some("org.example.box".to_string()),
    };
    assert_eq!(sim.take_events(car).first(), Some(&invited));
}
