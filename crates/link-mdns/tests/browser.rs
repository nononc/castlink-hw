//! 查找的一方：询问的时刻与内容，以及由应答得出的结论。

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{sweep, Rng};
use box_types::datagram::{Notice, Request};
use box_types::lookup::{self, Instance};
use box_types::{Input, InputOf, Instant, Machine, Output, Strict};
use bytes::BytesMut;
use link_mdns::browser::{Browser, ASKING, MOST_INSTANCES, MOST_TEXT};
use link_mdns::message::{kind, Data, Message, Question, Record};
use link_mdns::name::Name;
use link_mdns::responder::{GROUP, MOST_MESSAGE, PORT};

const KIND: &str = "_airplay._tcp.local";
const INSTANCE: &str = "Front Screen._airplay._tcp.local";
const HOST: &str = "box.local";
const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const EVERYONE: SocketAddr = SocketAddr::new(IpAddr::V4(GROUP), PORT);
const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(ADDRESS), PORT);

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

fn name(text: &str) -> Name {
    Name::parse(text).expect("可以写成域名")
}

fn record(owner: &str, ttl: u32, data: Data) -> Record {
    Record {
        name: name(owner),
        flush: false,
        ttl,
        data,
    }
}

fn pointer(ttl: u32) -> Record {
    record(KIND, ttl, Data::Ptr(name(INSTANCE)))
}

fn srv(ttl: u32, port: u16) -> Record {
    let data = Data::Srv {
        priority: 0,
        weight: 0,
        port,
        target: name(HOST),
    };
    record(INSTANCE, ttl, data)
}

fn txt(ttl: u32, strings: &[&str]) -> Record {
    let strings = strings.iter().map(|string| string.as_bytes().to_vec());
    record(INSTANCE, ttl, Data::Txt(strings.collect()))
}

fn address(ttl: u32, address: Ipv4Addr) -> Record {
    record(HOST, ttl, Data::A(address))
}

/// 一份应答，各条记录均在应答部分。
fn response(answers: &[Record]) -> Message {
    Message {
        response: true,
        authoritative: true,
        answers: answers.to_vec(),
        ..Message::default()
    }
}

/// 一个实例的全部记录。
fn whole() -> Message {
    response(&[
        pointer(4500),
        srv(120, 7000),
        txt(4500, &["model=Box"]),
        address(120, ADDRESS),
    ])
}

/// 查找的状态机上报的事。
type Event = lookup::Notice;

fn found(port: u16, address: Ipv4Addr, txt: &[(&str, &str)]) -> Event {
    let pair = |(key, value): &(&str, &str)| (key.to_string(), value.to_string());
    Event::Found(Instance {
        name: "Front Screen".to_string(),
        host: HOST.to_string(),
        address,
        port,
        txt: txt.iter().map(pair).collect(),
    })
}

fn question(owner: &str, kind: u16) -> Question {
    Question {
        name: name(owner),
        kind,
        unicast: false,
    }
}

/// 要求查找类型为 `kind` 的服务。
fn seek(kind: &str) -> InputOf<Browser> {
    Input::Above(lookup::Request::Seek {
        kind: kind.to_string(),
    })
}

/// 只询问该类型的各个实例、不带已知应答的一份询问。
fn plain() -> Message {
    Message {
        questions: vec![question(KIND, kind::PTR)],
        ..Message::default()
    }
}

/// 一台查找的状态机。
struct Driven {
    browser: Strict<Browser>,
}

impl Driven {
    /// 刚被要求查找的一台：它在多播 DNS 的端口上收发，加入多播组，并已询问一次；下一次询问在 1 秒时。
    fn new() -> Driven {
        let mut browser = Strict::new(Browser::new());
        assert_eq!(browser.poll_output(at(0)), None);
        browser.handle(at(0), seek("_airplay._tcp"));
        let group = IpAddr::V4(GROUP);
        let opening = [
            Request::Bind { port: PORT },
            Request::Join { port: PORT, group },
        ];
        for expected in opening {
            assert_eq!(browser.poll_output(at(0)), Some(Output::Below(expected)));
        }
        let Some(Output::Below(Request::Send { port, to, payload })) = browser.poll_output(at(0))
        else {
            panic!("被要求查找时应当随即询问");
        };
        assert_eq!((port, to), (PORT, EVERYONE));
        assert_eq!(Message::parse(&payload), Some(plain()));
        assert_eq!(browser.poll_output(at(0)), None);
        Driven { browser }
    }

