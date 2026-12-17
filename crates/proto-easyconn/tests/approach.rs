//! 向车机靠拢：商定网络、加入热点或提供热点、得知车机的地址之后邀请，以及各种落空之后重新开始协商。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_types::lookup::{self, Instance};
use box_types::station;
use box_types::{Either, Input, InputOf, Instant, Machine, Output, OutputOf, Strict};
use proto_easyconn::approach::{
    Approach, Command, Event, Settings, ADDRESS_WITHIN, MOST_FOUND, STALE_AFTER,
};
use proto_easyconn::ble::message::{AccessPoint, Password};
use proto_easyconn::ble::negotiator::{self, Reason};
use proto_easyconn::discovery::SERVICE;
use proto_easyconn::invite::{self, Failure};

const NOW: Instant = Instant::ORIGIN;
/// 协商得到结果的时刻。
const RESULT: Instant = Instant::from_origin(Duration::from_secs(5));
/// 在 [`RESULT`] 得到结果之后，等待得知车机的地址至多到该时刻。
const LIMIT: Instant = Instant::from_origin(Duration::from_secs(5).saturating_add(ADDRESS_WITHIN));
const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 1);
const PUSHED: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 7);

/// 状态机的一项动作，按去向归类。
#[derive(Debug, PartialEq, Eq)]
enum Did {
    Negotiate(negotiator::Command),
    Network(station::Request),
    Invite(invite::Command),
    /// 要求查找车机公布的服务。
    Seek,
    Report(Event),
}

fn did(output: OutputOf<Approach>) -> Did {
    match output {
        Output::Below(Either::Left(command)) => Did::Negotiate(command),
        Output::Below(Either::Right(Either::Left(request))) => Did::Network(request),
        Output::Below(Either::Right(Either::Right(Either::Left(command)))) => Did::Invite(command),
        Output::Below(Either::Right(Either::Right(Either::Right(request)))) => {
            let kind = SERVICE.to_string();
            assert_eq!(request, lookup::Request::Seek { kind });
            Did::Seek
        }
        Output::Above(event) => Did::Report(event),
    }
}

/// 重新开始协商：先要求结束，再要求开始。
const AGAIN: [Did; 2] = [
    Did::Negotiate(negotiator::Command::End),
    Did::Negotiate(negotiator::Command::Begin),
];
/// 撤回邀请、上报网络不再可用，然后重新开始协商。
const DOWN: [Did; 4] = [
    Did::Invite(invite::Command::Withdraw),
    Did::Report(Event::Down),
    Did::Negotiate(negotiator::Command::End),
    Did::Negotiate(negotiator::Command::Begin),
];
/// 邀请无法连接车机的邀请端口。
const UNREACHABLE: invite::Event = invite::Event::Failed(Failure::Unreachable);

/// 要求邀请在 `car` 的惯用端口上等待邀请的车机，并上报。
fn inviting(car: Ipv4Addr) -> [Did; 2] {
    inviting_at(SocketAddr::new(IpAddr::V4(car), invite::PORT))
}

/// 要求邀请在 `car` 上等待邀请的车机，并上报。
fn inviting_at(car: SocketAddr) -> [Did; 2] {
    [
        Did::Invite(invite::Command::Invite { car }),
        Did::Report(Event::Inviting(car)),
    ]
}

/// 查找到的车机等待邀请的地址与端口：端口由它公布，不是惯用的端口。
const FOUND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 50, 23)), 20_930);

/// 车机公布的服务实例：它在 [`FOUND`] 的地址上，附加说明中给出端口 `port`。
fn published(port: u16) -> Instance {
    let IpAddr::V4(address) = FOUND.ip() else {
        panic!("是 IPv4 地址");
    };
    Instance {
        name: "EasyConn".to_string(),
        host: "car.local".to_string(),
        address,
        port: invite::PORT,
        txt: vec![("port".to_string(), port.to_string())],
    }
}

/// 结束协商。
const END: Did = Did::Negotiate(negotiator::Command::End);

