//! 各个虚构协议自身的行为，以及会话在两侧无法协商一致、对端不应答、车机未及请求画面、车机较晚接入时的表现。

mod support;

use std::time::Duration;

use box_conformance::fake::{cedar, maple, orchid, tulip};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_conformance::suite::{picture, session_events, with_sets, SETS};
use box_model::audio::Lane;
use box_model::endpoint::{SinkEnd, SourceEnd};
use box_model::input::{Phase, Ratio};
use box_model::status::{EndReason, Liveness};
use box_session::{assemble, Assembled, Command, Event, Origin, Side};
use box_sim::{End, Hostable, Node, Sim};
use box_types::{Control, Machine};
use support::{HD, SMALL, WIDE};

const SETTLE: Duration = Duration::from_millis(300);

/// 虚拟手机、虚拟车机与转接盒三个节点，依次加入仿真。
struct Rig<P, C, B> {
    sim: Sim,
    phone: Node<P>,
    car: Node<C>,
    boxed: Node<B>,
}

/// 三个节点加入仿真，下达开始的命令，车机与手机各自报到，然后运行一段时间。
fn gathered<P, S, C, K>(phone: P, source: S, car: C, sink: K) -> Rig<P, C, Assembled<S, K>>
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    S: Machine<Up = SourceEnd> + 'static,
    K: Machine<Up = SinkEnd> + 'static,
    Assembled<S, K>: Hostable<Up = Control<Command, Event>>,
{
    let mut sim = Sim::new(6);
    let phone = sim.add_node("phone", phone);
    let car = sim.add_node("car", car);
    let boxed = sim.add_node("box", assemble(source, sink));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(SETTLE);
    Rig {
        sim,
        phone,
        car,
        boxed,
    }
}

/// 同 [`gathered`]，并确认投屏已经开始；此前的事件均已取走。
fn projecting<P, S, C, K>(phone: P, source: S, car: C, sink: K) -> Rig<P, C, Assembled<S, K>>
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    S: Machine<Up = SourceEnd> + 'static,
    K: Machine<Up = SinkEnd> + 'static,
    Assembled<S, K>: Hostable<Up = Control<Command, Event>>,
{
    let mut rig = gathered(phone, source, car, sink);
    assert!(matches!(
        session_events(&mut rig.sim, rig.boxed).as_slice(),
        [Event::Started(_)]
    ));
    rig.sim.take_events(rig.phone);
    rig.sim.take_events(rig.car);
    rig
}

/// 手机、车机、转接盒依次加入，地址随之确定。
fn at_car() -> std::net::IpAddr {
    Sim::nth_address(1)
}

fn at_box() -> std::net::IpAddr {
    Sim::nth_address(2)
}

fn orchid_with_maple() -> Rig<orchid::Phone, maple::Car, Assembled<orchid::Orchid, maple::Maple>> {
    projecting(
        orchid::Phone::new(at_box()),
        orchid::Orchid::new(),
        maple::Car::new(at_box(), HD),
        maple::Maple::new(),
    )
}

fn orchid_with_cedar() -> Rig<orchid::Phone, cedar::Car, Assembled<orchid::Orchid, cedar::Cedar>> {
    projecting(
        orchid::Phone::new(at_box()),
        orchid::Orchid::new(),
        cedar::Car::new(vec![WIDE]),
        cedar::Cedar::new(at_car()),
    )
}

fn frame(keyframe: bool, data: &[u8]) -> PhoneCommand {
    PhoneCommand::Picture {
        keyframe,
        data: data.to_vec(),
    }
}

#[test]
fn two_sides_with_no_picture_size_in_common_are_both_told_to_stop() {
    let mut rig = gathered(
        tulip::Phone::new(at_box(), vec![SMALL]),
        tulip::Tulip::new(),
        maple::Car::new(at_box(), HD),
        maple::Maple::new(),
    );

    assert_eq!(
        session_events(&mut rig.sim, rig.boxed),
        [Event::Ended {
            reason: EndReason::NegotiationFailed,
            origin: Origin::Session,
        }]
    );
    assert_eq!(
        rig.sim.take_events(rig.phone),
        [PhoneEvent::Stopped, PhoneEvent::Gone]
    );
    assert_eq!(
        rig.sim.take_events(rig.car),
        [CarEvent::Ended, CarEvent::Gone]
    );
}

#[test]
fn a_phone_that_falls_silent_is_first_doubted_and_then_given_up_on() {
    let Rig {
        mut sim,
        car,
        boxed,
        ..
    } = projecting(
        tulip::Phone::new(at_box(), vec![HD]),
        tulip::Tulip::new(),
        cedar::Car::new(vec![HD]),
        cedar::Cedar::new(at_car()),
    );
    let to_box = sim
        .links()
        .into_iter()
        .find(|link| link.port == tulip::PORT)
        .expect("手机与转接盒保持连接")
        .id;
    let doubted = || Event::Liveness {
        side: Side::Source,
        liveness: Liveness::Suspect,
    };

    // 心跳消息无法到达转接盒：先报告可疑。
    sim.stall(to_box, End::Acceptor);
    sim.run_for(tulip::SUSPECT_AFTER + Duration::from_secs(1));
    assert_eq!(session_events(&mut sim, boxed), [doubted()]);

    // 心跳再次到达：恢复正常。
    sim.resume(to_box, End::Acceptor);
    sim.run_for(Duration::from_millis(500));
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Liveness {
            side: Side::Source,
            liveness: Liveness::Alive,
        }]
    );

    // 此后不再到达：可疑之后认定对端已不存在，会话结束，车机被告知。
    sim.stall(to_box, End::Acceptor);
    sim.run_for(tulip::DEAD_AFTER + Duration::from_secs(1));
    assert_eq!(
        session_events(&mut sim, boxed),
        [
            doubted(),
            Event::Ended {
                reason: EndReason::Timeout,
                origin: Origin::Side(Side::Source),
            }
        ]
    );
    assert!(sim.take_events(car).contains(&CarEvent::Ended));
}

