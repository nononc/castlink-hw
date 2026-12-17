//! 应答的一方与查找的一方在仿真中相遇：找到、撤回、更换、数据报丢失与重复、断电、二者在一台设备上
//! 共用端口，以及面对任意的报文。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{DatagramProfile, Node, Rng, Sim, Step};
use box_types::datagram::{Datagrams, Notice, Request};
use box_types::lookup::{self, Instance};
use box_types::{
    Beside, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Strict,
};
use bytes::{Bytes, BytesMut};
use link_mdns::browser::Browser;
use link_mdns::message::{kind, Message, Question};
use link_mdns::name::Name;
use link_mdns::responder::{Command, Host, Responder, Service, GROUP, LEGACY_TTL, PORT};

fn service(instance: &str) -> Service {
    Service {
        instance: instance.to_string(),
        kind: "_airplay._tcp".to_string(),
        port: 7000,
        txt: vec![
            ("deviceid".to_string(), "02:00:5E:10:00:01".to_string()),
            ("features".to_string(), "0x4a7ffff7,0x1e".to_string()),
            ("empty".to_string(), String::new()),
        ],
    }
}

/// 查找的一方应当找到的内容。
fn found(instance: &str, address: Ipv4Addr) -> lookup::Notice {
    lookup::Notice::Found(Instance {
        name: instance.to_string(),
        host: "box.local".to_string(),
        address,
        port: 7000,
        txt: service(instance).txt,
    })
}

/// 查找的一方得知该实例已被撤回。
fn lost(instance: &str) -> lookup::Notice {
    lookup::Notice::Lost {
        name: instance.to_string(),
    }
}

/// 仿真中的一个应答方与若干个查找方。应答方是第一个节点。
struct World {
    sim: Sim,
    responder: Node<Responder>,
    address: Ipv4Addr,
}

fn responder() -> Responder {
    Responder::new(99)
}

/// 以 `address` 上名为 `box` 的主机的名义公布 [`service`]。
fn publish(instance: &str, address: Ipv4Addr) -> Command {
    Command::Publish {
        host: Host {
            name: "box".to_string(),
            address,
        },
        service: service(instance),
    }
}

impl World {
    fn new(seed: u64) -> World {
        let mut sim = Sim::new(seed);
        let IpAddr::V4(address) = Sim::nth_address(0) else {
            panic!("仿真中的地址是 IPv4 地址");
        };
        let responder = sim.add_node("box", responder());
        World {
            sim,
            responder,
            address,
        }
    }

    fn browser(&mut self) -> Node<Browser> {
        let browser = self.sim.add_node("phone", Browser::new());
        let kind = "_airplay._tcp".to_string();
        self.sim.command(browser, lookup::Request::Seek { kind });
        browser
    }

    fn publish(&mut self, instance: &str) {
        let command = publish(instance, self.address);
        self.sim.command(self.responder, command);
    }

    /// 应答方至此以多播发出的报文的份数。
    fn multicasts(&self) -> usize {
        let group = SocketAddr::new(IpAddr::V4(GROUP), PORT);
        let sent = |step: &Step| matches!(step, Step::DatagramSent { to, .. } if *to == group);
        let trace = self.sim.trace().of(self.responder.id());
        trace.filter(|entry| sent(&entry.step)).count()
    }
}

#[test]
fn a_browser_finds_a_service_published_before_or_after_it_started_looking() {
    // 查找在前：公布的报文到达时即找到。
    let mut world = World::new(1);
    let early = world.browser();
    world.sim.run_for(Duration::from_secs(3));
    assert_eq!(world.sim.take_events(early), []);
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_millis(100));
    assert_eq!(
        world.sim.take_events(early),
        [found("Front Screen", world.address)]
    );

    // 查找在后：公布早已结束，凭询问找到。
    world.sim.run_for(Duration::from_secs(30));
    let late = world.browser();
    world.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        world.sim.take_events(late),
        [found("Front Screen", world.address)]
    );
    // 此后各方反复询问，已找到的实例不重复报告。
    world.sim.run_for(Duration::from_secs(60));
    assert_eq!(world.sim.take_events(early), []);
    assert_eq!(world.sim.take_events(late), []);
}