    /// 交付一项输入，给出它以多播发出的各份报文与上报的各件事。
    fn feed(&mut self, now: Instant, input: InputOf<Browser>) -> (Vec<Message>, Vec<Event>) {
        self.browser.handle(now, input);
        let (mut sent, mut events) = (Vec::new(), Vec::new());
        while let Some(output) = self.browser.poll_output(now) {
            match output {
                Output::Below(Request::Send { port, to, payload }) => {
                    assert_eq!((port, to), (PORT, EVERYONE));
                    assert!(payload.len() <= MOST_MESSAGE, "{} 字节", payload.len());
                    sent.push(Message::parse(&payload).expect("发出的报文可以读取"));
                }
                Output::Below(other) => panic!("不应当提出该要求：{other:?}"),
                Output::Above(event) => events.push(event),
            }
        }
        (sent, events)
    }

    /// 到 `now` 时发出的询问，恰好一份。
    fn asks(&mut self, now: Instant) -> Message {
        assert_eq!(self.browser.next_wake(), Some(now));
        let (mut sent, events) = self.feed(now, Input::Tick);
        assert_eq!(events, []);
        let asked = sent.pop().expect("到时刻即询问");
        assert!(sent.is_empty() && !asked.response);
        asked
    }

    /// 一份报文在 `now` 到达，给出上报的各件事。此刻不到询问的时刻。
    fn hears(&mut self, now: Instant, message: &Message) -> Vec<Event> {
        let received = Notice::Received {
            port: PORT,
            from: PEER,
            payload: BytesMut::from(&message.encode()[..]),
        };
        let (sent, events) = self.feed(now, Input::Below(received));
        assert_eq!(sent, []);
        events
    }
}

#[test]
fn it_asks_at_once_and_then_after_one_two_four_and_every_eight_seconds() {
    // 被要求查找时即询问一次（见 `Driven::new`）。
    let mut driven = Driven::new();

    for now in [1_000, 3_000, 7_000, 15_000, 23_000, 31_000] {
        // 不到时刻时不询问。
        let early = driven.feed(at(now - 1), Input::Tick);
        assert_eq!(early, (vec![], vec![]), "{now} 毫秒之前");
        assert_eq!(driven.asks(at(now)), plain(), "{now} 毫秒");
    }
    let seconds = ASKING.map(|interval| interval.as_secs());
    assert_eq!(seconds, [1, 2, 4, 8]);
}

#[test]
fn before_it_is_asked_to_seek_it_uses_no_port_and_does_nothing() {
    let mut browser = Strict::new(Browser::new());
    assert_eq!(browser.poll_output(at(0)), None);
    assert_eq!(browser.next_wake(), None);

    let received = Notice::Received {
        port: PORT,
        from: PEER,
        payload: BytesMut::from(&whole().encode()[..]),
    };
    for input in [Input::Tick, Input::Below(received)] {
        browser.handle(at(100), input);
        assert_eq!(browser.poll_output(at(100)), None);
    }
}

#[test]
fn a_kind_that_cannot_be_a_name_is_not_asked_about() {
    // 加上 `local` 之后超出名称的长度上限。
    let long = [
        "x".repeat(63),
        "x".repeat(63),
        "x".repeat(63),
        "x".repeat(59),
    ]
    .join(".");
    assert!(Name::parse(&long).is_some());
    for kind in ["_airplay.._tcp", &"x".repeat(64), &long] {
        let mut browser = Strict::new(Browser::new());
        assert_eq!(browser.poll_output(at(0)), None);
        browser.handle(at(0), seek(kind));
        // 端口同样开始使用，但不询问。
        let outputs: Vec<_> = std::iter::from_fn(|| browser.poll_output(at(0))).collect();
        assert_eq!(outputs.len(), 2, "{kind}：{outputs:?}");
        assert_eq!(browser.next_wake(), None, "{kind}");
    }

    // 此前查找的类型随之作废：到达的应答不再采用。
    let mut driven = Driven::new();
    assert_eq!(
        driven.feed(at(100), seek("_airplay.._tcp")),
        (vec![], vec![])
    );
    assert_eq!(driven.hears(at(200), &whole()), []);
    assert_eq!(driven.browser.next_wake(), None);
}

