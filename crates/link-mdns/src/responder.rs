//! 应答的一方：在多播 DNS 上公布本机的一项服务，并应答对它的查询。
//!
//! 下方是数据报；上方是命令与事件：以本机在所处网络上的名称与地址公布一项服务（[`Command::Publish`]），
//! 或撤回（[`Command::Withdraw`]）。
//! 有公布的服务期间在端口 [`PORT`] 上收发，并加入多播组 [`GROUP`]；没有时不占用端口。
//!
//! 公布一项服务，即拥有以下各条记录（`<类型>` 形如 `_airplay._tcp`，各名称均在 `local` 之下）：
//!
//! | 名称 | 类型 | 内容 | 存活时间 |
//! | --- | --- | --- | --- |
//! | `_services._dns-sd._udp` | PTR | `<类型>` | [`LONG`] |
//! | `<类型>` | PTR | `<实例>.<类型>` | [`LONG`] |
//! | `<实例>.<类型>` | SRV | 主机名与端口 | [`SHORT`] |
//! | `<实例>.<类型>` | TXT | 各项附加说明，每项写作 `键=值` | [`LONG`] |
//! | `<主机>` | A | 本机的地址 | [`SHORT`] |
//!
//! 前两条可以由多台设备各自拥有内容不同的同名记录，称为共有的记录；后三条只属于本机，写出时带有
//! 「丢弃此前缓存的同名记录」的标志。
//!
//! - **公布**：以多播发出全部记录，共 [`ANNOUNCEMENTS`] 次，相邻两次间隔 [`ANNOUNCE_INTERVAL`]。
//! - **应答**：收到的问题与某条记录的名称、类型相符（或所问为任意类型）时应答该记录。问题附带的已知应答中
//!   已有该记录，且其存活时间不少于本机给出的一半时，不再应答。应答指向实例的 PTR 时附带该实例的 SRV、TXT
//!   与主机的 A；应答 SRV 时附带 A。
//!   - 问题来自 [`PORT`] 之外的端口时，提问的是普通的 DNS 解析程序：以单播应答到它的地址，沿用它的编号并
//!     重复它的问题，存活时间不超过 [`LEGACY_TTL`]，不带丢弃缓存的标志。
//!   - 问题要求以单播应答时，以单播应答到提问一方的地址。
//!   - 其余以多播应答。应答中有共有的记录时，推迟一段随机的时间（[`DELAY`] 之内）再发出，
//!     以免与其他设备的应答同时到达；其间到来的其他问题的应答并入同一份报文，发出的时刻不变。
//!     同一条记录不论作为应答还是附带的记录，在 [`SPACING`] 之内不因问题而重复以多播发出。
//! - **撤回**：以多播发出存活时间为零的全部记录，此后不再应答，并停止在端口上收发。
//!   公布另一项服务时先撤回此前的一项，其间端口保持不变。
//!
//! 以多播发出的报文均不超出 [`MOST_MESSAGE`]：全部记录无法写入这样一份报文的服务不予公布。
//!
//! 应答的报文一律忽略：本机发往多播组的报文也会回到本机。
//!
//! 本实现不在公布之前探测名称是否已被占用，也不处理与其他设备的名称冲突：它用于转接盒自身提供的网络，
//! 其中的名称由转接盒决定。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::ops::Range;
use core::time::Duration;

use box_types::datagram::{Datagrams, Notice, Request};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;

use crate::message::{kind, Data, Message, Record};
use crate::name::Name;

/// 多播 DNS 的端口。
pub const PORT: u16 = 5353;
/// 多播 DNS 的多播组。
pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// 与主机有关的记录（SRV、A）的存活时间，单位为秒。
pub const SHORT: u32 = 120;
/// 其余记录的存活时间，单位为秒。
pub const LONG: u32 = 4500;
/// 应答普通的 DNS 解析程序时存活时间的上限，单位为秒。
pub const LEGACY_TTL: u32 = 10;
/// 公布时发出全部记录的次数。
pub const ANNOUNCEMENTS: u8 = 2;
/// 相邻两次公布的间隔。
pub const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(1);
/// 应答中有共有的记录时推迟的时间的范围。
pub const DELAY: Range<Duration> = Duration::from_millis(20)..Duration::from_millis(120);
/// 同一条记录两次因问题而以多播发出的最短间隔。
pub const SPACING: Duration = Duration::from_secs(1);
/// 以多播发出的一份报文的字节数上限：以太网的最大传输单元 1500 减去 IP 与 UDP 的头部。
/// 超出时数据报须分片，其中任何一片丢失，整份报文即丢失。
pub const MOST_MESSAGE: usize = 1472;

