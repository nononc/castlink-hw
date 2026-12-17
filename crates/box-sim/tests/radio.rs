//! 把仿真中的一条连接作为低功耗蓝牙上的一条连接。

use std::cell::Cell;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, Advertiser, End, Node, Scanner, Sim, RESCAN};
use box_types::attribute::{central, peripheral, Central, Characteristic, Peripheral, Uuid};
use box_types::stream::{self, ConnId, ConnectRequest};
use box_types::{
    Boundary, Control, Input, InputOf, Instant, Machine, NoticeOf, Output, OutputOf, RequestOf,
    Stack, Strict,
};
use bytes::{Bytes, BytesMut};

const PORT: u16 = 11;
const LIMIT: usize = 182;
const SERVICE: Uuid = Uuid(0xA0);
const INBOX: Uuid = Uuid(0xA1);
const OUTBOX: Uuid = Uuid(0xA2);
const SETTLE: Duration = Duration::from_millis(100);

/// 把一道没有通道的边界原样交给用例：命令即为要求，事件即为报告。
struct Bare<B: Boundary<Lane = Infallible>>(VecDeque<OutputOf<Self>>);

impl<B: Boundary<Lane = Infallible>> Default for Bare<B> {
    fn default() -> Self {
        Bare(VecDeque::new())
    }
}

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

type Phone = Stack<Strict<Scanner>, Bare<Central>>;
type Gadget = Stack<Strict<Advertiser>, Bare<Peripheral>>;

fn characteristics() -> Vec<Characteristic> {
    vec![
        Characteristic {
            uuid: INBOX,
            notifies: false,
            writes: true,
        },
        Characteristic {
            uuid: OUTBOX,
            notifies: true,
            writes: false,
        },
    ]
}

fn serve() -> peripheral::Request {
    peripheral::Request::Serve {
        service: SERVICE,
        characteristics: characteristics(),
    }
}

fn found() -> central::Notice {
    central::Notice::Connected {
        characteristics: characteristics(),
        limit: LIMIT,
    }
}

fn write(text: &'static [u8]) -> central::Request {
    central::Request::Write {
        characteristic: INBOX,
        value: Bytes::from_static(text),
    }
}

fn notify(text: &'static [u8]) -> peripheral::Request {
    peripheral::Request::Notify {
        characteristic: OUTBOX,
        value: Bytes::from_static(text),
    }
}

fn written(text: &[u8]) -> peripheral::Notice {
    peripheral::Notice::Written {
        characteristic: INBOX,
        value: BytesMut::from(text),
    }
}

fn notified(text: &[u8]) -> central::Notice {
    central::Notice::Notified {
        characteristic: OUTBOX,
        value: BytesMut::from(text),
    }
}

struct Scene {
    sim: Sim,
    gadget: Node<Gadget>,
    phone: Node<Phone>,
}

impl Scene {
    fn new(mut sim: Sim) -> Self {
        let gadget = Stack::new(Strict::new(Advertiser::new(PORT, LIMIT)), Bare::default());
        let gadget = sim.add_node("gadget", gadget);
        let peer = SocketAddr::new(sim.address(gadget.id()), PORT);
        let phone = Stack::new(Strict::new(Scanner::new(peer)), Bare::default());
        let phone = sim.add_node("phone", phone);
        Scene { sim, gadget, phone }
    }

    /// 外设已提供服务，中心已找到它并建立连接。
    fn connected(sim: Sim) -> Self {
        let mut scene = Scene::new(sim);
        scene.sim.command(scene.gadget, serve());
        scene.look();
        scene.sim.run_for(SETTLE);
        assert_eq!(scene.sim.take_events(scene.phone), [found()]);
        assert_eq!(
            scene.sim.take_events(scene.gadget),
            [peripheral::Notice::Connected]
        );
        scene
    }

    /// 连接已建立，中心还订阅了通知。
    fn subscribed(sim: Sim) -> Self {
        let mut scene = Scene::connected(sim);
        let subscribe = central::Request::Subscribe {
            characteristic: OUTBOX,
        };
        scene.sim.command(scene.phone, subscribe);
        scene.sim.run_for(SETTLE);
        assert_eq!(
            scene.sim.take_events(scene.phone),
            [central::Notice::Subscribed]
        );
        assert_eq!(
            scene.sim.take_events(scene.gadget),
            [peripheral::Notice::Subscribed {
                characteristic: OUTBOX
            }]
        );
        scene
    }

    fn look(&mut self) {
        let connect = central::Request::Connect { service: SERVICE };
        self.sim.command(self.phone, connect);
    }
}

const LOST: central::Notice = central::Notice::Disconnected(central::Ending::Lost);