/// 转接盒自身的热点。
fn hotspot() -> AccessPoint {
    AccessPoint {
        ssid: "Box-AP".to_string(),
        password: Password("box-secret-1".to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: Some("192.168.50.1".to_string()),
    }
}

struct Driven {
    approach: Strict<Approach>,
    /// 最近一次交给状态机的时刻：此后未指明时刻的输入均在该时刻交给它。
    now: Instant,
}

impl Driven {
    /// 刚构造的一台：它已开始协商。`hotspot` 是转接盒自身的热点。
    fn new(hotspot: Option<AccessPoint>) -> Driven {
        let mut approach = Strict::new(Approach::new(Settings { hotspot }));
        // 它已开始协商，并已要求查找车机公布的服务。
        let begin = Did::Negotiate(negotiator::Command::Begin);
        assert_eq!(approach.poll_output(NOW).map(did), Some(begin));
        assert_eq!(approach.poll_output(NOW).map(did), Some(Did::Seek));
        assert!(approach.poll_output(NOW).is_none());
        assert_eq!(approach.next_wake(), None);
        Driven { approach, now: NOW }
    }

    fn feed(&mut self, input: InputOf<Approach>) -> Vec<Did> {
        self.feed_at(self.now, input)
    }

    fn feed_at(&mut self, now: Instant, input: InputOf<Approach>) -> Vec<Did> {
        self.now = now;
        self.approach.handle(now, input);
        std::iter::from_fn(|| self.approach.poll_output(now))
            .map(did)
            .collect()
    }

    /// 请求热点的状态机在 [`RESULT`] 上报一件事。
    fn settled(&mut self, event: negotiator::Event) -> Vec<Did> {
        self.feed_at(RESULT, Input::Below(Either::Left(event)))
    }

    /// 时间到达 `now`。
    fn tick(&mut self, now: Instant) -> Vec<Did> {
        self.feed_at(now, Input::Tick)
    }

    /// 到该时刻仍不知道车机的地址时重新开始协商；不在等待时没有。
    fn waits_until(&self) -> Option<Instant> {
        self.approach.next_wake()
    }

    /// 请求热点的状态机上报一件事。
    fn negotiated(&mut self, event: negotiator::Event) -> Vec<Did> {
        self.feed(Input::Below(Either::Left(event)))
    }

    /// 无线网络报告一件事。
    fn networked(&mut self, notice: station::Notice) -> Vec<Did> {
        self.feed(Input::Below(Either::Right(Either::Left(notice))))
    }

    fn told(&mut self, command: Command) -> Vec<Did> {
        self.feed(Input::Above(command))
    }

    /// 邀请的一方上报一次邀请的结果。
    fn invited(&mut self, event: invite::Event) -> Vec<Did> {
        let event = Either::Right(Either::Right(Either::Left(event)));
        self.feed(Input::Below(event))
    }

    /// 查找服务的一方报告一件事。
    fn looked(&mut self, notice: lookup::Notice) -> Vec<Did> {
        let notice = Either::Right(Either::Right(Either::Right(notice)));
        self.feed(Input::Below(notice))
    }

    /// 在所处的网络上查找到车机：它在 [`FOUND`] 上等待邀请。
    fn finds(&mut self) -> Vec<Did> {
        self.looked(lookup::Notice::Found(published(FOUND.port())))
    }

    /// 查找到的车机撤回它的服务。
    fn loses(&mut self) -> Vec<Did> {
        let name = "EasyConn".to_string();
        self.looked(lookup::Notice::Lost { name })
    }

    /// 邀请连续无法连接，比使地址作废的次数少一次：其间没有任何动作。
    fn almost_stale(&mut self) {
        for _ in 1..STALE_AFTER {
            assert_eq!(self.invited(UNREACHABLE), []);
        }
    }

    /// 车机给出热点 `CarAP`，密码为 `password`。
    fn offered(&mut self, password: &str) -> Vec<Did> {
        self.negotiated(negotiator::Event::Join {
            ssid: "CarAP".to_string(),
            password: Password(password.to_string()),
        })
    }

    /// 已加入车机的热点、正在邀请网关上的车机的一台。
    fn joined() -> Driven {
        Driven::joined_with(None)
    }

    /// 同 [`Driven::joined`]；`hotspot` 是转接盒自身的热点。
    fn joined_with(hotspot: Option<AccessPoint>) -> Driven {
        let mut driven = Driven::new(hotspot);
        driven.offered("car-secret-1");
        let gateway = Some(GATEWAY);
        let joined = driven.networked(station::Notice::Joined { gateway });
        assert_eq!(joined, inviting(GATEWAY));
        driven
    }
}

/// 加入热点 `CarAP` 的要求。
fn join(password: Option<&str>) -> Did {
    Did::Network(station::Request::Join {
        ssid: "CarAP".to_string(),
        password: password.map(str::to_string),
    })
}

#[test]
fn the_hotspot_the_car_gives_is_joined_and_the_car_at_its_gateway_is_invited() {
    let mut driven = Driven::new(None);

    // 与车机建立连接本身不引起任何动作。
    assert_eq!(driven.negotiated(negotiator::Event::Reached), []);
    let asked = driven.offered("car-secret-1");
    assert_eq!(
        asked,
        [join(Some("car-secret-1")), Did::Report(Event::Joining)]
    );
    // 加入之后，车机没有推送地址：邀请该网络的网关。
    let gateway = Some(GATEWAY);
    let joined = driven.networked(station::Notice::Joined { gateway });
    assert_eq!(joined, inviting(GATEWAY));

    // 开放的热点密码为空：加入时不带密码。
    let mut driven = Driven::new(None);
    assert_eq!(
        driven.offered(""),
        [join(None), Did::Report(Event::Joining)]
    );
}

#[test]
fn an_address_the_car_pushes_is_preferred_to_the_gateway() {
    // 正在加入时推送：等待加入的结果，加入之后邀请推送的地址。
    let mut driven = Driven::new(None);
    driven.offered("car-secret-1");
    let pushed = negotiator::Event::Addresses(vec![PUSHED, GATEWAY]);
    assert_eq!(driven.negotiated(pushed.clone()), []);
    let gateway = Some(GATEWAY);
    let joined = driven.networked(station::Notice::Joined { gateway });
    assert_eq!(joined, inviting(PUSHED));
    // 同一个地址再次推送：不重复要求。
    assert_eq!(driven.negotiated(pushed.clone()), []);

    // 已在邀请网关时推送：改为邀请推送的地址。
    let mut driven = Driven::joined();
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn an_address_pushed_without_any_hotspot_joined_is_invited_all_the_same() {
    let mut driven = Driven::new(None);

    // 车机声明网络已经连通，随后推送它的地址：它认为双方已在同一网络。
    assert_eq!(driven.negotiated(negotiator::Event::AlreadyUp), []);
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
    // 协商随后结束：已知道车机的地址，不重新开始。
    let ended = negotiator::Event::Ended(Reason::Lost);
    assert_eq!(driven.negotiated(ended), []);
}

#[test]
fn a_negotiation_that_ends_without_an_address_is_begun_again() {
    let mut driven = Driven::new(None);
    let ended = negotiator::Event::Ended(Reason::TimedOut);
    assert_eq!(driven.negotiated(ended.clone()), AGAIN);

    driven.offered("car-secret-1");
    // 协商在加入期间结束：等待加入的结果，不重新开始。
    assert_eq!(driven.negotiated(ended.clone()), []);
    // 加入之后既没有网关、车机也没有推送地址：无从邀请。
    let joined = driven.networked(station::Notice::Joined { gateway: None });
    assert_eq!(joined, []);
    assert_eq!(driven.negotiated(ended), AGAIN);
    // 再次协商时车机推送了地址：邀请它。
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn a_hotspot_that_cannot_be_joined_or_is_lost_leads_to_negotiating_again() {
    // 未能加入：此前没有邀请，无需撤回。
    let mut driven = Driven::new(None);
    driven.offered("car-secret-1");
    let failed = driven.networked(station::Notice::Failed);
    assert_eq!(failed, DOWN[1..]);

    // 已加入的热点不再可用：撤回邀请。车机推送过的地址随之作废。
    let mut driven = Driven::joined();
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
    assert_eq!(driven.networked(station::Notice::Lost), DOWN);
    driven.offered("car-secret-1");
    let gateway = Some(GATEWAY);
    let joined = driven.networked(station::Notice::Joined { gateway });
    assert_eq!(joined, inviting(GATEWAY));
}

#[test]
fn a_car_that_wants_a_hotspot_is_given_the_one_the_box_has() {
    let mut driven = Driven::new(Some(hotspot()));

    let wanted = driven.negotiated(negotiator::Event::WantsAccessPoint);
    let offered = Did::Negotiate(negotiator::Command::Offer(hotspot()));
    assert_eq!(wanted, [offered, Did::Report(Event::Hosting)]);
    // 车机加入之后推送它的地址：邀请它。
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
    // 无线网络的客户端一侧未被使用，它的报告与此无关。
    assert_eq!(driven.networked(station::Notice::Lost), []);

    // 车机始终没有推送地址，协商结束：重新开始。车机在此后的协商中推送地址时，同样邀请它。
    let mut driven = Driven::new(Some(hotspot()));
    driven.negotiated(negotiator::Event::WantsAccessPoint);
    let ended = negotiator::Event::Ended(Reason::TimedOut);
    assert_eq!(driven.negotiated(ended), AGAIN);
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn a_car_that_wants_a_hotspot_when_the_box_has_none_is_negotiated_with_again() {
    let mut driven = Driven::new(None);

    let wanted = driven.negotiated(negotiator::Event::WantsAccessPoint);

    assert_eq!(wanted, AGAIN);
}

#[test]
fn giving_the_car_a_hotspot_leaves_the_one_joined_before_and_withdraws_the_invitation() {
    let mut driven = Driven::joined_with(Some(hotspot()));
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed.clone()), inviting(PUSHED));

    let wanted = driven.negotiated(negotiator::Event::WantsAccessPoint);

    assert_eq!(
        wanted,
        [
            Did::Network(station::Request::Leave),
            Did::Invite(invite::Command::Withdraw),
            Did::Negotiate(negotiator::Command::Offer(hotspot())),
            Did::Report(Event::Hosting),
        ]
    );
    // 此前的网关与此前推送的地址均不相干：协商结束时仍不知道车机的地址，重新开始。
    let ended = negotiator::Event::Ended(Reason::Lost);
    assert_eq!(driven.negotiated(ended), AGAIN);
    // 车机推送它在新网络上的地址时邀请它。
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));

    // 正在加入时同样离开；此前没有邀请，无需撤回。
    let mut driven = Driven::new(Some(hotspot()));
    driven.offered("car-secret-1");
    let wanted = driven.negotiated(negotiator::Event::WantsAccessPoint);
    assert_eq!(wanted.len(), 3, "{wanted:?}");
    assert_eq!(wanted[0], Did::Network(station::Request::Leave));
    // 已放弃的热点的结果不再采用。
    let gateway = Some(GATEWAY);
    assert_eq!(driven.networked(station::Notice::Joined { gateway }), []);
    assert_eq!(driven.networked(station::Notice::Failed), []);
}

