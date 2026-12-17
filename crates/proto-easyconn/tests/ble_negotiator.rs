//! 直接驱动向车机请求热点的状态机：它写出的每一段、每一个时限，以及车机不遵守协议时的表现。

use std::net::Ipv4Addr;
use std::time::Duration;

use box_sim::Rng;
use box_types::attribute::central::{Ending, Notice, Request};
use box_types::attribute::Uuid;
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Strict};
use bytes::{Bytes, BytesMut};
use proto_easyconn::ble::car::Layout;
use proto_easyconn::ble::message::{
    status, AccessPoint, BuildNet, CarAddress, CarInfo, CarNetwork, FromCar, FromPhone, Password,
    MODE_DIRECT,
};
use proto_easyconn::ble::negotiator::{
    Command, Event, Negotiator, Reason, Settings, ASK_AGAIN, BIND_NOTICE, CLOSE_WITHIN, GAP, HOLD,
    INTRODUCTION_REPLY, QUIET, SETTLE, WHOLE,
};
use proto_easyconn::ble::wire::{encode, Coding, Frame, B362, B363, B364, CHUNK, SERVICE};

type Out = OutputOf<Negotiator>;

const MS: Duration = Duration::from_millis(1);
/// 车机一次至多接收的字节数。
const LIMIT: usize = 182;
const LAYOUTS: [Layout; 3] = [Layout::Single, Layout::Split, Layout::Shared];
/// 用例中等待状态机结束的循环的次数上限。达到上限仍未结束视为不合格，不无限等待。
const ROUNDS: usize = 400;

fn settings() -> Settings {
    Settings {
        phone_type: 1,
        phone_id: "box-0001".to_string(),
    }
}

fn at(elapsed: Duration) -> Instant {
    Instant::from_origin(elapsed)
}

/// 一条报文在线上的字节。
fn wire(frame: &Frame, coding: Coding) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(frame, coding, &mut out).expect("一帧可以容纳");
    out.to_vec()
}

fn hotspot() -> CarNetwork {
    CarNetwork {
        ssid: Some("CarAP-1234".to_string()),
        password: Some(Password("car-secret-1".to_string())),
        mode: Some(1),
        ..CarNetwork::default()
    }
}

fn reply(status: i64, network: Option<CarNetwork>) -> FromCar {
    FromCar::BuildNet(BuildNet {
        status: Some(status),
        phone_ap_frequency: None,
        network,
    })
}

fn joined() -> Event {
    Event::Join {
        ssid: "CarAP-1234".to_string(),
        password: Password("car-secret-1".to_string()),
    }
}

fn events(outputs: &[Out]) -> Vec<Event> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(event) => Some(event.clone()),
            _ => None,
        })
        .collect()
}

fn requests(outputs: &[Out]) -> Vec<Request> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Below(request) => Some(request.clone()),
            _ => None,
        })
        .collect()
}

struct Driven {
    machine: Strict<Negotiator>,
    now: Instant,
    layout: Layout,
}

impl Driven {
    fn new(settings: Settings) -> Self {
        let mut driven = Driven {
            machine: Strict::new(Negotiator::new(settings)),
            now: Instant::ORIGIN,
            layout: Layout::Single,
        };
        assert!(driven.machine.poll_output(driven.now).is_none());
        driven
    }

    fn feed(&mut self, input: InputOf<Negotiator>) -> Vec<Out> {
        self.machine.handle(self.now, input);
        std::iter::from_fn(|| self.machine.poll_output(self.now)).collect()
    }

    fn command(&mut self, command: Command) -> Vec<Out> {
        self.feed(Input::Above(command))
    }

    fn notice(&mut self, notice: Notice) -> Vec<Out> {
        self.feed(Input::Below(notice))
    }

    /// 时间推进到 `target`，途中在状态机要求唤醒的各个时刻逐一唤醒。返回途中的动作及其时刻。
    fn run_until(&mut self, target: Instant) -> Vec<(Instant, Out)> {
        let mut seen = Vec::new();
        for _ in 0..10_000 {
            match self.machine.next_wake().filter(|wake| *wake <= target) {
                Some(wake) => {
                    self.now = self.now.max(wake);
                    let now = self.now;
                    seen.extend(self.feed(Input::Tick).into_iter().map(|out| (now, out)));
                }
                None => {
                    self.now = self.now.max(target);
                    return seen;
                }
            }
        }
        panic!("状态机一直要求在同一时刻唤醒");
    }

    fn advance(&mut self, by: Duration) -> Vec<(Instant, Out)> {
        self.run_until(self.now + by)
    }

    /// 车机经用于通知的特征推送一段。
    fn notified(&mut self, value: &[u8]) -> Vec<Out> {
        let characteristic = self.layout.wiring().notify();
        self.notice(Notice::Notified {
            characteristic,
            value: BytesMut::from(value),
        })
    }

