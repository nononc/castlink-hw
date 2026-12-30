//! 邀请车机反向连接：亿连经 Wi‑Fi 传输时车机不主动连接，手机须先在它的邀请端口上发出一次邀请，车机才反向连接手机的各个端口。
//!
//! 下方是字节流，上方是命令与事件。此处只负责邀请；车机接入之后的处理在 [`crate::sink`]，两者互不了解对方。
//! 车机已接入、已离开，由上层用 [`Command::Joined`]、[`Command::Left`] 告知。
//!
//! 一次邀请：连接车机的 [`PORT`]，发送一个业务包 [`sys::INVITE`]（正文见 [`body`]），等待车机应答
//! [`sys::INVITE_ACK`]，然后关闭该连接。建立连接与等待应答两步各自至多等待 [`STEP_LIMIT`]。
//!
//! 车机应答并不意味着它会连接：它认为上一次投屏仍在连接时，以及刚发现断开之后的一小段时间内，对邀请只应答而不执行。
//! 因此：
//!
//! - 车机刚离开时，间隔 [`COOLDOWN`] 才发出邀请；
//! - 一次邀请有了结果（应答、被拒、失败）而车机尚未接入时，间隔 [`AGAIN_AFTER`] 再次邀请，直到它接入。
//!   重复的邀请对车机没有副作用：投屏进行中，或它正在连接的过程中，它只应答。
//!
//! 参照 CastLink 的 `Sources/Sinks/EasyConnSink/EasyConnReverseSink.swift` 与
//! `Sources/Protocols/EasyConnProtocol/EasyConnInvite.swift` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use core::convert::Infallible;
use core::net::SocketAddr;
use core::time::Duration;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};
use serde_json::{Map, Value};

use crate::business::{self, Kind, Packet};
use crate::command::sys;

/// 车机等待邀请的端口。
pub const PORT: u16 = 10930;
/// 邀请中报告的手机种类。车机只在它恰好是这三个字符（或全大写的 `IOS`）时按 iPhone 的方式反向连接，
/// 其他写法一律视为另一种手机。
pub const PHONE_TYPE: &str = "iOS";
/// 一次邀请中的每一步（连接邀请端口、等待应答）的最长等待时间。
pub const STEP_LIMIT: Duration = Duration::from_secs(1);
/// 一次邀请有了结果而车机尚未接入时，间隔该时长再次邀请。
pub const AGAIN_AFTER: Duration = Duration::from_millis(500);
/// 车机离开之后间隔该时长才发出邀请。
pub const COOLDOWN: Duration = Duration::from_millis(200);

/// 邀请的正文：应用的包名与手机种类，键按字母顺序排列。
pub fn body(package: &str) -> Bytes {
    let mut object = Map::new();
    object.insert("packageName".to_string(), Value::from(package));
    object.insert("phoneType".to_string(), Value::from(PHONE_TYPE));
    Bytes::from(Value::Object(object).to_string())
}

/// 车机是否按邀请中报告的手机种类采用 iPhone 的反向连接方式。
pub fn names_an_iphone(body: &[u8]) -> bool {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    matches!(fields.get("phoneType"), Some(Value::String(kind)) if kind == "iOS" || kind == "IOS")
}

/// 邀请的正文中报告的应用包名。正文不是 JSON 对象，或其中没有以文字写出的包名时没有。
pub fn package(body: &[u8]) -> Option<String> {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    match fields.get("packageName") {
        Some(Value::String(package)) => Some(package.clone()),
        _ => None,
    }
}

/// 应答的正文是否表示「接受」。只有写明 `status` 为假（`false` 或 `0`）才是拒绝；没有该项，或
/// 正文不是 JSON 对象时，均视为接受。
pub fn accepts(body: &[u8]) -> bool {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return true;
    };
    match fields.get("status") {
        Some(Value::Bool(status)) => *status,
        Some(Value::Number(status)) => status.as_f64() != Some(0.0),
        _ => true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 邀请中报告的应用包名。
    pub package: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 车机在该地址与端口上等待邀请，端口通常是 [`PORT`]。它尚未接入时立即邀请，此后每隔一段时间再次邀请，
    /// 直到它接入。
    Invite { car: SocketAddr },
    /// 车机已接入：不再邀请。
    Joined,
    /// 车机建立的连接已断开：重新邀请。
    Left,
    /// 车机已不在该地址：不再邀请，直到再次给出地址。
    Withdraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// 车机应答了一次邀请。
    Invited,
    /// 一次邀请未成功。
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 邀请端口无法连接，或时限之内未能建立连接。
    Unreachable,
    /// 连接已建立，但时限之内没有应答，或车机未应答就断开。
    Unanswered,
    /// 车机写明了拒绝，或应答的不是邀请的应答。
    Refused,
}