#[test]
fn seeking_again_forgets_what_was_known_and_asks_anew_on_the_port_already_in_use() {
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &whole()).len(), 1);
    driven.asks(at(1_000));
    driven.asks(at(3_000));

    // 再次被要求查找：端口不变，随即询问，不带已知应答；询问的间隔重新自 1 秒起。
    let again = driven.feed(at(5_000), seek("_airplay._tcp"));
    assert_eq!(again, (vec![plain()], vec![]));
    assert_eq!(driven.asks(at(6_000)), plain());

    // 此前得知的地址同样作废：缺少地址的实例不报告，下一次询问它的地址。
    let partial = response(&[pointer(4500), srv(120, 7000), txt(4500, &["model=Box"])]);
    assert_eq!(driven.hears(at(6_100), &partial), []);
    let asked = driven.asks(at(8_000));
    assert_eq!(
        asked.questions,
        [question(KIND, kind::PTR), question(HOST, kind::A)]
    );
    // 仍在网络上的实例重新报告。
    let events = driven.hears(at(8_100), &whole());
    assert_eq!(events, [found(7000, ADDRESS, &[("model", "Box")])]);

    // 改为查找另一种类型：此前的类型的记录不再采用。
    let other = driven.feed(at(9_000), seek("_other._tcp"));
    let questions = vec![question("_other._tcp.local", kind::PTR)];
    let expected = Message {
        questions,
        ..Message::default()
    };
    assert_eq!(other, (vec![expected], vec![]));
    assert_eq!(driven.hears(at(9_100), &whole()), []);
}

#[test]
fn an_answer_that_does_not_come_from_the_port_of_the_protocol_is_ignored() {
    let mut driven = Driven::new();
    let elsewhere = Notice::Received {
        port: PORT,
        from: SocketAddr::new(IpAddr::V4(ADDRESS), PORT + 1),
        payload: BytesMut::from(&whole().encode()[..]),
    };

    let ignored = driven.feed(at(100), Input::Below(elsewhere));

    assert_eq!(ignored, (vec![], vec![]));
    assert_eq!(driven.asks(at(1_000)), plain());
}

/// 第 `nth` 个实例的全部记录：各自位于一台主机，地址的最后一段是 `nth`。
fn numbered(nth: u8) -> [Record; 4] {
    let instance = format!("Screen {nth}._airplay._tcp.local");
    let host = format!("host-{nth}.local");
    let service = Data::Srv {
        priority: 0,
        weight: 0,
        port: 7000,
        target: name(&host),
    };
    [
        record(KIND, 4500, Data::Ptr(name(&instance))),
        record(&instance, 120, service),
        record(&instance, 4500, Data::Txt(Vec::new())),
        record(&host, 120, Data::A(Ipv4Addr::new(192, 0, 2, nth))),
    ]
}

#[test]
fn only_so_many_instances_are_kept_and_one_more_is_taken_once_another_is_gone() {
    let mut driven = Driven::new();
    let most = u8::try_from(MOST_INSTANCES).expect("不超出一个字节");

    for nth in 0..most {
        assert_eq!(driven.hears(at(100), &response(&numbered(nth))).len(), 1);
    }
    // 再出现的实例不予采用。
    assert_eq!(driven.hears(at(200), &response(&numbered(most))), []);
    assert_eq!(driven.asks(at(1_000)).answers.len(), MOST_INSTANCES);

    // 其中一个被撤回之后，可以再采用一个。
    let [pointer, ..] = numbered(3);
    let gone = Record { ttl: 0, ..pointer };
    assert_eq!(driven.hears(at(1_100), &response(&[gone])).len(), 1);
    let taken = driven.hears(at(1_200), &response(&numbered(most)));
    assert!(
        matches!(taken.as_slice(), [Event::Found(instance)] if instance.name == "Screen 16"),
        "{taken:?}"
    );
}

#[test]
fn notes_longer_than_the_limit_are_not_taken() {
    // 八段各 255 字节，再加一段：合计恰为上限，或超出一个字节。
    let notes = |last: usize| {
        let mut strings = vec!["n".repeat(255); 8];
        strings.push("n".repeat(last));
        let strings: Vec<&str> = strings.iter().map(String::as_str).collect();
        response(&[
            pointer(4500),
            srv(120, 7000),
            txt(4500, &strings),
            address(120, ADDRESS),
        ])
    };
    assert_eq!(8 * 255 + 8, MOST_TEXT);

    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &notes(9)), []);
    // 附加说明仍然缺少。
    let asked = driven.asks(at(1_000));
    assert_eq!(
        asked.questions,
        [question(KIND, kind::PTR), question(INSTANCE, kind::TXT)]
    );
    assert_eq!(driven.hears(at(1_100), &notes(8)).len(), 1);
}

