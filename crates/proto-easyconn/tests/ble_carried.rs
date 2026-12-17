//! 向车机请求热点的状态机与虚拟车机在仿真中完成整个过程，以及中途出现各种状况时的表现。

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{sweep, Advertiser, End, Node, Scanner, Sim};
use box_types::{Stack, Strict};
use bytes::Bytes;
use proto_easyconn::ble::car::{self, Car, Layout, Manner};
use proto_easyconn::ble::message::{status, AccessPoint, FromPhone, Password};
use proto_easyconn::ble::negotiator::{
    Command, Event, Negotiator, Reason, Settings, GAP, HOLD, SETTLE, WHOLE,
};

/// 蓝牙在仿真中占用的端口。
const RADIO: u16 = 13;
const LAYOUTS: [Layout; 3] = [Layout::Single, Layout::Split, Layout::Shared];

type Boxed = Stack<Strict<Scanner>, Strict<Negotiator>>;
type Vehicle = Stack<Strict<Advertiser>, Strict<Car>>;

struct Scene {
    sim: Sim,
    car: Node<Vehicle>,
    negotiator: Node<Boxed>,
}

/// `limit` 是车机一次至多接收的字节数。
fn scene(mut sim: Sim, manner: Manner, limit: usize) -> Scene {
    let vehicle = Stack::new(
        Strict::new(Advertiser::new(RADIO, limit)),
        Strict::new(Car::new(manner)),
    );
    let car = sim.add_node("car", vehicle);
    let peer = SocketAddr::new(sim.address(car.id()), RADIO);
    let settings = Settings {
        phone_type: 1,
        phone_id: String::from("box-0001"),
    };
    let boxed = Stack::new(
        Strict::new(Scanner::new(peer)),
        Strict::new(Negotiator::new(settings)),
    );
    let negotiator = sim.add_node("box", boxed);
    Scene {
        sim,
        car,
        negotiator,
    }
}

fn introduction() -> car::Event {
    car::Event::Heard(FromPhone::ClientInfo {
        phone_type: 1,
        phone_id: String::from("box-0001"),
    })
}

fn request() -> car::Event {
    car::Event::Heard(FromPhone::BuildNet)
}

fn joined() -> Event {
    Event::Join {
        ssid: String::from("CarAP-1234"),
        password: Password(String::from("car-secret-1")),
    }
}

fn point() -> AccessPoint {
    AccessPoint {
        ssid: String::from("Box"),
        // 该密码按每段 20 字节切分时，其中的帧头字节恰好位于段首。
        password: Password(String::from("0123456789abcdef$xyz")),
        auth: String::from("WPA2"),
        mac: None,
        ip: Some(String::from("172.20.10.1")),
    }
}

#[test]
fn the_cars_hotspot_is_obtained_whatever_the_layout_and_however_the_bytes_are_cut() {
    for layout in LAYOUTS {
        for (notify_chunk, limit) in [(20, 182), (1, 20), (7, 5), (200, 23), (13, 1)] {
            let manner = Manner {
                layout,
                notify_chunk,
                ..Manner::default()
            };
            let mut scene = scene(Sim::new(1), manner, limit);

            scene.sim.command(scene.negotiator, Command::Begin);
            scene.sim.run_for(Duration::from_secs(10));

            assert_eq!(
                scene.sim.take_events(scene.negotiator),
                [Event::Reached, joined()],
                "{layout:?}，每段 {notify_chunk} 字节，一次写入 {limit} 字节"
            );
            assert_eq!(
                scene.sim.take_events(scene.car),
                [car::Event::Connected, introduction(), request()]
            );
            assert_eq!(scene.sim.census().links, 1);
        }
    }
}

#[test]
fn a_car_that_answers_with_its_abilities_is_asked_just_the_same() {
    let manner = Manner {
        acknowledges: false,
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(1), manner, 182);

    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(Duration::from_secs(10));

    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Reached, joined()]
    );
}