#[test]
fn a_central_finds_the_peripheral_and_learns_its_characteristics_and_how_much_it_may_write() {
    Scene::connected(Sim::new(1));
}

#[test]
fn a_central_keeps_looking_until_the_peripheral_shows_its_service() {
    let mut scene = Scene::new(Sim::new(1));

    scene.look();
    scene.sim.run_for(10 * RESCAN);
    assert_eq!(scene.sim.take_events(scene.phone), []);
    scene.sim.command(scene.gadget, serve());
    scene.sim.run_for(RESCAN + SETTLE);

    assert_eq!(scene.sim.take_events(scene.phone), [found()]);
}

#[test]
fn a_central_looking_for_another_service_is_never_told_it_connected() {
    let mut scene = Scene::new(Sim::new(1));
    scene.sim.command(scene.gadget, serve());

    let connect = central::Request::Connect {
        service: Uuid(0xB0),
    };
    scene.sim.command(scene.phone, connect);
    scene.sim.run_for(10 * RESCAN);

    assert_eq!(scene.sim.take_events(scene.phone), []);
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn what_the_central_writes_is_delivered_and_acknowledged_in_order() {
    let mut scene = Scene::connected(Sim::new(1));

    scene.sim.command(scene.phone, write(b"one"));
    scene.sim.command(scene.phone, write(b""));
    scene.sim.command(scene.phone, write(b"three"));
    scene.sim.run_for(SETTLE);

    assert_eq!(
        scene.sim.take_events(scene.gadget),
        [written(b"one"), written(b""), written(b"three")]
    );
    assert_eq!(
        scene.sim.take_events(scene.phone),
        vec![central::Notice::Written; 3]
    );
}

#[test]
fn notifications_reach_the_central_only_once_it_has_subscribed() {
    let mut scene = Scene::connected(Sim::new(1));

    scene.sim.command(scene.gadget, notify(b"too early"));
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(scene.phone), []);

    let mut scene = Scene::subscribed(Sim::new(1));
    scene.sim.command(scene.gadget, notify(b"first"));
    scene.sim.command(scene.gadget, notify(b"second"));
    let stray = peripheral::Request::Notify {
        characteristic: INBOX,
        value: Bytes::from_static(b"not subscribed"),
    };
    scene.sim.command(scene.gadget, stray);
    scene.sim.run_for(SETTLE);

    assert_eq!(
        scene.sim.take_events(scene.phone),
        [notified(b"first"), notified(b"second")]
    );
}

#[test]
fn asking_for_what_a_characteristic_does_not_allow_loses_the_link() {
    let refused = [
        central::Request::Subscribe {
            characteristic: INBOX,
        },
        central::Request::Subscribe {
            characteristic: Uuid(0xFF),
        },
        central::Request::Write {
            characteristic: OUTBOX,
            value: Bytes::from_static(b"x"),
        },
        central::Request::Write {
            characteristic: Uuid(0xFF),
            value: Bytes::from_static(b"x"),
        },
    ];

    for request in refused {
        let mut scene = Scene::connected(Sim::new(1));
        scene.sim.command(scene.phone, request);
        scene.sim.run_for(SETTLE);

        assert_eq!(scene.sim.take_events(scene.phone), [LOST]);
        assert_eq!(
            scene.sim.take_events(scene.gadget),
            [peripheral::Notice::Disconnected]
        );
        assert_eq!(scene.sim.census().links, 0);
    }
}

#[test]
fn the_side_that_drops_the_link_hears_no_more_and_the_other_side_learns_of_it() {
    let mut by_central = Scene::subscribed(Sim::new(1));
    let disconnect = central::Request::Disconnect;
    by_central.sim.command(by_central.phone, disconnect);
    by_central.sim.run_for(SETTLE);
    let mut by_peripheral = Scene::subscribed(Sim::new(1));
    let disconnect = peripheral::Request::Disconnect;
    by_peripheral.sim.command(by_peripheral.gadget, disconnect);
    by_peripheral.sim.run_for(SETTLE);

    assert_eq!(by_central.sim.take_events(by_central.phone), []);
    assert_eq!(
        by_central.sim.take_events(by_central.gadget),
        [peripheral::Notice::Disconnected]
    );
    assert_eq!(by_peripheral.sim.take_events(by_peripheral.gadget), []);
    assert_eq!(by_peripheral.sim.take_events(by_peripheral.phone), [LOST]);
    assert_eq!(by_central.sim.census().links, 0);
    assert_eq!(by_peripheral.sim.census().links, 0);
}