#[test]
fn an_address_is_kept_only_for_the_host_an_instance_is_at() {
    // 地址先于 SRV 到达：此时没有实例位于该主机，不予记下。
    let mut driven = Driven::new();
    assert_eq!(
        driven.hears(at(100), &response(&[address(120, ADDRESS)])),
        []
    );
    let rest = response(&[pointer(4500), srv(120, 7000), txt(4500, &["model=Box"])]);
    assert_eq!(driven.hears(at(200), &rest), []);
    let asked = driven.asks(at(1_000));
    assert_eq!(
        asked.questions,
        [question(KIND, kind::PTR), question(HOST, kind::A)]
    );

    // 实例换了主机：此前的地址不属于新的主机，得知新主机的地址之后才再次报告。
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &whole()).len(), 1);
    let moved = Data::Srv {
        priority: 0,
        weight: 0,
        port: 7000,
        target: name("other.local"),
    };
    let moved = response(&[record(INSTANCE, 120, moved)]);
    assert_eq!(driven.hears(at(200), &moved), []);
    // 原主机的地址再次到达：与该实例无关。
    assert_eq!(
        driven.hears(at(300), &response(&[address(120, ADDRESS)])),
        []
    );
    let asked = driven.asks(at(1_000));
    assert_eq!(
        asked.questions,
        [question(KIND, kind::PTR), question("other.local", kind::A)]
    );
    let elsewhere = Ipv4Addr::new(192, 0, 2, 9);
    let arrived = response(&[record("other.local", 120, Data::A(elsewhere))]);
    let events = driven.hears(at(1_100), &arrived);
    let expected = Event::Found(Instance {
        name: "Front Screen".to_string(),
        host: "other.local".to_string(),
        address: elsewhere,
        port: 7000,
        txt: vec![("model".to_string(), "Box".to_string())],
    });
    assert_eq!(events, [expected]);
}

#[test]
fn instances_at_one_host_share_its_address_which_is_asked_for_once() {
    let mut driven = Driven::new();
    let second = "Rear Screen._airplay._tcp.local";
    let service = |port| Data::Srv {
        priority: 0,
        weight: 0,
        port,
        target: name(HOST),
    };
    let both = response(&[
        pointer(4500),
        record(KIND, 4500, Data::Ptr(name(second))),
        srv(120, 7000),
        record(second, 120, service(7001)),
        txt(4500, &[]),
        record(second, 4500, Data::Txt(Vec::new())),
    ]);
    assert_eq!(driven.hears(at(100), &both), []);

    let asked = driven.asks(at(1_000));
    assert_eq!(
        asked.questions,
        [question(KIND, kind::PTR), question(HOST, kind::A)]
    );
    let events = driven.hears(at(1_100), &response(&[address(120, ADDRESS)]));
    let ports = events.iter().map(|event| match event {
        Event::Found(instance) => (instance.name.as_str(), instance.address, instance.port),
        Event::Lost { name } => panic!("不应当撤回：{name}"),
    });
    let ports: Vec<_> = ports.collect();
    assert_eq!(
        ports,
        [
            ("Front Screen", ADDRESS, 7000),
            ("Rear Screen", ADDRESS, 7001)
        ]
    );
}

#[test]
fn it_asks_for_whatever_a_known_instance_still_lacks_and_reports_it_once_complete() {
    let mut driven = Driven::new();

    // 只得知实例的名称：下一次询问它的 SRV 与 TXT，并在已知应答中写入该实例。
    assert_eq!(driven.hears(at(100), &response(&[pointer(4500)])), []);
    let asked = driven.asks(at(1_000));
    let questions = [
        question(KIND, kind::PTR),
        question(INSTANCE, kind::SRV),
        question(INSTANCE, kind::TXT),
    ];
    assert_eq!(asked.questions, questions);
    assert_eq!(asked.answers, [pointer(4500)]);

    // 得知 SRV：下一次询问 TXT 与主机的地址。
    assert_eq!(driven.hears(at(1_100), &response(&[srv(120, 7000)])), []);
    let asked = driven.asks(at(3_000));
    let questions = [
        question(KIND, kind::PTR),
        question(INSTANCE, kind::TXT),
        question(HOST, kind::A),
    ];
    assert_eq!(asked.questions, questions);

    // 得知 TXT：只缺主机的地址。
    let notes = txt(4500, &["model=Box"]);
    assert_eq!(driven.hears(at(3_100), &response(&[notes])), []);
    let asked = driven.asks(at(7_000));
    let questions = [question(KIND, kind::PTR), question(HOST, kind::A)];
    assert_eq!(asked.questions, questions);

    // 得知地址：各项齐备，报告一次。此后只询问该类型的各个实例。
    let events = driven.hears(at(7_100), &response(&[address(120, ADDRESS)]));
    assert_eq!(events, [found(7000, ADDRESS, &[("model", "Box")])]);
    let asked = driven.asks(at(15_000));
    assert_eq!(asked.questions, [question(KIND, kind::PTR)]);
    assert_eq!(asked.answers, [pointer(4500)]);
}