/// 一次邀请的进度。
enum Attempt {
    /// 未在邀请。`at` 是下一次邀请的时刻；无需邀请时为 `None`。
    Resting { at: Option<Instant> },
    /// 正在连接邀请端口。
    Dialing {
        request: ConnectRequest,
        until: Instant,
    },
    /// 邀请已加入发送队列，等待应答。
    Asking {
        conn: ConnId,
        decoder: business::Decoder,
        outbox: Segments,
        until: Instant,
    },
}

/// 邀请车机反向连接的状态机。
pub struct Inviter {
    settings: Settings,
    outputs: VecDeque<OutputOf<Inviter>>,
    car: Option<SocketAddr>,
    joined: bool,
    attempt: Attempt,
    /// 该时刻之前不邀请：车机刚离开。
    not_before: Option<Instant>,
    requests: u32,
}

impl Inviter {
    pub fn new(settings: Settings) -> Self {
        Inviter {
            settings,
            outputs: VecDeque::new(),
            car: None,
            joined: false,
            attempt: Attempt::Resting { at: None },
            not_before: None,
            requests: 0,
        }
    }

    fn below(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    /// 放弃当前的邀请：已建立的连接予以关闭；尚未建立的，在其建立时关闭。然后按当前状态重新安排下一次邀请。
    fn restart(&mut self, at: Instant) {
        if let Attempt::Asking { conn, .. } = self.attempt {
            self.below(Request::Close { conn });
        }
        self.rest(at);
    }

    /// 安排下一次邀请：有可邀请的车机且它尚未接入时，在 `at` 发出邀请，但不早于车机离开之后的间隔。
    fn rest(&mut self, at: Instant) {
        let wanted = self.car.is_some() && !self.joined;
        let at = wanted.then(|| self.not_before.map_or(at, |floor| floor.max(at)));
        self.attempt = Attempt::Resting { at };
    }

    fn fail(&mut self, now: Instant, failure: Failure) {
        self.report(Event::Failed(failure));
        self.rest(now + AGAIN_AFTER);
    }

    fn connected(&mut self, now: Instant, request: ConnectRequest, conn: ConnId) {
        if !matches!(self.attempt, Attempt::Dialing { request: current, .. } if current == request)
        {
            return self.below(Request::Close { conn });
        }
        let invitation = Packet {
            command: sys::INVITE,
            body: body(&self.settings.package),
            extra: 0,
        };
        let mut wire = BytesMut::new();
        let mut outbox = Segments::new();
        if business::encode(Kind::Business, &invitation, &mut wire).is_ok() {
            outbox.push(wire.freeze());
        }
        self.attempt = Attempt::Asking {
            conn,
            decoder: business::Decoder::new(Kind::Business),
            outbox,
            until: now + STEP_LIMIT,
        };
    }

    fn received(&mut self, now: Instant, from: ConnId, bytes: BytesMut) {
        let Attempt::Asking { conn, decoder, .. } = &mut self.attempt else {
            return;
        };
        if *conn != from {
            return;
        }
        decoder.push(bytes);
        let answer = match decoder.poll() {
            Ok(None) => return,
            Ok(Some(answer)) => Some(answer),
            Err(_) => None,
        };
        self.below(Request::Close { conn: from });
        match answer {
            Some(answer) if answer.command == sys::INVITE_ACK && accepts(&answer.body) => {
                self.report(Event::Invited);
                self.rest(now + AGAIN_AFTER);
            }
            _ => self.fail(now, Failure::Refused),
        }
    }

    /// 到达唤醒时刻的处理：到达邀请的时刻时建立连接；某一步等待超时时放弃本次邀请。
    fn advance(&mut self, now: Instant) {
        match self.attempt {
            Attempt::Resting { at: Some(at) } if now >= at => {
                let Some(car) = self.car else {
                    return;
                };
                self.requests = self.requests.wrapping_add(1);
                let request = ConnectRequest(self.requests);
                self.below(Request::Connect { request, to: car });
                self.attempt = Attempt::Dialing {
                    request,
                    until: now + STEP_LIMIT,
                };
            }
            Attempt::Dialing { until, .. } if now >= until => {
                self.fail(now, Failure::Unreachable);
            }
            Attempt::Asking { conn, until, .. } if now >= until => {
                self.below(Request::Close { conn });
                self.fail(now, Failure::Unanswered);
            }
            _ => {}
        }
    }
}

impl Machine for Inviter {
    type Down = Streams;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Invite { car }) => {
                if self.car != Some(car) {
                    self.car = Some(car);
                    self.restart(now);
                }
            }
            Input::Above(Command::Withdraw) => {
                self.car = None;
                self.restart(now);
            }
            Input::Above(Command::Joined) => {
                self.joined = true;
                self.restart(now);
            }
            Input::Above(Command::Left) => {
                self.joined = false;
                self.not_before = Some(now + COOLDOWN);
                if let Attempt::Resting { at } = self.attempt {
                    self.rest(at.unwrap_or(now));
                }
            }
            Input::Below(Notice::Connected { request, conn }) => self.connected(now, request, conn),
            Input::Below(Notice::ConnectFailed { request }) => {
                if matches!(self.attempt, Attempt::Dialing { request: current, .. } if current == request)
                {
                    self.fail(now, Failure::Unreachable);
                }
            }
            Input::Below(Notice::Data { conn, bytes }) => self.received(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => {
                if matches!(self.attempt, Attempt::Asking { conn: current, .. } if current == conn)
                {
                    self.fail(now, Failure::Unanswered);
                }
            }
            Input::Below(Notice::Accepted { .. }) | Input::Tick => {}
        }
        self.advance(now);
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
        if let Attempt::Asking { conn, outbox, .. } = &mut self.attempt {
            if *conn == lane {
                outbox.transfer(budget, out);
            }
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        match self.attempt {
            Attempt::Resting { at } => at,
            Attempt::Dialing { until, .. } | Attempt::Asking { until, .. } => Some(until),
        }
    }

