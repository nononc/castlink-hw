//! 配件一侧的状态机：等待手机接入，建链，认证，识别，然后请求手机发起无线 CarPlay。
//!
//! 下方是两道边界：字节流（手机经它接入）与配件身份（证书与签名由它给出）。上方是命令与事件。
//!
//! 一条连接上的顺序：
//!
//! 1. 连接建立后发出在线标记，间隔 [`SYN_DELAY`] 发出 SYN，其中带有自报的链路参数。
//! 2. 手机应答它的 SYN，其中有它指定的控制会话号。链路至此建立，此后只处理该会话上的包。
//! 3. 手机请求证书并给出挑战；证书与签名经配件身份边界取得。手机宣布认证通过。
//! 4. 手机要求配件提供识别信息；配件发送识别报文；手机接受。
//! 5. 手机告知无线 CarPlay 可用。此时若已得到邀请的内容（[`Command::Invite`]），即请求手机发起；
//!    手机接入之前，每隔 [`INVITE_AGAIN`] 重新请求。手机接入之后又离开时，隔 [`INVITE_AFTER_LEAVING`] 才再次请求：
//!    手机接连几次接入之后随即离开时，这段间隔逐次加长，请求因此不会接连不断。
//!
//! 6. 手机接入之后（[`Command::Joined`]）不再需要配件通道：它在投屏开始时要求配件停用蓝牙，过后自行断开
//!    配件通道上的连接。手机接入期间该连接结束之后，配件不再监听，下层因此不再为手机建立连接；
//!    手机离开（[`Command::Left`]）之后重新监听。
//!
//! 任何一步不符合协议时，该连接到此结束（[`Event::Ended`]）并被关闭；状态机继续等待下一条连接。
//! 连接建立之后 [`SETUP_LIMIT`] 之内认证与识别没有完成时同样如此：手机保持连接而不再应答时，
//! 配件不会一直等待这条连接。此后的各步没有时限：手机在用户同意之前可以不告知无线 CarPlay 可用。
//!
//! 手机只发送而不取走发给它的字节时，排队待发送的字节达到 [`MOST_UNSENT`] 之后该连接到此结束。
//! 证书与签名各自至多有一项要求等待配件身份的答复：答复到达之前手机再次请求时，该连接同样到此结束。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::time::Duration;

use box_types::identity::{self, Identity};
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{
    Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
};
use bytes::{Bytes, BytesMut};

use crate::accessory::{
    identification, start_session, DeviceId, Wifi, AUTHENTICATION_FAILED, AUTHENTICATION_SUCCEEDED,
    CARPLAY_AVAILABLE, CERTIFICATE, CHALLENGE_RESPONSE, IDENTIFICATION_ACCEPTED,
    IDENTIFICATION_REJECTED, LINK_PARAMETERS, REQUEST_CERTIFICATE, REQUEST_CHALLENGE,
    START_IDENTIFICATION,
};
use crate::control::{Message, Param};
use crate::packet::{encode, Decoder, Event as Decoded, Header, ACK, EAK, PRESENCE, RST, SYN};

/// 发出在线标记之后间隔该时长发出 SYN。
pub const SYN_DELAY: Duration = Duration::from_millis(100);
/// 连接建立之后，建链、认证与识别在该时长之内没有完成时，该连接到此结束。手机通常在一两秒之内完成。
pub const SETUP_LIMIT: Duration = Duration::from_secs(30);
/// 请求手机发起之后，手机迟迟未接入时，每隔该时长重新请求一次。
pub const INVITE_AGAIN: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(9),
];
/// 手机接入之后又离开时，到再次请求它发起的间隔。接连几次停留不足 [`STAYED`] 时依次取其后的一项，
/// 直至最后一项。
pub const INVITE_AFTER_LEAVING: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
];
/// 手机接入之后的停留不短于该时长时，其后离开的间隔重新自第一项取起。
pub const STAYED: Duration = Duration::from_secs(10);
/// 一条连接上排队待发送而尚未被下层取走的字节数上限：可以容纳两个最长的包。
pub const MOST_UNSENT: usize = 128 * 1024;
/// 配件一侧的序号的起始值。
pub const FIRST_SEQUENCE: u8 = 0x10;
/// 手机的 SYN 中，它指定的控制会话号在载荷中的位置。
const SESSION_OFFSET: usize = 10;