#[test]
fn records_are_taken_from_every_part_of_a_message_in_whatever_order() {
    let mut driven = Driven::new();
    // 指向实例的 PTR 位于报文的最后。
    let message = Message {
        response: true,
        answers: vec![srv(120, 7000), txt(4500, &["model=Box"])],
        authorities: vec![address(120, ADDRESS)],
        additionals: vec![pointer(4500)],
        ..Message::default()
    };

    let events = driven.hears(at(100), &message);

    assert_eq!(events, [found(7000, ADDRESS, &[("model", "Box")])]);

    // 主机的地址位于最前，先于它所属的实例的各条记录。
    let mut driven = Driven::new();
    let message = response(&[
        address(120, ADDRESS),
        txt(4500, &["model=Box"]),
        srv(120, 7000),
        pointer(4500),
    ]);
    let events = driven.hears(at(100), &message);
    assert_eq!(events, [found(7000, ADDRESS, &[("model", "Box")])]);
}

#[test]
fn notes_are_split_at_the_first_equals_sign_and_empty_ones_are_left_out() {
    let mut driven = Driven::new();
    let notes = txt(4500, &["a=1", "flag", "", "k=v=w", "blank="]);
    let message = response(&[pointer(4500), srv(120, 7000), notes, address(120, ADDRESS)]);

    let events = driven.hears(at(100), &message);

    let pairs = [("a", "1"), ("flag", ""), ("k", "v=w"), ("blank", "")];
    assert_eq!(events, [found(7000, ADDRESS, &pairs)]);
}

#[test]
fn what_is_already_reported_is_reported_again_only_when_something_changed() {
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &whole()).len(), 1);

    // 同样的内容再次到达，或只有存活时间不同：不再报告。
    assert_eq!(driven.hears(at(200), &whole()), []);
    assert_eq!(driven.hears(at(300), &response(&[pointer(60)])), []);
    // 存活时间以最近得知的为准，写入此后的已知应答。
    assert_eq!(driven.asks(at(1_000)).answers, [pointer(60)]);

    // 端口、附加说明、地址各有变化时，各报告一次。
    let events = driven.hears(at(1_100), &response(&[srv(120, 7001)]));
    assert_eq!(events, [found(7001, ADDRESS, &[("model", "Box")])]);
    let events = driven.hears(at(1_200), &response(&[txt(4500, &["model=Other"])]));
    assert_eq!(events, [found(7001, ADDRESS, &[("model", "Other")])]);
    let moved = Ipv4Addr::new(192, 0, 2, 7);
    let events = driven.hears(at(1_300), &response(&[address(120, moved)]));
    assert_eq!(events, [found(7001, moved, &[("model", "Other")])]);
}

#[test]
fn a_pointer_or_a_service_record_with_no_time_to_live_means_the_instance_is_gone() {
    let lost = [Event::Lost {
        name: "Front Screen".to_string(),
    }];

    for gone in [pointer(0), srv(0, 7000)] {
        let mut driven = Driven::new();
        assert_eq!(driven.hears(at(100), &whole()).len(), 1);

        let gone = response(&[gone]);
        assert_eq!(driven.hears(at(200), &gone), lost);
        // 已撤回的实例不再有记录：再次撤回不报告，此后的询问不再提及。
        assert_eq!(driven.hears(at(300), &gone), []);
        assert_eq!(driven.asks(at(1_000)).answers, []);
        // 再次公布时重新找到。
        assert_eq!(driven.hears(at(1_100), &whole()).len(), 1);
    }

    // 附加说明或地址的存活时间为零：不采用，也不视为撤回。
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &whole()).len(), 1);
    let ignored = response(&[txt(0, &["model=Other"]), address(0, Ipv4Addr::LOCALHOST)]);
    assert_eq!(driven.hears(at(200), &ignored), []);
    assert_eq!(driven.hears(at(300), &whole()), []);
}