    /// 车机发来一条报文，20 字节一段。
    fn hears(&mut self, message: &FromCar) -> Vec<Out> {
        let bytes = wire(&message.frame(), self.layout.wiring().coding());
        bytes
            .chunks(20)
            .flat_map(|chunk| self.notified(chunk))
            .collect()
    }

    /// `outputs` 中有写出的一段：逐段接收，直到状态机不再写出。返回写出的各段与其余的动作。
    fn take_written(&mut self, mut outputs: Vec<Out>) -> (Vec<Bytes>, Vec<Out>) {
        let mut chunks = Vec::new();
        let mut others = Vec::new();
        for _ in 0..ROUNDS {
            if outputs.is_empty() {
                return (chunks, others);
            }
            let mut wrote = false;
            for output in outputs.drain(..) {
                match output {
                    Output::Below(Request::Write {
                        characteristic,
                        value,
                    }) => {
                        assert_eq!(characteristic, self.layout.wiring().write());
                        assert!(!wrote, "上一段被接收之前不得再写出");
                        wrote = true;
                        chunks.push(value);
                    }
                    other => others.push(other),
                }
            }
            if wrote {
                outputs = self.notice(Notice::Written);
            }
        }
        panic!("每接收一段，状态机就再写出一段，没有终止");
    }

    /// 写出的各段拼接而成的字节。不应有其余的动作。
    fn written(&mut self, outputs: Vec<Out>) -> Vec<u8> {
        let (chunks, others) = self.take_written(outputs);
        assert!(others.is_empty(), "只应当有写出：{others:?}");
        chunks.concat()
    }

    /// 上层要求开始，与车机的连接已建立，车机提供的特征为 `layout`。
    fn reached(layout: Layout) -> Self {
        let mut driven = Driven::new(settings());
        driven.layout = layout;
        assert_eq!(
            driven.command(Command::Begin),
            [Output::Below(Request::Connect { service: SERVICE })]
        );
        let outputs = driven.notice(Notice::Connected {
            characteristics: layout.characteristics(),
            limit: LIMIT,
        });
        assert_eq!(
            outputs,
            [
                Output::Above(Event::Reached),
                Output::Below(Request::Subscribe {
                    characteristic: layout.wiring().notify()
                }),
            ]
        );
        driven
    }

    /// 通知已订阅，自报身份的写入已完成。
    fn introduced(layout: Layout) -> Self {
        let mut driven = Driven::reached(layout);
        assert!(driven.notice(Notice::Subscribed).is_empty());
        let outputs = driven.advance(SETTLE);
        let outputs = outputs.into_iter().map(|(_, output)| output).collect();
        let hello = FromPhone::ClientInfo {
            phone_type: 1,
            phone_id: "box-0001".to_string(),
        };
        assert_eq!(
            driven.written(outputs),
            wire(&hello.frame(), layout.wiring().coding())
        );
        driven
    }

    /// 车机已确认身份，建网请求已写出完毕。
    fn asked(layout: Layout) -> Self {
        let mut driven = Driven::introduced(layout);
        let outputs = driven.hears(&FromCar::Acknowledged);
        assert_eq!(driven.written(outputs), [0x24, 0x50, 0x04, 0x70, 0x0A]);
        driven
    }

    /// 车机已给出热点，连接保留。
    fn settled() -> Self {
        let mut driven = Driven::asked(Layout::Single);
        let outputs = driven.hears(&reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())));
        assert_eq!(outputs, [Output::Above(joined())]);
        driven
    }

    /// 车机要求连接手机的热点。
    fn wanting() -> Self {
        let mut driven = Driven::asked(Layout::Single);
        let outputs = driven.hears(&reply(status::USES_PHONE_ACCESS_POINT, None));
        assert_eq!(outputs, [Output::Above(Event::WantsAccessPoint)]);
        driven
    }
}

