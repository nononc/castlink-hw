//! 向车机靠拢：使转接盒与车机处于同一网络，得知车机的地址，然后邀请车机反向连接。
//!
//! 下方自左至右是四道边界：向车机请求热点的状态机（[`negotiator`]）的命令与事件，无线网络的客户端一侧
//! （[`Station`]），邀请车机的状态机（[`invite`]）的命令与事件，查找服务的边界（[`Lookup`]）。
//! 上方是命令与事件：车机已接入、已离开，由上层用 [`Command::Joined`]、[`Command::Left`] 告知，与 [`invite`] 相同。
//!
//! 车机的地址有三个来源，依次采用：
//!
//! 1. 在所处的网络上查找到的车机（[`discovery`]）：车机的无线服务就绪之后公布一项服务，其中有它等待邀请的端口。
//!    连接过转接盒的热点的车机，此后自行连接该热点，不再经蓝牙告知地址，只能由此得知。
//!    网络上有几个实例时，采用其中最早查找到的一个，直到它撤回服务：其间出现的其他实例只是记下，
//!    不更换邀请的对象；它撤回之后改用余下的实例中最早的一个。至多记下 [`MOST_FOUND`] 个。
//! 2. 车机经蓝牙推送的地址。
//! 3. 已加入的车机热点的网关。
//!
//! 后两种来源的车机在惯用的端口（[`invite::PORT`]）上等待邀请。
//!
//! - 构造之后即开始经蓝牙协商，并开始查找车机公布的服务。
//! - 查找到车机时，协商不再需要，随即结束：车机已在所处的网络上，再次请求它准备网络会使它重新连接。
//!   协商结束之后到达的协商结果不予采用。
//! - 车机给出热点时加入该热点。加入之后，车机的地址取它经蓝牙推送的地址，没有推送时取该网络的网关。
//! - 车机要连接手机的热点时，把转接盒自身的热点（[`Settings::hotspot`]）交给它，并离开此前加入的热点；
//!   车机加入之后推送它的地址，或公布它的服务。没有可提供的热点时重新开始协商。
//! - 得知车机的地址之后，要求邀请该地址上的车机；地址有变化时改为邀请新的地址。正在加入热点期间，
//!   后两种来源的地址等待加入的结果。
//! - 采用的车机撤回它的服务时，该地址作废：仍有其他实例或其他来源的地址时改为邀请它，否则撤回邀请，
//!   车机不在场时重新开始协商。
//! - 以下情形重新开始协商：协商结束时仍不知道车机的地址；热点未能加入；已加入的热点不再可用；
//!   邀请连续 [`STALE_AFTER`] 次无法连接车机等待邀请的端口（车机已不在该地址）；协商得到结果之后
//!   [`ADDRESS_WITHIN`] 之内仍不知道车机的地址，车机也没有接入（车机没有推送地址，没有公布服务，
//!   已加入的网络也没有网关）。后四种情形并撤回邀请，此前得知的地址作废，已加入的热点随之离开；
//!   此前查找到的车机重新查找，它仍在网络上时重新得知。
//! - 车机接入之后结束协商：蓝牙上的连接不再需要。车机在场期间，协商结束不引出重新协商：请求车机准备网络
//!   会改变车机自身的网络；已加入的热点不再可用时除外，网络既已不在，车机的连接随后也将断开。
//!   车机离开之后，仍知道它的地址时由邀请的一方重新邀请，否则重新开始协商。
//!
//! 请求热点的状态机在得到结果之后保留与车机的连接，其间不接受开始的要求；重新开始协商因此总是先要求结束、
//! 再要求开始，它在连接断开并间隔一段时间之后重新连接。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::time::Duration;

use box_types::lookup::{self, Lookup};
use box_types::station::{self, Station};
use box_types::{Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

use crate::ble::message::AccessPoint;
use crate::ble::negotiator;
use crate::{discovery, invite};

/// 邀请连续该次数无法连接车机等待邀请的端口时，不再采用车机的地址。
pub const STALE_AFTER: u8 = 10;
/// 协商得到结果之后，等待得知车机的地址的最长时间：车机连接转接盒的热点并推送地址需要一段时间。
pub const ADDRESS_WITHIN: Duration = Duration::from_secs(60);
/// 在所处的网络上查找到的车机至多记下的个数。
pub const MOST_FOUND: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 转接盒自身的热点：车机要连接手机的热点时交给它。没有时为 `None`。
    pub hotspot: Option<AccessPoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 车机已接入。
    Joined,
    /// 车机建立的连接已断开。
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 车机给出了热点，正在加入。
    Joining,
    /// 已把转接盒自身的热点交给车机。
    Hosting,
    /// 已得知车机等待邀请的地址与端口，要求邀请它。
    Inviting(SocketAddr),
    /// 热点未能加入、已加入的热点不再可用、车机已不在此前得知的地址，或车机迟迟没有告知它的地址。
    Down,
}