#[test]
fn a_central_does_not_look_again_by_itself_after_the_link_is_lost_but_can_be_asked_to() {
    let mut scene = Scene::subscribed(Sim::new(1));
    let link = scene.sim.links()[0].id;

    scene.sim.reset_link(link);
    scene.sim.run_for(10 * RESCAN);
    assert_eq!(scene.sim.take_events(scene.phone), [LOST]);
    assert_eq!(
        scene.sim.take_events(scene.gadget),
        [peripheral::Notice::Disconnected]
    );
    scene.look();
    scene.sim.run_for(SETTLE);

    assert_eq!(scene.sim.take_events(scene.phone), [found()]);
    // 新的连接上，先前订阅的通知不再有效。
    scene.sim.command(scene.gadget, notify(b"stale"));
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(scene.phone), []);
}

#[test]
fn stopping_the_search_means_the_peripheral_is_not_connected_when_it_appears() {
    let mut scene = Scene::new(Sim::new(1));
    scene.look();
    scene.sim.run_for(3 * RESCAN);

    scene.sim.command(scene.phone, central::Request::Disconnect);
    scene.sim.command(scene.gadget, serve());
    scene.sim.run_for(10 * RESCAN);

    assert_eq!(scene.sim.take_events(scene.phone), []);
    assert_eq!(scene.sim.take_events(scene.gadget), []);
}

#[test]
fn a_search_stopped_while_the_connection_is_being_made_leaves_no_link_behind() {
    let mut scene = Scene::new(Sim::new(1));
    scene.sim.command(scene.gadget, serve());

    // 同一时刻先要求查找、再要求停止查找：连接的请求已经发出，结果尚在途中。
    scene.look();
    scene.sim.command(scene.phone, central::Request::Disconnect);
    scene.sim.run_for(10 * RESCAN);

    assert_eq!(scene.sim.take_events(scene.phone), []);
    assert_eq!(
        scene.sim.take_events(scene.gadget),
        [
            peripheral::Notice::Connected,
            peripheral::Notice::Disconnected
        ]
    );
    assert_eq!(scene.sim.census().links, 0);
    // 此后再次要求查找时，仍然可以找到。
    scene.look();
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(scene.phone), [found()]);
}

/// 直接驱动中心一侧的适配器：交给它一项输入，返回它给出的动作。
fn fed(
    scanner: &mut Strict<Scanner>,
    now: Instant,
    input: InputOf<Scanner>,
) -> Vec<OutputOf<Scanner>> {
    scanner.handle(now, input);
    std::iter::from_fn(|| scanner.poll_output(now)).collect()
}

#[test]
fn the_search_is_repeated_at_the_set_interval_and_not_before() {
    let peer = SocketAddr::from(([192, 0, 2, 1], PORT));
    let dial = |number| {
        Output::Below(stream::Request::Connect {
            request: ConnectRequest(number),
            to: peer,
        })
    };
    let mut scanner = Strict::new(Scanner::new(peer));
    let start = Instant::ORIGIN;
    assert!(scanner.poll_output(start).is_none());

    let looked = fed(
        &mut scanner,
        start,
        Input::Above(central::Request::Connect { service: SERVICE }),
    );
    let failed = stream::Notice::ConnectFailed {
        request: ConnectRequest(1),
    };
    let refused = fed(&mut scanner, start, Input::Below(failed));
    let wake = scanner.next_wake();
    let early = fed(&mut scanner, start + RESCAN / 2, Input::Tick);
    let due = fed(&mut scanner, start + RESCAN, Input::Tick);

    assert_eq!(looked, [dial(1)]);
    assert!(refused.is_empty());
    assert_eq!(wake, Some(start + RESCAN));
    assert!(early.is_empty(), "{early:?}");
    assert_eq!(due, [dial(2)]);
    assert_eq!(scanner.next_wake(), None);
}

#[test]
fn a_tick_while_a_connection_exists_does_not_start_another_search() {
    let peer = SocketAddr::from(([192, 0, 2, 1], PORT));
    let mut scanner = Strict::new(Scanner::new(peer));
    let start = Instant::ORIGIN;
    assert!(scanner.poll_output(start).is_none());
    fed(
        &mut scanner,
        start,
        Input::Above(central::Request::Connect { service: SERVICE }),
    );
    let connected = stream::Notice::Connected {
        request: ConnectRequest(1),
        conn: ConnId(7),
    };
    assert!(fed(&mut scanner, start, Input::Below(connected)).is_empty());

    let ticked = fed(&mut scanner, start + 10 * RESCAN, Input::Tick);

    assert!(ticked.is_empty(), "{ticked:?}");
    assert_eq!(scanner.next_wake(), None);
}