fn point(password: &str) -> AccessPoint {
    AccessPoint {
        ssid: "Box".to_string(),
        password: Password(password.to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: Some("172.20.10.1".to_string()),
    }
}

/// 动作中断开的时刻；不应有其他动作。
fn dropped_at(outputs: &[(Instant, Out)]) -> Instant {
    match outputs {
        [(when, Output::Below(Request::Disconnect))] => *when,
        other => panic!("应当只有一次断开：{other:?}"),
    }
}

#[test]
fn the_wiring_a_phone_should_choose_is_the_one_the_car_reads_with() {
    use proto_easyconn::ble::wire::wiring;

    for layout in LAYOUTS {
        assert_eq!(wiring(&layout.characteristics()), Some(layout.wiring()));
    }
}

#[test]
fn nothing_happens_until_the_layer_above_asks_to_begin() {
    let mut driven = Driven::new(settings());

    assert!(driven.advance(Duration::from_secs(600)).is_empty());
    assert_eq!(
        driven.command(Command::Begin),
        [Output::Below(Request::Connect { service: SERVICE })]
    );
}

#[test]
fn the_characteristics_the_car_shows_decide_where_to_listen_and_where_to_write() {
    let expected: [(Layout, Uuid, Uuid); 3] = [
        (Layout::Single, B364, B364),
        (Layout::Split, B364, B363),
        (Layout::Shared, B362, B362),
    ];

    for (layout, notify, write) in expected {
        assert_eq!(layout.wiring().notify(), notify);
        assert_eq!(layout.wiring().write(), write);
        // `reached` 已核对订阅的是哪一条特征，`asked` 已核对每一段写入哪一条特征。
        Driven::asked(layout);
    }
}

#[test]
fn a_car_whose_characteristics_fit_no_known_wiring_is_given_up_and_held_for_two_seconds() {
    let mut driven = Driven::new(settings());
    driven.command(Command::Begin);
    driven.advance(Duration::from_secs(3));
    let connected = driven.now;

    let outputs = driven.notice(Notice::Connected {
        characteristics: vec![Layout::Split.characteristics()[0]],
        limit: LIMIT,
    });
    let later = driven.advance(Duration::from_secs(60));

    assert_eq!(
        outputs,
        [
            Output::Above(Event::Reached),
            Output::Above(Event::Ended(Reason::Unsupported)),
        ]
    );
    assert_eq!(dropped_at(&later), connected + HOLD);
}

#[test]
fn nothing_is_written_until_a_second_after_the_subscription() {
    let mut unsubscribed = Driven::reached(Layout::Single);
    let mut driven = Driven::reached(Layout::Single);
    driven.advance(700 * MS);
    assert!(driven.notice(Notice::Subscribed).is_empty());
    let subscribed = driven.now;

    let before = driven.run_until(subscribed + (SETTLE - MS));
    let then = driven.run_until(subscribed + SETTLE);
    let never = unsubscribed.advance(WHOLE - MS);

    assert!(before.is_empty());
    assert!(
        matches!(
            then.as_slice(),
            [(when, Output::Below(Request::Write { .. }))] if *when == subscribed + SETTLE
        ),
        "{then:?}"
    );
    assert!(never.is_empty());
}

#[test]
fn a_frame_is_written_one_chunk_at_a_time_and_no_chunk_exceeds_twenty_bytes_or_the_limit() {
    for limit in [1, 7, 19, 20, 182] {
        let mut driven = Driven::new(settings());
        driven.command(Command::Begin);
        driven.notice(Notice::Connected {
            characteristics: Layout::Single.characteristics(),
            limit,
        });
        driven.notice(Notice::Subscribed);
        let outputs = driven.advance(SETTLE);
        let outputs = outputs.into_iter().map(|(_, output)| output).collect();

        let (chunks, others) = driven.take_written(outputs);

        assert!(others.is_empty());
        let longest = chunks.iter().map(Bytes::len).max().expect("已写出内容");
        assert_eq!(longest, limit.min(CHUNK), "上限 {limit}");
        let hello = FromPhone::ClientInfo {
            phone_type: 1,
            phone_id: "box-0001".to_string(),
        };
        assert_eq!(chunks.concat(), wire(&hello.frame(), Coding::Transformed));
    }
}

#[test]
fn whatever_else_happens_the_next_chunk_waits_until_the_last_one_was_taken() {
    let mut driven = Driven::reached(Layout::Single);
    driven.notice(Notice::Subscribed);
    let first = driven.advance(SETTLE);
    assert!(matches!(
        first.as_slice(),
        [(_, Output::Below(Request::Write { .. }))]
    ));

    // 第一段尚未被接收：车机推送数据、时间流逝、上层下达命令，都不应引出下一段。
    let pushed = driven.notified(BIND_NOTICE);
    let noise = driven.notified(b"\x00noise");
    let later = driven.advance(3 * Duration::from_secs(1));
    let commanded = driven.command(Command::Begin);
    let offered = driven.command(Command::Offer(point("12345678")));
    let taken = driven.notice(Notice::Written);

    assert!(pushed.is_empty(), "{pushed:?}");
    assert!(noise.is_empty(), "{noise:?}");
    assert!(later.is_empty(), "{later:?}");
    assert!(commanded.is_empty(), "{commanded:?}");
    assert!(offered.is_empty(), "{offered:?}");
    assert!(
        matches!(taken.as_slice(), [Output::Below(Request::Write { .. })]),
        "{taken:?}"
    );
}

#[test]
fn the_car_may_answer_the_introduction_with_its_abilities_or_with_a_bare_acknowledgement() {
    let abilities = FromCar::CarInfo(CarInfo {
        identifier: Some("HU-77".to_string()),
        support_function: Some(3),
        sdk: Some(2),
    });

    for layout in LAYOUTS {
        for answer in [&abilities, &FromCar::Acknowledged] {
            let mut driven = Driven::introduced(layout);
            let outputs = driven.hears(answer);
            assert_eq!(driven.written(outputs), [0x24, 0x50, 0x04, 0x70, 0x0A]);
        }
    }
}

#[test]
fn a_car_that_does_not_say_it_builds_networks_is_not_asked_to() {
    for support_function in [Some(1), Some(0), None] {
        let mut driven = Driven::introduced(Layout::Single);

        let outputs = driven.hears(&FromCar::CarInfo(CarInfo {
            identifier: None,
            support_function,
            sdk: None,
        }));
        let later = driven.advance(Duration::from_secs(60));

        assert_eq!(outputs, [Output::Above(Event::Ended(Reason::Unsupported))]);
        dropped_at(&later);
    }
}

#[test]
fn a_car_silent_after_the_introduction_is_given_up_six_seconds_after_it_was_written() {
    let mut driven = Driven::reached(Layout::Single);
    driven.notice(Notice::Subscribed);
    let outputs = driven.advance(SETTLE);
    assert_eq!(outputs.len(), 1);
    // 第一段迟迟未被接收：时限从整条写入完成起算，不从开始写入起算。
    driven.advance(4 * Duration::from_secs(1));
    let mut outputs = driven.notice(Notice::Written);
    for _ in 0..ROUNDS {
        if outputs.is_empty() {
            break;
        }
        driven.advance(10 * MS);
        outputs = driven.notice(Notice::Written);
    }
    assert!(outputs.is_empty(), "自报身份的写入应当能够完成");
    let finished = driven.now;

    let before = driven.run_until(finished + (INTRODUCTION_REPLY - MS));
    let then = driven.run_until(finished + INTRODUCTION_REPLY);

    assert!(before.is_empty());
    let given_up = finished + INTRODUCTION_REPLY;
    assert_eq!(
        then,
        [
            (given_up, Output::Above(Event::Ended(Reason::TimedOut))),
            (given_up, Output::Below(Request::Disconnect)),
        ]
    );
}

#[test]
fn the_cars_hotspot_is_reported_and_the_link_is_kept() {
    for layout in LAYOUTS {
        let mut driven = Driven::asked(layout);

        let outputs = driven.hears(&reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())));
        let later = driven.advance(Duration::from_secs(600));

        assert_eq!(outputs, [Output::Above(joined())]);
        assert!(later.is_empty());
    }
}

