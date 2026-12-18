//! 在邻居中找出等待邀请的车机：直接驱动状态机，核对它询问邻居的时刻、试探的地址与报告的内容；
//! 另在仿真中面对虚拟亿连车机，核对试探不影响此后的邀请。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Rng, Roster, Sim};
use box_types::lookup::{Instance, Notice, Request};
use box_types::stream::{self, ConnId, ConnectRequest, Streams};
use box_types::{neighbour, Beside, Either, Input, InputOf, Instant, Machine, Output, OutputOf};
use box_types::{Passthrough, Stack, Strict};
use bytes::BytesMut;
use proto_easyconn::discovery::SERVICE;
use proto_easyconn::head_unit::{Car, Event, Manner};
use proto_easyconn::invite::{self, Inviter, PORT};
use proto_easyconn::probe::{Prober, MOST_TRACKED, ROUND};

type Out = OutputOf<Prober>;

const MS: Duration = Duration::from_millis(1);

/// 网络上的第 `host` 台主机。
fn neighbour(host: u8) -> Ipv4Addr {
    Ipv4Addr::new(192, 168, 4, host)
}

fn seek(kind: &str) -> InputOf<Prober> {
    Input::Above(Request::Seek {
        kind: kind.to_string(),
    })
}

fn listed(hosts: impl IntoIterator<Item = u8>) -> InputOf<Prober> {
    let neighbours = hosts.into_iter().map(neighbour).collect();
    Input::Below(Either::Right(neighbour::Notice::Listed(neighbours)))
}

fn connected(request: u32, conn: u32) -> InputOf<Prober> {
    Input::Below(Either::Left(stream::Notice::Connected {
        request: ConnectRequest(request),
        conn: ConnId(conn),
    }))
}

fn refused(request: u32) -> InputOf<Prober> {
    Input::Below(Either::Left(stream::Notice::ConnectFailed {
        request: ConnectRequest(request),
    }))
}

/// 询问邻居。
fn list() -> Out {
    Output::Below(Either::Right(neighbour::Request::List))
}

/// 试探第 `host` 台主机的邀请端口。
fn probe(request: u32, host: u8) -> Out {
    Output::Below(Either::Left(stream::Request::Connect {
        request: ConnectRequest(request),
        to: SocketAddr::new(IpAddr::V4(neighbour(host)), PORT),
    }))
}

fn close(conn: u32) -> Out {
    Output::Below(Either::Left(stream::Request::Close { conn: ConnId(conn) }))
}

/// 报告第 `host` 台主机是一台等待邀请的车机。
fn found(host: u8) -> Out {
    let name = format!("192.168.4.{host}");
    Output::Above(Notice::Found(Instance {
        host: name.clone(),
        name,
        address: neighbour(host),
        port: PORT,
        txt: Vec::new(),
    }))
}

struct Driven {
    prober: Strict<Prober>,
    now: Instant,
}

impl Driven {
    fn new() -> Driven {
        let mut driven = Driven {
            prober: Strict::new(Prober::new()),
            now: Instant::ORIGIN,
        };
        assert_eq!(driven.drain(), [], "构造之后没有任何动作");
        driven
    }

    /// 已被要求查找车机，第一次询问邻居已发出。
    fn seeking() -> Driven {
        let mut driven = Driven::new();
        assert_eq!(driven.feed(seek(SERVICE)), [list()]);
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.prober.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Prober>) -> Vec<Out> {
        self.prober.handle(self.now, input);
        self.drain()
    }

    /// 时间经过 `by`，然后唤醒一次。
    fn after(&mut self, by: Duration) -> Vec<Out> {
        self.now = self.now + by;
        self.feed(Input::Tick)
    }
}

#[test]
fn until_asked_to_seek_cars_it_does_nothing() {
    let mut driven = Driven::new();

    assert_eq!(driven.prober.next_wake(), None);
    assert_eq!(driven.after(ROUND), []);
    // 没有在查找时列出的邻居不予试探。
    assert_eq!(driven.feed(listed([2, 3])), []);
}

#[test]
fn asked_to_seek_cars_it_asks_for_the_neighbours_at_once_and_then_every_round() {
    let mut driven = Driven::new();
    driven.now = driven.now + MS * 5;

    assert_eq!(driven.feed(seek(SERVICE)), [list()]);
    assert_eq!(driven.prober.next_wake(), Some(driven.now + ROUND));

    assert_eq!(driven.after(ROUND - MS), []);
    assert_eq!(driven.after(MS), [list()]);
    assert_eq!(driven.prober.next_wake(), Some(driven.now + ROUND));
}

#[test]
fn the_round_is_due_whatever_input_arrives_then() {
    let mut driven = Driven::seeking();
    driven.now = driven.now + ROUND;

    assert_eq!(driven.feed(listed([2])), [probe(1, 2), list()]);
}