#[test]
fn a_car_no_longer_reached_at_its_address_is_negotiated_with_again() {
    // 已加入车机的热点：离开该热点，撤回邀请，重新开始协商。
    let mut driven = Driven::joined();
    driven.almost_stale();
    let stale = driven.invited(UNREACHABLE);
    assert_eq!(stale[0], Did::Network(station::Request::Leave));
    assert_eq!(stale[1..], DOWN);
    // 此后没有在邀请的地址：邀请的结果不再计数。
    for _ in 0..STALE_AFTER {
        assert_eq!(driven.invited(UNREACHABLE), []);
    }

    // 车机在转接盒自身的热点上：没有可离开的热点。此后车机再次推送地址时重新邀请。
    let mut driven = Driven::new(Some(hotspot()));
    driven.negotiated(negotiator::Event::WantsAccessPoint);
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed.clone()), inviting(PUSHED));
    driven.almost_stale();
    assert_eq!(driven.invited(UNREACHABLE), DOWN);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn only_invitations_in_a_row_that_cannot_reach_the_car_count_against_its_address() {
    // 车机应答了邀请、连接已建立而没有应答、车机拒绝：车机仍在该地址，重新计数。
    for reached in [
        invite::Event::Invited,
        invite::Event::Failed(Failure::Unanswered),
        invite::Event::Failed(Failure::Refused),
    ] {
        let mut driven = Driven::joined();
        driven.almost_stale();
        assert_eq!(driven.invited(reached), [], "{reached:?}");
        driven.almost_stale();
        assert_eq!(driven.invited(UNREACHABLE).len(), 5, "{reached:?}");
    }

    // 改为邀请另一个地址时重新计数。
    let mut driven = Driven::joined();
    driven.almost_stale();
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
    driven.almost_stale();
    assert_eq!(driven.invited(UNREACHABLE).len(), 5);
}