#[test]
fn a_car_still_working_is_asked_again_a_second_later_however_often_it_says_so() {
    let mut driven = Driven::asked(Layout::Single);
    let pending = reply(status::AUTH_PENDING, None);

    assert!(driven.hears(&pending).is_empty());
    let first = driven.now;
    driven.advance(300 * MS);
    assert!(driven.hears(&pending).is_empty());
    assert!(driven.hears(&pending).is_empty());
    let before = driven.run_until(first + (ASK_AGAIN - MS));
    let then = driven.run_until(first + ASK_AGAIN);

    assert!(before.is_empty());
    let outputs = then.into_iter().map(|(_, output)| output).collect();
    assert_eq!(driven.written(outputs), [0x24, 0x50, 0x04, 0x70, 0x0A]);
    assert!(driven.advance(5 * ASK_AGAIN).is_empty());

    let outputs = driven.hears(&reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())));
    assert_eq!(outputs, [Output::Above(joined())]);
}

#[test]
fn a_car_that_keeps_working_is_given_up_thirty_seconds_after_it_was_reached() {
    let mut driven = Driven::asked(Layout::Single);
    let pending = reply(status::AUTH_PENDING, None);
    let mut asks = 1;

    let mut ended = None;
    for _ in 0..ROUNDS {
        assert!(driven.hears(&pending).is_empty());
        let outputs = driven.advance(ASK_AGAIN);
        if let [(when, Output::Above(Event::Ended(reason))), ..] = outputs.as_slice() {
            ended = Some((*when, *reason));
            break;
        }
        let outputs = outputs.into_iter().map(|(_, output)| output).collect();
        assert_eq!(driven.written(outputs), [0x24, 0x50, 0x04, 0x70, 0x0A]);
        asks += 1;
    }

    assert_eq!(ended, Some((at(WHOLE), Reason::TimedOut)));
    // 第一次在连接建立满 1 秒时发出，此后每秒一次；第 30 秒先到达的是时限。
    assert_eq!(asks, 29);
}

#[test]
fn the_time_limit_no_longer_applies_once_there_is_a_result() {
    let mut settled = Driven::settled();
    let mut wanting = Driven::wanting();

    assert!(settled.advance(2 * WHOLE).is_empty());
    assert!(wanting.advance(2 * WHOLE).is_empty());
}

