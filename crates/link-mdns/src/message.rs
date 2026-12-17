//! 报文：问题与资源记录。
//!
//! 报文以 12 个字节的头部开始：编号、标志、问题数、应答数、权威记录数、附加记录数，均为大端的 16 位整数。
//! 其后依次是各个问题（名称、类型、类别）与各条记录（名称、类型、类别、存活时间、数据的长度、数据）。
//!
//! 多播 DNS 中类别字段的最高位另有含义：在问题中表示希望以单播应答，在记录中表示收到的一方应当丢弃
//! 此前缓存的同名同类型的其他记录。类别只使用因特网（1）；问题中另有「任意类别」（255）。
//!
//! 报文来自网络上的任意设备。解析时不信任其中的任何长度与数量：格式不符的报文整个不予采用。

use alloc::vec::Vec;
use core::net::Ipv4Addr;

use crate::name::Name;

/// 记录的类型。
pub mod kind {
    /// 主机的 IPv4 地址。
    pub const A: u16 = 1;
    /// 指向另一个名称：服务的类型指向它的各个实例。
    pub const PTR: u16 = 12;
    /// 若干段文字：服务实例的附加说明。
    pub const TXT: u16 = 16;
    /// 服务实例所在的主机与端口。
    pub const SRV: u16 = 33;
    /// 只用于问题：任意类型。
    pub const ANY: u16 = 255;
}

/// 类别：因特网。
const IN: u16 = 1;
/// 只用于问题：任意类别。
const ANY_CLASS: u16 = 255;
/// 类别字段的最高位。
const TOP: u16 = 0x8000;
/// 标志：该报文是应答。
const RESPONSE: u16 = 0x8000;
/// 标志：应答出自对这些记录有权威的一方。
const AUTHORITATIVE: u16 = 0x0400;
/// 标志：报文被截断，其余内容在此后的报文中。
const TRUNCATED: u16 = 0x0200;
/// 头部的字节数。
const HEADER: usize = 12;
/// 一份报文中采用的问题与记录的总数上限，超出时整个报文不予采用。
pub const MOST_ENTRIES: usize = 256;
/// 一条记录的数据的字节数上限：它的长度是 16 位整数。
pub const MOST_DATA: usize = 0xFFFF;

/// 一条记录的数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    A(Ipv4Addr),
    Ptr(Name),
    /// 各段文字。写出时每段至多 255 字节。
    Txt(Vec<Vec<u8>>),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: Name,
    },
    /// 其他类型的记录：类型与未经解释的数据。
    Other {
        kind: u16,
        bytes: Vec<u8>,
    },
}

impl Data {
    /// 该数据所属记录的类型。
    pub fn kind(&self) -> u16 {
        match self {
            Data::A(_) => kind::A,
            Data::Ptr(_) => kind::PTR,
            Data::Txt(_) => kind::TXT,
            Data::Srv { .. } => kind::SRV,
            Data::Other { kind, .. } => *kind,
        }
    }
}

/// 一条资源记录，类别为因特网。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    /// 收到的一方应当丢弃此前缓存的同名同类型的其他记录。
    pub flush: bool,
    /// 存活时间，单位为秒。为零表示该记录不再有效。
    pub ttl: u32,
    pub data: Data,
}

/// 一个问题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub name: Name,
    /// 所问的类型，可以是 [`kind::ANY`]。
    pub kind: u16,
    /// 提问的一方希望以单播应答。
    pub unicast: bool,
}

/// 一份报文。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub response: bool,
    pub authoritative: bool,
    pub truncated: bool,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authorities: Vec<Record>,
    pub additionals: Vec<Record>,
}

/// 自 `bytes` 的 `at` 处读出一个大端的 16 位整数。
fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let pair = bytes.get(at..)?.first_chunk::<2>()?;
    Some(u16::from_be_bytes(*pair))
}

/// 读取时的位置。
struct Reader<'a> {
    message: &'a [u8],
    at: usize,
    /// 此后还可以采用的问题与记录的条数。
    left: usize,
}

impl Reader<'_> {
    fn u16(&mut self) -> Option<u16> {
        let value = u16_at(self.message, self.at)?;
        self.at += 2;
        Some(value)
    }

    fn name(&mut self) -> Option<Name> {
        let (name, after) = Name::read(self.message, self.at)?;
        self.at = after;
        Some(name)
    }

    /// 一个问题。类别既不是因特网也不是任意类别的问题与本机无关，给出 `None`。
    fn question(&mut self) -> Option<Option<Question>> {
        self.left = self.left.checked_sub(1)?;
        let name = self.name()?;
        let kind = self.u16()?;
        let class = self.u16()?;
        let ours = matches!(class & !TOP, IN | ANY_CLASS);
        Some(ours.then_some(Question {
            name,
            kind,
            unicast: class & TOP != 0,
        }))
    }

    /// 一条记录。类别不是因特网的记录与本机无关，给出 `None`。
    fn record(&mut self) -> Option<Option<Record>> {
        self.left = self.left.checked_sub(1)?;
        let name = self.name()?;
        let kind = self.u16()?;
        let class = self.u16()?;
        let ttl = u32::from(self.u16()?) << 16 | u32::from(self.u16()?);
        let length = usize::from(self.u16()?);
        let start = self.at;
        let end = start.checked_add(length)?;
        let rdata = self.message.get(start..end)?;
        self.at = end;
        let data = match kind {
            kind::A => Data::A(Ipv4Addr::from(*<&[u8; 4]>::try_from(rdata).ok()?)),
            kind::PTR => {
                let (target, after) = Name::read(self.message, start)?;
                (after == end).then_some(Data::Ptr(target))?
            }
            kind::SRV => {
                let (target, after) = Name::read(self.message, start + 6)?;
                (after == end).then_some(())?;
                Data::Srv {
                    priority: u16_at(rdata, 0)?,
                    weight: u16_at(rdata, 2)?,
                    port: u16_at(rdata, 4)?,
                    target,
                }
            }
            kind::TXT => Data::Txt(strings(rdata)?),
            kind => Data::Other {
                kind,
                bytes: rdata.to_vec(),
            },
        };
        Some((class & !TOP == IN).then_some(Record {
            name,
            flush: class & TOP != 0,
            ttl,
            data,
        }))
    }

    /// `count` 条记录中与本机有关的各条。
    fn records(&mut self, count: u16) -> Option<Vec<Record>> {
        let mut records = Vec::new();
        for _ in 0..count {
            records.extend(self.record()?);
        }
        Some(records)
    }
}