/// 本机在所处网络上的名称与地址。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// 主机名，不含 `local`，例如 `castlink`。
    pub name: String,
    /// 本机在该网络上的地址。
    pub address: Ipv4Addr,
}

/// 一项服务。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// 实例的名称，例如屏幕的名称。可以含有空格与点。
    pub instance: String,
    /// 服务的类型，例如 `_airplay._tcp`。
    pub kind: String,
    /// 提供该服务的端口。
    pub port: u16,
    /// 各项附加说明：键与值。
    pub txt: Vec<(String, String)>,
}

/// 上层下达的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 以 `host` 的名称与地址公布一项服务，取代此前公布的一项。
    Publish { host: Host, service: Service },
    /// 撤回公布的服务。
    Withdraw,
}

/// 向上层报告的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 要求公布的服务无法公布：主机名、实例的名称或服务的类型无法写成域名，某项附加说明写作 `键=值`
    /// 之后超出 255 字节，或全部记录无法写入一份不超出 [`MOST_MESSAGE`] 的报文。
    Unusable,
}

/// 本机拥有的一条记录。
struct Owned {
    record: Record,
    /// 最近一次以多播发出的时刻。
    multicast: Option<Instant>,
}

/// 本机拥有的各条记录中的若干条：第几位为 1，即包含 [`Published::records`] 中的第几条。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Set(u8);

impl Set {
    /// 指向实例的 PTR。
    const INSTANCE: Set = Set(1 << 1);
    const SRV: Set = Set(1 << 2);
    const TXT: Set = Set(1 << 3);
    const ADDRESS: Set = Set(1 << 4);
    const ALL: Set = Set(0b1_1111);

    /// 只含第 `index` 条。
    fn only(index: usize) -> Set {
        Set(1 << index)
    }

    fn includes(self, other: Set) -> bool {
        self.0 & other.0 == other.0
    }

    fn with(self, other: Set) -> Set {
        Set(self.0 | other.0)
    }