#[test]
fn each_neighbour_is_tried_on_the_invitation_port() {
    let mut driven = Driven::seeking();

    assert_eq!(driven.feed(listed([2, 9])), [probe(1, 2), probe(2, 9)]);
    // 同一轮中重复列出的地址只试探一次。
    assert_eq!(driven.feed(listed([5, 5])), [probe(3, 5)]);
}

#[test]
fn a_neighbour_that_accepts_is_reported_once_as_a_car_and_the_connection_is_closed_at_once() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2, 9]));

    assert_eq!(driven.feed(connected(2, 70)), [close(70), found(9)]);

    // 已报告的地址不再试探；仍在试探之中的地址不重复试探。
    assert_eq!(driven.after(ROUND), [list()]);
    assert_eq!(driven.feed(listed([2, 9])), []);
}

#[test]
fn a_neighbour_that_refuses_is_tried_again_in_the_next_round() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2, 9]));

    assert_eq!(driven.feed(refused(1)), []);

    driven.after(ROUND);
    assert_eq!(driven.feed(listed([2, 9])), [probe(3, 2)]);
}

#[test]
fn asked_again_it_forgets_what_it_reported_and_reports_it_anew() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2]));
    driven.feed(connected(1, 70));
    driven.now = driven.now + MS;

    // 再次被要求查找：随即询问邻居，此前报告过的地址重新试探、重新报告。
    assert_eq!(driven.feed(seek(SERVICE)), [list()]);
    assert_eq!(driven.prober.next_wake(), Some(driven.now + ROUND));
    assert_eq!(driven.feed(listed([2])), [probe(2, 2)]);
    assert_eq!(driven.feed(connected(2, 71)), [close(71), found(2)]);
}

#[test]
fn a_probe_begun_before_it_was_asked_again_still_counts() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2]));

    driven.feed(seek(SERVICE));
    // 该地址仍在试探之中，不重复试探；连接建立时报告。
    assert_eq!(driven.feed(listed([2])), []);
    assert_eq!(driven.feed(connected(1, 70)), [close(70), found(2)]);
}

#[test]
fn asked_for_another_kind_of_service_it_stops_and_reports_nothing_more() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2, 9]));
    driven.feed(connected(1, 70));

    assert_eq!(driven.feed(seek("_airplay._tcp")), []);
    assert_eq!(driven.prober.next_wake(), None);
    assert_eq!(driven.after(ROUND), []);

    // 此前开始的试探：连接建立时只是关闭，不报告；邻居列出时不予试探。
    assert_eq!(driven.feed(connected(2, 71)), [close(71)]);
    assert_eq!(driven.feed(listed([2, 9, 11])), []);

    // 重新查找车机时，此前报告过的地址重新试探。
    assert_eq!(driven.feed(seek(SERVICE)), [list()]);
    assert_eq!(
        driven.feed(listed([2, 9])),
        [probe(3, 2), probe(4, 9)],
        "两个地址均不再处于试探之中，也不再记为已报告"
    );
}

#[test]
fn no_more_than_the_limit_is_tracked_and_the_other_neighbours_take_their_turn() {
    let most = u8::try_from(MOST_TRACKED).expect("上限不超过一个字节");
    let hosts = || 1..=most + 8;
    let mut driven = Driven::seeking();

    // 第一轮：自第一个邻居起，试探到上限为止。
    let first: Vec<Out> = (1..=most)
        .map(|host| probe(u32::from(host), host))
        .collect();
    assert_eq!(driven.feed(listed(hosts())), first);

    // 上限之内没有空余时，下一轮不再试探。
    driven.after(ROUND);
    assert_eq!(driven.feed(listed(hosts())), []);

    // 其中一台是车机，其余均无法连接：已报告的地址仍计入上限。
    assert_eq!(driven.feed(connected(1, 70)), [close(70), found(1)]);
    for request in 2..=u32::from(most) {
        assert_eq!(driven.feed(refused(request)), []);
    }

    // 下一轮自上一轮停下之处继续，轮到末尾之后回到开头，略过已报告的地址。
    driven.after(ROUND);
    let next = (most + 1..=most + 8).chain(2..=most - 8);
    let second: Vec<Out> = next
        .zip(u32::from(most) + 1..)
        .map(|(host, request)| probe(request, host))
        .collect();
    assert_eq!(second.len(), MOST_TRACKED - 1);
    assert_eq!(driven.feed(listed(hosts())), second);
}

#[test]
fn when_the_neighbour_tried_last_is_gone_the_next_round_starts_from_the_first() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2, 9]));
    driven.feed(refused(1));
    driven.feed(refused(2));

    driven.after(ROUND);
    assert_eq!(driven.feed(listed([4, 5])), [probe(3, 4), probe(4, 5)]);
    // 没有邻居时不试探。
    driven.feed(refused(3));
    driven.feed(refused(4));
    assert_eq!(driven.feed(listed([])), []);
}