#[test]
fn an_instance_gone_before_it_was_complete_is_not_reported_at_all() {
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &response(&[pointer(4500)])), []);

    assert_eq!(driven.hears(at(200), &response(&[pointer(0)])), []);

    // 此后到达的其余记录不属于任何已知的实例。
    let rest = response(&[srv(120, 7000), txt(4500, &[]), address(120, ADDRESS)]);
    assert_eq!(driven.hears(at(300), &rest), []);
    assert_eq!(
        driven.asks(at(1_000)).questions,
        [question(KIND, kind::PTR)]
    );
}

#[test]
fn questions_from_others_and_records_about_other_things_are_ignored() {
    let mut driven = Driven::new();

    // 另一个查找方的询问，已知应答中带有全部记录：不是应答，不采用。
    let asked = Message {
        response: false,
        questions: vec![question(KIND, kind::PTR)],
        ..whole()
    };
    assert_eq!(driven.hears(at(100), &asked), []);
    // 另一种类型的实例，以及其他种类的记录。
    let other = "_other._tcp.local";
    let elsewhere = [
        record(other, 4500, Data::Ptr(name(INSTANCE))),
        record("_services._dns-sd._udp.local", 4500, Data::Ptr(name(KIND))),
        record(
            HOST,
            120,
            Data::Other {
                kind: 28,
                bytes: vec![0; 16],
            },
        ),
    ];
    assert_eq!(driven.hears(at(200), &response(&elsewhere)), []);
    // 不是报文的字节。
    let received = Notice::Received {
        port: PORT,
        from: PEER,
        payload: BytesMut::from(&[0xFF; 7][..]),
    };
    assert_eq!(
        driven.feed(at(300), Input::Below(received)),
        (vec![], vec![])
    );

    let asked = driven.asks(at(1_000));
    assert_eq!(asked.questions, [question(KIND, kind::PTR)]);
    assert_eq!(asked.answers, []);
}

#[test]
fn a_message_that_arrives_when_a_question_is_due_is_taken_before_asking() {
    let mut driven = Driven::new();

    let received = Notice::Received {
        port: PORT,
        from: PEER,
        payload: BytesMut::from(&whole().encode()[..]),
    };
    let (sent, events) = driven.feed(at(1_000), Input::Below(received));

    assert_eq!(events.len(), 1);
    // 询问中已写入刚得知的实例。
    let [asked] = sent.as_slice() else {
        panic!("应当恰好发出一份询问：{sent:?}");
    };
    assert_eq!(asked.answers, [pointer(4500)]);
}