    fn without(self, other: Set) -> Set {
        Set(self.0 & !other.0)
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// 已公布的服务。
struct Published {
    /// 依次为：指向服务类型的 PTR、指向实例的 PTR、SRV、TXT、A。
    records: [Owned; 5],
    /// 余下的公布次数，及下一次公布的时刻。
    announcing: Option<(u8, Instant)>,
    /// 待以多播发出的应答：发出的时刻，以及其中的各条记录。
    pending: Option<(Instant, Set)>,
}

impl Published {
    /// 由主机与服务得出各条记录，自 `now` 起公布。服务无法公布（见 [`Event::Unusable`]）时没有。
    fn new(host: &Host, service: &Service, now: Instant) -> Option<Published> {
        let local = Name::parse("local")?;
        let address = host.address;
        let host = local.under(host.name.as_bytes())?;
        let kind = Name::parse(&service.kind)?;
        let kind = Name::of(kind.labels().chain(local.labels()))?;
        let instance = kind.under(service.instance.as_bytes())?;
        let mut strings = Vec::new();
        for (key, value) in &service.txt {
            let string = format!("{key}={value}").into_bytes();
            (string.len() <= usize::from(u8::MAX)).then_some(())?;
            strings.push(string);
        }
        let record = |name: &Name, flush, ttl, data| Owned {
            record: Record {
                name: name.clone(),
                flush,
                ttl,
                data,
            },
            multicast: None,
        };
        let srv = Data::Srv {
            priority: 0,
            weight: 0,
            port: service.port,
            target: host.clone(),
        };
        let services = Name::parse("_services._dns-sd._udp.local")?;
        let published = Published {
            records: [
                record(&services, false, LONG, Data::Ptr(kind.clone())),
                record(&kind, false, LONG, Data::Ptr(instance.clone())),
                record(&instance, true, SHORT, srv),
                record(&instance, true, LONG, Data::Txt(strings)),
                record(&host, true, SHORT, Data::A(address)),
            ],
            announcing: Some((ANNOUNCEMENTS, now)),
            pending: None,
        };
        // 含有全部记录的报文最长：其余以多播发出的报文只含其中的一部分。
        let whole = published.message(Set::ALL, Set::default());
        (whole.encode().len() <= MOST_MESSAGE).then_some(published)
    }

    /// 各条记录及其所在的位置。
    fn each(&self) -> impl Iterator<Item = (Set, &Owned)> {
        let numbered = self.records.iter().enumerate();
        numbered.map(|(index, owned)| (Set::only(index), owned))
    }

    /// 各条记录中满足 `wanted` 的各条。
    fn those(&self, wanted: impl Fn(&Owned) -> bool) -> Set {
        let wanted = self.each().filter(|(_, owned)| wanted(owned));
        wanted.fold(Set::default(), |set, (one, _)| set.with(one))
    }

    /// 所选的各条记录。
    fn chosen(&self, chosen: Set) -> impl Iterator<Item = &Record> {
        let chosen = self.each().filter(move |(one, _)| chosen.includes(*one));
        chosen.map(|(_, owned)| &owned.record)
    }

    /// 应答 `answers` 中各条记录时附带的记录：指向实例的 PTR 附带 SRV、TXT 与 A，SRV 附带 A；
    /// 已在应答之中的不再附带。
    fn additional(answers: Set) -> Set {
        let mut additional = Set::default();
        if answers.includes(Set::INSTANCE) {
            additional = Set::SRV.with(Set::TXT).with(Set::ADDRESS);
        }
        if answers.includes(Set::SRV) {
            additional = additional.with(Set::ADDRESS);
        }
        additional.without(answers)
    }

    /// 一份应答：没有编号，没有问题，声明自身有权威。
    fn message(&self, answers: Set, additional: Set) -> Message {
        Message {
            response: true,
            authoritative: true,
            answers: self.chosen(answers).cloned().collect(),
            additionals: self.chosen(additional).cloned().collect(),
            ..Message::default()
        }
    }

    /// 以多播发出的一份应答。记下其中各条记录发出的时刻。
    fn multicast(&mut self, now: Instant, answers: Set, additional: Set) -> Message {
        let sent = answers.with(additional);
        for (index, owned) in self.records.iter_mut().enumerate() {
            if sent.includes(Set::only(index)) {
                owned.multicast = Some(now);
            }
        }
        self.message(answers, additional)
    }

    /// 撤回时发出的报文：存活时间为零的全部记录。
    fn goodbye(&self) -> Message {
        let mut message = self.message(Set::ALL, Set::default());
        for record in &mut message.answers {
            record.ttl = 0;
        }
        message
    }

    /// 来自 `query` 的各个问题所问的记录：应当以单播应答的各条，与应当以多播应答的各条。
    fn asked(&self, query: &Message, legacy: bool) -> (Set, Set) {
        // 提问一方已知的记录不再应答。普通的 DNS 解析程序不附带已知应答。
        let known = |record: &Record| {
            let same = |answer: &&Record| answer.name == record.name && answer.data == record.data;
            let answer = query.answers.iter().find(same);
            !legacy && answer.is_some_and(|answer| answer.ttl >= record.ttl / 2)
        };
        let (mut direct, mut shared) = (Set::default(), Set::default());
        for question in &query.questions {
            let asked = self.those(|owned| {
                let record = &owned.record;
                let named = record.name == question.name;
                let typed = [kind::ANY, record.data.kind()].contains(&question.kind);
                named && typed && !known(record)
            });
            if legacy || question.unicast {
                direct = direct.with(asked);
            } else {
                shared = shared.with(asked);
            }
        }
        (direct, shared)
    }

    /// 以单播应答 `answers` 中各条记录的报文。提问的是普通的 DNS 解析程序时，沿用它的编号并重复它的问题，
    /// 存活时间不超过 [`LEGACY_TTL`]，不带丢弃缓存的标志。
    fn direct(&self, answers: Set, legacy: bool, query: Message) -> Message {
        let mut message = self.message(answers, Published::additional(answers));
        if legacy {
            for record in message.answers.iter_mut().chain(&mut message.additionals) {
                record.ttl = record.ttl.min(LEGACY_TTL);
                record.flush = false;
            }
            message.id = query.id;
            message.questions = query.questions;
        }
        message
    }

    /// 把各条记录并入待以多播发出的应答。其中有共有的记录时，发出的时刻推迟 `delay`；
    /// 已有待发出的应答时，发出的时刻不变。
    fn postpone(&mut self, now: Instant, answers: Set, delay: Duration) {
        let common = self.those(|owned| !owned.record.flush);
        let due = if answers.without(common) == answers {
            now
        } else {
            now + delay
        };
        let (at, pending) = self.pending.unwrap_or((due, Set::default()));
        self.pending = Some((at, pending.with(answers)));
    }

    /// 已到时刻的公布或应答：应当以多播发出的报文。
    fn proceed(&mut self, now: Instant) -> Option<Message> {
        if let Some((left, _)) = self.announcing.filter(|(_, at)| *at <= now) {
            let left = left.saturating_sub(1);
            self.announcing = (left > 0).then_some((left, now + ANNOUNCE_INTERVAL));
            // 公布包含全部记录：此刻待发出的应答到时刻时，其中各条记录均在不久之前发出过，不再另发。
            return Some(self.multicast(now, Set::ALL, Set::default()));
        }
        let (_, answers) = self.pending.take_if(|(at, _)| *at <= now)?;
        // 不久之前以多播发出过的记录不再重复。
        let recent = self.those(|owned| owned.multicast.is_some_and(|at| now < at + SPACING));
        let answers = answers.without(recent);
        let additional = Published::additional(answers).without(recent);
        (!answers.is_empty()).then(|| self.multicast(now, answers, additional))
    }
}

/// 随机数序列（xorshift64）。状态不为零。
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// [`DELAY`] 之内的一段时间：范围的 65536 等分之一的若干倍。
    fn delay(&mut self) -> Duration {
        let [high, low, ..] = self.next().to_be_bytes();
        let parts = u32::from(u16::from_be_bytes([high, low]));
        DELAY.start + (DELAY.end - DELAY.start) * parts / 65536
    }
}

/// 多播组在多播 DNS 的端口上的地址。
const EVERYONE: SocketAddr = SocketAddr::new(IpAddr::V4(GROUP), PORT);

/// 把报文发往 `to` 的要求。
fn send(to: SocketAddr, message: &Message) -> OutputOf<Responder> {
    Output::Below(Request::Send {
        port: PORT,
        to,
        payload: Bytes::from(message.encode()),
    })
}

/// 应答一方的状态机。
pub struct Responder {
    outputs: VecDeque<OutputOf<Responder>>,
    published: Option<Published>,
    random: Random,
}

impl Responder {
    /// `seed` 是随机推迟所用的种子。
    pub fn new(seed: u64) -> Self {
        Responder {
            outputs: VecDeque::new(),
            published: None,
            random: Random(seed | 1),
        }
    }