/// 配件的设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 在该端口上等待手机接入。
    pub port: u16,
    /// 报告给手机的配件名称。
    pub name: String,
    /// 配件的硬件地址。
    pub id: DeviceId,
}

/// 请求手机发起无线 CarPlay 时告知它的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invitation {
    /// 手机需要连接的地址与端口。
    pub address: String,
    pub port: u16,
    /// 要求手机先连接的热点。手机已在同一网络时为 `None`。
    pub wifi: Option<Wifi>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 给出邀请的内容。手机已告知无线 CarPlay 可用且尚未接入时，立即请求它发起。
    Invite(Invitation),
    /// 手机已接入：不再请求。
    Joined,
    /// 手机建立的连接已断开：重新请求。
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 链路已建立。
    Linked,
    /// 手机宣布认证通过。
    Authenticated,
    /// 手机接受了识别报文。
    Identified,
    /// 手机告知无线 CarPlay 可用。
    Available,
    /// 发出了一次邀请。
    Invited,
    /// 手机确认收到了最近发出的一次邀请所在的包。
    Delivered,
    /// 该连接到此结束。
    Ended(Reason),
}

/// 一条连接到此结束的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 手机关闭了连接。
    PeerClosed,
    /// 手机又建立了一条连接，新连接取代了先前的连接。
    Replaced,
    /// 手机要求重置链路。
    LinkReset,
    /// 手机发来的字节不符合协议。
    Malformed,
    AuthenticationRejected,
    IdentificationRejected,
    /// 手机在认证与识别完成之前即告知无线 CarPlay 可用。
    OutOfOrder,
    /// 无法取得证书或签名，或其长度超出一个包所能容纳的范围。
    IdentityUnavailable,
    /// 手机在时限之内没有完成建链、认证与识别。
    Stalled,
    /// 手机不取走发给它的字节，排队待发送的字节超出上限。
    Unread,
}

/// 在配件身份的边界上提出、尚未得到答复的要求。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Awaiting {
    Certificate,
    Signature,
}

/// 一条连接上的状态。
struct Link {
    conn: ConnId,
    decoder: Decoder,
    sequence: u8,
    acknowledgement: u8,
    /// 手机指定的控制会话号。链路建立之后才有。
    session: Option<u8>,
    /// 上一个带载荷的包的序号，用于识别重发的包。
    last_payload: Option<u8>,
    /// 已到达而尚不足整条消息的字节。消息的长度占两个字节，到齐之后即取走，
    /// 因此此处至多为一条最长的消息加一个包的载荷。
    reassembly: BytesMut,
    authenticated: bool,
    identified: bool,
    available: bool,
    /// 到达该时刻时发出 SYN。
    syn_due: Option<Instant>,
    /// 到达该时刻时认证与识别仍未完成的，该连接到此结束。二者均已完成之后没有。
    setup_due: Option<Instant>,
    /// 最近发出的一次邀请所在的包的序号。手机确认收到之后没有。
    invited: Option<u8>,
    outbox: Segments,
}

impl Link {
    /// 认证与识别均已完成时，不再计时。
    fn progressed(&mut self) {
        if self.authenticated && self.identified {
            self.setup_due = None;
        }
    }