#[test]
fn a_question_too_long_for_one_message_leaves_out_known_answers_first_and_then_questions() {
    // 名称很长的若干个实例，只得知名称：对每一个都要询问 SRV 与 TXT，并写入已知应答。
    let long = |nth: usize| format!("{}{nth:02}._airplay._tcp.local", "s".repeat(61));
    let pointers = |count: usize| -> Vec<Record> {
        let pointer = |nth| record(KIND, 4500, Data::Ptr(name(&long(nth))));
        (0..count).map(pointer).collect()
    };
    let whole = |count: usize| 1 + 2 * count;

    // 十五个：恰好可以完整写入一份报文。
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &response(&pointers(15))), []);
    let asked = driven.asks(at(1_000));
    assert_eq!(
        (asked.questions.len(), asked.answers.len()),
        (whole(15), 15)
    );

    // 十六个：略去若干条已知应答，问题仍然齐全。
    let mut driven = Driven::new();
    assert_eq!(driven.hears(at(100), &response(&pointers(16))), []);
    let asked = driven.asks(at(1_000));
    assert_eq!(asked.questions.len(), whole(16));
    assert!(
        (1..16).contains(&asked.answers.len()),
        "{}",
        asked.answers.len()
    );

    // 完整的询问恰为上限时不略去任何内容，超出一个字节时略去一条已知应答。
    let sized = |last: usize| -> Vec<Record> {
        let mut records = pointers(15);
        let extra = format!("{}._airplay._tcp.local", "t".repeat(last));
        records.push(record(KIND, 4500, Data::Ptr(name(&extra))));
        records
    };
    let complete = |records: &[Record]| {
        let mut questions = vec![question(KIND, kind::PTR)];
        for record in records {
            let Data::Ptr(instance) = &record.data else {
                panic!("只有指向实例的记录");
            };
            for kind in [kind::SRV, kind::TXT] {
                questions.push(Question {
                    name: instance.clone(),
                    kind,
                    unicast: false,
                });
            }
        }
        let message = Message {
            questions,
            answers: records.to_vec(),
            ..Message::default()
        };
        message.encode().len()
    };
    let exact = (1..=63).find(|last| complete(&sized(*last)) == MOST_MESSAGE);
    let exact = exact.expect("有一个长度使询问恰为上限");
    for (last, kept) in [(exact, 16), (exact + 1, 15)] {
        let mut driven = Driven::new();
        assert_eq!(driven.hears(at(100), &response(&sized(last))), []);
        let asked = driven.asks(at(1_000));
        assert_eq!(
            (asked.questions.len(), asked.answers.len()),
            (whole(16), kept)
        );
    }

    // 名称各不相干、无从压缩时，已知应答全部略去之后仍然超出：再略去靠后的问题。
    let apart = |nth: usize| {
        let label = |seed: usize| ((b'a' + (seed % 26) as u8) as char).to_string().repeat(63);
        format!(
            "{}.{}.{}._airplay._tcp.local",
            label(nth),
            label(nth + 7),
            label(nth + 13)
        )
    };
    let mut driven = Driven::new();
    let apart: Vec<Record> = (0..MOST_INSTANCES)
        .map(|nth| record(KIND, 4500, Data::Ptr(name(&apart(nth)))))
        .collect();
    assert_eq!(driven.hears(at(100), &response(&apart)), []);
    let asked = driven.asks(at(1_000));
    assert_eq!(asked.answers, []);
    assert!((2..whole(MOST_INSTANCES)).contains(&asked.questions.len()));
    assert_eq!(asked.questions[0], question(KIND, kind::PTR));
}

/// 随意的一条记录：名称取自为数不多的几个实例与主机，种类、存活时间与内容随 `rng` 而定。
fn arbitrary(rng: &mut Rng) -> Record {
    let kinds = ["_airplay._tcp.local", "_other._tcp.local"];
    let kind = kinds[rng.below(2) as usize];
    let instance = format!("I{}.{kind}", rng.below(24));
    let host = format!("h{}.local", rng.below(6));
    let ttl = [0, 120, 4500][rng.below(3) as usize];
    match rng.below(4) {
        0 => record(kind, ttl, Data::Ptr(name(&instance))),
        1 => {
            let service = Data::Srv {
                priority: 0,
                weight: 0,
                port: 7000 + rng.below(3) as u16,
                target: name(&host),
            };
            record(&instance, ttl, service)
        }
        2 => {
            // 有的附加说明超出上限。
            let strings = vec![vec![b'n'; 200]; rng.below(13) as usize];
            record(&instance, ttl, Data::Txt(strings))
        }
        _ => {
            let address = Ipv4Addr::new(192, 0, 2, rng.below(4) as u8);
            record(&host, ttl, Data::A(address))
        }
    }
}

