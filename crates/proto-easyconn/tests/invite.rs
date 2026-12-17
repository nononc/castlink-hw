//! 直接驱动邀请车机反向连接的状态机：它发出的每一个字节、每一个时限，以及车机不遵守协议时的表现。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::Rng;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Supply};
use bytes::{Bytes, BytesMut};
use proto_easyconn::business::{self, Kind, Packet};
use proto_easyconn::invite::{
    accepts, body, names_an_iphone, package, Command, Event, Failure, Inviter, Settings,
    AGAIN_AFTER, COOLDOWN, PHONE_TYPE, PORT, STEP_LIMIT,
};

type Out = OutputOf<Inviter>;

const MS: Duration = Duration::from_millis(1);
/// 车机等待邀请的地址与端口。
const CAR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1)), PORT);
/// 另一个地址上、另一个端口。
const ELSEWHERE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7)), 20_930);

/// 最上层没有可拉取的一方。
struct Top;

impl Supply<core::convert::Infallible> for Top {
    fn pull(&mut self, lane: core::convert::Infallible, _budget: usize, _out: &mut Segments) {
        match lane {}
    }
}

fn dial(request: u32, car: SocketAddr) -> Out {
    Output::Below(Request::Connect {
        request: ConnectRequest(request),
        to: car,
    })
}

fn close(conn: ConnId) -> Out {
    Output::Below(Request::Close { conn })
}

fn failed(failure: Failure) -> Out {
    Output::Above(Event::Failed(failure))
}

fn ack(body: &'static [u8]) -> Packet {
    Packet {
        command: 0x7000_0011,
        body: Bytes::from_static(body),
        extra: 0,
    }
}

fn wire(packet: &Packet) -> Vec<u8> {
    let mut out = BytesMut::new();
    business::encode(Kind::Business, packet, &mut out).expect("可以容纳");
    out.to_vec()
}

struct Driven {
    machine: Strict<Inviter>,
    now: Instant,
    conns: u32,
}