#[test]
fn once_the_car_has_joined_the_negotiation_is_ended_and_not_begun_again() {
    let mut driven = Driven::joined();

    let joined = driven.told(Command::Joined);
    assert_eq!(
        joined,
        [
            Did::Invite(invite::Command::Joined),
            Did::Negotiate(negotiator::Command::End),
        ]
    );
    // 车机在场期间协商结束：不重新开始。
    let ended = negotiator::Event::Ended(Reason::Lost);
    assert_eq!(driven.negotiated(ended), []);
}

#[test]
fn after_the_car_has_left_it_is_invited_again_or_negotiated_with_again() {
    // 仍知道车机的地址：由邀请的一方重新邀请。
    let mut driven = Driven::joined();
    driven.told(Command::Joined);
    let left = Did::Invite(invite::Command::Left);
    assert_eq!(driven.told(Command::Left), [left]);

    // 车机在场期间热点不再可用：当即撤回邀请并重新开始协商。该次协商在车机仍被视为在场期间落空时
    // 不再开始；车机离开时仍不知道它的地址，重新开始。
    let mut driven = Driven::joined();
    driven.told(Command::Joined);
    assert_eq!(driven.networked(station::Notice::Lost), DOWN);
    let ended = negotiator::Event::Ended(Reason::TimedOut);
    assert_eq!(driven.negotiated(ended), []);
    let again = driven.told(Command::Left);
    assert_eq!(again[0], Did::Invite(invite::Command::Left));
    assert_eq!(again[1..], AGAIN);
}