#[test]
fn each_final_answer_either_settles_the_attempt_or_ends_it() {
    let direct = CarNetwork {
        mode: Some(MODE_DIRECT),
        ..hotspot()
    };
    let nameless = CarNetwork {
        ssid: None,
        ..hotspot()
    };
    let expected = [
        (reply(status::SUCCEEDED, Some(hotspot())), joined()),
        (reply(status::SUCCEEDED, None), Event::AlreadyUp),
        (
            reply(status::USES_PHONE_ACCESS_POINT, None),
            Event::WantsAccessPoint,
        ),
        (
            reply(status::AUTH_FAILED, Some(hotspot())),
            Event::Ended(Reason::Refused),
        ),
        (
            reply(status::NEEDS_PHONE_TO_JOIN, Some(direct)),
            Event::Ended(Reason::NotJoinable),
        ),
        (
            reply(status::NEEDS_PHONE_TO_JOIN, Some(nameless)),
            Event::Ended(Reason::Incomplete),
        ),
        (
            reply(status::NEEDS_PHONE_TO_JOIN, None),
            Event::Ended(Reason::Incomplete),
        ),
    ];

    for (answer, event) in expected {
        let mut driven = Driven::asked(Layout::Single);
        let outputs = driven.hears(&answer);
        let later = driven.advance(Duration::from_secs(60));

        assert_eq!(outputs, [Output::Above(event.clone())], "{answer:?}");
        if matches!(event, Event::Ended(_)) {
            dropped_at(&later);
        } else {
            assert!(later.is_empty(), "{answer:?}");
        }
    }
}

#[test]
fn the_access_point_is_handed_over_once_and_only_after_the_car_asked_for_it() {
    let mut early = Driven::asked(Layout::Single);
    let mut settled = Driven::settled();
    let mut driven = Driven::wanting();

    assert!(early.command(Command::Offer(point("12345678"))).is_empty());
    assert!(settled
        .command(Command::Offer(point("12345678")))
        .is_empty());
    let outputs = driven.command(Command::Offer(point("12345678")));
    let handed = driven.written(outputs);
    let again = driven.command(Command::Offer(point("87654321")));

    assert_eq!(
        handed,
        wire(
            &FromPhone::AccessPoint(point("12345678")).frame(),
            Coding::Transformed
        )
    );
    assert!(again.is_empty());
    // 热点交出之后车机才能接入网络，它的地址随后到达。
    let address = |ip: &str| CarAddress {
        name: Some("wlan0".to_string()),
        ip: Some(ip.to_string()),
        mask: None,
    };
    let outputs = driven.hears(&FromCar::Addresses(vec![
        address("192.168.43.1"),
        address("fe80::1"),
        address("10.0.0.7"),
    ]));
    assert_eq!(
        outputs,
        [Output::Above(Event::Addresses(vec![
            Ipv4Addr::new(192, 168, 43, 1),
            Ipv4Addr::new(10, 0, 0, 7),
        ]))]
    );
    assert!(driven
        .hears(&FromCar::Addresses(vec![address("fe80::1")]))
        .is_empty());
    assert!(driven.hears(&FromCar::Addresses(Vec::new())).is_empty());
}

#[test]
fn a_dollar_sign_in_the_content_never_starts_a_chunk_of_what_is_written() {
    let mut driven = Driven::asked(Layout::Shared);
    driven.hears(&reply(status::USES_PHONE_ACCESS_POINT, None));
    let handed = FromPhone::AccessPoint(AccessPoint {
        ssid: "x".to_string(),
        password: Password("0123456789abcdef$xyz".to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: Some("172.20.10.1".to_string()),
    });
    let bytes = wire(&handed.frame(), Coding::Plain);
    assert_eq!(
        bytes[60], b'$',
        "前提：按每段 20 字节切分时，该字节恰好位于段首"
    );

    let outputs = driven.command(Command::Offer(match handed {
        FromPhone::AccessPoint(point) => point,
        other => panic!("{other:?}"),
    }));
    let (chunks, _) = driven.take_written(outputs);

    assert_eq!(chunks.concat(), bytes);
    assert_eq!(
        chunks.iter().map(Bytes::len).collect::<Vec<_>>()[..3],
        [20, 20, 19]
    );
    assert!(chunks.iter().skip(1).all(|chunk| chunk[0] != b'$'));
}

#[test]
fn the_notice_the_car_pushes_by_itself_is_not_taken_for_part_of_a_frame() {
    let mut driven = Driven::asked(Layout::Single);
    let bytes = wire(
        &reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())).frame(),
        Coding::Transformed,
    );
    let (head, tail) = bytes.split_at(40);

    let mut outputs = Vec::new();
    for chunk in head.chunks(20) {
        outputs.extend(driven.notified(chunk));
    }
    outputs.extend(driven.notified(BIND_NOTICE));
    for chunk in tail.chunks(20) {
        outputs.extend(driven.notified(chunk));
    }

    assert_eq!(outputs, [Output::Above(joined())]);
}

#[test]
fn what_arrives_on_a_characteristic_that_was_not_subscribed_is_ignored() {
    let mut driven = Driven::asked(Layout::Split);
    let bytes = wire(
        &reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())).frame(),
        Coding::Plain,
    );

    let stray = driven.notice(Notice::Notified {
        characteristic: B363,
        value: BytesMut::from(&bytes[..]),
    });
    let proper = driven.notified(&bytes);

    assert!(stray.is_empty());
    assert_eq!(proper, [Output::Above(joined())]);
}