#[test]
fn a_browser_that_knows_the_instance_says_so_and_is_not_answered_again() {
    let mut world = World::new(2);
    world.publish("Front Screen");
    let phone = world.browser();
    world.sim.run_for(Duration::from_secs(5));
    assert_eq!(world.sim.take_events(phone).len(), 1);
    let before = world.multicasts();

    // 查找的一方此后每 8 秒询问一次，并附带已知的实例：应答方不再以多播应答。
    world.sim.run_for(Duration::from_secs(120));

    assert_eq!(world.multicasts(), before);
}

#[test]
fn a_withdrawn_service_is_reported_as_lost_and_another_one_as_found() {
    let mut world = World::new(3);
    let phone = world.browser();
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_secs(2));
    world.sim.take_events(phone);

    world.sim.command(world.responder, Command::Withdraw);
    world.sim.run_for(Duration::from_secs(1));
    assert_eq!(world.sim.take_events(phone), [lost("Front Screen")]);

    // 更换为另一项服务：先前的一项被撤回，新的一项被找到。
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_secs(2));
    world.sim.take_events(phone);
    world.publish("Rear Screen");
    world.sim.run_for(Duration::from_secs(2));
    assert_eq!(
        world.sim.take_events(phone),
        [lost("Front Screen"), found("Rear Screen", world.address)]
    );
}

#[test]
fn whatever_is_lost_or_repeated_on_the_way_the_service_is_found_whole() {
    for seed in 0..40 {
        let mut world = World::new(seed);
        // 四成丢失、三成重复，先后颠倒；内容不被改坏。
        world.sim.set_datagram_profile(DatagramProfile {
            latency: Duration::from_millis(2),
            jitter: Duration::from_millis(300),
            loss: 400,
            duplicate: 300,
            garble: 0,
        });
        let phones = [world.browser(), world.browser()];
        world.publish("Front Screen");

        world.sim.run_for(Duration::from_secs(120));

        // 找到的内容完整无误，且只报告一次：重复到达的记录不引起重复的报告。
        for phone in phones {
            assert_eq!(
                world.sim.take_events(phone),
                [found("Front Screen", world.address)],
                "种子 {seed}"
            );
        }
        // 应答的份数有限：两分钟之内，两个查找方反复询问，以多播发出的不超过数十份。
        assert!(
            world.multicasts() < 60,
            "种子 {seed}：{} 份",
            world.multicasts()
        );
    }
}

#[test]
fn a_box_that_lost_power_publishes_again_and_is_still_found_as_before() {
    let mut world = World::new(5);
    let phone = world.browser();
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_secs(5));
    assert_eq!(world.sim.take_events(phone).len(), 1);

    // 断电时未能撤回。重新上电之后再次公布同一项服务：查找的一方所知不变，不重复报告。
    world.sim.power_cycle(world.responder, responder());
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_secs(30));
    assert_eq!(world.sim.take_events(phone), []);

    // 此后开始查找的一方同样找到。
    let late = world.browser();
    world.sim.run_for(Duration::from_secs(2));
    assert_eq!(
        world.sim.take_events(late),
        [found("Front Screen", world.address)]
    );
}

/// 普通的 DNS 解析程序：自一个临时端口向应答方的地址提出一个问题，上报收到的应答。
struct Resolver {
    outputs: VecDeque<OutputOf<Resolver>>,
}

const TEMPORARY: u16 = 40_000;