#[test]
fn what_does_not_change_the_network_or_the_address_leads_to_nothing() {
    let mut driven = Driven::new(None);

    // 没有正在加入或已加入的热点时，无线网络的报告与此无关。
    let gateway = Some(GATEWAY);
    assert_eq!(driven.networked(station::Notice::Joined { gateway }), []);
    assert_eq!(driven.networked(station::Notice::Failed), []);
    assert_eq!(driven.networked(station::Notice::Lost), []);
    // 没有在邀请的地址时，邀请的结果与此无关；时间的流逝不引起任何动作。
    for event in [invite::Event::Invited, UNREACHABLE] {
        assert_eq!(driven.invited(event), []);
    }
    assert_eq!(driven.feed(Input::Tick), []);

    // 已加入的热点未能加入的报告、正在加入时不再可用的报告，同样无关。
    let mut driven = Driven::joined();
    assert_eq!(driven.networked(station::Notice::Failed), []);
    let mut driven = Driven::new(None);
    driven.offered("car-secret-1");
    assert_eq!(driven.networked(station::Notice::Lost), []);
}

#[test]
fn a_car_that_does_not_say_where_it_is_in_time_is_negotiated_with_again() {
    // 车机得到转接盒的热点之后迟迟没有推送地址。此前没有邀请，无需撤回；没有可离开的热点。
    let mut driven = Driven::new(Some(hotspot()));
    driven.settled(negotiator::Event::WantsAccessPoint);
    assert_eq!(driven.waits_until(), Some(LIMIT));
    // 时限之前不引起任何动作。
    let before = Instant::from_origin(LIMIT.since_origin() - Duration::from_millis(1));
    assert_eq!(driven.tick(before), []);
    assert_eq!(driven.tick(LIMIT), DOWN[1..]);
    // 重新开始的协商得到结果之前不再等待。
    assert_eq!(driven.waits_until(), None);
    assert_eq!(driven.tick(LIMIT + ADDRESS_WITHIN), []);

    // 车机声明网络已经连通，而没有推送地址。
    let mut driven = Driven::new(None);
    assert_eq!(driven.settled(negotiator::Event::AlreadyUp), []);
    assert_eq!(driven.waits_until(), Some(LIMIT));
    assert_eq!(driven.tick(LIMIT), DOWN[1..]);

    // 已加入的热点没有网关，车机也没有推送地址：离开该热点。正在加入期间不计时。
    let mut driven = Driven::new(None);
    driven.offered("car-secret-1");
    assert_eq!(driven.waits_until(), None);
    let joined = Input::Below(Either::Right(Either::Left(station::Notice::Joined {
        gateway: None,
    })));
    assert_eq!(driven.feed_at(RESULT, joined), []);
    assert_eq!(driven.waits_until(), Some(LIMIT));
    let late = driven.tick(LIMIT);
    assert_eq!(late[0], Did::Network(station::Request::Leave));
    assert_eq!(late[1..], DOWN[1..]);
}

#[test]
fn the_wait_for_the_address_is_over_once_it_is_known_or_the_car_has_joined() {
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);

    // 车机推送了地址。
    let mut driven = Driven::new(Some(hotspot()));
    driven.settled(negotiator::Event::WantsAccessPoint);
    assert_eq!(driven.negotiated(pushed.clone()), inviting(PUSHED));
    assert_eq!(driven.waits_until(), None);
    assert_eq!(driven.tick(LIMIT), []);

    // 车机未经邀请自行接入。
    let mut driven = Driven::new(Some(hotspot()));
    driven.settled(negotiator::Event::WantsAccessPoint);
    driven.told(Command::Joined);
    assert_eq!(driven.waits_until(), None);
    assert_eq!(driven.tick(LIMIT), []);

    // 协商因其他原因重新开始。
    let mut driven = Driven::new(Some(hotspot()));
    driven.settled(negotiator::Event::WantsAccessPoint);
    let ended = negotiator::Event::Ended(Reason::Lost);
    assert_eq!(driven.negotiated(ended), AGAIN);
    assert_eq!(driven.waits_until(), None);

    // 已知道车机的地址时不等待：已加入的热点有网关，或车机在声明网络已经连通之前推送了地址。
    let mut driven = Driven::joined();
    assert_eq!(driven.settled(negotiator::Event::AlreadyUp), []);
    assert_eq!(driven.waits_until(), None);
    let mut driven = Driven::new(None);
    driven.negotiated(pushed.clone());
    assert_eq!(driven.settled(negotiator::Event::AlreadyUp), []);
    assert_eq!(driven.waits_until(), None);

    // 正在加入热点期间等待的是加入的结果：车机在此期间推送地址，不开始计时。
    let mut driven = Driven::new(None);
    driven.offered("car-secret-1");
    assert_eq!(driven.settled(pushed), []);
    assert_eq!(driven.waits_until(), None);
}