#[test]
fn a_car_that_stops_asking_gets_a_keyframe_first_when_it_asks_again() {
    let Rig {
        mut sim,
        phone,
        car,
        ..
    } = orchid_with_maple();
    let key = picture(0x65, 500);
    let fresh_key = picture(0x65, 600);
    let ordinary: Vec<Vec<u8>> = (0..6).map(|index| picture(0x41, 100 + index)).collect();

    // 车机取得第一帧之后不再请求。转接盒为它缓存三帧，第四帧到达时缓存已满：全部丢弃，向手机请求关键帧。
    sim.command(car, CarCommand::Hold(true));
    sim.command(phone, PhoneCommand::Configure(SETS.to_vec()));
    sim.command(phone, frame(true, &key));
    for data in &ordinary[..5] {
        sim.command(phone, frame(false, data));
    }
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(phone), [PhoneEvent::KeyframeAsked]);

    // 新的关键帧及其后的一帧已到达，车机再次请求：先得到的是关键帧。
    sim.command(phone, frame(true, &fresh_key));
    sim.command(phone, frame(false, &ordinary[5]));
    sim.command(car, CarCommand::Hold(false));
    sim.run_for(SETTLE);

    let shown: Vec<(bool, Vec<u8>)> = sim
        .take_events(car)
        .into_iter()
        .filter_map(|event| match event {
            CarEvent::Picture { keyframe, data } => Some((keyframe, data)),
            _ => None,
        })
        .collect();
    assert_eq!(
        shown,
        [
            (true, with_sets(&key)),
            (true, with_sets(&fresh_key)),
            (false, ordinary[5].clone()),
        ]
    );
    assert!(sim.take_events(phone).is_empty());
}

#[test]
fn a_sink_keeps_dialling_until_the_car_is_there() {
    let (at_box, at_car) = (Sim::nth_address(0), Sim::nth_address(1));
    let mut sim = Sim::new(2);
    let boxed = sim.add_node(
        "box",
        assemble(orchid::Orchid::new(), cedar::Cedar::new(at_car)),
    );
    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_millis(2_500));
    assert!(session_events(&mut sim, boxed).is_empty());

    // 车机此时才出现，手机随后建立连接。
    let car = sim.add_node("car", cedar::Car::new(vec![WIDE]));
    let phone = sim.add_node("phone", orchid::Phone::new(at_box));
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(cedar::RETRY + SETTLE);

    assert!(matches!(
        session_events(&mut sim, boxed).as_slice(),
        [Event::Started(plan)] if plan.video.map(|video| video.size) == Some(WIDE)
    ));
}

#[test]
fn a_touch_in_pixels_reaches_the_phone_as_a_share_of_the_picture() {
    let Rig {
        mut sim,
        phone,
        car,
        ..
    } = orchid_with_maple();

    sim.command(
        car,
        CarCommand::Tap {
            pointer: 1,
            phase: Phase::Moved,
            x: 640,
            y: 719,
        },
    );
    sim.run_for(SETTLE);

    assert_eq!(
        sim.take_events(phone),
        [PhoneEvent::Touched {
            pointer: 1,
            phase: Phase::Moved,
            x: Ratio::of(640, 1280).0,
            y: u16::MAX,
        }]
    );
}

#[test]
fn a_phone_that_lowers_the_media_is_heard_by_a_car_that_plays_it() {
    let Rig {
        mut sim,
        phone,
        car,
        ..
    } = orchid_with_cedar();

    sim.command(phone, PhoneCommand::Quiet(30));
    sim.run_for(SETTLE);

    assert_eq!(sim.take_events(car), [CarEvent::Quieted(30)]);
}

#[test]
fn the_car_going_dark_or_showing_something_else_reaches_a_phone_that_follows_it() {
    let Rig {
        mut sim,
        phone,
        car,
        ..
    } = orchid_with_cedar();

    sim.command(car, CarCommand::Dark(true));
    sim.command(car, CarCommand::Hide(true));
    sim.command(car, CarCommand::Hide(false));
    sim.run_for(SETTLE);

    assert_eq!(
        sim.take_events(phone),
        [
            PhoneEvent::Night(true),
            PhoneEvent::Hidden(true),
            PhoneEvent::Hidden(false)
        ]
    );
}

#[test]
fn the_phone_learns_when_the_car_cannot_play_a_lane_it_uses() {
    let Rig {
        mut sim,
        phone,
        car,
        ..
    } = orchid_with_maple();

    // 手机只输出媒体声音：另一路的状况与它无关。
    for lane in [Lane::Guidance, Lane::Media] {
        sim.command(car, CarCommand::Busy { lane, busy: true });
    }
    sim.command(
        car,
        CarCommand::Busy {
            lane: Lane::Media,
            busy: false,
        },
    );
    sim.run_for(SETTLE);

    assert_eq!(
        sim.take_events(phone),
        [
            PhoneEvent::Output {
                lane: Lane::Media,
                available: false
            },
            PhoneEvent::Output {
                lane: Lane::Media,
                available: true
            },
        ]
    );
}