impl Machine for Resolver {
    type Down = Datagrams;
    type Up = Control<(SocketAddr, Message), Message>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Above((to, message)) => Output::Below(Request::Send {
                port: TEMPORARY,
                to,
                payload: Bytes::from(message.encode()),
            }),
            Input::Below(Notice::Received { payload, .. }) => {
                Output::Above(Message::parse(&payload).expect("应答可以读取"))
            }
            Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

#[test]
fn an_ordinary_resolver_asking_the_box_directly_gets_its_answer_directly() {
    let mut world = World::new(6);
    world.publish("Front Screen");
    world.sim.run_for(Duration::from_secs(5));
    let before = world.multicasts();
    let resolver = Resolver {
        outputs: VecDeque::from([Output::Below(Request::Bind { port: TEMPORARY })]),
    };
    let resolver = world.sim.add_node("resolver", resolver);
    let asked = Message {
        id: 0x5151,
        questions: vec![Question {
            name: Name::parse("_airplay._tcp.local").expect("可以写成域名"),
            kind: kind::PTR,
            unicast: false,
        }],
        ..Message::default()
    };

    let to = SocketAddr::new(IpAddr::V4(world.address), PORT);
    world.sim.command(resolver, (to, asked.clone()));
    world.sim.run_for(Duration::from_secs(1));

    let answers = world.sim.take_events(resolver);
    let [answer] = answers.as_slice() else {
        panic!("应当恰好收到一份应答：{answers:?}");
    };
    assert_eq!((answer.id, &answer.questions), (0x5151, &asked.questions));
    assert_eq!((answer.answers.len(), answer.additionals.len()), (1, 3));
    let records = answer.answers.iter().chain(&answer.additionals);
    assert!(records
        .clone()
        .all(|record| record.ttl <= LEGACY_TTL && !record.flush));
    // 该应答只发给提问的一方，不发往多播组。
    assert_eq!(world.multicasts(), before);
}

#[test]
fn whatever_arrives_the_responder_holds_together_and_sends_no_more_than_it_was_asked_for() {
    let names = [
        "_airplay._tcp.local",
        "_services._dns-sd._udp.local",
        "Front Screen._airplay._tcp.local",
        "box.local",
        "other.local",
    ];
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let address = Ipv4Addr::new(192, 0, 2, 1);
        let mut responder = Strict::new(responder());
        let mut now = Instant::ORIGIN;
        // 它此刻是否在多播 DNS 的端口上收发：起初没有公布的服务，不占用端口。
        let mut bound = false;
        assert!(responder.poll_output(now).is_none());
        // 至此以多播发出的各份报文的时刻。
        let mut multicasts: Vec<Instant> = Vec::new();

        for step in 0..300 {
            now = now + Duration::from_millis(rng.below(700));
            let from_port = [PORT, 40_000][rng.below(2) as usize];
            let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)), from_port);
            let input: InputOf<Responder> = match rng.below(10) {
                0 => Input::Above(publish("Front Screen", address)),
                1 => Input::Above(Command::Withdraw),
                2 | 3 => Input::Tick,
                4 => {
                    let len = rng.below(80) as usize;
                    let payload = BytesMut::from(&rng.bytes(len)[..]);
                    Input::Below(Notice::Received {
                        port: PORT,
                        from,
                        payload,
                    })
                }
                _ => {
                    let count = rng.below(3) + 1;
                    let kinds = [kind::PTR, kind::SRV, kind::TXT, kind::A, kind::ANY];
                    let questions: Vec<Question> = (0..count)
                        .map(|_| Question {
                            name: Name::parse(names[rng.below(5) as usize]).expect("可以写成域名"),
                            kind: kinds[rng.below(5) as usize],
                            unicast: rng.below(4) == 0,
                        })
                        .collect();
                    let message = Message {
                        id: rng.below(1 << 16) as u16,
                        response: rng.below(8) == 0,
                        questions,
                        ..Message::default()
                    };
                    let mut payload = message.encode();
                    // 有时改动其中一个字节。
                    if rng.below(5) == 0 {
                        let at = rng.below(payload.len() as u64) as usize;
                        payload[at] = rng.below(256) as u8;
                    }
                    let payload = BytesMut::from(&payload[..]);
                    Input::Below(Notice::Received {
                        port: PORT,
                        from,
                        payload,
                    })
                }
            };
            let command = matches!(input, Input::Above(_));
            let asked = matches!(input, Input::Below(_));
            responder.handle(now, input);

            let mut sent = Vec::new();
            while let Some(output) = responder.poll_output(now) {
                // 只在有公布的服务期间占用端口，且只在占用端口期间发出报文。
                let (port, to, payload) = match output {
                    Output::Below(Request::Send { port, to, payload }) => (port, to, payload),
                    Output::Below(Request::Bind { port: PORT }) if !bound => {
                        bound = true;
                        continue;
                    }
                    Output::Below(Request::Join { port: PORT, .. }) if bound => continue,
                    Output::Below(Request::Unbind { port: PORT }) if bound => {
                        bound = false;
                        continue;
                    }
                    other => panic!("种子 {seed} 第 {step} 步：不应当有该动作：{other:?}"),
                };
                assert!(bound, "种子 {seed} 第 {step} 步");
                assert_eq!(port, PORT);
                let message = Message::parse(&payload).expect("发出的报文可以读取");
                assert!(message.response, "种子 {seed} 第 {step} 步：只发出应答");
                sent.push(to);
            }
            // 一项输入至多引出一份单播的应答（发给提问的一方）与一份多播的报文；命令至多引出撤回与公布两份。
            let direct = sent.iter().filter(|to| !to.ip().is_multicast());
            let direct: Vec<&SocketAddr> = direct.collect();
            assert!(
                direct.len() <= usize::from(asked),
                "种子 {seed} 第 {step} 步"
            );
            assert!(
                direct.iter().all(|to| **to == from),
                "种子 {seed} 第 {step} 步"
            );
            let group = sent.len() - direct.len();
            assert!(
                group <= if command { 2 } else { 1 },
                "种子 {seed} 第 {step} 步"
            );
            multicasts.extend(std::iter::repeat_n(now, group));
            // 有待发出的内容时要求唤醒，且不在过去太久：推迟不超过 120 毫秒，公布的间隔是 1 秒。
            if let Some(wake) = responder.next_wake() {
                assert!(
                    wake <= now + Duration::from_secs(1),
                    "种子 {seed} 第 {step} 步"
                );
            }
        }
        // 不论被问多少次，以多播发出的报文平均每秒不超过数份：同一条记录一秒之内不重复发出。
        let seconds = now.since_origin().as_secs().max(1);
        assert!(
            (multicasts.len() as u64) <= seconds * 4,
            "种子 {seed}：{} 秒之内 {} 份",
            seconds,
            multicasts.len()
        );
    }
}