#[test]
fn while_the_car_is_present_its_address_is_not_waited_for() {
    // 车机在场期间热点不再可用，重新开始的协商得到结果而车机没有推送地址：请求车机准备网络
    // 会改变车机自身的网络，车机仍在场时不因此再次协商。
    let mut driven = Driven::joined();
    driven.told(Command::Joined);
    assert_eq!(driven.networked(station::Notice::Lost), DOWN);
    assert_eq!(driven.settled(negotiator::Event::AlreadyUp), []);
    assert_eq!(driven.waits_until(), None);
    assert_eq!(driven.tick(LIMIT), []);

    // 车机离开时仍不知道它的地址：重新开始协商。
    let again = driven.told(Command::Left);
    assert_eq!(again[1..], AGAIN);
}

#[test]
fn a_car_found_on_the_network_is_invited_where_it_says_and_the_negotiation_is_ended() {
    let mut driven = Driven::new(None);

    // 车机已在所处的网络上：协商不再需要；邀请它公布的端口。
    let found = driven.finds();
    let [invite, report] = inviting_at(FOUND);
    assert_eq!(found, [END, invite, report]);
    assert_eq!(driven.waits_until(), None);
    // 同样的内容再次报告：不重复要求。它公布的端口有变化时改为邀请新的端口。
    assert_eq!(driven.finds(), []);
    let moved = SocketAddr::new(FOUND.ip(), 20_931);
    let again = driven.looked(lookup::Notice::Found(published(moved.port())));
    assert_eq!(again, inviting_at(moved));

    // 查找到的地址优先于已加入的热点的网关。
    let mut driven = Driven::joined();
    let [invite, report] = inviting_at(FOUND);
    assert_eq!(driven.finds(), [END, invite, report]);
}

#[test]
fn a_car_found_while_its_address_is_awaited_ends_the_wait() {
    let mut driven = Driven::new(Some(hotspot()));
    driven.settled(negotiator::Event::WantsAccessPoint);
    assert_eq!(driven.waits_until(), Some(LIMIT));

    assert_eq!(driven.finds().len(), 3);

    assert_eq!(driven.waits_until(), None);
    assert_eq!(driven.tick(LIMIT), []);
}

#[test]
fn what_a_negotiation_yields_after_it_was_ended_is_not_taken() {
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    let results = |driven: &mut Driven| {
        let mut did = driven.negotiated(negotiator::Event::WantsAccessPoint);
        did.extend(driven.offered("car-secret-1"));
        did.extend(driven.negotiated(negotiator::Event::Addresses(vec![PUSHED])));
        did.extend(driven.negotiated(negotiator::Event::AlreadyUp));
        did.extend(driven.negotiated(negotiator::Event::Reached));
        did
    };

    // 查找到车机之后协商已结束。
    let mut driven = Driven::new(Some(hotspot()));
    driven.finds();
    assert_eq!(results(&mut driven), []);
    assert_eq!(driven.waits_until(), None);
    // 车机接入时不再要求结束。
    let joined = Did::Invite(invite::Command::Joined);
    assert_eq!(driven.told(Command::Joined), [joined]);

    // 车机接入之后协商已结束。
    let mut driven = Driven::joined_with(Some(hotspot()));
    driven.told(Command::Joined);
    assert_eq!(results(&mut driven), []);

    // 协商自行结束，而车机的地址已知：不重新开始，此后到达的结果同样不予采用。
    let mut driven = Driven::joined_with(Some(hotspot()));
    let ended = negotiator::Event::Ended(Reason::Lost);
    assert_eq!(driven.negotiated(ended), []);
    assert_eq!(results(&mut driven), []);
    // 重新开始协商之后，结果重新采用。
    assert_eq!(driven.networked(station::Notice::Lost), DOWN);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn a_found_car_that_withdraws_its_service_is_no_longer_invited() {
    let withdraw = Did::Invite(invite::Command::Withdraw);

    // 没有其他来源的地址：撤回邀请，重新开始协商。
    let mut driven = Driven::new(None);
    driven.finds();
    let other = "Another".to_string();
    assert_eq!(driven.looked(lookup::Notice::Lost { name: other }), []);
    let lost = driven.loses();
    assert_eq!(lost[0], withdraw);
    assert_eq!(lost[1..], AGAIN);
    // 已不知道任何实例：再次报告撤回时没有动作。
    assert_eq!(driven.loses(), []);
    // 车机再次公布时重新邀请，协商随之结束。
    assert_eq!(driven.finds().len(), 3);

    // 已加入的热点有网关：改为邀请网关上的车机，不重新开始协商。
    let mut driven = Driven::joined();
    driven.finds();
    assert_eq!(driven.loses(), inviting(GATEWAY));

    // 车机在场：撤回邀请，不重新开始协商；车机离开时仍不知道它的地址，重新开始。
    let mut driven = Driven::new(None);
    driven.finds();
    driven.told(Command::Joined);
    assert_eq!(driven.loses(), [withdraw]);
    let left = driven.told(Command::Left);
    assert_eq!(left[0], Did::Invite(invite::Command::Left));
    assert_eq!(left[1..], AGAIN);
}

/// 另一台车机等待邀请的地址与端口：`number` 区分各台。
fn elsewhere(number: u8) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(192, 168, 50, 100 + number)),
        20_930,
    )
}