#[test]
fn a_car_without_the_ability_is_not_asked_and_is_let_go_after_two_seconds() {
    for support_function in [Some(1), None] {
        let manner = Manner {
            acknowledges: false,
            support_function,
            ..Manner::default()
        };
        let mut scene = scene(Sim::new(1), manner, 182);

        scene.sim.command(scene.negotiator, Command::Begin);
        scene.sim.run_for(HOLD - Duration::from_millis(100));
        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Reached, Event::Ended(Reason::Unsupported)]
        );
        assert_eq!(
            scene.sim.take_events(scene.car),
            [car::Event::Connected, introduction()]
        );
        scene.sim.run_for(Duration::from_millis(200));

        assert_eq!(scene.sim.take_events(scene.car), [car::Event::Disconnected]);
        assert_eq!(scene.sim.census().links, 0);
    }
}

#[test]
fn a_car_still_working_is_asked_until_it_gives_its_hotspot() {
    let manner = Manner {
        statuses: vec![
            status::AUTH_PENDING,
            status::AUTH_PENDING,
            status::AUTH_PENDING,
            status::NEEDS_PHONE_TO_JOIN,
        ],
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(1), manner, 182);

    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(SETTLE + Duration::from_millis(2900));
    assert_eq!(scene.sim.take_events(scene.negotiator), [Event::Reached]);
    scene.sim.run_for(Duration::from_millis(400));

    assert_eq!(scene.sim.take_events(scene.negotiator), [joined()]);
    assert_eq!(
        scene.sim.take_events(scene.car),
        [
            car::Event::Connected,
            introduction(),
            request(),
            request(),
            request(),
            request()
        ]
    );
}

#[test]
fn a_car_that_wants_the_phones_hotspot_is_handed_it_and_reports_its_address() {
    for layout in LAYOUTS {
        let manner = Manner {
            layout,
            statuses: vec![status::USES_PHONE_ACCESS_POINT],
            ..Manner::default()
        };
        let mut scene = scene(Sim::new(1), manner, 182);
        scene.sim.command(scene.negotiator, Command::Begin);
        scene.sim.run_for(Duration::from_secs(5));
        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Reached, Event::WantsAccessPoint]
        );
        scene.sim.take_events(scene.car);

        scene.sim.command(scene.negotiator, Command::Offer(point()));
        scene.sim.run_for(Duration::from_secs(5));

        assert_eq!(
            scene.sim.take_events(scene.car),
            [car::Event::Heard(FromPhone::AccessPoint(point()))],
            "{layout:?}"
        );
        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Addresses(vec![Ipv4Addr::new(192, 168, 43, 1)])]
        );
    }
}

#[test]
fn a_car_that_never_answers_the_request_is_given_up_after_thirty_seconds() {
    let manner = Manner {
        statuses: Vec::new(),
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(1), manner, 182);

    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(WHOLE - Duration::from_millis(100));
    assert_eq!(scene.sim.take_events(scene.negotiator), [Event::Reached]);
    scene.sim.run_for(Duration::from_millis(200));

    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Ended(Reason::TimedOut)]
    );
    assert_eq!(
        scene.sim.take_events(scene.car),
        [
            car::Event::Connected,
            introduction(),
            request(),
            car::Event::Disconnected
        ]
    );
}

#[test]
fn a_link_cut_halfway_ends_the_attempt_and_the_next_one_succeeds_after_the_gap() {
    let mut scene = scene(Sim::new(1), Manner::default(), 182);
    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(Duration::from_millis(500));
    let link = scene.sim.links()[0].id;

    scene.sim.reset_link(link);
    scene.sim.run_for(Duration::from_millis(100));
    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Reached, Event::Ended(Reason::Lost)]
    );
    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(GAP - Duration::from_millis(200));
    assert_eq!(scene.sim.take_events(scene.negotiator), []);
    assert_eq!(scene.sim.census().links, 0);
    scene.sim.run_for(Duration::from_secs(5));

    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Reached, joined()]
    );
}

#[test]
fn a_car_that_hangs_up_after_giving_its_hotspot_ends_the_kept_link() {
    let mut scene = scene(Sim::new(1), Manner::default(), 182);
    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(Duration::from_secs(5));
    scene.sim.take_events(scene.negotiator);

    scene.sim.command(scene.car, car::Command::HangUp);
    scene.sim.run_for(Duration::from_millis(100));

    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Ended(Reason::Lost)]
    );
}

