//! 查找的一方：按服务的类型查找实例。
//!
//! 下方是数据报；上方是查找服务的边界（`box_types::lookup`）：使用者要求查找一种类型（[`Request::Seek`]），
//! 得知找到的实例（[`Notice::Found`]）与已被撤回的实例（[`Notice::Lost`]）。
//!
//! 第一次被要求查找时开始在多播 DNS 的端口上收发并加入多播组；此前不占用端口。每次被要求查找，此前得知的
//! 实例一并作废，随即以多播询问该类型的各个实例，此后按 [`ASKING`] 中的间隔重复询问，最后一个间隔一直沿用。
//! 询问时附带已知的实例（已知应答），并一并询问已知实例所缺的记录。类型无法写成域名时不询问。
//!
//! 应答须来自多播 DNS 的端口，其中的记录不论位于报文的哪一部分均予采用：指向实例的 PTR、实例的 SRV 与 TXT、
//! 主机的 A。一个实例的 SRV、TXT 与其主机的 A 齐备时报告一次，此后其中任一项有变化时再次报告。
//! 指向实例的 PTR 或实例的 SRV 的存活时间为零时，报告该实例已被撤回。
//!
//! 记录不按存活时间过期：使用者发现找到的实例已不在原处时，再次要求查找。
//!
//! 数据来自网络上的任意设备，记下的内容因此有上限：至多 [`MOST_INSTANCES`] 个实例，此后出现的实例不予采用；
//! 一个实例的附加说明超出 [`MOST_TEXT`] 字节时不予采用；主机的地址只在有实例位于该主机时记下。
//! 发出的询问不超出应答的一方以多播发出的报文的字节数上限：超出时先略去已知应答，再略去对所缺记录的询问。
//!
//! 报文的读写与应答的一方共用；查找的步骤另行实现。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::time::Duration;