/// 名为 `name` 的实例，在 `at` 上等待邀请。
fn instance(name: &str, at: SocketAddr) -> lookup::Notice {
    let IpAddr::V4(address) = at.ip() else {
        panic!("是 IPv4 地址");
    };
    lookup::Notice::Found(Instance {
        name: name.to_string(),
        host: format!("{name}.local"),
        address,
        port: at.port(),
        txt: Vec::new(),
    })
}

fn lost(name: &str) -> lookup::Notice {
    let name = name.to_string();
    lookup::Notice::Lost { name }
}

#[test]
fn among_several_cars_on_the_network_the_earliest_found_is_kept_until_it_withdraws() {
    let mut driven = Driven::new(None);
    assert_eq!(driven.finds().len(), 3);

    // 其间出现的另一台只是记下：邀请的对象不变。它的内容有变化、它撤回服务时同样没有动作。
    assert_eq!(driven.looked(instance("Other", elsewhere(1))), []);
    assert_eq!(driven.looked(instance("Other", elsewhere(2))), []);
    assert_eq!(driven.looked(lost("Other")), []);

    // 采用的车机接入之后离开：仍知道它的地址，由邀请的一方重新邀请，不重新开始协商。
    driven.told(Command::Joined);
    let left = Did::Invite(invite::Command::Left);
    assert_eq!(driven.told(Command::Left), [left]);

    // 采用的车机撤回服务时，改用余下的实例中最早的一个。
    driven.looked(instance("Second", elsewhere(3)));
    driven.looked(instance("Third", elsewhere(4)));
    assert_eq!(driven.loses(), inviting_at(elsewhere(3)));
    assert_eq!(driven.looked(lost("Second")), inviting_at(elsewhere(4)));
    // 采用的车机的地址有变化时，改为邀请新的地址。
    let moved = driven.looked(instance("Third", elsewhere(5)));
    assert_eq!(moved, inviting_at(elsewhere(5)));
    // 最后一台撤回：撤回邀请，重新开始协商；没有实例未被记下，不重新查找。
    let none = driven.looked(lost("Third"));
    assert_eq!(none[0], Did::Invite(invite::Command::Withdraw));
    assert_eq!(none[1..], AGAIN);
}

#[test]
fn only_so_many_cars_are_kept_and_the_rest_are_sought_again_once_none_is_left() {
    let mut driven = Driven::new(None);
    let name = |number: usize| format!("Car {number}");
    let most = u8::try_from(MOST_FOUND).expect("上限不大");
    for number in 0..=most {
        driven.looked(instance(&name(usize::from(number)), elsewhere(number)));
    }

    // 记下的各台依次撤回：每一次改用余下的最早一台。超出上限的一台没有被记下。
    for number in 1..most {
        let next = driven.looked(lost(&name(usize::from(number) - 1)));
        assert_eq!(next, inviting_at(elsewhere(number)), "第 {number} 台");
    }
    // 未被记下的一台撤回服务时没有动作。
    assert_eq!(driven.looked(lost(&name(MOST_FOUND))), []);
    // 记下的最后一台撤回：有实例未被记下，重新查找，仍在网络上的实例重新得知。
    let none = driven.looked(lost(&name(MOST_FOUND - 1)));
    assert_eq!(none[0], Did::Seek);
    assert_eq!(none[1], Did::Invite(invite::Command::Withdraw));
    assert_eq!(none[2..], AGAIN);
    // 重新查找之后再次撤回至没有实例时，不再重新查找。
    driven.looked(instance("Late", elsewhere(9)));
    let none = driven.looked(lost("Late"));
    assert_eq!(none[0], Did::Invite(invite::Command::Withdraw));
    assert_eq!(none[1..], AGAIN);
}

/// 撤回邀请、重新查找、上报网络不再可用，然后重新开始协商。
const SOUGHT_AGAIN: [Did; 5] = [
    Did::Invite(invite::Command::Withdraw),
    Did::Seek,
    Did::Report(Event::Down),
    Did::Negotiate(negotiator::Command::End),
    Did::Negotiate(negotiator::Command::Begin),
];