/// 转接盒在车机的热点上的状况。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Network {
    /// 未加入车机的热点。
    Apart,
    /// 正在加入车机的热点。
    Joining,
    /// 已加入车机的热点；其中是该网络的网关。
    Joined(Option<Ipv4Addr>),
}

/// 下方的四道边界。
type Below = Both<
    Control<negotiator::Command, negotiator::Event>,
    Both<Station, Both<Control<invite::Command, invite::Event>, Lookup>>,
>;

/// 向车机靠拢的状态机。
pub struct Approach {
    settings: Settings,
    outputs: VecDeque<OutputOf<Approach>>,
    network: Network,
    /// 在所处的网络上查找到的各台车机，按查找到的先后：实例的名称，以及它等待邀请的地址与端口。
    /// 采用其中的第一个。
    found: Vec<(String, SocketAddr)>,
    /// 查找到的车机多于记下的上限，有实例未被记下。
    crowded: bool,
    /// 车机经蓝牙推送的地址。
    pushed: Option<Ipv4Addr>,
    /// 已要求邀请的地址与端口。
    inviting: Option<SocketAddr>,
    /// 对该地址的邀请已连续多少次无法连接。
    unreachable: u8,
    /// 车机已接入。
    present: bool,
    /// 协商已得到结果，而仍不知道车机的地址：到该时刻重新开始协商。
    address_by: Option<Instant>,
    /// 协商正在进行：已要求开始，此后既未要求结束，它也未自行结束。
    negotiating: bool,
}

impl Approach {
    pub fn new(settings: Settings) -> Self {
        let mut approach = Approach {
            settings,
            outputs: VecDeque::new(),
            network: Network::Apart,
            found: Vec::new(),
            crowded: false,
            pushed: None,
            inviting: None,
            unreachable: 0,
            present: false,
            address_by: None,
            negotiating: true,
        };
        approach.negotiate(negotiator::Command::Begin);
        approach.seek();
        approach
    }

    fn negotiate(&mut self, command: negotiator::Command) {
        self.outputs.push_back(Output::Below(Either::Left(command)));
    }

    fn network(&mut self, request: station::Request) {
        let request = Either::Right(Either::Left(request));
        self.outputs.push_back(Output::Below(request));
    }

    fn invite(&mut self, command: invite::Command) {
        let command = Either::Right(Either::Right(Either::Left(command)));
        self.outputs.push_back(Output::Below(command));
    }