#[test]
fn a_result_of_a_request_it_never_made_only_gets_the_connection_closed() {
    let mut driven = Driven::seeking();
    driven.feed(listed([2]));

    assert_eq!(driven.feed(connected(99, 70)), [close(70)]);
    assert_eq!(driven.feed(refused(99)), []);
    // 它发起的试探不受影响。
    assert_eq!(driven.feed(connected(1, 71)), [close(71), found(2)]);
}

#[test]
fn nothing_else_the_streams_report_brings_any_action() {
    let mut driven = Driven::seeking();
    let from = SocketAddr::new(IpAddr::V4(neighbour(2)), 40_000);
    let others = [
        stream::Notice::Accepted {
            port: PORT,
            conn: ConnId(1),
            from,
        },
        stream::Notice::Data {
            conn: ConnId(1),
            bytes: BytesMut::from(&b"x"[..]),
        },
        stream::Notice::Closed { conn: ConnId(1) },
    ];

    for notice in others {
        assert_eq!(driven.feed(Input::Below(Either::Left(notice))), []);
    }
}

#[test]
fn whatever_arrives_in_whatever_order_it_holds_together() {
    for seed in 0..200 {
        let mut dice = Rng::new(seed);
        let mut driven = Driven::new();
        // 已发出、尚无结果的连接请求。
        let mut asked: Vec<u32> = Vec::new();
        let mut conns = 0;
        for _ in 0..300 {
            driven.now = driven.now + Duration::from_millis(dice.below(2_000));
            let input = match dice.below(6) {
                0 => seek(if dice.below(4) == 0 {
                    "_other._tcp"
                } else {
                    SERVICE
                }),
                1 => {
                    let count = dice.below(48);
                    let hosts = (0..count).map(|_| u8::try_from(dice.below(64)).expect("小于 64"));
                    listed(hosts.collect::<Vec<u8>>())
                }
                2 | 3 if !asked.is_empty() => {
                    let index = usize::try_from(dice.below(asked.len() as u64)).expect("在范围内");
                    let request = asked.swap_remove(index);
                    if dice.below(2) == 0 {
                        conns += 1;
                        connected(request, conns)
                    } else {
                        refused(request)
                    }
                }
                _ => Input::Tick,
            };
            for output in driven.feed(input) {
                if let Output::Below(Either::Left(stream::Request::Connect { request, to })) =
                    output
                {
                    assert_eq!(to.port(), PORT, "种子 {seed}");
                    asked.push(request.0);
                }
            }
            assert!(asked.len() <= MOST_TRACKED, "种子 {seed}");
        }
    }
}

/// 仿真中的转接盒一侧：字节流与邻居表之上是查找的状态机。
type Probing = Stack<Beside<Passthrough<Streams>, Roster>, Prober>;

#[test]
fn among_the_neighbours_only_the_car_is_found_and_being_probed_does_not_disturb_it() {
    let mut sim = Sim::new(5);
    let nth = |index: usize| match Sim::nth_address(index) {
        IpAddr::V4(address) => address,
        IpAddr::V6(_) => panic!("仿真中的地址是 IPv4 地址"),
    };
    // 邻居表中依次是：一台不监听邀请端口的主机、车机、一台已不在网络上的主机。
    let (box_at, bystander_at, car_at, gone) = (nth(0), nth(1), nth(2), nth(9));
    let ports = Beside::new(
        Passthrough::new(),
        Roster::new([bystander_at, car_at, gone]),
    );
    let boxed = sim.add_node::<Probing>("box", Stack::new(ports, Prober::new()));
    let inviter = Inviter::new(invite::Settings {
        package: "org.example.box".to_string(),
    });
    let bystander = sim.add_node("bystander", Strict::new(inviter));
    let car = sim.add_node(
        "car",
        Strict::new(Car::new(IpAddr::V4(box_at), Manner::default())),
    );

    sim.command(
        boxed,
        Request::Seek {
            kind: SERVICE.to_string(),
        },
    );
    sim.run_for(ROUND * 3);

    // 只报告车机，且只报告一次。
    let name = car_at.to_string();
    let instance = Instance {
        host: name.clone(),
        name,
        address: car_at,
        port: PORT,
        txt: Vec::new(),
    };
    assert_eq!(sim.take_events(boxed), [Notice::Found(instance)]);
    assert_eq!(sim.census().links, 0, "试探所用的连接均已关闭");
    // 车机对试探不作处理：没有上报任何事件。
    assert_eq!(sim.take_events(car), []);
    assert_eq!(sim.take_events(bystander), []);

    // 此后的邀请不受影响：车机应答邀请。
    let at = SocketAddr::new(IpAddr::V4(car_at), PORT);
    sim.command(bystander, invite::Command::Invite { car: at });
    sim.run_for(Duration::from_millis(200));
    assert_eq!(sim.take_events(bystander), [invite::Event::Invited]);
    let invited = |event: &Event| matches!(event, Event::Invited { .. });
    assert!(sim.take_events(car).iter().any(invited));
}