    fn new(conn: ConnId, now: Instant) -> Self {
        let mut outbox = Segments::new();
        outbox.push(Bytes::from_static(&PRESENCE));
        Link {
            conn,
            decoder: Decoder::new(),
            sequence: FIRST_SEQUENCE,
            acknowledgement: 0,
            session: None,
            last_payload: None,
            reassembly: BytesMut::new(),
            authenticated: false,
            identified: false,
            available: false,
            syn_due: Some(now + SYN_DELAY),
            setup_due: Some(now + SETUP_LIMIT),
            invited: None,
            outbox,
        }
    }

    /// 把一个包加入队列。`payload` 超出一个包所能容纳的长度时返回 `false`，不加入任何内容。
    fn queue(&mut self, control: u8, session: u8, payload: &[u8]) -> bool {
        let header = Header {
            control,
            sequence: self.sequence,
            acknowledgement: self.acknowledgement,
            session,
        };
        let mut packet = BytesMut::new();
        let fits = encode(header, payload, &mut packet).is_ok();
        if fits {
            self.outbox.push(packet.freeze());
        }
        fits
    }

    fn acknowledge(&mut self) {
        self.queue(ACK, 0, &[]);
    }

    /// 在控制会话上发送一条消息。一个包无法容纳该消息时返回 `false`。
    fn send(&mut self, message: &Message) -> bool {
        let Some(session) = self.session else {
            return false;
        };
        let mut encoded = BytesMut::new();
        if message.encode(&mut encoded).is_err() {
            return false;
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.queue(ACK, session, &encoded)
    }

    /// 已到齐的下一条消息。不足一条时为 `Ok(None)`。
    ///
    /// 得到的不是一条消息时报错，已到达的字节随之丢弃，此后不再给出任何内容。
    fn next_message(&mut self) -> Result<Option<Message>, Reason> {
        let Some([_, _, high, low]) = self.reassembly.first_chunk::<4>() else {
            return Ok(None);
        };
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        if self.reassembly.len() < length {
            return Ok(None);
        }
        let bytes = self.reassembly.split_to(length).freeze();
        Message::decode(bytes).map(Some).map_err(|_| {
            self.reassembly.clear();
            Reason::Malformed
        })
    }
}

/// 配件一侧的状态机。
pub struct Accessory {
    settings: Settings,
    outputs: VecDeque<OutputOf<Accessory>>,
    link: Option<Link>,
    /// 每更换一条连接加一，用于识别给上一条连接的、延迟到达的答复。
    generation: u32,
    /// 已向配件身份提出、尚未答复的要求，以及提出时的 `generation`。
    awaiting: VecDeque<(u32, Awaiting)>,
    invitation: Option<Invitation>,
    /// 手机已接入。
    joined: bool,
    /// 手机此次接入的时刻。
    joined_at: Option<Instant>,
    /// 手机接连接入而停留不足的次数。
    brief: usize,
    /// 下一次重新请求的时刻。
    again: VecDeque<Instant>,
    /// 正在监听。手机已接入、又没有连接时不监听。
    listening: bool,
}

impl Accessory {
    pub fn new(settings: Settings) -> Self {
        let listen = Request::Listen {
            port: settings.port,
        };
        Accessory {
            settings,
            outputs: VecDeque::from([Output::Below(Either::Left(listen))]),
            link: None,
            generation: 0,
            awaiting: VecDeque::new(),
            invitation: None,
            joined: false,
            joined_at: None,
            brief: 0,
            again: VecDeque::new(),
            listening: true,
        }
    }

    /// 是否需要监听：手机尚未接入，或已有的连接仍在。
    fn attends(&self) -> bool {
        !self.joined || self.link.is_some()
    }

