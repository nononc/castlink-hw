//! 虚拟手机：按手机一侧的行为实现的对端，供仿真与用例使用，不用于设备。
//!
//! 它连接配件，应答配件的 SYN，依次请求证书、给出挑战、请求识别报文，然后告知无线 CarPlay 可用，
//! 并把配件的邀请原样上报。它对待配件的方式由 [`Manner`] 决定。配件发来的字节不符合链路包的格式时，
//! 它关闭连接并上报连接已断开，与配件一侧的做法相同。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::SocketAddr;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::accessory::{
    AUTHENTICATION_FAILED, AUTHENTICATION_SUCCEEDED, CARPLAY_AVAILABLE, CERTIFICATE,
    CHALLENGE_RESPONSE, IDENTIFICATION, IDENTIFICATION_ACCEPTED, IDENTIFICATION_REJECTED,
    REQUEST_CERTIFICATE, REQUEST_CHALLENGE, START_CARPLAY_SESSION, START_IDENTIFICATION,
};
use crate::control::{Message, Param};
use crate::packet::{encode, Decoder, Event as Decoded, Header, ACK, PRESENCE, RST, SYN};

/// 该手机对待配件的方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manner {
    /// 它指定的控制会话号。
    pub session: u8,
    /// 它的序号的起始值。
    pub first_sequence: u8,
    /// 它给配件的挑战。
    pub challenge: Vec<u8>,
    /// 它认可的签名。配件给出的签名与此不同时，认证不通过。
    pub signature: Vec<u8>,
    /// 是否接受配件的识别报文。
    pub accepts_identification: bool,
}