#[test]
fn ending_lets_the_car_go_and_beginning_again_asks_afresh() {
    let mut scene = scene(Sim::new(1), Manner::default(), 182);
    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(Duration::from_secs(5));
    scene.sim.take_events(scene.negotiator);
    scene.sim.take_events(scene.car);

    scene.sim.command(scene.negotiator, Command::End);
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(scene.sim.take_events(scene.car), [car::Event::Disconnected]);
    scene.sim.command(scene.negotiator, Command::Begin);
    scene.sim.run_for(GAP + Duration::from_secs(5));

    assert_eq!(
        scene.sim.take_events(scene.negotiator),
        [Event::Reached, joined()]
    );
    assert_eq!(
        scene.sim.take_events(scene.car),
        [car::Event::Connected, introduction(), request()]
    );
}

#[test]
fn stray_bytes_from_the_car_do_not_stop_the_hotspot_from_being_obtained() {
    for layout in LAYOUTS {
        let manner = Manner {
            layout,
            ..Manner::default()
        };
        let mut scene = scene(Sim::new(1), manner, 182);
        scene.sim.command(scene.negotiator, Command::Begin);
        // 通知订阅成功之后、转接盒开始发送之前：遗留在特征上的半帧，以及不成帧的杂散字节。
        scene.sim.run_for(Duration::from_millis(300));
        let stray = Bytes::from_static(b"$\x50\x40{\"status\":");
        scene.sim.command(scene.car, car::Command::Push(stray));
        let noise = Bytes::from_static(b"\x00\xFF\x0Anoise");
        scene.sim.command(scene.car, car::Command::Push(noise));
        scene.sim.run_for(Duration::from_secs(10));

        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Reached, joined()],
            "{layout:?}"
        );
    }
}

#[test]
fn the_hotspot_is_obtained_in_harsh_worlds() {
    sweep(0..60, |seed| {
        let manner = Manner {
            layout: LAYOUTS[(seed % 3) as usize],
            notify_chunk: [20, 1, 7, 200][(seed / 3 % 4) as usize],
            acknowledges: seed % 2 == 0,
            statuses: vec![status::AUTH_PENDING, status::NEEDS_PHONE_TO_JOIN],
            ..Manner::default()
        };
        let limit = [182, 20, 5][(seed / 12 % 3) as usize];
        let mut scene = scene(Sim::harsh(seed), manner, limit);

        scene.sim.command(scene.negotiator, Command::Begin);
        scene.sim.run_for(Duration::from_secs(20));

        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Reached, joined()]
        );
        assert_eq!(
            scene.sim.take_events(scene.car),
            [car::Event::Connected, introduction(), request(), request()]
        );
    });
}

#[test]
fn after_garbled_bytes_and_a_cut_link_a_fresh_attempt_still_obtains_the_hotspot() {
    sweep(0..60, |seed| {
        let manner = Manner {
            layout: LAYOUTS[(seed % 3) as usize],
            ..Manner::default()
        };
        let mut scene = scene(Sim::harsh(seed), manner, 182);
        scene.sim.command(scene.negotiator, Command::Begin);
        scene.sim.run_for(Duration::from_millis(100 + 40 * seed));
        for link in scene.sim.links() {
            scene.sim.garble(link.id, End::Initiator, 20);
            scene.sim.garble(link.id, End::Acceptor, 20);
        }
        scene.sim.run_for(Duration::from_secs(4));
        for link in scene.sim.links() {
            scene.sim.reset_link(link.id);
        }
        scene.sim.run_for(Duration::from_secs(1));
        scene.sim.command(scene.negotiator, Command::End);
        scene.sim.run_for(WHOLE);
        scene.sim.take_events(scene.negotiator);
        scene.sim.take_events(scene.car);

        scene.sim.command(scene.negotiator, Command::Begin);
        scene.sim.run_for(Duration::from_secs(20));

        assert_eq!(
            scene.sim.take_events(scene.negotiator),
            [Event::Reached, joined()]
        );
        assert_eq!(
            scene.sim.take_events(scene.car),
            [car::Event::Connected, introduction(), request()]
        );
    });
}
