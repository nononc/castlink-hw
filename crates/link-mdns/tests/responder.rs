//! 应答的一方：公布、应答（多播、单播、对普通解析程序）、已知应答、合并与间隔、撤回。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_types::datagram::{Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, Strict};
use bytes::BytesMut;
use link_mdns::message::{kind, Data, Message, Question, Record};
use link_mdns::name::Name;
use link_mdns::responder::{
    Command, Event, Host, Responder, Service, ANNOUNCE_INTERVAL, DELAY, GROUP, LEGACY_TTL, LONG,
    MOST_MESSAGE, PORT, SHORT, SPACING,
};

const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
/// 网络上的另一台设备，自多播 DNS 的端口提问。
const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)), PORT);
/// 多播组的地址与端口。
const EVERYONE: SocketAddr = SocketAddr::new(IpAddr::V4(GROUP), PORT);

const SERVICES: &str = "_services._dns-sd._udp.local";
const KIND: &str = "_airplay._tcp.local";
const INSTANCE: &str = "Front Screen._airplay._tcp.local";
const HOST: &str = "box.local";

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

fn name(text: &str) -> Name {
    // 实例的名称中有空格，按点分隔即可。
    Name::parse(text).expect("可以写成域名")
}

fn service() -> Service {
    Service {
        instance: "Front Screen".to_string(),
        kind: "_airplay._tcp".to_string(),
        port: 7000,
        txt: vec![
            ("deviceid".to_string(), "02:00:5E:10:00:01".to_string()),
            ("flags".to_string(), "0x4".to_string()),
        ],
    }
}

fn record(owner: &str, flush: bool, ttl: u32, data: Data) -> Record {
    Record {
        name: name(owner),
        flush,
        ttl,
        data,
    }
}

/// 转接盒在所处网络上的名称与地址。
fn host() -> Host {
    Host {
        name: "box".to_string(),
        address: ADDRESS,
    }
}

/// 以 [`host`] 的名义公布 [`service`] 之后拥有的五条记录：指向服务类型的 PTR、指向实例的 PTR、SRV、TXT、A。
fn owned() -> [Record; 5] {
    let srv = Data::Srv {
        priority: 0,
        weight: 0,
        port: 7000,
        target: name(HOST),
    };
    let txt = Data::Txt(vec![
        b"deviceid=02:00:5E:10:00:01".to_vec(),
        b"flags=0x4".to_vec(),
    ]);
    [
        record(SERVICES, false, LONG, Data::Ptr(name(KIND))),
        record(KIND, false, LONG, Data::Ptr(name(INSTANCE))),
        record(INSTANCE, true, SHORT, srv),
        record(INSTANCE, true, LONG, txt),
        record(HOST, true, SHORT, Data::A(ADDRESS)),
    ]
}

fn asking(questions: &[(&str, u16)]) -> Message {
    let question = |(name_, kind): &(&str, u16)| Question {
        name: name(name_),
        kind: *kind,
        unicast: false,
    };
    Message {
        questions: questions.iter().map(question).collect(),
        ..Message::default()
    }
}

/// 一台应答的状态机：每交付一项输入，给出它发出的各份报文及其目的地。
struct Driven {
    responder: Strict<Responder>,
    events: Vec<Event>,
    /// 它此刻是否在多播 DNS 的端口上收发。
    bound: bool,
}

impl Driven {
    fn new() -> Driven {
        Driven::seeded(7)
    }

    /// 刚构造的一台，随机推迟所用的种子是 `seed`：没有公布的服务，不占用端口。
    fn seeded(seed: u64) -> Driven {
        let mut responder = Strict::new(Responder::new(seed));
        assert_eq!(responder.poll_output(at(0)), None);
        Driven {
            responder,
            events: Vec::new(),
            bound: false,
        }
    }