    fn request(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    fn command(&mut self, now: Instant, command: Command) {
        // 有公布的服务期间，端口已在使用。
        let bound = self.published.is_some();
        if let Some(published) = self.published.take() {
            self.outputs.push_back(send(EVERYONE, &published.goodbye()));
        }
        if let Command::Publish { host, service } = command {
            self.published = Published::new(&host, &service, now);
            if self.published.is_none() {
                self.outputs.push_back(Output::Above(Event::Unusable));
            }
        }
        match (bound, self.published.is_some()) {
            (false, true) => {
                let group = IpAddr::V4(GROUP);
                self.request(Request::Bind { port: PORT });
                self.request(Request::Join { port: PORT, group });
            }
            (true, false) => self.request(Request::Unbind { port: PORT }),
            _ => {}
        }
        self.proceed(now);
    }

    /// 处理一份来自 `from` 的报文。
    fn received(&mut self, now: Instant, from: SocketAddr, payload: &[u8]) {
        let Some(query) = Message::parse(payload).filter(|message| !message.response) else {
            return;
        };
        let Some(published) = &mut self.published else {
            return;
        };
        let legacy = from.port() != PORT;
        let (direct, shared) = published.asked(&query, legacy);
        if !direct.is_empty() {
            let message = published.direct(direct, legacy, query);
            self.outputs.push_back(send(from, &message));
        }
        if !shared.is_empty() {
            published.postpone(now, shared, self.random.delay());
            self.proceed(now);
        }
    }

    /// 发出已到时刻的公布或应答。
    fn proceed(&mut self, now: Instant) {
        let published = self.published.as_mut();
        if let Some(message) = published.and_then(|published| published.proceed(now)) {
            self.outputs.push_back(send(EVERYONE, &message));
        }
    }
}

impl Machine for Responder {
    type Down = Datagrams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => self.command(now, command),
            Input::Below(Notice::Received { from, payload, .. }) => {
                self.received(now, from, &payload);
            }
            Input::Tick => self.proceed(now),
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        let published = self.published.as_ref()?;
        let announcing = published.announcing.map(|(_, at)| at);
        let pending = published.pending.map(|(at, _)| at);
        announcing.into_iter().chain(pending).min()
    }
}