/// 若干段以一个字节的长度开头的文字。没有任何一段时，按只有空的一段计。
fn strings(mut rdata: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut strings = Vec::new();
    while let Some((&length, rest)) = rdata.split_first() {
        let (string, rest) = rest.split_at_checked(usize::from(length))?;
        strings.push(string.to_vec());
        rdata = rest;
    }
    if strings.is_empty() {
        strings.push(Vec::new());
    }
    Some(strings)
}

impl Message {
    /// 读取一份报文。格式不符，或问题与记录的总数超出 [`MOST_ENTRIES`] 时没有。
    pub fn parse(bytes: &[u8]) -> Option<Message> {
        let flags = u16_at(bytes, 2)?;
        let counts = [4, 6, 8, 10].map(|at| u16_at(bytes, at));
        let [Some(questions), Some(answers), Some(authorities), Some(additionals)] = counts else {
            return None;
        };
        let mut reader = Reader {
            message: bytes,
            at: HEADER,
            left: MOST_ENTRIES,
        };
        let mut asked = Vec::new();
        for _ in 0..questions {
            asked.extend(reader.question()?);
        }
        Some(Message {
            id: u16_at(bytes, 0)?,
            response: flags & RESPONSE != 0,
            authoritative: flags & AUTHORITATIVE != 0,
            truncated: flags & TRUNCATED != 0,
            questions: asked,
            answers: reader.records(answers)?,
            authorities: reader.records(authorities)?,
            additionals: reader.records(additionals)?,
        })
    }

    /// 写出该报文。名称在报文中再次出现时以指针代替。
    ///
    /// 超出格式所能容纳的内容不写出：各部分至多 65535 条；一段文字至多 255 字节；一条记录的数据至多
    /// [`MOST_DATA`]，文字记录中无法容纳的各段整段略去。
    pub fn encode(&self) -> Vec<u8> {
        let count = |entries: usize| u16::try_from(entries).unwrap_or(u16::MAX);
        let counts = [
            count(self.questions.len()),
            count(self.answers.len()),
            count(self.authorities.len()),
            count(self.additionals.len()),
        ];
        let mut flags = 0;
        for (set, flag) in [
            (self.response, RESPONSE),
            (self.authoritative, AUTHORITATIVE),
            (self.truncated, TRUNCATED),
        ] {
            flags |= if set { flag } else { 0 };
        }
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(&self.id.to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        for count in counts {
            out.extend_from_slice(&count.to_be_bytes());
        }
        let mut written = Vec::new();
        for question in self.questions.iter().take(usize::from(counts[0])) {
            question.name.write(&mut out, &mut written);
            out.extend_from_slice(&question.kind.to_be_bytes());
            let class = IN | if question.unicast { TOP } else { 0 };
            out.extend_from_slice(&class.to_be_bytes());
        }
        let sections = [&self.answers, &self.authorities, &self.additionals];
        for (records, count) in sections.into_iter().zip(counts.into_iter().skip(1)) {
            for record in records.iter().take(usize::from(count)) {
                record.write(&mut out, &mut written);
            }
        }
        out
    }
}

impl Record {
    fn write(&self, out: &mut Vec<u8>, written: &mut Vec<(Name, usize)>) {
        self.name.write(out, written);
        out.extend_from_slice(&self.data.kind().to_be_bytes());
        let class = IN | if self.flush { TOP } else { 0 };
        out.extend_from_slice(&class.to_be_bytes());
        out.extend_from_slice(&self.ttl.to_be_bytes());
        // 数据的长度在数据写出之后才能得知，先占位。
        let length_at = out.len();
        out.extend_from_slice(&[0, 0]);
        match &self.data {
            Data::A(address) => out.extend_from_slice(&address.octets()),
            Data::Ptr(target) => target.write(out, written),
            Data::Txt(strings) => {
                let mut room = MOST_DATA;
                for string in strings {
                    let string = string.get(..usize::from(u8::MAX)).unwrap_or(string);
                    let Some(left) = room.checked_sub(string.len() + 1) else {
                        break;
                    };
                    room = left;
                    out.push(u8::try_from(string.len()).unwrap_or(u8::MAX));
                    out.extend_from_slice(string);
                }
                // 没有任何一段时写出长度为零的一段：数据不能为空。
                if strings.is_empty() {
                    out.push(0);
                }
            }
            Data::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                for field in [priority, weight, port] {
                    out.extend_from_slice(&field.to_be_bytes());
                }
                target.write(out, written);
            }
            Data::Other { bytes, .. } => {
                out.extend_from_slice(bytes.get(..MOST_DATA).unwrap_or(bytes));
            }
        }
        let length = u16::try_from(out.len() - length_at - 2).unwrap_or(u16::MAX);
        if let Some(slot) = out.get_mut(length_at..length_at + 2) {
            slot.copy_from_slice(&length.to_be_bytes());
        }
    }
}