    /// 已公布 [`service`]、两次公布均已发出的一台，此刻是 `now`；`now` 须在公布开始 2 秒之后。
    fn published(now: Instant) -> Driven {
        let mut driven = Driven::new();
        assert_eq!(driven.publish(at(0)).len(), 1);
        assert_eq!(driven.tick(at(0) + ANNOUNCE_INTERVAL).len(), 1);
        assert_eq!(driven.next_wake(), None);
        assert!(now >= at(2_000));
        driven
    }

    fn feed(&mut self, now: Instant, input: InputOf<Responder>) -> Vec<(SocketAddr, Message)> {
        self.responder.handle(now, input);
        let mut sent = Vec::new();
        while let Some(output) = self.responder.poll_output(now) {
            match output {
                Output::Below(Request::Send { port, to, payload }) => {
                    assert!(self.bound, "发出报文时应当正在端口上收发");
                    assert_eq!(port, PORT);
                    let message = Message::parse(&payload).expect("发出的报文可以读取");
                    sent.push((to, message));
                }
                // 开始在端口上收发之后随即加入多播组。
                Output::Below(Request::Bind { port: PORT }) => {
                    assert!(!self.bound, "端口已在使用");
                    let group = IpAddr::V4(GROUP);
                    let join = Output::Below(Request::Join { port: PORT, group });
                    assert_eq!(self.responder.poll_output(now), Some(join));
                    self.bound = true;
                }
                Output::Below(Request::Unbind { port: PORT }) => {
                    assert!(self.bound, "端口并未在使用");
                    self.bound = false;
                }
                Output::Below(other) => panic!("不应当提出该要求：{other:?}"),
                Output::Above(event) => self.events.push(event),
            }
        }
        sent
    }

    /// 以 [`host`] 的名义公布 [`service`]。
    fn publish(&mut self, now: Instant) -> Vec<(SocketAddr, Message)> {
        self.offer(now, service())
    }

    /// 以 [`host`] 的名义公布 `service`。
    fn offer(&mut self, now: Instant, service: Service) -> Vec<(SocketAddr, Message)> {
        let host = host();
        self.feed(now, Input::Above(Command::Publish { host, service }))
    }

    fn tick(&mut self, now: Instant) -> Vec<(SocketAddr, Message)> {
        self.feed(now, Input::Tick)
    }

    /// 一份报文自 `from` 到达。
    fn hears(
        &mut self,
        now: Instant,
        from: SocketAddr,
        message: &Message,
    ) -> Vec<(SocketAddr, Message)> {
        let received = Notice::Received {
            port: PORT,
            from,
            payload: BytesMut::from(&message.encode()[..]),
        };
        self.feed(now, Input::Below(received))
    }

    fn next_wake(&self) -> Option<Instant> {
        self.responder.next_wake()
    }

    /// 自多播 DNS 的端口提出的问题在 `now` 到达，给出此后以多播发出的应答（恰好一份）及其发出的时刻。
    fn answers(&mut self, now: Instant, questions: &[(&str, u16)]) -> (Instant, Message) {
        assert_eq!(self.hears(now, PEER, &asking(questions)), []);
        let due = self.next_wake().expect("应答已排定");
        let mut sent = self.tick(due);
        let (to, message) = sent.pop().expect("到时刻即发出");
        assert_eq!((to, sent.len()), (EVERYONE, 0));
        (due, message)
    }
}

/// 以多播发出的一份应答：没有编号，没有问题，声明自身有权威。
fn multicast(answers: &[Record], additionals: &[Record]) -> Message {
    Message {
        response: true,
        authoritative: true,
        answers: answers.to_vec(),
        additionals: additionals.to_vec(),
        ..Message::default()
    }
}