    /// 按是否需要监听，要求下层开始或停止监听。
    fn attend(&mut self) {
        let wanted = self.attends();
        if wanted == self.listening {
            return;
        }
        self.listening = wanted;
        let port = self.settings.port;
        let request = if wanted {
            Request::Listen { port }
        } else {
            Request::Unlisten { port }
        };
        self.outputs.push_back(Output::Below(Either::Left(request)));
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    /// 向配件身份提出一项要求。同一种要求在该连接上尚未得到答复时，该连接到此结束。
    fn ask(&mut self, request: identity::Request, awaiting: Awaiting) {
        let pending = (self.generation, awaiting);
        if self.awaiting.contains(&pending) {
            return self.end(Reason::OutOfOrder);
        }
        self.awaiting.push_back(pending);
        self.outputs
            .push_back(Output::Below(Either::Right(request)));
    }

    /// 该连接到此结束：关闭它，回到等待下一条连接的状态。
    fn end(&mut self, reason: Reason) {
        if let Some(link) = self.link.take() {
            if reason != Reason::PeerClosed {
                let close = Request::Close { conn: link.conn };
                self.outputs.push_back(Output::Below(Either::Left(close)));
            }
            self.again.clear();
            self.report(Event::Ended(reason));
        }
    }

    /// 排队待发送的字节超出上限时，该连接到此结束。
    fn bound(&mut self) {
        let unsent = self.link.as_ref().map(|link| link.outbox.bytes());
        if unsent.is_some_and(|unsent| unsent > MOST_UNSENT) {
            self.end(Reason::Unread);
        }
    }

    fn accepted(&mut self, now: Instant, conn: ConnId) {
        self.end(Reason::Replaced);
        self.generation = self.generation.wrapping_add(1);
        self.link = Some(Link::new(conn, now));
    }

    /// 在控制会话上发送一条消息；无法发送时该连接到此结束。
    fn send(&mut self, message: &Message, otherwise: Reason) {
        if !self.link.as_mut().is_some_and(|link| link.send(message)) {
            self.end(otherwise);
        }
    }

    /// 请求手机发起。`fresh` 为真时重新确定下一次请求的时刻。
    fn invite(&mut self, now: Instant, fresh: bool) {
        let ready = self.link.as_ref().is_some_and(|link| link.available);
        let Some(invitation) = self.invitation.clone().filter(|_| ready && !self.joined) else {
            return;
        };
        let Ok(message) = start_session(
            &invitation.address,
            invitation.port,
            self.settings.id,
            invitation.wifi.as_ref(),
        ) else {
            return self.end(Reason::Malformed);
        };
        self.send(&message, Reason::Malformed);
        if let Some(link) = &mut self.link {
            link.invited = Some(link.sequence);
            self.report(Event::Invited);
            if fresh {
                self.again = INVITE_AGAIN.iter().map(|delay| now + *delay).collect();
            }
        }
    }

    /// 手机已离开：隔一段时间再次请求它发起，此后仍未接入时同样每隔 [`INVITE_AGAIN`] 重新请求。
    /// 这段时间随接连的短暂停留逐次加长。
    fn left(&mut self, now: Instant) {
        self.joined = false;
        let joined = self.joined_at.take();
        if joined.is_some_and(|since| now >= since + STAYED) {
            self.brief = 0;
        }
        let waits = INVITE_AFTER_LEAVING;
        let wait = waits.get(self.brief).or(waits.last()).copied();
        self.brief = self.brief.saturating_add(1);
        let ready = self.link.as_ref().is_some_and(|link| link.available);
        if let (Some(wait), true) = (wait, ready && self.invitation.is_some()) {
            let first = now + wait;
            let later = INVITE_AGAIN.iter().map(|delay| first + *delay);
            self.again = core::iter::once(first).chain(later).collect();
        }
    }

    fn received(&mut self, now: Instant, bytes: BytesMut) {
        let Some(link) = &mut self.link else {
            return;
        };
        if link.decoder.push(bytes).is_err() {
            return self.end(Reason::Malformed);
        }
        while let Some(link) = &mut self.link {
            match link.decoder.poll() {
                Ok(None) => break,
                Ok(Some(Decoded::Presence)) => {}
                Ok(Some(Decoded::Packet { header, payload })) => self.packet(now, header, &payload),
                Err(_) => self.end(Reason::Malformed),
            }
            self.bound();
        }
    }

    fn packet(&mut self, now: Instant, header: Header, payload: &[u8]) {
        let Some(link) = &mut self.link else {
            return;
        };
        if header.control & (EAK | RST) != 0 {
            return self.end(Reason::LinkReset);
        }
        // 手机确认收到的正是最近一次邀请所在的包：邀请已送达。
        if header.control & ACK != 0 && link.invited == Some(header.acknowledgement) {
            link.invited = None;
            self.report(Event::Delivered);
        }
        let Some(link) = &mut self.link else {
            return;
        };
        if header.control & SYN != 0 {
            let Some(session) = payload
                .get(SESSION_OFFSET)
                .filter(|_| payload.len() >= LINK_PARAMETERS.len())
            else {
                return self.end(Reason::Malformed);
            };
            if link.session.is_none() {
                link.acknowledgement = header.sequence;
                link.session = Some(*session);
                link.acknowledge();
                self.report(Event::Linked);
            } else {
                link.acknowledge();
            }
            return;
        }
        if link.session != Some(header.session) || payload.is_empty() {
            return;
        }
        link.acknowledgement = header.sequence;
        link.acknowledge();
        if link.last_payload.replace(header.sequence) == Some(header.sequence) {
            return;
        }
        link.reassembly.extend_from_slice(payload);
        while let Some(link) = &mut self.link {
            match link.next_message() {
                Ok(None) => break,
                Ok(Some(message)) => self.message(now, &message),
                Err(reason) => self.end(reason),
            }
        }
    }

    fn message(&mut self, now: Instant, message: &Message) {
        let Some(link) = &mut self.link else {
            return;
        };
        match message.id {
            REQUEST_CERTIFICATE => self.ask(identity::Request::Certificate, Awaiting::Certificate),
            REQUEST_CHALLENGE => match message.params.iter().find(|param| param.id == 0) {
                Some(param) => {
                    let challenge = param.value.clone();
                    self.ask(identity::Request::Sign { challenge }, Awaiting::Signature);
                }
                None => self.end(Reason::Malformed),
            },
            AUTHENTICATION_FAILED => self.end(Reason::AuthenticationRejected),
            AUTHENTICATION_SUCCEEDED => {
                link.authenticated = true;
                link.progressed();
                self.report(Event::Authenticated);
            }
            START_IDENTIFICATION => match identification(&self.settings.name, self.settings.id) {
                Ok(reply) => self.send(&reply, Reason::Malformed),
                Err(_) => self.end(Reason::Malformed),
            },
            IDENTIFICATION_ACCEPTED => {
                link.identified = true;
                link.progressed();
                self.report(Event::Identified);
            }
            IDENTIFICATION_REJECTED => self.end(Reason::IdentificationRejected),
            CARPLAY_AVAILABLE if link.authenticated && link.identified => {
                link.available = true;
                self.report(Event::Available);
                self.invite(now, true);
            }
            CARPLAY_AVAILABLE => self.end(Reason::OutOfOrder),
            _ => {}
        }
    }

    /// 配件身份给出了答复。给上一条连接的、延迟到达的答复不予采用。
    fn answered(&mut self, notice: identity::Notice) {
        let Some((generation, awaiting)) = self.awaiting.pop_front() else {
            return;
        };
        if generation != self.generation || self.link.is_none() {
            return;
        }
        let reply = match (awaiting, notice) {
            (Awaiting::Certificate, identity::Notice::Certificate(certificate)) => {
                Message::new(CERTIFICATE, alloc::vec![Param::new(0, &certificate)])
            }
            (Awaiting::Signature, identity::Notice::Signature(signature)) => {
                Message::new(CHALLENGE_RESPONSE, alloc::vec![Param::new(0, &signature)])
            }
            _ => return self.end(Reason::IdentityUnavailable),
        };
        self.send(&reply, Reason::IdentityUnavailable);
    }

    fn tick(&mut self, now: Instant) {
        let setup = self.link.as_ref().and_then(|link| link.setup_due);
        if setup.is_some_and(|due| now >= due) {
            return self.end(Reason::Stalled);
        }
        if let Some(link) = &mut self.link {
            if link.syn_due.is_some_and(|due| now >= due) {
                link.syn_due = None;
                link.queue(SYN, 0, &LINK_PARAMETERS);
            }
        }
        if self.again.front().is_some_and(|due| now >= *due) {
            self.again.pop_front();
            self.invite(now, false);
        }
    }
}

impl Machine for Accessory {
    type Down = Both<Streams, Identity>;
    type Up = Control<Command, Event>;
    type Job = core::convert::Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(Notice::Accepted { conn, .. })) => self.accepted(now, conn),
            Input::Below(Either::Left(Notice::Data { conn, bytes })) => {
                if self.link.as_ref().is_some_and(|link| link.conn == conn) {
                    self.received(now, bytes);
                }
            }
            Input::Below(Either::Left(Notice::Closed { conn })) => {
                if self.link.as_ref().is_some_and(|link| link.conn == conn) {
                    self.end(Reason::PeerClosed);
                }
            }
            Input::Below(Either::Left(_)) => {}
            Input::Below(Either::Right(notice)) => self.answered(notice),
            Input::Above(Command::Invite(invitation)) => {
                self.invitation = Some(invitation);
                self.invite(now, true);
            }
            Input::Above(Command::Joined) => {
                self.joined = true;
                self.joined_at = Some(now);
                self.again.clear();
            }
            Input::Above(Command::Left) => self.left(now),
            Input::Tick => self.tick(now),
        }
        self.bound();
        self.attend();
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: Either<ConnId, core::convert::Infallible>,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<core::convert::Infallible>,
    ) {
        let Some(link) = self
            .link
            .as_mut()
            .filter(|link| Either::Left(link.conn) == lane)
        else {
            return;
        };
        link.outbox.transfer(budget, out);
    }

    fn next_wake(&self) -> Option<Instant> {
        let syn = self.link.as_ref().and_then(|link| link.syn_due);
        let setup = self.link.as_ref().and_then(|link| link.setup_due);
        let again = self.again.front().copied();
        [syn, setup, again].into_iter().flatten().min()
    }

    /// 手机已接入、又没有连接时不监听，其余时候监听。没有连接时不会安排重新请求的时刻；
    /// 一条连接上排队待发送的字节不超过上限；
    /// 一条连接上，认证、识别、可用各步都发生在链路建立之后，可用又发生在认证与识别之后。
    fn check(&self) -> Result<(), String> {
        if self.listening != self.attends() {
            return Err(String::from("监听与否与手机是否接入、有无连接不相符"));
        }
        let Some(link) = &self.link else {
            return if self.again.is_empty() {
                Ok(())
            } else {
                Err(String::from("没有连接，却安排了重新请求手机的时刻"))
            };
        };
        if link.outbox.bytes() > MOST_UNSENT {
            return Err(String::from("排队待发送的字节超出上限"));
        }
        if link.session.is_none() && (link.authenticated || link.identified || link.available) {
            return Err(String::from("链路尚未建立，却已进行到其后的步骤"));
        }
        if link.available && !(link.authenticated && link.identified) {
            return Err(String::from(
                "认证与识别尚未完成，却记录了无线 CarPlay 可用",
            ));
        }
        if link.setup_due.is_none() != (link.authenticated && link.identified) {
            return Err(String::from("认证与识别的时限与二者是否均已完成不相符"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn accessory() -> Accessory {
        Accessory::new(Settings {
            port: 1,
            name: String::from("Box"),
            id: [0; 6],
        })
    }

    fn with_link(change: impl FnOnce(&mut Link)) -> Accessory {
        let mut accessory = accessory();
        let mut link = Link::new(ConnId(1), Instant::ORIGIN);
        change(&mut link);
        accessory.link = Some(link);
        accessory
    }

    #[test]
    fn the_states_a_connection_passes_through_satisfy_the_check() {
        let waiting = accessory();
        let fresh = with_link(|_| {});
        let ready = with_link(|link| {
            link.session = Some(4);
            link.authenticated = true;
            link.identified = true;
            link.progressed();
            link.available = true;
        });

        for sound in [waiting, fresh, ready] {
            assert_eq!(sound.check(), Ok(()));
        }
    }

    #[test]
    fn bytes_that_are_not_a_message_are_refused_once_and_what_follows_is_dropped() {
        let mut following = BytesMut::new();
        Message::new(REQUEST_CERTIFICATE, Vec::new())
            .encode(&mut following)
            .expect("消息不超长");
        for claimed in [0u8, 3, 6] {
            let mut link = Link::new(ConnId(1), Instant::ORIGIN);
            link.reassembly.extend_from_slice(&[0, 0, 0, claimed, 0, 0]);
            link.reassembly.extend_from_slice(&following);

            assert_eq!(
                link.next_message(),
                Err(Reason::Malformed),
                "声明的长度为 {claimed} 字节"
            );
            assert_eq!(link.next_message(), Ok(None), "声明的长度为 {claimed} 字节");
        }
    }

    #[test]
    fn listening_that_does_not_match_the_phone_and_the_connection_does_not_pass() {
        let mut deaf = accessory();
        deaf.listening = false;
        let mut needless = accessory();
        needless.joined = true;

        for broken in [deaf, needless] {
            assert_eq!(
                broken.check(),
                Err(String::from("监听与否与手机是否接入、有无连接不相符"))
            );
        }
    }

    #[test]
    fn more_unsent_bytes_than_the_limit_do_not_pass() {
        let broken = with_link(|link| {
            link.outbox.push(Bytes::from(alloc::vec![0; MOST_UNSENT]));
        });

        assert_eq!(
            broken.check(),
            Err(String::from("排队待发送的字节超出上限"))
        );
    }

    #[test]
    fn invitations_scheduled_without_a_connection_do_not_pass() {
        let mut broken = accessory();
        broken.again.push_back(Instant::ORIGIN);

        assert_eq!(
            broken.check(),
            Err(String::from("没有连接，却安排了重新请求手机的时刻"))
        );
    }

    #[test]
    fn later_steps_reached_before_the_link_is_up_do_not_pass() {
        for change in [
            (|link| link.authenticated = true) as fn(&mut Link),
            |link| link.identified = true,
            |link| link.available = true,
        ] {
            assert_eq!(
                with_link(change).check(),
                Err(String::from("链路尚未建立，却已进行到其后的步骤"))
            );
        }
    }

    #[test]
    fn a_limit_that_does_not_match_the_steps_completed_does_not_pass() {
        let unlimited = with_link(|link| link.setup_due = None);
        let still_limited = with_link(|link| {
            link.session = Some(4);
            link.authenticated = true;
            link.identified = true;
        });

        for broken in [unlimited, still_limited] {
            assert_eq!(
                broken.check(),
                Err(String::from("认证与识别的时限与二者是否均已完成不相符"))
            );
        }
    }

    #[test]
    fn availability_recorded_before_the_earlier_steps_does_not_pass() {
        for (authenticated, identified) in [(false, true), (true, false)] {
            let broken = with_link(|link| {
                link.session = Some(4);
                link.authenticated = authenticated;
                link.identified = identified;
                link.available = true;
            });

            assert_eq!(
                broken.check(),
                Err(String::from(
                    "认证与识别尚未完成，却记录了无线 CarPlay 可用"
                ))
            );
        }
    }
}