#[test]
fn whatever_arrives_what_it_reports_is_coherent_and_what_it_keeps_and_sends_stays_bounded() {
    sweep(0..200, |seed| {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::new();
        // 已报告而尚未撤回的各个实例，及其最近一次报告的内容。
        let mut live: BTreeMap<String, Instance> = BTreeMap::new();
        let mut now = 0;
        for step in 0..400 {
            now += rng.below(700);
            let input = match rng.below(12) {
                0 => Input::Tick,
                1 => {
                    // 再次被要求查找：此前得知的实例作废，不另行报告。
                    live.clear();
                    seek(["_airplay._tcp", "_other._tcp", "no..name"][rng.below(3) as usize])
                }
                2 => {
                    let bytes: Vec<u8> = (0..rng.below(80)).map(|_| rng.below(256) as u8).collect();
                    Input::Below(Notice::Received {
                        port: PORT,
                        from: PEER,
                        payload: BytesMut::from(&bytes[..]),
                    })
                }
                _ => {
                    let records: Vec<Record> =
                        (0..rng.below(7)).map(|_| arbitrary(&mut rng)).collect();
                    let message = Message {
                        response: rng.below(8) > 0,
                        answers: records,
                        ..Message::default()
                    };
                    // 有的不是来自多播 DNS 的端口。
                    let port = if rng.below(8) > 0 { PORT } else { PORT + 1 };
                    Input::Below(Notice::Received {
                        port: PORT,
                        from: SocketAddr::new(IpAddr::V4(ADDRESS), port),
                        payload: BytesMut::from(&message.encode()[..]),
                    })
                }
            };

            // `feed` 核对每一份询问均发往多播组，且不超出一份报文的上限。
            let (sent, events) = driven.feed(at(now), input);

            for event in events {
                match event {
                    Event::Found(instance) => {
                        let before = live.insert(instance.name.clone(), instance.clone());
                        assert_ne!(before, Some(instance), "种子 {seed} 第 {step} 步：重复报告");
                    }
                    Event::Lost { name } => {
                        let known = live.remove(&name).is_some();
                        assert!(known, "种子 {seed} 第 {step} 步：撤回未曾报告的 {name}");
                    }
                }
                assert!(live.len() <= MOST_INSTANCES, "种子 {seed} 第 {step} 步");
            }
            for asked in sent {
                assert!(!asked.response, "种子 {seed} 第 {step} 步");
                assert!(asked.answers.len() <= MOST_INSTANCES);
                assert!(asked.questions.len() <= 1 + 2 * MOST_INSTANCES);
            }
        }
    });
}

#[test]
fn an_announcement_shaped_like_that_of_a_head_unit_is_taken_as_it_stands() {
    // 车机所用的多播 DNS 库公布的形式：服务类型中有大写字母；主机名由地址写成，其前多出一个斜杠；
    // 指针、端口、附加说明与地址四条记录在同一份应答中，后三条带有丢弃缓存的标志。
    let kind = "_EasyConn._tcp.local";
    let instance = "EasyConn._EasyConn._tcp.local";
    let host = "/192-0-2-2.local";
    let notes = [
        "flavor=1",
        "huname=HeadUnit-0001",
        "port=10930",
        "ip=192.0.2.2",
        "channel=10001",
        "packagename=net.easyconn.example",
        "huid=0123456789abcdef0123456789abcdef",
        "ec_name=EC_MIRROR_0001",
    ];
    let owned = |owner: &str, ttl: u32, data: Data| Record {
        flush: true,
        ..record(owner, ttl, data)
    };
    let announced = |ttl: u32| {
        let service = Data::Srv {
            priority: 0,
            weight: 0,
            port: 10_930,
            target: name(host),
        };
        let strings = notes.iter().map(|note| note.as_bytes().to_vec());
        response(&[
            record(kind, ttl, Data::Ptr(name(instance))),
            owned(instance, ttl, service),
            owned(instance, ttl, Data::Txt(strings.collect())),
            owned(host, ttl, Data::A(Ipv4Addr::new(192, 0, 2, 2))),
        ])
    };
    // 查找时类型写作小写：名称的比较不区分大小写。
    let mut browser = Strict::new(Browser::new());
    assert_eq!(browser.poll_output(at(0)), None);
    browser.handle(at(0), seek("_easyconn._tcp"));
    while browser.poll_output(at(0)).is_some() {}
    let mut hears = |now: Instant, message: &Message| {
        let received = Notice::Received {
            port: PORT,
            from: PEER,
            payload: BytesMut::from(&message.encode()[..]),
        };
        browser.handle(now, Input::Below(received));
        let outputs = std::iter::from_fn(|| browser.poll_output(now));
        let events = outputs.filter_map(|output| match output {
            Output::Above(event) => Some(event),
            Output::Below(_) => None,
        });
        events.collect::<Vec<Event>>()
    };

    let found = hears(at(100), &announced(3600));

    let pair = |note: &&str| {
        let (key, value) = note.split_once('=').expect("形如键=值");
        (key.to_string(), value.to_string())
    };
    let expected = Event::Found(Instance {
        name: "EasyConn".to_string(),
        host: host.to_string(),
        address: Ipv4Addr::new(192, 0, 2, 2),
        port: 10_930,
        txt: notes.iter().map(pair).collect(),
    });
    assert_eq!(found, [expected]);
    // 车机撤回时四条记录的存活时间均为零。
    let lost = Event::Lost {
        name: "EasyConn".to_string(),
    };
    assert_eq!(hears(at(200), &announced(0)), [lost]);
}