#[test]
fn a_device_that_publishes_one_service_and_seeks_another_does_both_on_the_one_port() {
    box_sim::sweep(0..40, |seed| {
        let mut sim = Sim::new(seed);
        sim.set_datagram_profile(DatagramProfile {
            latency: Duration::from_millis(5),
            jitter: Duration::from_millis(300),
            loss: 300,
            duplicate: 300,
            garble: 0,
        });
        let address = |nth| match Sim::nth_address(nth) {
            IpAddr::V4(address) => address,
            IpAddr::V6(_) => panic!("仿真中的地址是 IPv4 地址"),
        };
        // 转接盒公布一项服务，同时查找车机公布的另一项；二者并排，各自绑定多播 DNS 的端口。
        let both = Beside::new(Responder::new(seed), Browser::new());
        let boxed = sim.add_node("box", both);
        let car = sim.add_node("car", Responder::new(seed + 1));
        let phone = sim.add_node("phone", Browser::new());
        let seek = |kind: &str| lookup::Request::Seek {
            kind: kind.to_string(),
        };
        let offered = Service {
            instance: "EasyConn".to_string(),
            kind: "_EasyConn._tcp".to_string(),
            port: 10_930,
            txt: vec![("port".to_string(), "10930".to_string())],
        };
        let host = Host {
            name: "car".to_string(),
            address: address(1),
        };
        sim.command(boxed, Either::Left(publish("Front Screen", address(0))));
        sim.command(boxed, Either::Right(seek("_EasyConn._tcp")));
        let service = offered.clone();
        sim.command(car, Command::Publish { host, service });
        sim.command(phone, seek("_airplay._tcp"));

        sim.run_for(Duration::from_secs(120));

        // 转接盒找到车机，手机找到转接盒，各恰好一次；转接盒自身公布的服务不在它查找的类型之内。
        let car_found = lookup::Notice::Found(Instance {
            name: offered.instance,
            host: "car.local".to_string(),
            address: address(1),
            port: offered.port,
            txt: offered.txt,
        });
        assert_eq!(
            sim.take_events(boxed),
            [Either::Right(car_found)],
            "种子 {seed}"
        );
        assert_eq!(
            sim.take_events(phone),
            [found("Front Screen", address(0))],
            "种子 {seed}"
        );
        assert_eq!(sim.take_events(car), [], "种子 {seed}");
    });
}