    /// 查找车机公布的服务。此前查找到的车机仍在网络上时重新得知。
    fn seek(&mut self) {
        self.crowded = false;
        let kind = String::from(discovery::SERVICE);
        let request = Either::Right(Either::Right(Either::Right(lookup::Request::Seek { kind })));
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    /// 重新开始协商：先要求结束，再要求开始。
    fn renegotiate(&mut self) {
        self.address_by = None;
        self.negotiating = true;
        self.negotiate(negotiator::Command::End);
        self.negotiate(negotiator::Command::Begin);
    }

    /// 协商不再需要：正在进行时要求结束。
    fn conclude(&mut self) {
        if self.negotiating {
            self.negotiating = false;
            self.negotiate(negotiator::Command::End);
        }
    }

    /// 车机等待邀请的地址与端口：查找到的；否则是它推送的地址，没有推送时是已加入的网络的网关。
    /// 正在加入热点期间，后两种没有。
    fn car(&self) -> Option<SocketAddr> {
        if let Some((_, found)) = self.found.first() {
            return Some(*found);
        }
        let gateway = match self.network {
            Network::Joining => return None,
            Network::Joined(gateway) => gateway,
            Network::Apart => None,
        };
        let address = self.pushed.or(gateway)?;
        Some(SocketAddr::new(IpAddr::V4(address), invite::PORT))
    }

    /// 协商得到结果、或车机的地址有新的来源之后：得知车机的地址、且与已要求邀请的地址不同时，要求邀请它。
    /// 仍不知道地址、车机也未接入时，自 `now` 起至多等待 [`ADDRESS_WITHIN`]；正在加入热点时等待其结果。
    fn aim(&mut self, now: Instant) {
        let Some(car) = self.car() else {
            if !self.present && self.network != Network::Joining {
                self.address_by = Some(now + ADDRESS_WITHIN);
            }
            return;
        };
        self.address_by = None;
        if self.inviting == Some(car) {
            return;
        }
        self.inviting = Some(car);
        self.unreachable = 0;
        self.invite(invite::Command::Invite { car });
        self.report(Event::Inviting(car));
    }

    /// 仍不知道车机的地址、车机也未接入时，重新开始协商。正在加入热点时等待其结果。
    fn retry(&mut self) {
        if !self.present && self.network != Network::Joining && self.car().is_none() {
            self.renegotiate();
        }
    }

    /// 不再邀请此前得知的地址：各个来源的地址一并作废。此前查找到的车机重新查找。
    fn forget(&mut self) {
        self.pushed = None;
        if self.inviting.take().is_some() {
            self.invite(invite::Command::Withdraw);
        }
        if !self.found.is_empty() {
            self.found.clear();
            self.seek();
        }
    }

    /// 离开已加入的或正在加入的热点。
    fn leave(&mut self) {
        if self.network != Network::Apart {
            self.network = Network::Apart;
            self.network(station::Request::Leave);
        }
    }

    /// 与车机共处的网络不再可用、车机已不在此前得知的地址，或车机迟迟没有告知它的地址：重新开始协商。
    fn down(&mut self) {
        self.network = Network::Apart;
        self.forget();
        self.report(Event::Down);
        self.renegotiate();
    }

    fn negotiated(&mut self, now: Instant, event: negotiator::Event) {
        if let negotiator::Event::Ended(_) = event {
            self.negotiating = false;
            return self.retry();
        }
        // 协商结束之后到达的结果不予采用。
        if !self.negotiating {
            return;
        }
        match event {
            negotiator::Event::Join { ssid, password } => {
                self.network = Network::Joining;
                // 开放热点的密码为空。
                let password = Some(password.0).filter(|password| !password.is_empty());
                self.network(station::Request::Join { ssid, password });
                self.report(Event::Joining);
            }
            negotiator::Event::WantsAccessPoint => match self.settings.hotspot.clone() {
                Some(hotspot) => {
                    // 此前得知的地址在此前的网络上。
                    self.leave();
                    self.forget();
                    self.negotiate(negotiator::Command::Offer(hotspot));
                    self.report(Event::Hosting);
                    self.aim(now);
                }
                None => self.renegotiate(),
            },
            negotiator::Event::Addresses(addresses) => {
                self.pushed = addresses.first().copied();
                self.aim(now);
            }
            negotiator::Event::AlreadyUp => self.aim(now),
            negotiator::Event::Reached | negotiator::Event::Ended(_) => {}
        }
    }

    fn networked(&mut self, now: Instant, notice: station::Notice) {
        match (notice, self.network) {
            (station::Notice::Joined { gateway }, Network::Joining) => {
                self.network = Network::Joined(gateway);
                self.aim(now);
            }
            (station::Notice::Failed, Network::Joining)
            | (station::Notice::Lost, Network::Joined(_)) => self.down(),
            // 已放弃的热点的结果。
            _ => {}
        }
    }

    /// 一次邀请的结果。邀请的一方自行重复邀请，直到车机接入；此处只留意车机是否仍在该地址。
    fn invited(&mut self, event: invite::Event) {
        let reached = event != invite::Event::Failed(invite::Failure::Unreachable);
        if reached || self.inviting.is_none() {
            self.unreachable = 0;
            return;
        }
        self.unreachable = self.unreachable.saturating_add(1);
        if self.unreachable >= STALE_AFTER {
            self.leave();
            self.down();
        }
    }

    /// 查找服务的一方报告的事。各个实例按查找到的先后记下，采用其中的第一个。
    fn looked(&mut self, now: Instant, notice: lookup::Notice) {
        match notice {
            lookup::Notice::Found(instance) => {
                let at = discovery::invited_at(&instance);
                let known = self
                    .found
                    .iter_mut()
                    .find(|(name, _)| *name == instance.name);
                if let Some((_, address)) = known {
                    *address = at;
                } else if self.found.len() < MOST_FOUND {
                    self.found.push((instance.name, at));
                } else {
                    self.crowded = true;
                }
                // 车机已在所处的网络上：协商不再需要。
                self.conclude();
                self.aim(now);
            }
            lookup::Notice::Lost { name } => {
                let Some(at) = self.found.iter().position(|(known, _)| *known == name) else {
                    return;
                };
                self.found.remove(at);
                // 记下的实例已全部撤回，而此前有实例未被记下：重新查找，仍在网络上的实例重新得知。
                if self.found.is_empty() && self.crowded {
                    self.seek();
                }
                // 撤回的不是采用的那一个时，车机的地址不变，以下没有动作。
                if self.car().is_some() {
                    return self.aim(now);
                }
                if self.inviting.take().is_some() {
                    self.invite(invite::Command::Withdraw);
                }
                self.retry();
            }
        }
    }
}

impl Machine for Approach {
    type Down = Below;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Joined) => {
                self.present = true;
                self.address_by = None;
                self.invite(invite::Command::Joined);
                self.conclude();
            }
            Input::Above(Command::Left) => {
                self.present = false;
                self.invite(invite::Command::Left);
                self.retry();
            }
            Input::Below(Either::Left(event)) => self.negotiated(now, event),
            Input::Below(Either::Right(Either::Left(notice))) => self.networked(now, notice),
            Input::Below(Either::Right(Either::Right(Either::Left(event)))) => self.invited(event),
            Input::Below(Either::Right(Either::Right(Either::Right(notice)))) => {
                self.looked(now, notice);
            }
            Input::Tick => {
                if self.address_by.is_some_and(|by| now >= by) {
                    self.leave();
                    self.down();
                }
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.address_by
    }