#[test]
fn replies_that_cannot_be_read_are_passed_over_and_a_good_one_still_counts() {
    let mut driven = Driven::asked(Layout::Single);
    let good = wire(
        &reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())).frame(),
        Coding::Transformed,
    );
    let mut broken = good.clone();
    let last = broken.len() - 2;
    broken[last] ^= 0x5A;
    let not_json = wire(
        &Frame {
            command: 0x50,
            payload: Bytes::from_static(b"hello"),
        },
        Coding::Transformed,
    );
    let not_transformed = wire(
        &Frame {
            command: 0x50,
            payload: Bytes::from_static(br#"{"status":1}"#),
        },
        Coding::Plain,
    );

    assert!(driven.notified(&broken).is_empty());
    assert!(driven.notified(&not_json).is_empty());
    assert!(driven.notified(&not_transformed).is_empty());
    assert!(driven.notified(b"\x00\xFFnoise").is_empty());
    assert_eq!(driven.notified(&good), [Output::Above(joined())]);
}

#[test]
fn a_reply_to_a_step_that_is_not_the_current_one_changes_nothing() {
    let mut introduced = Driven::introduced(Layout::Single);
    let mut asked = Driven::asked(Layout::Single);
    let mut settled = Driven::settled();
    let abilities = FromCar::CarInfo(CarInfo {
        identifier: None,
        support_function: Some(0),
        sdk: None,
    });

    // 尚未请求建网，车机已给出建网的应答。
    assert!(introduced
        .hears(&reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())))
        .is_empty());
    // 已请求建网，车机又应答了能力，其中声明它不支持建网。
    assert!(asked.hears(&abilities).is_empty());
    assert!(asked.hears(&FromCar::Acknowledged).is_empty());
    // 得到结果之后车机再次应答。
    assert!(settled.hears(&reply(status::AUTH_FAILED, None)).is_empty());
    assert!(settled.hears(&abilities).is_empty());
}

#[test]
fn an_attempt_that_ends_early_keeps_the_link_until_two_seconds_after_it_was_made() {
    let mut driven = Driven::asked(Layout::Single);
    assert!(driven.now < at(HOLD - QUIET));

    let outputs = driven.hears(&reply(status::AUTH_FAILED, None));
    let later = driven.advance(Duration::from_secs(60));

    assert_eq!(outputs, [Output::Above(Event::Ended(Reason::Refused))]);
    assert_eq!(dropped_at(&later), at(HOLD));
}

#[test]
fn the_link_is_dropped_only_after_half_a_second_without_traffic() {
    let mut driven = Driven::asked(Layout::Single);
    driven.advance(Duration::from_secs(10));
    driven.hears(&reply(status::AUTH_FAILED, None));
    let ended = driven.now;

    driven.advance(300 * MS);
    assert!(driven.notified(b"late").is_empty());
    let later = driven.advance(Duration::from_secs(60));

    assert_eq!(dropped_at(&later), ended + 300 * MS + QUIET);
}

#[test]
fn a_car_that_never_falls_silent_is_dropped_two_seconds_after_the_attempt_ended() {
    let mut driven = Driven::asked(Layout::Single);
    driven.advance(Duration::from_secs(10));
    let outputs = driven.hears(&reply(status::AUTH_FAILED, None));
    assert_eq!(outputs, [Output::Above(Event::Ended(Reason::Refused))]);
    let ended = driven.now;

    let mut dropped = Vec::new();
    for _ in 0..ROUNDS {
        if !dropped.is_empty() {
            break;
        }
        assert!(driven.notified(b"chatter").is_empty());
        dropped = driven.advance(100 * MS);
    }

    assert_eq!(dropped_at(&dropped), ended + CLOSE_WITHIN);
}

#[test]
fn a_chunk_not_yet_taken_holds_the_link_until_it_is_taken_or_two_seconds_pass() {
    let unanswered = |taken_after: Option<Duration>| {
        let mut driven = Driven::wanting();
        driven.advance(Duration::from_secs(10));
        let outputs = driven.command(Command::Offer(point("12345678")));
        assert!(matches!(
            outputs.as_slice(),
            [Output::Below(Request::Write { .. })]
        ));
        assert!(driven.command(Command::End).is_empty());
        let ended = driven.now;
        if let Some(after) = taken_after {
            assert!(driven.advance(after).is_empty());
            assert!(driven.notice(Notice::Written).is_empty());
        }
        let later = driven.advance(Duration::from_secs(60));
        dropped_at(&later) - ended
    };

    assert_eq!(unanswered(Some(700 * MS)), 700 * MS + QUIET);
    assert_eq!(unanswered(Some(1800 * MS)), CLOSE_WITHIN);
    assert_eq!(unanswered(None), CLOSE_WITHIN);
}

#[test]
fn the_next_attempt_waits_five_seconds_after_the_link_was_dropped() {
    let mut driven = Driven::asked(Layout::Single);
    driven.hears(&reply(status::AUTH_FAILED, None));

    assert!(driven.command(Command::Begin).is_empty());
    let outputs = driven.advance(Duration::from_secs(60));

    let [(dropped, Output::Below(Request::Disconnect)), (began, Output::Below(Request::Connect { service: SERVICE }))] =
        outputs.as_slice()
    else {
        panic!("应当先断开，再查找：{outputs:?}");
    };
    assert_eq!(*began, *dropped + GAP);
}