#[test]
fn publishing_sends_every_record_to_the_group_twice_a_second_apart() {
    let mut driven = Driven::new();
    assert_eq!(driven.next_wake(), None);

    // 公布时开始在端口上收发并加入多播组，随即发出第一次。
    let sent = driven.publish(at(500));
    assert!(driven.bound);
    assert_eq!(sent, [(EVERYONE, multicast(&owned(), &[]))]);
    assert_eq!(driven.next_wake(), Some(at(1_500)));

    assert_eq!(driven.tick(at(1_499)), []);
    let sent = driven.tick(at(1_500));
    assert_eq!(sent, [(EVERYONE, multicast(&owned(), &[]))]);
    assert_eq!(driven.next_wake(), None);
    assert_eq!(driven.tick(at(9_000)), []);
    assert_eq!(driven.events, []);
}

#[test]
fn before_anything_is_published_questions_get_no_answer() {
    let mut driven = Driven::new();

    assert_eq!(
        driven.hears(at(10), PEER, &asking(&[(KIND, kind::PTR)])),
        []
    );
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn a_question_for_the_instances_is_answered_to_the_group_after_a_random_delay_with_all_it_takes() {
    let mut driven = Driven::published(at(5_000));

    let (due, message) = driven.answers(at(5_000), &[(KIND, kind::PTR)]);

    let [_, pointer, srv, txt, address] = owned();
    assert_eq!(message, multicast(&[pointer], &[srv, txt, address]));
    let delay = due.saturating_duration_since(at(5_000));
    assert!(DELAY.contains(&delay), "{delay:?}");
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn the_delay_differs_from_one_answer_to_the_next() {
    let mut driven = Driven::published(at(5_000));
    let mut delays = Vec::new();
    for round in 0..20 {
        let now = at(5_000 + round * 2_000);
        let (due, _) = driven.answers(now, &[(KIND, kind::PTR)]);
        delays.push(due.saturating_duration_since(now));
    }

    assert!(
        delays.iter().all(|delay| DELAY.contains(delay)),
        "{delays:?}"
    );
    delays.sort();
    delays.dedup();
    assert!(delays.len() > 15, "{delays:?}");
}

#[test]
fn the_delays_follow_from_the_seed() {
    let delays = |seed: u64| -> Vec<Duration> {
        let mut driven = Driven::seeded(seed);
        assert_eq!(driven.publish(at(0)).len(), 1);
        assert_eq!(driven.tick(at(0) + ANNOUNCE_INTERVAL).len(), 1);
        let delay = |round: u64| {
            let now = at(5_000 + round * 2_000);
            let (due, _) = driven.answers(now, &[(KIND, kind::PTR)]);
            due.saturating_duration_since(now)
        };
        (0..8).map(delay).collect()
    };

    assert_eq!(delays(7), delays(7));
    assert_ne!(delays(7), delays(8));
    // 种子为零时同样可用：推迟的时间在范围之内，且各次不同。
    let zero = delays(0);
    assert!(zero.iter().all(|delay| DELAY.contains(delay)), "{zero:?}");
    assert!(zero.windows(2).all(|pair| pair[0] != pair[1]), "{zero:?}");
}

/// 一组问题，以及应当给出的应答与附带的记录。
type Case<'a> = (&'a [(&'a str, u16)], &'a [Record], &'a [Record]);

#[test]
fn questions_for_records_only_this_machine_has_are_answered_at_once() {
    let [services, _, srv, txt, address] = owned();
    let both = [srv.clone(), txt.clone()];
    let pair = [srv.clone(), address.clone()];
    let one = std::slice::from_ref;
    let cases: [Case; 5] = [
        (&[(INSTANCE, kind::SRV)], one(&srv), one(&address)),
        (&[(INSTANCE, kind::TXT)], one(&txt), &[]),
        (&[(HOST, kind::A)], one(&address), &[]),
        // 所问为任意类型：该名称下的各条记录。
        (&[(INSTANCE, kind::ANY)], &both, one(&address)),
        // 两个问题的应答合为一份，已在应答之中的记录不再附带。
        (&[(INSTANCE, kind::SRV), (HOST, kind::A)], &pair, &[]),
    ];
    for (round, (questions, answers, additionals)) in cases.into_iter().enumerate() {
        let now = at(5_000 + round as u64 * 2_000);
        let mut driven = Driven::published(now);

        let sent = driven.hears(now, PEER, &asking(questions));

        assert_eq!(
            sent,
            [(EVERYONE, multicast(answers, additionals))],
            "{questions:?}"
        );
    }

    // 询问有哪些服务类型：指向服务类型的 PTR 是共有的记录，同样推迟。
    let mut driven = Driven::published(at(5_000));
    let (due, message) = driven.answers(at(5_000), &[(SERVICES, kind::PTR)]);
    assert_eq!(message, multicast(&[services], &[]));
    assert!(due > at(5_000));
}

#[test]
fn names_in_questions_match_whatever_the_case_of_their_letters() {
    let mut driven = Driven::published(at(5_000));
    let [_, _, _, _, address] = owned();

    let sent = driven.hears(at(5_000), PEER, &asking(&[("BOX.Local", kind::A)]));

    assert_eq!(sent, [(EVERYONE, multicast(&[address], &[]))]);
}

#[test]
fn questions_about_other_names_or_other_kinds_and_messages_that_are_answers_get_nothing() {
    let mut driven = Driven::published(at(5_000));
    let unanswered = [
        asking(&[("_raop._tcp.local", kind::PTR)]),
        asking(&[("other.local", kind::A)]),
        // 名称相符而类型不符。
        asking(&[(HOST, kind::TXT)]),
        asking(&[(KIND, kind::SRV)]),
        asking(&[]),
        // 应答的报文一律忽略，即使其中带有问题。
        Message {
            response: true,
            ..asking(&[(KIND, kind::PTR)])
        },
        multicast(&owned(), &[]),
    ];

    for message in unanswered {
        assert_eq!(driven.hears(at(5_000), PEER, &message), [], "{message:?}");
        assert_eq!(driven.next_wake(), None, "{message:?}");
    }
    // 无法读取的字节。
    let garbage = Notice::Received {
        port: PORT,
        from: PEER,
        payload: BytesMut::from(&b"\x00\x00\x00\x00\x00\x09garbage"[..]),
    };
    assert_eq!(driven.feed(at(5_000), Input::Below(garbage)), []);
}

#[test]
fn a_record_the_asker_already_knows_is_left_out_unless_what_it_knows_is_about_to_expire() {
    let [_, pointer, srv, txt, address] = owned();
    let knowing = |ttl: u32| Message {
        answers: vec![Record {
            ttl,
            ..pointer.clone()
        }],
        ..asking(&[(KIND, kind::PTR)])
    };

    // 提问一方所知的记录的存活时间不少于一半：不再应答。
    let mut driven = Driven::published(at(5_000));
    assert_eq!(driven.hears(at(5_000), PEER, &knowing(LONG / 2)), []);
    assert_eq!(driven.next_wake(), None);

    // 少于一半：应答，使它得以延续。
    assert_eq!(driven.hears(at(5_000), PEER, &knowing(LONG / 2 - 1)), []);
    let due = driven.next_wake().expect("应答已排定");
    let sent = driven.tick(due);
    assert_eq!(
        sent,
        [(
            EVERYONE,
            multicast(std::slice::from_ref(&pointer), &[srv, txt, address])
        )]
    );

    // 所知的是另一条记录（指向另一个实例）：不影响应答。
    let mut driven = Driven::published(at(5_000));
    let other = Message {
        answers: vec![record(
            KIND,
            false,
            LONG,
            Data::Ptr(name("Other._airplay._tcp.local")),
        )],
        ..asking(&[(KIND, kind::PTR)])
    };
    assert_eq!(driven.hears(at(5_000), PEER, &other), []);
    assert!(driven.next_wake().is_some());
}

#[test]
fn a_question_asking_for_a_direct_answer_is_answered_to_the_asker_alone() {
    let mut driven = Driven::published(at(5_000));
    let mut asked = asking(&[(KIND, kind::PTR)]);
    asked.questions[0].unicast = true;
    asked.id = 77;

    let sent = driven.hears(at(5_000), PEER, &asked);

    // 立即应答，不带编号与问题，存活时间与标志同多播时。
    let [_, pointer, srv, txt, address] = owned();
    assert_eq!(sent, [(PEER, multicast(&[pointer], &[srv, txt, address]))]);
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn an_ordinary_resolver_is_answered_directly_with_its_number_its_question_and_short_lives() {
    let mut driven = Driven::published(at(5_000));
    let resolver = SocketAddr::new(PEER.ip(), 40_000);
    let mut asked = asking(&[(KIND, kind::PTR)]);
    asked.id = 0xBEEF;
    // 普通的解析程序不附带已知应答；即使报文中有，也不据此省略。
    asked.answers = vec![owned()[1].clone()];

    let sent = driven.hears(at(5_000), resolver, &asked);

    let short = |record: &Record| Record {
        ttl: record.ttl.min(LEGACY_TTL),
        flush: false,
        ..record.clone()
    };
    let [_, pointer, srv, txt, address] = owned();
    let expected = Message {
        id: 0xBEEF,
        questions: asked.questions.clone(),
        ..multicast(
            &[short(&pointer)],
            &[short(&srv), short(&txt), short(&address)],
        )
    };
    assert_eq!(sent, [(resolver, expected)]);
    assert_eq!(LEGACY_TTL, 10);
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn answers_to_questions_that_arrive_while_one_is_waiting_go_out_together() {
    let mut driven = Driven::published(at(5_000));

    assert_eq!(
        driven.hears(at(5_000), PEER, &asking(&[(KIND, kind::PTR)])),
        []
    );
    let due = driven.next_wake().expect("应答已排定");
    // 等待期间又到达一个只属于本机的记录的问题：并入同一份应答，时刻不推迟。
    assert_eq!(
        driven.hears(at(5_001), PEER, &asking(&[(HOST, kind::A)])),
        []
    );
    assert_eq!(driven.next_wake(), Some(due));
    // 发出之前又到达一个共有的记录的问题：它单独应答时应当再推迟一段时间，并入之后时刻同样不变。
    let last = Instant::from_origin(due.since_origin() - Duration::from_millis(1));
    let asked = asking(&[(SERVICES, kind::PTR)]);
    assert_eq!(driven.hears(last, PEER, &asked), []);
    assert_eq!(driven.next_wake(), Some(due));

    let sent = driven.tick(due);

    let [services, pointer, srv, txt, address] = owned();
    assert_eq!(
        sent,
        [(
            EVERYONE,
            multicast(&[services, pointer, address], &[srv, txt])
        )]
    );
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn a_record_sent_to_the_group_is_not_sent_to_it_again_within_a_second() {
    let mut driven = Driven::published(at(5_000));
    let [_, _, _, _, address] = owned();
    let asked = asking(&[(HOST, kind::A)]);

    assert_eq!(driven.hears(at(5_000), PEER, &asked).len(), 1);
    // 一秒之内再次被问：不再以多播发出。
    assert_eq!(driven.hears(at(5_999), PEER, &asked), []);
    assert_eq!(driven.next_wake(), None);
    // 满一秒之后再次应答。
    let sent = driven.hears(at(5_000) + SPACING, PEER, &asked);
    assert_eq!(sent, [(EVERYONE, multicast(&[address], &[]))]);

    // 公布本身也计入：公布之后一秒之内的问题不再引出多播的应答。
    let mut driven = Driven::new();
    driven.publish(at(0));
    assert_eq!(driven.hears(at(500), PEER, &asked), []);
    assert_eq!(driven.next_wake(), Some(at(1_000)));
    // 待发出的应答早于第二次公布：先在应答的时刻醒来，其中的记录不久之前发出过，不再发出。
    let shared = asking(&[(KIND, kind::PTR)]);
    assert_eq!(driven.hears(at(600), PEER, &shared), []);
    let due = driven.next_wake().expect("应答已排定");
    assert!(due < at(1_000), "{due:?}");
    assert_eq!(driven.tick(due), []);
    assert_eq!(driven.next_wake(), Some(at(1_000)));
    // 待发出的应答与第二次公布相邻：只发出公布，不另发应答。
    assert_eq!(driven.hears(at(950), PEER, &shared), []);
    let mut sent = Vec::new();
    while let Some(due) = driven.next_wake() {
        sent.extend(driven.tick(due));
    }
    assert_eq!(sent, [(EVERYONE, multicast(&owned(), &[]))]);
}

#[test]
fn a_record_sent_along_with_an_answer_counts_as_sent_and_is_not_sent_along_again() {
    let mut driven = Driven::published(at(5_000));
    let [_, pointer, srv, txt, address] = owned();

    // 主机的地址刚以多播发出。
    let asked = asking(&[(HOST, kind::A)]);
    assert_eq!(driven.hears(at(5_000), PEER, &asked).len(), 1);
    // 随后应答指向实例的 PTR：附带 SRV 与 TXT，不再附带地址。
    let (due, message) = driven.answers(at(5_100), &[(KIND, kind::PTR)]);
    assert_eq!(message, multicast(&[pointer], &[srv.clone(), txt]));
    // SRV 刚作为附带的记录发出：一秒之内被问到时不再发出。
    let asked = asking(&[(INSTANCE, kind::SRV)]);
    assert_eq!(driven.hears(at(5_900), PEER, &asked), []);
    assert_eq!(driven.next_wake(), None);
    // 满一秒之后再次应答；地址此时也已满一秒，一并附带。
    let sent = driven.hears(due + SPACING, PEER, &asked);
    assert_eq!(sent, [(EVERYONE, multicast(&[srv], &[address]))]);
}

#[test]
fn a_direct_answer_is_given_however_recently_the_record_went_to_the_group() {
    let mut driven = Driven::new();
    driven.publish(at(0));
    let resolver = SocketAddr::new(PEER.ip(), 40_000);

    let sent = driven.hears(at(100), resolver, &asking(&[(HOST, kind::A)]));

    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, resolver);
}

#[test]
fn withdrawing_tells_the_group_every_record_is_gone_and_then_nothing_is_answered() {
    let mut driven = Driven::published(at(5_000));

    let sent = driven.feed(at(5_000), Input::Above(Command::Withdraw));

    let gone = owned().map(|record| Record { ttl: 0, ..record });
    assert_eq!(sent, [(EVERYONE, multicast(&gone, &[]))]);
    // 发出之后停止在端口上收发。
    assert!(!driven.bound);
    assert_eq!(
        driven.hears(at(6_000), PEER, &asking(&[(KIND, kind::PTR)])),
        []
    );
    assert_eq!(driven.next_wake(), None);
    // 没有公布任何服务时撤回：没有可撤回的。
    assert_eq!(driven.feed(at(7_000), Input::Above(Command::Withdraw)), []);
    // 再次公布时重新开始在端口上收发。
    assert_eq!(driven.publish(at(8_000)).len(), 1);
    assert!(driven.bound);
}

#[test]
fn withdrawing_while_an_answer_or_an_announcement_is_waiting_cancels_it() {
    let mut driven = Driven::new();
    driven.publish(at(0));
    assert_eq!(driven.next_wake(), Some(at(1_000)));

    assert_eq!(
        driven.feed(at(300), Input::Above(Command::Withdraw)).len(),
        1
    );

    assert_eq!(driven.next_wake(), None);
    assert_eq!(driven.tick(at(1_000)), []);
}

#[test]
fn publishing_another_service_first_withdraws_the_one_before() {
    let mut driven = Driven::published(at(5_000));
    let other = Service {
        instance: "Rear Screen".to_string(),
        port: 7001,
        ..service()
    };

    let sent = driven.offer(at(5_000), other);

    let gone = owned().map(|record| Record { ttl: 0, ..record });
    let [(first, withdrawn), (second, announced)] = sent.as_slice() else {
        panic!("应当先撤回、再公布：{sent:?}");
    };
    assert_eq!((*first, *second), (EVERYONE, EVERYONE));
    assert_eq!(*withdrawn, multicast(&gone, &[]));
    let rear = name("Rear Screen._airplay._tcp.local");
    assert_eq!(announced.answers[1].data, Data::Ptr(rear.clone()));
    assert_eq!(announced.answers[2].name, rear);
    assert!(matches!(
        announced.answers[2].data,
        Data::Srv { port: 7001, .. }
    ));
    assert_eq!(driven.next_wake(), Some(at(6_000)));
    // 其间一直在端口上收发。
    assert!(driven.bound);

    // 更换为无法公布的服务：先前的一项被撤回，此后不再占用端口。
    let unusable = Service {
        kind: String::new(),
        ..service()
    };
    let sent = driven.offer(at(7_000), unusable);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.answers.iter().all(|record| record.ttl == 0));
    assert_eq!(
        (driven.bound, driven.events.as_slice()),
        (false, &[Event::Unusable][..])
    );
    assert_eq!(driven.next_wake(), None);
}

#[test]
fn a_service_is_published_only_if_all_its_records_fit_in_one_message() {
    let padded = |last: usize| {
        let note = |index: usize| (format!("k{index}"), "v".repeat(240));
        let mut txt: Vec<(String, String)> = (0..5).map(note).collect();
        txt.push(("last".to_string(), "v".repeat(last)));
        Service { txt, ..service() }
    };
    let publish = |service: Service| {
        let mut driven = Driven::new();
        let sent = driven.offer(at(0), service);
        let sizes: Vec<usize> = sent.iter().map(|(_, sent)| sent.encode().len()).collect();
        (sizes, driven.events)
    };

    // 先量出最后一项的值为空时报文的长度，再把该值补足到报文恰好达到上限。
    let (sizes, _) = publish(padded(0));
    let room = MOST_MESSAGE - sizes[0];
    assert!((1..200).contains(&room), "{room}");

    assert_eq!(publish(padded(room)), (vec![MOST_MESSAGE], vec![]));
    assert_eq!(publish(padded(room + 1)), (vec![], vec![Event::Unusable]));
}

#[test]
fn a_service_whose_names_or_notes_do_not_fit_is_reported_as_unusable_and_not_published() {
    let long = "x".repeat(64);
    let unusable = [
        Service {
            instance: long.clone(),
            ..service()
        },
        Service {
            kind: "_airplay..tcp".to_string(),
            ..service()
        },
        Service {
            kind: String::new(),
            ..service()
        },
        // 一项附加说明连同等号超出 255 字节。
        Service {
            txt: vec![("pk".to_string(), "0".repeat(253))],
            ..service()
        },
    ];
    for service in unusable {
        let mut driven = Driven::new();
        let sent = driven.offer(at(0), service.clone());
        assert_eq!(
            (sent.len(), driven.events.as_slice()),
            (0, &[Event::Unusable][..]),
            "{service:?}"
        );
        assert_eq!((driven.bound, driven.next_wake()), (false, None));
    }

    // 恰好 255 字节的一项附加说明可以公布。
    let fitting = Service {
        txt: vec![("pk".to_string(), "0".repeat(252))],
        ..service()
    };
    let mut driven = Driven::new();
    assert_eq!(driven.offer(at(0), fitting).len(), 1);

    // 主机名无法写成域名时同样无法公布。
    let host = Host {
        name: "bad.name".repeat(20),
        address: ADDRESS,
    };
    let service = service();
    let mut driven = Driven::new();
    let sent = driven.feed(at(0), Input::Above(Command::Publish { host, service }));
    assert_eq!(
        (sent.len(), driven.events.as_slice()),
        (0, &[Event::Unusable][..])
    );
}