    fn check(&self) -> Result<(), String> {
        if self.negotiating && !self.found.is_empty() {
            return Err(String::from("车机已在所处的网络上找到，协商却仍在进行"));
        }
        if self.address_by.is_some() && (self.present || self.car().is_some()) {
            return Err(String::from(
                "车机已接入或它的地址已知，却仍在等待它告知地址",
            ));
        }
        // 车机不在场时总有一件事在进行，否则此后没有任何事能使它接入。
        let waiting = self.network == Network::Joining || self.address_by.is_some();
        if !(self.present || self.negotiating || self.inviting.is_some() || waiting) {
            return Err(String::from(
                "车机不在场，却既没有在协商、邀请，也没有在加入热点或等待车机告知地址",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1)), 10_930);

    fn approach() -> Approach {
        Approach::new(Settings { hotspot: None })
    }

    #[test]
    fn the_states_it_passes_through_satisfy_the_check() {
        let negotiating = approach();
        let mut inviting = approach();
        inviting.negotiating = false;
        inviting.found = Vec::from([(String::from("EasyConn"), CAR)]);
        inviting.inviting = Some(CAR);
        let mut present = approach();
        present.negotiating = false;
        present.present = true;
        let mut joining = approach();
        joining.negotiating = false;
        joining.network = Network::Joining;
        let mut waiting = approach();
        waiting.negotiating = false;
        waiting.address_by = Some(Instant::ORIGIN);

        for sound in [negotiating, inviting, present, joining, waiting] {
            assert_eq!(sound.check(), Ok(()));
        }
    }

    #[test]
    fn negotiating_although_the_car_was_found_does_not_pass() {
        let mut broken = approach();
        broken.found = Vec::from([(String::from("EasyConn"), CAR)]);

        assert_eq!(
            broken.check(),
            Err(String::from("车机已在所处的网络上找到，协商却仍在进行"))
        );
    }

    #[test]
    fn waiting_for_an_address_already_known_or_for_a_car_already_in_does_not_pass() {
        let mut known = approach();
        known.address_by = Some(Instant::ORIGIN);
        known.pushed = Some(Ipv4Addr::new(192, 168, 43, 1));
        let mut already_in = approach();
        already_in.address_by = Some(Instant::ORIGIN);
        already_in.present = true;

        for broken in [known, already_in] {
            assert_eq!(
                broken.check(),
                Err(String::from(
                    "车机已接入或它的地址已知，却仍在等待它告知地址"
                ))
            );
        }
    }

    #[test]
    fn having_nothing_in_hand_while_the_car_is_away_does_not_pass() {
        let mut idle = approach();
        idle.negotiating = false;

        let broken = idle.check();

        assert_eq!(
            broken,
            Err(String::from(
                "车机不在场，却既没有在协商、邀请，也没有在加入热点或等待车机告知地址"
            ))
        );
    }
}