#[test]
fn an_attempt_asked_for_after_the_gap_begins_at_once_and_one_asked_for_within_it_waits() {
    let mut late = Driven::asked(Layout::Single);
    late.hears(&reply(status::AUTH_FAILED, None));
    let dropped = dropped_at(&late.advance(Duration::from_secs(3)));
    let mut early = Driven::asked(Layout::Single);
    early.hears(&reply(status::AUTH_FAILED, None));
    early.advance(Duration::from_secs(3));

    late.run_until(dropped + GAP);
    let at_once = late.command(Command::Begin);
    early.run_until(dropped + (GAP - MS));
    let waiting = early.command(Command::Begin);
    let then = early.advance(MS);

    assert_eq!(
        at_once,
        [Output::Below(Request::Connect { service: SERVICE })]
    );
    assert!(waiting.is_empty());
    assert_eq!(
        then,
        [(
            dropped + GAP,
            Output::Below(Request::Connect { service: SERVICE })
        )]
    );
}

#[test]
fn the_gap_also_follows_a_link_the_car_dropped() {
    let mut driven = Driven::asked(Layout::Single);
    driven.advance(Duration::from_secs(4));

    let outputs = driven.notice(Notice::Disconnected(Ending::Lost));
    let lost = driven.now;
    assert!(driven.command(Command::Begin).is_empty());
    let later = driven.advance(Duration::from_secs(60));

    assert_eq!(outputs, [Output::Above(Event::Ended(Reason::Lost))]);
    assert_eq!(
        later,
        [(
            lost + GAP,
            Output::Below(Request::Connect { service: SERVICE })
        )]
    );
}

#[test]
fn asking_to_begin_while_searching_or_linked_changes_nothing() {
    let mut searching = Driven::new(settings());
    searching.command(Command::Begin);
    let mut linked = Driven::asked(Layout::Single);
    let mut settled = Driven::settled();

    assert!(searching.command(Command::Begin).is_empty());
    assert!(linked.command(Command::Begin).is_empty());
    assert!(settled.command(Command::Begin).is_empty());
    assert!(searching.advance(Duration::from_secs(60)).is_empty());
    assert!(settled.advance(Duration::from_secs(60)).is_empty());
}

#[test]
fn ending_while_searching_stops_the_search_at_once_and_the_next_attempt_need_not_wait() {
    let mut driven = Driven::new(settings());
    driven.command(Command::Begin);
    driven.advance(Duration::from_secs(7));

    let stopped = driven.command(Command::End);
    let stale = driven.notice(Notice::Connected {
        characteristics: Layout::Single.characteristics(),
        limit: LIMIT,
    });
    let again = driven.command(Command::Begin);

    assert_eq!(stopped, [Output::Below(Request::Disconnect)]);
    assert!(stale.is_empty());
    assert_eq!(
        again,
        [Output::Below(Request::Connect { service: SERVICE })]
    );
}

#[test]
fn ending_a_kept_link_reports_nothing_and_drops_it_with_the_same_care() {
    let mut driven = Driven::settled();
    let last_traffic = driven.now;
    driven.advance(200 * MS);

    let outputs = driven.command(Command::End);
    let later = driven.advance(Duration::from_secs(60));

    assert!(outputs.is_empty());
    assert_eq!(dropped_at(&later), at(HOLD).max(last_traffic + QUIET));
}

#[test]
fn ending_withdraws_an_attempt_that_was_waiting_for_the_gap() {
    let mut driven = Driven::asked(Layout::Single);
    driven.hears(&reply(status::AUTH_FAILED, None));
    driven.command(Command::Begin);

    assert!(driven.command(Command::End).is_empty());
    let later = driven.advance(Duration::from_secs(60));

    dropped_at(&later);
}

#[test]
fn a_link_that_goes_away_ends_the_attempt_and_a_kept_link_alike() {
    let mut busy = Driven::introduced(Layout::Single);
    let mut unpaired = Driven::reached(Layout::Single);
    let mut kept = Driven::settled();
    let mut releasing = Driven::asked(Layout::Single);
    releasing.hears(&reply(status::AUTH_FAILED, None));

    assert_eq!(
        busy.notice(Notice::Disconnected(Ending::Lost)),
        [Output::Above(Event::Ended(Reason::Lost))]
    );
    assert_eq!(
        unpaired.notice(Notice::Disconnected(Ending::Unpaired)),
        [Output::Above(Event::Ended(Reason::Unpaired))]
    );
    assert_eq!(
        kept.notice(Notice::Disconnected(Ending::Lost)),
        [Output::Above(Event::Ended(Reason::Lost))]
    );
    // 已报告过结束的不再报告，也不再断开。
    assert!(releasing
        .notice(Notice::Disconnected(Ending::Lost))
        .is_empty());
    assert!(releasing.advance(Duration::from_secs(60)).is_empty());
    for driven in [&mut busy, &mut unpaired, &mut kept] {
        assert!(driven.advance(Duration::from_secs(60)).is_empty());
        assert!(driven.notified(b"late").is_empty());
        assert!(driven.notice(Notice::Written).is_empty());
        assert!(driven.notice(Notice::Subscribed).is_empty());
    }
}