impl Driven {
    fn new() -> Self {
        let mut driven = Driven {
            machine: Strict::new(Inviter::new(Settings {
                package: "org.example.box".to_string(),
            })),
            now: Instant::ORIGIN,
            conns: 0,
        };
        assert!(driven.drain().is_empty(), "给出地址之前不执行任何动作");
        assert_eq!(driven.machine.next_wake(), None);
        driven
    }

    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.machine.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Inviter>) -> Vec<Out> {
        self.machine.handle(self.now, input);
        self.drain()
    }

    fn command(&mut self, command: Command) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    fn notice(&mut self, notice: Notice) -> Vec<Out> {
        self.feed(Input::Below(notice))
    }

    /// 时间推进 `by`，途中在状态机要求唤醒的各个时刻逐一唤醒。返回途中的动作及其时刻。
    fn advance(&mut self, by: Duration) -> Vec<(Instant, Out)> {
        let target = self.now + by;
        let mut seen = Vec::new();
        for _ in 0..10_000 {
            match self.machine.next_wake().filter(|wake| *wake <= target) {
                Some(wake) => {
                    self.now = self.now.max(wake);
                    let now = self.now;
                    seen.extend(self.feed(Input::Tick).into_iter().map(|out| (now, out)));
                }
                None => {
                    self.now = target;
                    return seen;
                }
            }
        }
        panic!("状态机一直要求在同一时刻唤醒");
    }

    /// 第 `request` 次连接请求的连接已建立，返回连接编号。建立连接本身不产生动作。
    fn connected(&mut self, request: u32) -> ConnId {
        self.conns += 1;
        let conn = ConnId(self.conns);
        let outputs = self.notice(Notice::Connected {
            request: ConnectRequest(request),
            conn,
        });
        assert!(outputs.is_empty(), "建立连接不应立即产生动作：{outputs:?}");
        conn
    }

    /// 状态机在该连接上待发送的字节。
    fn written(&mut self, conn: ConnId) -> Vec<u8> {
        let mut out = Segments::new();
        self.machine
            .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut Top);
        assert!(self.drain().is_empty(), "拉取不应产生其他动作");
        out.parts().concat()
    }

    fn hears(&mut self, conn: ConnId, bytes: &[u8]) -> Vec<Out> {
        self.notice(Notice::Data {
            conn,
            bytes: BytesMut::from(bytes),
        })
    }

    /// 已给出地址、邀请端口的连接已建立、邀请已被取走。返回该连接。
    fn asking(&mut self) -> ConnId {
        assert_eq!(self.command(Command::Invite { car: CAR }), [dial(1, CAR)]);
        let conn = self.connected(1);
        assert!(!self.written(conn).is_empty());
        conn
    }

    /// 一次邀请被车机应答，返回应答引出的动作。
    fn invited(&mut self) -> Vec<Out> {
        let conn = self.asking();
        self.hears(conn, &wire(&ack(br#"{"status":true}"#)))
    }
}

#[test]
fn the_port_and_the_timings_are_fixed() {
    assert_eq!(PORT, 10930);
    assert_eq!(STEP_LIMIT, Duration::from_secs(1));
    assert_eq!(AGAIN_AFTER, Duration::from_millis(500));
    assert_eq!(COOLDOWN, Duration::from_millis(200));
}

#[test]
fn the_invitation_names_the_package_and_a_phone_of_exactly_three_characters() {
    assert_eq!(PHONE_TYPE, "iOS");
    assert_eq!(
        body("org.example.box"),
        Bytes::from_static(br#"{"packageName":"org.example.box","phoneType":"iOS"}"#)
    );
    assert_eq!(
        body("a\"b"),
        Bytes::from_static(br#"{"packageName":"a\"b","phoneType":"iOS"}"#),
        "包名中的引号须转义"
    );
    assert!(names_an_iphone(&body("org.example.box")));
    // 车机读出的包名即为写入的包名。
    assert_eq!(
        package(&body("org.example.box")).as_deref(),
        Some("org.example.box")
    );
    assert_eq!(package(&body("a\"b")).as_deref(), Some("a\"b"));
    assert_eq!(package(br#"{"packageName":7}"#), None);
    assert_eq!(package(b"{}"), None);
    assert_eq!(package(b"not json"), None);
}

#[test]
fn the_car_takes_only_ios_spelled_exactly_for_an_iphone() {
    let named = |kind: &str| names_an_iphone(format!(r#"{{"phoneType":"{kind}"}}"#).as_bytes());

    assert!(named("iOS"));
    assert!(named("IOS"));
    for other in ["iPhone", "ios", "Android", "", "iOS "] {
        assert!(!named(other), "{other:?}");
    }
    assert!(!names_an_iphone(br#"{"phoneType":3}"#));
    assert!(!names_an_iphone(b"{}"));
    assert!(!names_an_iphone(b"not json"));
}

#[test]
fn an_answer_is_a_refusal_only_when_it_says_status_false() {
    for accepted in [
        &br#"{"status":true}"#[..],
        br#"{"status":1}"#,
        br#"{"status":"no"}"#,
        b"{}",
        b"",
        b"not json",
        b"[false]",
    ] {
        assert!(accepts(accepted), "{:?}", Bytes::copy_from_slice(accepted));
    }
    for refused in [&br#"{"status":false}"#[..], br#"{"status":0}"#] {
        assert!(!accepts(refused), "{:?}", Bytes::copy_from_slice(refused));
    }
}

#[test]
fn given_the_cars_address_it_dials_the_invite_port_at_once() {
    let mut driven = Driven::new();

    assert_eq!(driven.command(Command::Invite { car: CAR }), [dial(1, CAR)]);
    assert_eq!(driven.machine.next_wake(), Some(driven.now + STEP_LIMIT));
}

#[test]
fn once_connected_it_sends_exactly_one_invitation_as_a_business_packet() {
    let mut driven = Driven::new();
    driven.command(Command::Invite { car: CAR });
    let conn = driven.connected(1);

    let mut expected = Vec::new();
    let body = br#"{"packageName":"org.example.box","phoneType":"iOS"}"#;
    let total = u32::try_from(body.len() + 16).expect("四个字节可以表示");
    expected.extend(0x7000_0010u32.to_le_bytes());
    expected.extend(total.to_le_bytes());
    expected.extend((0x7000_0010u32 ^ total).to_le_bytes());
    expected.extend(0u32.to_le_bytes());
    expected.extend(body);

    assert!(
        driven.written(ConnId(77)).is_empty(),
        "其他连接拉取时不提供数据"
    );
    assert_eq!(driven.written(conn), expected);
    assert!(driven.written(conn).is_empty(), "只发送一次");
    assert_eq!(driven.machine.next_wake(), Some(driven.now + STEP_LIMIT));
}

#[test]
fn an_answered_invitation_is_reported_and_its_connection_closed() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    let outputs = driven.hears(conn, &wire(&ack(br#"{"status":true}"#)));

    assert_eq!(outputs, [close(conn), Output::Above(Event::Invited)]);
}

#[test]
fn the_answer_may_arrive_a_byte_at_a_time() {
    let mut driven = Driven::new();
    let conn = driven.asking();
    let answer = wire(&ack(b"{}"));
    let (last, rest) = answer.split_last().expect("不为空");

    for byte in rest {
        assert_eq!(driven.hears(conn, &[*byte]), []);
    }
    assert_eq!(
        driven.hears(conn, &[*last]),
        [close(conn), Output::Above(Event::Invited)]
    );
}

#[test]
fn while_the_car_has_not_come_it_asks_again_after_every_answer() {
    let mut driven = Driven::new();
    driven.invited();
    let answered = driven.now;

    for round in 2..=4 {
        let seen = driven.advance(AGAIN_AFTER);
        assert_eq!(seen, [(driven.now, dial(round, CAR))], "第 {round} 次");
        let conn = driven.connected(round);
        assert!(!driven.written(conn).is_empty());
        driven.hears(conn, &wire(&ack(b"{}")));
    }
    assert_eq!(driven.now, answered + AGAIN_AFTER * 3);
}

#[test]
fn it_does_not_ask_again_a_moment_too_early() {
    let mut driven = Driven::new();
    driven.invited();

    assert_eq!(driven.advance(AGAIN_AFTER - MS), []);
    assert_eq!(driven.advance(MS).len(), 1);
}

#[test]
fn once_the_car_has_joined_it_stops_asking() {
    let mut driven = Driven::new();
    driven.invited();

    assert_eq!(driven.command(Command::Joined), []);

    assert_eq!(driven.machine.next_wake(), None);
    assert_eq!(driven.advance(Duration::from_secs(60)), []);
}

#[test]
fn a_car_that_joins_while_the_invite_port_is_being_dialed_gets_the_late_connection_closed() {
    let mut driven = Driven::new();
    driven.command(Command::Invite { car: CAR });

    assert_eq!(driven.command(Command::Joined), []);
    let late = ConnId(9);
    let outputs = driven.notice(Notice::Connected {
        request: ConnectRequest(1),
        conn: late,
    });

    assert_eq!(outputs, [close(late)]);
    assert!(driven.written(late).is_empty(), "不再发送邀请");
    assert_eq!(driven.machine.next_wake(), None);
}

#[test]
fn a_car_that_joins_while_the_answer_is_awaited_gets_the_invite_connection_closed() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(driven.command(Command::Joined), [close(conn)]);

    // 该连接上延迟到达的应答及其关闭均不再产生影响。
    assert_eq!(driven.hears(conn, &wire(&ack(b"{}"))), []);
    assert_eq!(driven.notice(Notice::Closed { conn }), []);
    assert_eq!(driven.machine.next_wake(), None);
}

#[test]
fn after_the_car_leaves_it_waits_out_the_cooldown_and_then_asks() {
    let mut driven = Driven::new();
    driven.invited();
    driven.command(Command::Joined);
    driven.advance(Duration::from_secs(30));
    let left = driven.now;

    assert_eq!(driven.command(Command::Left), []);

    assert_eq!(driven.machine.next_wake(), Some(left + COOLDOWN));
    assert_eq!(driven.advance(COOLDOWN - MS), []);
    assert_eq!(driven.advance(MS), [(left + COOLDOWN, dial(2, CAR))]);
}

#[test]
fn a_car_reported_gone_while_being_asked_is_not_asked_sooner_than_the_cooldown() {
    let mut driven = Driven::new();
    driven.invited();
    let answered = driven.now;
    driven.advance(AGAIN_AFTER - MS);

    // 再过一毫秒原本就要再次邀请；车机此时才报告离开，自此须间隔完整的冷却时间。
    driven.command(Command::Left);

    assert_eq!(
        driven.advance(COOLDOWN),
        [(answered + (AGAIN_AFTER - MS + COOLDOWN), dial(2, CAR))]
    );
}

#[test]
fn the_cooldown_does_not_bring_a_later_invitation_forward() {
    let mut driven = Driven::new();
    driven.invited();
    let answered = driven.now;

    driven.command(Command::Left);

    assert_eq!(
        driven.advance(AGAIN_AFTER),
        [(answered + AGAIN_AFTER, dial(2, CAR))]
    );
}

#[test]
fn an_answer_that_says_no_or_is_not_the_acknowledgement_is_a_refusal() {
    let unreadable = [0xFFu8; 16];
    let refusals: [Vec<u8>; 3] = [
        wire(&ack(br#"{"status":false}"#)),
        wire(&Packet {
            command: 0x8000_0010,
            body: Bytes::new(),
            extra: 0,
        }),
        unreadable.to_vec(),
    ];

    for refusal in refusals {
        let mut driven = Driven::new();
        let conn = driven.asking();

        assert_eq!(
            driven.hears(conn, &refusal),
            [close(conn), failed(Failure::Refused)],
            "{refusal:02x?}"
        );
        assert_eq!(
            driven.advance(AGAIN_AFTER).len(),
            1,
            "间隔一段时间之后再次邀请"
        );
    }
}

#[test]
fn an_invite_port_that_refuses_the_connection_is_reported_and_tried_again() {
    let mut driven = Driven::new();
    driven.command(Command::Invite { car: CAR });

    let outputs = driven.notice(Notice::ConnectFailed {
        request: ConnectRequest(1),
    });

    assert_eq!(outputs, [failed(Failure::Unreachable)]);
    assert_eq!(
        driven.advance(AGAIN_AFTER),
        [(driven.now, dial(2, CAR))],
        "间隔一段时间之后再次连接"
    );
}

#[test]
fn a_connection_that_takes_too_long_is_given_up_and_closed_if_it_comes_late() {
    let mut driven = Driven::new();
    driven.command(Command::Invite { car: CAR });

    assert_eq!(driven.advance(STEP_LIMIT - MS), []);
    assert_eq!(
        driven.advance(MS),
        [(driven.now, failed(Failure::Unreachable))]
    );

    // 已放弃的邀请延迟到达的结果：连接已建立时予以关闭，未能建立时不再重复报告。
    let late = ConnId(5);
    assert_eq!(
        driven.notice(Notice::Connected {
            request: ConnectRequest(1),
            conn: late,
        }),
        [close(late)]
    );
    assert_eq!(
        driven.notice(Notice::ConnectFailed {
            request: ConnectRequest(1),
        }),
        []
    );
    assert_eq!(driven.advance(AGAIN_AFTER), [(driven.now, dial(2, CAR))]);
}

#[test]
fn what_comes_late_from_an_abandoned_connection_leaves_the_next_attempt_alone() {
    for comes_up_late in [false, true] {
        let mut driven = Driven::new();
        driven.command(Command::Invite { car: CAR });
        driven.advance(STEP_LIMIT);
        assert_eq!(driven.advance(AGAIN_AFTER), [(driven.now, dial(2, CAR))]);

        // 第二次邀请正在建立连接，第一次的结果此时才到达。
        let request = ConnectRequest(1);
        if comes_up_late {
            let late = ConnId(50);
            assert_eq!(
                driven.notice(Notice::Connected {
                    request,
                    conn: late
                }),
                [close(late)]
            );
        } else {
            assert_eq!(driven.notice(Notice::ConnectFailed { request }), []);
        }

        let conn = driven.connected(2);
        assert!(!driven.written(conn).is_empty(), "第二次邀请正常发出");
    }
}

#[test]
fn an_answer_that_takes_too_long_closes_the_connection_and_is_reported() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(driven.advance(STEP_LIMIT - MS), []);
    assert_eq!(
        driven.advance(MS),
        [
            (driven.now, close(conn)),
            (driven.now, failed(Failure::Unanswered))
        ]
    );
    assert_eq!(
        driven.hears(conn, &wire(&ack(b"{}"))),
        [],
        "延迟到达的应答不计入"
    );
}

#[test]
fn a_car_that_hangs_up_without_answering_is_reported_without_closing_again() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(
        driven.notice(Notice::Closed { conn }),
        [failed(Failure::Unanswered)]
    );
    assert_eq!(driven.advance(AGAIN_AFTER), [(driven.now, dial(2, CAR))]);
}

#[test]
fn a_new_address_drops_the_attempt_in_hand_and_is_asked_at_once() {
    let mut dialing = Driven::new();
    dialing.command(Command::Invite { car: CAR });
    assert_eq!(
        dialing.command(Command::Invite { car: ELSEWHERE }),
        [dial(2, ELSEWHERE)]
    );

    let mut asking = Driven::new();
    let conn = asking.asking();
    assert_eq!(
        asking.command(Command::Invite { car: ELSEWHERE }),
        [close(conn), dial(2, ELSEWHERE)]
    );
}

#[test]
fn the_same_address_given_again_changes_nothing() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(driven.command(Command::Invite { car: CAR }), []);

    assert_eq!(
        driven.hears(conn, &wire(&ack(b"{}"))),
        [close(conn), Output::Above(Event::Invited)]
    );
}

#[test]
fn withdrawing_stops_everything_until_an_address_is_given_again() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(driven.command(Command::Withdraw), [close(conn)]);
    assert_eq!(driven.machine.next_wake(), None);
    assert_eq!(driven.advance(Duration::from_secs(60)), []);

    assert_eq!(driven.command(Command::Invite { car: CAR }), [dial(2, CAR)]);
}

#[test]
fn an_address_given_while_the_car_is_in_is_kept_for_when_it_leaves() {
    let mut driven = Driven::new();
    driven.command(Command::Joined);

    assert_eq!(driven.command(Command::Invite { car: CAR }), []);
    assert_eq!(driven.advance(Duration::from_secs(60)), []);

    driven.command(Command::Left);
    assert_eq!(driven.advance(COOLDOWN), [(driven.now, dial(1, CAR))]);
}

#[test]
fn bytes_on_a_connection_it_is_not_waiting_on_are_ignored() {
    let mut driven = Driven::new();
    let conn = driven.asking();

    assert_eq!(driven.hears(ConnId(77), &wire(&ack(b"{}"))), []);
    assert_eq!(driven.notice(Notice::Closed { conn: ConnId(77) }), []);
    assert!(driven.written(ConnId(77)).is_empty());

    assert_eq!(
        driven.hears(conn, &wire(&ack(b"{}"))),
        [close(conn), Output::Above(Event::Invited)]
    );
}

/// 字节流一层遵守约定的随机对端：每个连接请求至多给出一次结果，已关闭的连接不再有事件。
struct Below {
    pending: Vec<ConnectRequest>,
    live: Vec<ConnId>,
    conns: u32,
}

impl Below {
    /// 记录状态机的动作：新提出的连接请求、它关闭的连接。被关闭的连接必须处于打开状态。
    fn observe(&mut self, outputs: Vec<Out>, seed: u64) {
        for output in outputs {
            match output {
                Output::Below(Request::Connect { request, .. }) => self.pending.push(request),
                Output::Below(Request::Close { conn }) => {
                    let before = self.live.len();
                    self.live.retain(|open| *open != conn);
                    assert_eq!(
                        self.live.len() + 1,
                        before,
                        "种子 {seed}：{conn:?} 不处于打开状态"
                    );
                }
                _ => {}
            }
        }
    }

    fn pick<T: Copy>(rng: &mut Rng, from: &[T]) -> Option<T> {
        let index = usize::try_from(rng.below(from.len().max(1) as u64)).expect("可以表示");
        from.get(index).copied()
    }
}

#[test]
fn whatever_happens_in_whatever_order_every_connection_it_opened_ends_up_closed() {
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::new();
        let mut below = Below {
            pending: Vec::new(),
            live: Vec::new(),
            conns: 0,
        };
        for _ in 0..300 {
            let outputs = match rng.below(12) {
                0 => driven.command(Command::Invite {
                    car: if rng.below(2) == 0 { CAR } else { ELSEWHERE },
                }),
                1 => driven.command(Command::Joined),
                2 => driven.command(Command::Left),
                3 => driven.command(Command::Withdraw),
                4 | 5 => match Below::pick(&mut rng, &below.pending) {
                    Some(request) => {
                        below.pending.retain(|pending| *pending != request);
                        below.conns += 1;
                        let conn = ConnId(below.conns);
                        below.live.push(conn);
                        driven.notice(Notice::Connected { request, conn })
                    }
                    None => Vec::new(),
                },
                6 => match Below::pick(&mut rng, &below.pending) {
                    Some(request) => {
                        below.pending.retain(|pending| *pending != request);
                        driven.notice(Notice::ConnectFailed { request })
                    }
                    None => Vec::new(),
                },
                7 | 8 => match Below::pick(&mut rng, &below.live) {
                    Some(conn) => {
                        let len = rng.below(40) as usize;
                        let bytes = if rng.below(3) == 0 {
                            wire(&ack(b"{}"))
                        } else {
                            rng.bytes(len)
                        };
                        driven.hears(conn, &bytes)
                    }
                    None => Vec::new(),
                },
                9 => match Below::pick(&mut rng, &below.live) {
                    Some(conn) => {
                        below.live.retain(|open| *open != conn);
                        driven.notice(Notice::Closed { conn })
                    }
                    None => Vec::new(),
                },
                _ => driven
                    .advance(MS * rng.below(700) as u32)
                    .into_iter()
                    .map(|(_, out)| out)
                    .collect(),
            };
            below.observe(outputs, seed);
            assert!(below.live.len() <= 1, "种子 {seed}：至多持有一条连接");
        }

        // 移除车机，再让尚无结果的连接请求全部建立连接：最终不应保留任何连接。
        let outputs = driven.command(Command::Withdraw);
        below.observe(outputs, seed);
        for request in std::mem::take(&mut below.pending) {
            below.conns += 1;
            let conn = ConnId(below.conns);
            below.live.push(conn);
            let outputs = driven.notice(Notice::Connected { request, conn });
            below.observe(outputs, seed);
        }
        assert_eq!(below.live, [], "种子 {seed}");
        assert_eq!(below.pending, [], "种子 {seed}：移除车机之后不再发起连接");
    }
}