impl Default for Manner {
    /// 会话号 4，序号自 0x2A 起，认可的签名即为挑战本身，接受识别报文。
    fn default() -> Self {
        let challenge = vec![0xC0, 0xFF, 0xEE, 0x01];
        Manner {
            session: 4,
            first_sequence: 0x2A,
            signature: challenge.clone(),
            challenge,
            accepts_identification: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 连接配件。
    Dial,
    /// 关闭连接。
    HangUp,
    /// 再次告知无线 CarPlay 可用。
    Announce,
    /// 要求重置链路。
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 无法连接配件。
    Unreachable,
    /// 链路已建立。
    Linked,
    /// 配件给出的证书。
    Certificate(Vec<u8>),
    /// 配件的签名是否相符。
    Verified(bool),
    /// 配件在识别报文中报告的名称。
    Named(String),
    /// 配件请求它发起无线 CarPlay。
    Invited(Invited),
    /// 连接已断开。
    Closed,
}

/// 配件的邀请中的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invited {
    pub address: String,
    pub port: u16,
    /// 配件的硬件地址的文字形式。
    pub device: String,
    /// 要求手机先连接的热点：名称、密码、信道、安全类型。
    pub hotspot: Option<(String, String, u8, u8)>,
}

struct Link {
    conn: ConnId,
    decoder: Decoder,
    sequence: u8,
    acknowledgement: u8,
    linked: bool,
    outbox: Segments,
}

/// 虚拟手机的状态机。
pub struct Phone {
    outputs: VecDeque<OutputOf<Phone>>,
    target: SocketAddr,
    manner: Manner,
    link: Option<Link>,
}

/// 不含结尾零字节的一段文字。
fn text(value: &[u8]) -> Option<String> {
    let (terminator, body) = value.split_last()?;
    (*terminator == 0).then(|| String::from_utf8_lossy(body).into_owned())
}

fn find(params: &[Param], id: u16) -> Option<&Param> {
    params.iter().find(|param| param.id == id)
}

/// 把邀请的报文解析为 [`Invited`]。
fn invited(message: &Message) -> Option<Invited> {
    let address = find(&message.params, 0)?.children().ok()?;
    let port = find(&message.params, 2)?.value.last_chunk::<2>()?;
    let hotspot = match find(&message.params, 1) {
        None => None,
        Some(group) => {
            let group = group.children().ok()?;
            Some((
                text(&find(&group, 0)?.value)?,
                text(&find(&group, 1)?.value)?,
                *find(&group, 2)?.value.first()?,
                *find(&group, 4)?.value.first()?,
            ))
        }
    };
    Some(Invited {
        address: text(&find(&address, 0)?.value)?,
        port: u16::from_be_bytes(*port),
        device: text(&find(&message.params, 3)?.value)?,
        hotspot,
    })
}

impl Phone {
    /// `target` 是配件等待手机接入的地址与端口。
    pub fn new(target: SocketAddr, manner: Manner) -> Self {
        Phone {
            outputs: VecDeque::new(),
            target,
            manner,
            link: None,
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn queue(&mut self, control: u8, session: u8, payload: &[u8]) {
        let Some(link) = &mut self.link else {
            return;
        };
        let header = Header {
            control,
            sequence: link.sequence,
            acknowledgement: link.acknowledgement,
            session,
        };
        let mut packet = BytesMut::new();
        if encode(header, payload, &mut packet).is_ok() {
            link.outbox.push(packet.freeze());
        }
    }

    fn send(&mut self, id: u16, params: Vec<Param>) {
        let mut encoded = BytesMut::new();
        if Message::new(id, params).encode(&mut encoded).is_err() {
            return;
        }
        if let Some(link) = &mut self.link {
            link.sequence = link.sequence.wrapping_add(1);
        }
        self.queue(ACK, self.manner.session, &encoded);
    }

    fn announce(&mut self) {
        let state = Param::group(0, &[Param::new(0, &[1])]);
        self.send(CARPLAY_AVAILABLE, state.into_iter().collect());
    }

    fn packet(&mut self, header: Header, payload: &[u8]) {
        let Some(link) = &mut self.link else {
            return;
        };
        if header.control & SYN != 0 {
            link.acknowledgement = header.sequence;
            let session = self.manner.session;
            let parameters = [1, 5, 8, 0, 7, 0xD0, 0, 0xFA, 3, 3, session, 0, 1];
            return self.queue(SYN | ACK, 0, &parameters);
        }
        if payload.is_empty() {
            // 配件对它的 SYN 的确认：链路建立，开始请求证书。
            if !link.linked && header.acknowledgement == link.sequence {
                link.linked = true;
                self.report(Event::Linked);
                self.send(REQUEST_CERTIFICATE, Vec::new());
            }
            return;
        }
        if header.session != self.manner.session {
            return;
        }
        link.acknowledgement = header.sequence;
        self.queue(ACK, 0, &[]);
        if let Ok(message) = Message::decode(Bytes::copy_from_slice(payload)) {
            self.message(&message);
        }
    }

    fn message(&mut self, message: &Message) {
        let first = message.params.first().map(|param| param.value.to_vec());
        match message.id {
            CERTIFICATE => {
                self.report(Event::Certificate(first.unwrap_or_default()));
                let challenge = Param::new(0, &self.manner.challenge);
                self.send(REQUEST_CHALLENGE, vec![challenge]);
            }
            CHALLENGE_RESPONSE => {
                let verified = first.as_deref() == Some(&self.manner.signature[..]);
                self.report(Event::Verified(verified));
                if verified {
                    self.send(AUTHENTICATION_SUCCEEDED, Vec::new());
                    self.send(START_IDENTIFICATION, Vec::new());
                } else {
                    self.send(AUTHENTICATION_FAILED, Vec::new());
                }
            }
            IDENTIFICATION => {
                let name = first.as_deref().and_then(text).unwrap_or_default();
                self.report(Event::Named(name));
                if self.manner.accepts_identification {
                    self.send(IDENTIFICATION_ACCEPTED, Vec::new());
                    self.announce();
                } else {
                    self.send(IDENTIFICATION_REJECTED, vec![Param::new(0, &[])]);
                }
            }
            START_CARPLAY_SESSION => {
                if let Some(invited) = invited(message) {
                    self.report(Event::Invited(invited));
                }
            }
            _ => {}
        }
    }

    fn received(&mut self, bytes: BytesMut) {
        let Some(link) = &mut self.link else {
            return;
        };
        if link.decoder.push(bytes).is_err() {
            return self.hang_up();
        }
        while let Some(link) = &mut self.link {
            match link.decoder.poll() {
                Ok(Some(Decoded::Packet { header, payload })) => self.packet(header, &payload),
                Ok(Some(Decoded::Presence)) => {}
                Ok(None) => break,
                Err(_) => self.hang_up(),
            }
        }
    }

    /// 配件发来的字节不符合链路包的格式：关闭连接，上报连接已断开。
    fn hang_up(&mut self) {
        if let Some(link) = self.link.take() {
            let close = Request::Close { conn: link.conn };
            self.outputs.push_back(Output::Below(close));
            self.report(Event::Closed);
        }
    }
}

impl Machine for Phone {
    type Down = Streams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Dial) => {
                self.outputs.push_back(Output::Below(Request::Connect {
                    request: ConnectRequest(0),
                    to: self.target,
                }))
            }
            Input::Above(Command::HangUp) => {
                if let Some(link) = self.link.take() {
                    let close = Request::Close { conn: link.conn };
                    self.outputs.push_back(Output::Below(close));
                }
            }
            Input::Above(Command::Announce) => self.announce(),
            Input::Above(Command::Reset) => self.queue(RST, 0, &[]),
            Input::Below(Notice::Connected { conn, .. }) => {
                let first_sequence = self.manner.first_sequence;
                let mut outbox = Segments::new();
                outbox.push(Bytes::from_static(&PRESENCE));
                self.link = Some(Link {
                    conn,
                    decoder: Decoder::new(),
                    sequence: first_sequence,
                    acknowledgement: 0,
                    linked: false,
                    outbox,
                });
            }
            Input::Below(Notice::ConnectFailed { .. }) => self.report(Event::Unreachable),
            Input::Below(Notice::Data { conn, bytes }) => {
                if self.link.as_ref().is_some_and(|link| link.conn == conn) {
                    self.received(bytes);
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.link.as_ref().is_some_and(|link| link.conn == conn) {
                    self.link = None;
                    self.report(Event::Closed);
                }
            }
            Input::Below(_) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Some(link) = self.link.as_mut().filter(|link| link.conn == lane) else {
            return;
        };
        link.outbox.transfer(budget, out);
    }
}