#[test]
fn a_report_that_the_link_went_away_when_there_is_none_changes_nothing() {
    let mut idle = Driven::new(settings());
    let mut searching = Driven::new(settings());
    searching.command(Command::Begin);

    assert!(idle.notice(Notice::Disconnected(Ending::Lost)).is_empty());
    assert!(searching
        .notice(Notice::Disconnected(Ending::Lost))
        .is_empty());

    assert_eq!(
        idle.command(Command::Begin),
        [Output::Below(Request::Connect { service: SERVICE })]
    );
    let outputs = searching.notice(Notice::Connected {
        characteristics: Layout::Single.characteristics(),
        limit: LIMIT,
    });
    assert_eq!(events(&outputs), [Event::Reached]);
}

#[test]
fn a_subscription_reported_a_second_time_does_not_start_the_attempt_over() {
    let mut asked = Driven::asked(Layout::Single);
    let mut settling = Driven::reached(Layout::Single);
    settling.notice(Notice::Subscribed);
    settling.advance(600 * MS);

    assert!(asked.notice(Notice::Subscribed).is_empty());
    assert!(asked.advance(2 * SETTLE).is_empty());
    assert!(settling.notice(Notice::Subscribed).is_empty());
    let outputs = settling.advance(400 * MS);

    assert!(
        matches!(
            outputs.as_slice(),
            [(when, Output::Below(Request::Write { .. }))] if *when == at(SETTLE)
        ),
        "{outputs:?}"
    );
}

#[test]
fn content_that_does_not_fit_a_frame_ends_the_attempt() {
    let mut long_name = Driven::new(Settings {
        phone_type: 0,
        phone_id: "x".repeat(300),
    });
    long_name.command(Command::Begin);
    long_name.notice(Notice::Connected {
        characteristics: Layout::Single.characteristics(),
        limit: LIMIT,
    });
    long_name.notice(Notice::Subscribed);
    let mut wanting = Driven::wanting();

    let at_settle = long_name.advance(SETTLE);
    let handed = wanting.command(Command::Offer(point(&"p".repeat(200))));

    assert_eq!(
        at_settle,
        [(at(SETTLE), Output::Above(Event::Ended(Reason::TooLong)))]
    );
    assert_eq!(handed, [Output::Above(Event::Ended(Reason::TooLong))]);
}

#[test]
fn no_sequence_of_inputs_brings_the_machine_down_or_breaks_what_must_hold() {
    let replies = [
        FromCar::Acknowledged,
        FromCar::CarInfo(CarInfo {
            identifier: None,
            support_function: Some(3),
            sdk: None,
        }),
        reply(status::AUTH_PENDING, None),
        reply(status::NEEDS_PHONE_TO_JOIN, Some(hotspot())),
        reply(status::USES_PHONE_ACCESS_POINT, None),
        reply(status::AUTH_FAILED, None),
        FromCar::Addresses(vec![CarAddress {
            name: None,
            ip: Some("10.0.0.7".to_string()),
            mask: None,
        }]),
    ];
    let mut rng = Rng::new(77);

    for _ in 0..300 {
        let mut driven = Driven::new(settings());
        driven.layout = LAYOUTS[rng.below(3) as usize];
        let mut begun = 0;
        let mut connects = 0;
        for _ in 0..200 {
            let outputs = match rng.below(12) {
                0 => {
                    begun += 1;
                    driven.command(Command::Begin)
                }
                1 => driven.command(Command::End),
                2 => driven.command(Command::Offer(point("12345678"))),
                3 => driven.notice(Notice::Connected {
                    characteristics: driven.layout.characteristics(),
                    limit: rng.below(200) as usize,
                }),
                4 => driven.notice(Notice::Subscribed),
                5 | 6 => driven.notice(Notice::Written),
                7 => driven.notice(Notice::Disconnected(Ending::Lost)),
                8 => {
                    let len = rng.below(40) as usize;
                    let noise = rng.bytes(len);
                    driven.notified(&noise)
                }
                9 | 10 => {
                    let message = replies[rng.below(replies.len() as u64) as usize].clone();
                    driven.hears(&message)
                }
                _ => {
                    let by = Duration::from_millis(rng.below(4000));
                    let outputs = driven.advance(by);
                    outputs.into_iter().map(|(_, output)| output).collect()
                }
            };
            connects += requests(&outputs)
                .iter()
                .filter(|request| matches!(request, Request::Connect { .. }))
                .count();
            for request in requests(&outputs) {
                if let Request::Write { value, .. } = request {
                    assert!(!value.is_empty() && value.len() <= CHUNK);
                }
            }
            let _ = events(&outputs);
        }
        assert!(connects <= begun, "没有开始的要求却进行了查找");
    }
}