#[test]
fn a_second_central_is_turned_away_while_the_first_is_connected() {
    let mut scene = Scene::connected(Sim::new(1));
    let peer = SocketAddr::new(scene.sim.address(scene.gadget.id()), PORT);
    let second: Phone = Stack::new(Strict::new(Scanner::new(peer)), Bare::default());
    let second = scene.sim.add_node("second", second);

    let connect = central::Request::Connect { service: SERVICE };
    scene.sim.command(second, connect);
    scene.sim.run_for(3 * RESCAN);
    assert_eq!(scene.sim.take_events(second), []);
    assert_eq!(scene.sim.take_events(scene.gadget), []);
    // 第一台离开之后，第二台可以建立连接。
    scene.sim.command(scene.phone, central::Request::Disconnect);
    scene.sim.run_for(RESCAN + SETTLE);

    assert_eq!(scene.sim.take_events(second), [found()]);
}

#[test]
fn garbled_bytes_never_reach_either_side_as_anything_but_values_or_a_lost_link() {
    let links_lost = Cell::new(0);
    let values_changed = Cell::new(0);
    sweep(0..200, |seed| {
        let mut scene = Scene::subscribed(Sim::new(seed));
        let link = scene.sim.links()[0].id;
        scene.sim.garble(link, End::Initiator, 3);
        scene.sim.garble(link, End::Acceptor, 3);

        for _ in 0..20 {
            scene.sim.command(scene.gadget, notify(b"from the gadget"));
            scene.sim.command(scene.phone, write(b"from the phone"));
            scene.sim.run_for(SETTLE);
        }

        let seen = scene.sim.take_events(scene.phone);
        let lost = seen.iter().filter(|notice| **notice == LOST).count();
        assert!(lost <= 1);
        if lost == 1 {
            assert_eq!(seen.last(), Some(&LOST));
            assert_eq!(scene.sim.census().links, 0);
        }
        assert!(seen.iter().all(|notice| matches!(
            notice,
            central::Notice::Written
                | central::Notice::Notified { .. }
                | central::Notice::Disconnected(_)
        )));
        links_lost.set(links_lost.get() + lost);
        let changed = |notice: &&central::Notice| {
            matches!(notice, central::Notice::Notified { .. })
                && **notice != notified(b"from the gadget")
        };
        values_changed.set(values_changed.get() + seen.iter().filter(changed).count());
    });
    // 两种结果在这些种子中均出现过，上述断言才有意义。
    assert!(links_lost.get() > 20, "{}", links_lost.get());
    assert!(values_changed.get() > 20, "{}", values_changed.get());
}

#[test]
fn values_arrive_whole_and_in_order_in_harsh_worlds() {
    sweep(0..100, |seed| {
        let mut sim = Sim::harsh(seed);
        let gadget = Stack::new(Strict::new(Advertiser::new(PORT, LIMIT)), Bare::default());
        let gadget: Node<Gadget> = sim.add_node("gadget", gadget);
        let peer = SocketAddr::new(sim.address(gadget.id()), PORT);
        let phone: Phone = Stack::new(Strict::new(Scanner::new(peer)), Bare::default());
        let phone = sim.add_node("phone", phone);
        sim.command(gadget, serve());
        sim.command(phone, central::Request::Connect { service: SERVICE });
        sim.run_for(Duration::from_secs(5));
        assert_eq!(sim.take_events(phone), [found()]);
        let subscribe = central::Request::Subscribe {
            characteristic: OUTBOX,
        };
        sim.command(phone, subscribe);
        sim.run_for(Duration::from_secs(5));
        sim.take_events(phone);
        sim.take_events(gadget);

        let values: Vec<Vec<u8>> = (0..40u8).map(|n| vec![n; usize::from(n) * 5]).collect();
        for value in &values {
            sim.command(
                gadget,
                peripheral::Request::Notify {
                    characteristic: OUTBOX,
                    value: Bytes::from(value.clone()),
                },
            );
            sim.command(
                phone,
                central::Request::Write {
                    characteristic: INBOX,
                    value: Bytes::from(value.clone()),
                },
            );
        }
        sim.run_for(Duration::from_secs(30));

        let to_gadget: Vec<_> = values.iter().map(|value| written(value)).collect();
        assert_eq!(sim.take_events(gadget), to_gadget);
        let to_phone = sim.take_events(phone);
        let pushed: Vec<_> = to_phone
            .iter()
            .filter(|notice| matches!(notice, central::Notice::Notified { .. }))
            .cloned()
            .collect();
        let expected: Vec<_> = values.iter().map(|value| notified(value)).collect();
        assert_eq!(pushed, expected);
        assert_eq!(to_phone.len(), 2 * values.len());
    });
}