#[test]
fn a_found_car_no_longer_reached_or_no_longer_on_the_network_is_sought_again() {
    // 邀请连续无法连接：该地址作废，重新查找，重新开始协商。
    let mut driven = Driven::new(None);
    driven.finds();
    driven.almost_stale();
    assert_eq!(driven.invited(UNREACHABLE), SOUGHT_AGAIN);
    // 车机仍在网络上时重新得知，再次邀请。
    let [invite, report] = inviting_at(FOUND);
    assert_eq!(driven.finds(), [END, invite, report]);

    // 已加入车机的热点时同时离开该热点。
    let mut driven = Driven::joined();
    driven.finds();
    driven.almost_stale();
    let stale = driven.invited(UNREACHABLE);
    assert_eq!(stale[0], Did::Network(station::Request::Leave));
    assert_eq!(stale[1..], SOUGHT_AGAIN);

    // 已加入的热点不再可用：查找到的车机在该网络上，同样作废。
    let mut driven = Driven::joined();
    driven.finds();
    assert_eq!(driven.networked(station::Notice::Lost), SOUGHT_AGAIN);
    // 车机推送的地址同样采用惯用的端口。
    let pushed = negotiator::Event::Addresses(vec![PUSHED]);
    assert_eq!(driven.negotiated(pushed), inviting(PUSHED));
}

#[test]
fn whatever_happens_in_whatever_order_it_never_idles_and_its_requests_are_coherent() {
    use box_sim::{sweep, Rng};

    sweep(0..400, |seed| {
        let mut rng = Rng::new(seed);
        let own = (seed % 2 == 0).then(hotspot);
        let mut driven = Driven::new(own.clone());
        // 由它提出的要求得出的状况：是否有邀请在外，是否加入或正在加入热点。
        let (mut inviting, mut networked) = (None, false);
        let mut now = 0;
        for step in 0..300 {
            now += rng.below(20_000);
            let at = Instant::from_origin(Duration::from_millis(now));
            let below = |event| Input::Below(Either::Left(event));
            let station = |notice| Input::Below(Either::Right(Either::Left(notice)));
            let invitation =
                |event| Input::Below(Either::Right(Either::Right(Either::Left(event))));
            let lookup = |notice| Input::Below(Either::Right(Either::Right(Either::Right(notice))));
            let gateway = [None, Some(GATEWAY)][rng.below(2) as usize];
            let reasons = [Reason::Lost, Reason::TimedOut, Reason::Refused];
            let input = match rng.below(19) {
                0 => Input::Above(Command::Joined),
                1 => Input::Above(Command::Left),
                2 => below(negotiator::Event::Reached),
                3 => below(negotiator::Event::Join {
                    ssid: "CarAP".to_string(),
                    password: Password(String::new()),
                }),
                4 => below(negotiator::Event::AlreadyUp),
                5 => below(negotiator::Event::WantsAccessPoint),
                6 => below(negotiator::Event::Addresses(vec![PUSHED])),
                7 => below(negotiator::Event::Addresses(Vec::new())),
                8 => below(negotiator::Event::Ended(reasons[rng.below(3) as usize])),
                9 => station(station::Notice::Joined { gateway }),
                10 => station(station::Notice::Failed),
                11 => station(station::Notice::Lost),
                12 => invitation(invite::Event::Invited),
                13 | 14 => invitation(UNREACHABLE),
                15 => invitation(invite::Event::Failed(Failure::Refused)),
                16 => lookup(lookup::Notice::Found(published(
                    20_930 + rng.below(2) as u16,
                ))),
                17 => lookup(lookup::Notice::Lost {
                    name: ["EasyConn", "Another"][rng.below(2) as usize].to_string(),
                }),
                _ => Input::Tick,
            };

            // `Strict` 在每一步之后核对状态机内部的条件，其中有「总有一件事在进行」。
            for did in driven.feed_at(at, input) {
                let context = format!("种子 {seed} 第 {step} 步：{did:?}");
                match did {
                    Did::Invite(invite::Command::Invite { car }) => {
                        assert_ne!(inviting.replace(car), Some(car), "{context}");
                    }
                    Did::Invite(invite::Command::Withdraw) => {
                        assert!(inviting.take().is_some(), "{context}");
                    }
                    Did::Network(station::Request::Join { .. }) => networked = true,
                    Did::Network(station::Request::Leave) => {
                        assert!(std::mem::take(&mut networked), "{context}");
                    }
                    Did::Negotiate(negotiator::Command::Offer(offered)) => {
                        assert_eq!(Some(offered), own, "{context}");
                    }
                    Did::Report(Event::Inviting(car)) => {
                        assert_eq!(inviting, Some(car), "{context}")
                    }
                    _ => {}
                }
            }
        }
    });
}