use box_types::datagram::{self, Datagrams};
use box_types::lookup::{Instance, Lookup, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;

use crate::message::{kind, Data, Message, Question, Record};
use crate::name::Name;
use crate::responder::{GROUP, MOST_MESSAGE, PORT};

/// 相邻两次询问的间隔，依次采用；最后一个一直沿用。
pub const ASKING: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// 至多记下的实例的个数。
pub const MOST_INSTANCES: usize = 16;
/// 一个实例的附加说明至多记下的字节数。
pub const MOST_TEXT: usize = 2048;

/// 已知的一个实例。
struct Known {
    name: Name,
    /// 指向它的 PTR 的存活时间，询问时写入已知应答。
    ttl: u32,
    /// 主机名与端口。
    srv: Option<(Name, u16)>,
    txt: Option<Vec<Vec<u8>>>,
    /// 主机的地址。
    address: Option<Ipv4Addr>,
    /// 最近一次报告的内容。
    reported: Option<Instance>,
}

impl Known {
    /// 它位于名为 `host` 的主机。
    fn at(&self, host: &Name) -> bool {
        self.srv.as_ref().is_some_and(|(name, _)| name == host)
    }
}

/// 查找一方的状态机。
#[derive(Default)]
pub struct Browser {
    /// 查找的服务的类型，含 `local`。尚未被要求查找，或要求的类型无法写成域名时没有。
    kind: Option<Name>,
    /// 已在多播 DNS 的端口上收发。
    bound: bool,
    outputs: VecDeque<OutputOf<Browser>>,
    instances: Vec<Known>,
    /// 已询问的次数，及下一次询问的时刻。
    asked: usize,
    next: Option<Instant>,
}

/// 名称的第一段，按文字显示。
fn first(name: &Name) -> String {
    let label = name.labels().next().unwrap_or_default();
    String::from_utf8_lossy(label).into_owned()
}

/// 采用一份应答中的各条记录的先后：指向实例的 PTR，实例的 SRV 与 TXT，主机的 A。
/// 后者属于哪一个实例由前者得知。
fn turn(data: &Data) -> usize {
    match data {
        Data::Ptr(_) => 0,
        Data::Srv { .. } | Data::Txt(_) => 1,
        _ => 2,
    }
}

impl Browser {
    pub fn new() -> Self {
        Browser::default()
    }

    /// 自 `now` 起查找类型为 `kind` 的服务。此前得知的实例一并作废。
    fn seek(&mut self, now: Instant, kind: &str) {
        let parts = Name::parse(kind).zip(Name::parse("local"));
        self.kind = parts.and_then(|(kind, local)| Name::of(kind.labels().chain(local.labels())));
        self.instances.clear();
        self.asked = 0;
        self.next = self.kind.as_ref().map(|_| now);
        if !self.bound {
            self.bound = true;
            let group = IpAddr::V4(GROUP);
            let opening = [
                datagram::Request::Bind { port: PORT },
                datagram::Request::Join { port: PORT, group },
            ];
            self.outputs.extend(opening.map(Output::Below));
        }
    }

    /// 以多播询问：类型为 `sought` 的各个实例，以及已知实例所缺的记录。
    fn ask(&mut self, now: Instant, sought: &Name) {
        let question = |name: &Name, kind| Question {
            name: name.clone(),
            kind,
            unicast: false,
        };
        let mut questions = Vec::from([question(sought, kind::PTR)]);
        for instance in &self.instances {
            if instance.srv.is_none() {
                questions.push(question(&instance.name, kind::SRV));
            }
            if instance.txt.is_none() {
                questions.push(question(&instance.name, kind::TXT));
            }
            let host = instance
                .srv
                .as_ref()
                .map(|(host, _)| question(host, kind::A));
            let lacking = host.filter(|_| instance.address.is_none());
            // 几个实例位于同一台主机时只询问一次。
            if let Some(host) = lacking.filter(|host| !questions.contains(host)) {
                questions.push(host);
            }
        }
        let known = self.instances.iter().map(|instance| Record {
            name: sought.clone(),
            flush: false,
            ttl: instance.ttl,
            data: Data::Ptr(instance.name.clone()),
        });
        let mut message = Message {
            questions,
            answers: known.collect(),
            ..Message::default()
        };
        // 询问不超出一份报文的字节数上限：超出时先略去已知应答，再略去对所缺记录的询问。
        let mut payload = message.encode();
        while payload.len() > MOST_MESSAGE {
            if message.answers.pop().is_none() {
                message.questions.pop();
            }
            payload = message.encode();
        }
        let asking = datagram::Request::Send {
            port: PORT,
            to: SocketAddr::new(IpAddr::V4(GROUP), PORT),
            payload: Bytes::from(payload),
        };
        self.outputs.push_back(Output::Below(asking));
        let interval = ASKING.get(self.asked).or(ASKING.last()).copied();
        self.asked = self.asked.saturating_add(1);
        self.next = Some(now + interval.unwrap_or_default());
    }

    /// 已知的该名称的实例。
    fn instance(&mut self, name: &Name) -> Option<&mut Known> {
        self.instances.iter_mut().find(|known| known.name == *name)
    }

    /// 该名称的实例已被撤回：此前报告过时，报告一次。
    fn lose(&mut self, name: &Name) {
        let Some(at) = self.instances.iter().position(|known| known.name == *name) else {
            return;
        };
        if self.instances.swap_remove(at).reported.is_some() {
            let name = first(name);
            self.outputs.push_back(Output::Above(Notice::Lost { name }));
        }
    }

    /// 采用应答中的一条记录。`sought` 是查找的类型。
    fn learn(&mut self, sought: &Name, record: &Record) {
        let gone = record.ttl == 0;
        match &record.data {
            Data::Ptr(instance) if record.name == *sought => {
                if gone {
                    return self.lose(instance);
                }
                let full = self.instances.len() >= MOST_INSTANCES;
                match self.instance(instance) {
                    Some(known) => known.ttl = record.ttl,
                    None if full => {}
                    None => self.instances.push(Known {
                        name: instance.clone(),
                        ttl: record.ttl,
                        srv: None,
                        txt: None,
                        address: None,
                        reported: None,
                    }),
                }
            }
            Data::Srv { .. } if gone => self.lose(&record.name),
            Data::Srv { port, target, .. } => {
                if let Some(known) = self.instance(&record.name) {
                    // 换了主机时，此前得知的地址不属于新的主机。
                    if !known.at(target) {
                        known.address = None;
                    }
                    known.srv = Some((target.clone(), *port));
                }
            }
            Data::Txt(strings) if !gone => {
                let size: usize = strings.iter().map(Vec::len).sum();
                if let Some(known) = self.instance(&record.name).filter(|_| size <= MOST_TEXT) {
                    known.txt = Some(strings.clone());
                }
            }
            Data::A(address) if !gone => {
                let hosted = |known: &&mut Known| known.at(&record.name);
                for known in self.instances.iter_mut().filter(hosted) {
                    known.address = Some(*address);
                }
            }
            _ => {}
        }
    }

    /// 报告记录已经齐备、且内容与最近一次报告不同的各个实例。
    fn conclude(&mut self) {
        for instance in &mut self.instances {
            let (Some((host, port)), Some(txt), Some(address)) =
                (&instance.srv, &instance.txt, instance.address)
            else {
                continue;
            };
            let pair = |string: &Vec<u8>| {
                let text = String::from_utf8_lossy(string);
                let (key, value) = text.split_once('=').unwrap_or((&text, ""));
                (String::from(key), String::from(value))
            };
            let filled = txt.iter().filter(|string| !string.is_empty());
            let now = Instance {
                name: first(&instance.name),
                host: host.text(),
                address,
                port: *port,
                txt: filled.map(pair).collect(),
            };
            if instance.reported.as_ref() != Some(&now) {
                instance.reported = Some(now.clone());
                self.outputs.push_back(Output::Above(Notice::Found(now)));
            }
        }
    }

    fn received(&mut self, sought: &Name, from: SocketAddr, payload: &[u8]) {
        // 多播 DNS 的应答一律自该端口发出。
        if from.port() != PORT {
            return;
        }
        let Some(message) = Message::parse(payload).filter(|message| message.response) else {
            return;
        };
        let sections = [&message.answers, &message.authorities, &message.additionals];
        for now in 0..3 {
            let records = sections.into_iter().flatten();
            for record in records.filter(|record| turn(&record.data) == now) {
                self.learn(sought, record);
            }
        }
        self.conclude();
    }
}

impl Machine for Browser {
    type Down = Datagrams;
    type Up = Lookup;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        if let Input::Above(Request::Seek { kind }) = &input {
            self.seek(now, kind);
        }
        // 没有查找的类型时，到达的数据报与时间的流逝均不引起任何动作。
        let Some(sought) = self.kind.take() else {
            return;
        };
        if let Input::Below(datagram::Notice::Received { from, payload, .. }) = &input {
            self.received(&sought, *from, payload);
        }
        if self.next.is_some_and(|next| next <= now) {
            self.ask(now, &sought);
        }
        self.kind = Some(sought);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.next
    }
}