    fn check(&self) -> Result<(), String> {
        let wanted = self.car.is_some() && !self.joined;
        let busy = !matches!(self.attempt, Attempt::Resting { at: None });
        if busy && !wanted {
            return Err(String::from("没有可邀请的车机，或车机已接入，却仍在邀请"));
        }
        if wanted && !busy {
            return Err(String::from(
                "有可邀请的车机且它尚未接入，却没有安排下一次邀请",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn inviter() -> Inviter {
        Inviter::new(Settings {
            package: String::from("org.example.box"),
        })
    }

    const CAR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1)), PORT);

    #[test]
    fn the_states_it_passes_through_satisfy_the_check() {
        let idle = inviter();
        let mut due = inviter();
        due.car = Some(CAR);
        due.attempt = Attempt::Resting {
            at: Some(Instant::ORIGIN),
        };
        let mut joined = inviter();
        joined.car = Some(CAR);
        joined.joined = true;

        for sound in [idle, due, joined] {
            assert_eq!(sound.check(), Ok(()));
        }
    }

    #[test]
    fn asking_with_no_car_to_ask_or_with_the_car_already_in_does_not_pass() {
        let mut nobody = inviter();
        nobody.attempt = Attempt::Resting {
            at: Some(Instant::ORIGIN),
        };
        let mut already_in = inviter();
        already_in.car = Some(CAR);
        already_in.joined = true;
        already_in.attempt = Attempt::Dialing {
            request: ConnectRequest(1),
            until: Instant::ORIGIN,
        };

        for broken in [nobody, already_in] {
            assert_eq!(
                broken.check(),
                Err(String::from("没有可邀请的车机，或车机已接入，却仍在邀请"))
            );
        }
    }

    #[test]
    fn a_car_waiting_to_be_asked_with_nothing_scheduled_does_not_pass() {
        let mut forgotten = inviter();
        forgotten.car = Some(CAR);

        assert_eq!(
            forgotten.check(),
            Err(String::from(
                "有可邀请的车机且它尚未接入，却没有安排下一次邀请"
            ))
        );
    }
}
