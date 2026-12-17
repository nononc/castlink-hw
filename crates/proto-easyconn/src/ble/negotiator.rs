//! 向车机请求热点的状态机：转接盒在低功耗蓝牙上扮演手机。
//!
//! 下方是属性读写的中心一侧，上方是命令与事件。
//!
//! 一次协商的顺序：
//!
//! 1. 查找提供建网服务的车机并建立连接，按它提供的特征选定连接方式，订阅通知。
//! 2. 订阅成功之后等待 [`SETTLE`]，然后自报身份。车机在 [`INTRODUCTION_REPLY`] 之内应答它的能力，或只应答一个确认。
//! 3. 请求车机建网。车机应答仍在处理时，每隔 [`ASK_AGAIN`] 重新请求。
//! 4. 车机的应答归结为三种结果之一：连接车机的热点，网络已经连通，车机要连接手机的热点
//!    （上层随后用 [`Command::Offer`] 把热点交给它）。自连接建立起 [`WHOLE`] 之内没有结果时放弃。
//! 5. 得到结果之后保留连接，车机推送它在网络上的地址时上报。
//!
//! 一次协商结束（[`Event::Ended`]）时立即上报结果，连接则在对车机稳妥的时机才断开：
//!
//! - 连接建立之后至少保持 [`HOLD`]：车机在连接建立后不久会主动推送一条通知（[`BIND_NOTICE`]）。
//! - 断开之前没有尚未被接收的写入，且距最近一次读写已满 [`QUIET`]；为此至多多等待 [`CLOSE_WITHIN`]。
//! - 断开之后间隔 [`GAP`] 才重新连接。
//!
//! 各个时限取自 CastLink 的实现，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::time::Duration;

use box_types::attribute::central::{Ending, Notice, Request};
use box_types::attribute::{Central, Uuid};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::{Bytes, BytesMut};

use super::message::{AccessPoint, Answer, CarAddress, FromCar, FromPhone, Password};
use super::wire::{chunk, encode, wiring, Event as Reassembled, Reassembler, Wiring, SERVICE};

/// 通知订阅成功之后，间隔该时长才自报身份。
pub const SETTLE: Duration = Duration::from_secs(1);
/// 自报身份的写入完成之后，等待车机应答的最长时间。
pub const INTRODUCTION_REPLY: Duration = Duration::from_secs(6);
/// 自连接建立起，该时长之内没有结果时放弃。
pub const WHOLE: Duration = Duration::from_secs(30);
/// 车机应答仍在处理之后，间隔该时长重新请求。
pub const ASK_AGAIN: Duration = Duration::from_secs(1);
/// 连接建立之后至少保持该时长才断开。
pub const HOLD: Duration = Duration::from_secs(2);
/// 断开之前距最近一次读写须满该时长。
pub const QUIET: Duration = Duration::from_millis(500);
/// 一次协商结束之后，为等待读写停止至多多等待该时长。
pub const CLOSE_WITHIN: Duration = Duration::from_secs(2);
/// 断开之后间隔该时长才重新连接。
pub const GAP: Duration = Duration::from_secs(5);
/// 车机在连接建立后不久主动推送的一条通知。它不成帧，单独占一段。
pub const BIND_NOTICE: &[u8] = b"ftBindSuccess";

/// 报告给车机的身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 手机的种类。车机据此决定由哪一方开启热点：取 0 时车机要求连接手机的热点，取 1 时车机开启自身的热点。
    pub phone_type: i64,
    pub phone_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 开始一次协商：查找车机，建立连接，向它请求热点。正在查找或已连接时不起作用。
    Begin,
    /// 把手机的热点交给车机。只在 [`Event::WantsAccessPoint`] 之后有效。
    Offer(AccessPoint),
    /// 到此结束：不再查找；已连接时断开。
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 已与车机建立连接。
    Reached,
    /// 车机已开启热点：连接该热点。开放热点的密码为空。
    Join { ssid: String, password: Password },
    /// 车机声明网络已经连通。
    AlreadyUp,
    /// 车机要连接手机的热点。
    WantsAccessPoint,
    /// 车机在网络上的地址。
    Addresses(Vec<Ipv4Addr>),
    /// 本次协商已结束：没有结果，或得到结果之后连接已断开。
    Ended(Reason),
}

/// 一次协商结束的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 车机提供的特征无法构成可识别的连接方式，或车机未声明支持建网。
    Unsupported,
    /// 车机未放行。
    Refused,
    /// 车机提供的是无线直连，不是可按常规方式加入的热点。
    NotJoinable,
    /// 车机要求手机连接，却未给出热点的名称。
    Incomplete,
    /// 到达时限仍没有结果。
    TimedOut,
    /// 要发送给车机的内容一帧无法容纳。
    TooLong,
    /// 连接已断开。
    Lost,
    /// 车机要求先配对，而配对没有完成。
    Unpaired,
}

/// 一条连接上与断开时机有关的状态。
#[derive(Clone, Copy)]
struct Held {
    connected_at: Instant,
    /// 最近一次读写：写出的一段被接收，或收到一段。
    last_activity: Instant,
    /// 有一段已写出，尚未被接收。
    in_flight: bool,
}

impl Held {
    /// 一次协商在 `cap - CLOSE_WITHIN` 结束之后，连接最早可以断开的时刻。
    fn release_at(&self, cap: Instant) -> Instant {
        let quiet = if self.in_flight {
            cap
        } else {
            (self.last_activity + QUIET).min(cap)
        };
        quiet.max(self.connected_at + HOLD)
    }
}

/// 一次协商的进度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// 等待通知订阅成功。
    Subscribing,
    /// 通知已订阅，到 `until` 时自报身份。
    Settling { until: Instant },
    /// 已自报身份，等待车机应答。该写入完成之后才有时限。
    Introducing { reply_by: Option<Instant> },
    /// 已请求车机建网，等待它应答。车机应答仍在处理之后，`again` 是重新请求的时刻。
    Asking { again: Option<Instant> },
    /// 车机要连接手机的热点，等待上层提供。
    Wanting,
    /// 已得到结果。
    Settled,
}

/// 一次协商中与车机的往来。
struct Talk {
    wiring: Wiring,
    /// 单次写入的字节数上限。
    limit: usize,
    reassembler: Reassembler,
    /// 排队待写入的帧，每一帧是它在线上尚未写出的字节。不同的帧不合并在一段中写入。
    outbox: VecDeque<Bytes>,
    /// 到该时刻仍没有结果时放弃。得到结果之后为 `None`。
    deadline: Option<Instant>,
    phase: Phase,
}

/// 往来中的一步产生的后果。
enum Step {
    Nothing,
    Report(Event),
    Finish(Reason),
}

impl Talk {
    /// 把一条报文加入队列。
    fn queue(&mut self, message: &FromPhone) -> Step {
        let mut wire = BytesMut::new();
        if encode(&message.frame(), self.wiring.coding(), &mut wire).is_err() {
            return Step::Finish(Reason::TooLong);
        }
        self.outbox.push_back(wire.freeze());
        Step::Nothing
    }

    fn ask(&mut self) -> Step {
        self.phase = Phase::Asking { again: None };
        self.queue(&FromPhone::BuildNet)
    }

    fn settle(&mut self, phase: Phase, event: Event) -> Step {
        self.phase = phase;
        self.deadline = None;
        Step::Report(event)
    }

    /// 到达唤醒时刻时应处理的事项。
    fn tick(&mut self, now: Instant, settings: &Settings) -> Step {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            return Step::Finish(Reason::TimedOut);
        }
        match self.phase {
            Phase::Settling { until } if now >= until => {
                self.phase = Phase::Introducing { reply_by: None };
                self.queue(&FromPhone::ClientInfo {
                    phone_type: settings.phone_type,
                    phone_id: settings.phone_id.clone(),
                })
            }
            Phase::Introducing {
                reply_by: Some(reply_by),
            } if now >= reply_by => Step::Finish(Reason::TimedOut),
            Phase::Asking { again: Some(again) } if now >= again => self.ask(),
            _ => Step::Nothing,
        }
    }

    /// 车机发来一条报文。
    fn hear(&mut self, now: Instant, message: FromCar) -> Step {
        match (message, self.phase) {
            (FromCar::Addresses(addresses), _) => {
                let found: Vec<_> = addresses.iter().filter_map(CarAddress::ipv4).collect();
                if found.is_empty() {
                    Step::Nothing
                } else {
                    Step::Report(Event::Addresses(found))
                }
            }
            (FromCar::CarInfo(info), Phase::Introducing { .. }) if !info.supports_build_net() => {
                Step::Finish(Reason::Unsupported)
            }
            (FromCar::CarInfo(_) | FromCar::Acknowledged, Phase::Introducing { .. }) => self.ask(),
            (FromCar::BuildNet(reply), Phase::Asking { again }) => match reply.answer() {
                Answer::Pending => {
                    self.phase = Phase::Asking {
                        again: again.or(Some(now + ASK_AGAIN)),
                    };
                    Step::Nothing
                }
                Answer::Join { ssid, password } => {
                    self.settle(Phase::Settled, Event::Join { ssid, password })
                }
                Answer::AlreadyUp => self.settle(Phase::Settled, Event::AlreadyUp),
                Answer::WantsAccessPoint => self.settle(Phase::Wanting, Event::WantsAccessPoint),
                Answer::NotJoinable => Step::Finish(Reason::NotJoinable),
                Answer::Refused => Step::Finish(Reason::Refused),
                Answer::Incomplete => Step::Finish(Reason::Incomplete),
            },
            _ => Step::Nothing,
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let phase = match self.phase {
            Phase::Settling { until } => Some(until),
            Phase::Introducing { reply_by } => reply_by,
            Phase::Asking { again } => again,
            Phase::Subscribing | Phase::Wanting | Phase::Settled => None,
        };
        [self.deadline, phase].into_iter().flatten().min()
    }
}

enum State {
    /// 没有连接，也不在查找。`until` 之前不再连接。
    Resting { until: Instant },
    /// 正在查找车机。
    Searching,
    /// 已与车机建立连接：协商仍在进行，或已得到结果、连接保留。
    Linked { held: Held, talk: Talk },
    /// 一次协商已结束，连接在可以断开时断开。`cap` 是为等待读写停止至多等到的时刻。
    Releasing { held: Held, cap: Instant },
}

/// 向车机请求热点的状态机。
pub struct Negotiator {
    settings: Settings,
    outputs: VecDeque<OutputOf<Negotiator>>,
    state: State,
    /// 上层要求开始，而当前尚不能连接。
    wanted: bool,
}

impl Negotiator {
    pub fn new(settings: Settings) -> Self {
        Negotiator {
            settings,
            outputs: VecDeque::new(),
            state: State::Resting {
                until: Instant::ORIGIN,
            },
            wanted: false,
        }
    }

    fn report(&mut self, event: Event) {
        self.outputs.push_back(Output::Above(event));
    }

    fn request(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    fn apply(&mut self, now: Instant, step: Step) {
        match step {
            Step::Nothing => {}
            Step::Report(event) => self.report(event),
            Step::Finish(reason) => {
                self.report(Event::Ended(reason));
                self.release(now);
            }
        }
    }

    /// 一次协商结束：连接保留到可以断开时。
    fn release(&mut self, now: Instant) {
        if let State::Linked { held, .. } = &self.state {
            self.state = State::Releasing {
                held: *held,
                cap: now + CLOSE_WITHIN,
            };
        }
    }

    fn connected(&mut self, now: Instant, found: Option<Wiring>, limit: usize) {
        let held = Held {
            connected_at: now,
            last_activity: now,
            in_flight: false,
        };
        self.report(Event::Reached);
        let Some(wiring) = found else {
            self.report(Event::Ended(Reason::Unsupported));
            self.state = State::Releasing {
                held,
                cap: now + CLOSE_WITHIN,
            };
            return;
        };
        self.request(Request::Subscribe {
            characteristic: wiring.notify(),
        });
        self.state = State::Linked {
            held,
            talk: Talk {
                wiring,
                limit,
                reassembler: Reassembler::new(),
                outbox: VecDeque::new(),
                deadline: Some(now + WHOLE),
                phase: Phase::Subscribing,
            },
        };
    }

    fn notified(&mut self, now: Instant, characteristic: Uuid, value: &[u8]) {
        let (State::Linked { held, .. } | State::Releasing { held, .. }) = &mut self.state else {
            return;
        };
        held.last_activity = now;
        let State::Linked { talk, .. } = &mut self.state else {
            return;
        };
        if characteristic != talk.wiring.notify() || value == BIND_NOTICE {
            return;
        }
        let mut reassembled = Vec::new();
        talk.reassembler.receive(value, &mut reassembled);
        let coding = talk.wiring.coding();
        for event in reassembled {
            let Reassembled::Frame(frame) = event else {
                continue;
            };
            let Ok(message) = FromCar::read(frame, coding) else {
                continue;
            };
            let State::Linked { talk, .. } = &mut self.state else {
                return;
            };
            let step = talk.hear(now, message);
            self.apply(now, step);
        }
    }

    fn written(&mut self, now: Instant) {
        let (State::Linked { held, .. } | State::Releasing { held, .. }) = &mut self.state else {
            return;
        };
        held.in_flight = false;
        held.last_activity = now;
        if let State::Linked { talk, .. } = &mut self.state {
            if let (true, Phase::Introducing { reply_by: None }) =
                (talk.outbox.is_empty(), talk.phase)
            {
                talk.phase = Phase::Introducing {
                    reply_by: Some(now + INTRODUCTION_REPLY),
                };
            }
        }
    }

    fn disconnected(&mut self, now: Instant, ending: Ending) {
        let linked = matches!(self.state, State::Linked { .. });
        if !linked && !matches!(self.state, State::Releasing { .. }) {
            return;
        }
        self.state = State::Resting { until: now + GAP };
        if linked {
            self.report(Event::Ended(match ending {
                Ending::Lost => Reason::Lost,
                Ending::Unpaired => Reason::Unpaired,
            }));
        }
    }

    fn offer(&mut self, now: Instant, point: AccessPoint) {
        let State::Linked { talk, .. } = &mut self.state else {
            return;
        };
        if talk.phase != Phase::Wanting {
            return;
        }
        talk.phase = Phase::Settled;
        let step = talk.queue(&FromPhone::AccessPoint(point));
        self.apply(now, step);
    }

    /// 到达唤醒时刻时应处理的事项，以及在可以写入时写入下一段。
    fn advance(&mut self, now: Instant) {
        if let State::Linked { talk, .. } = &mut self.state {
            let step = talk.tick(now, &self.settings);
            self.apply(now, step);
        }
        match &mut self.state {
            State::Resting { until } if self.wanted && now >= *until => {
                self.wanted = false;
                self.state = State::Searching;
                self.request(Request::Connect { service: SERVICE });
            }
            State::Linked { held, talk } if !held.in_flight => {
                let Some(frame) = talk.outbox.front_mut() else {
                    return;
                };
                let value = frame.split_to(chunk(frame, talk.limit));
                if frame.is_empty() {
                    talk.outbox.pop_front();
                }
                held.in_flight = true;
                let characteristic = talk.wiring.write();
                self.request(Request::Write {
                    characteristic,
                    value,
                });
            }
            State::Releasing { held, cap } if now >= held.release_at(*cap) => {
                self.state = State::Resting { until: now + GAP };
                self.request(Request::Disconnect);
            }
            _ => {}
        }
    }
}

impl Machine for Negotiator {
    type Down = Central;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Command::Begin) => {
                self.wanted = matches!(self.state, State::Resting { .. } | State::Releasing { .. });
            }
            Input::Above(Command::Offer(point)) => self.offer(now, point),
            Input::Above(Command::End) => {
                self.wanted = false;
                if matches!(self.state, State::Searching) {
                    self.state = State::Resting { until: now };
                    self.request(Request::Disconnect);
                }
                self.release(now);
            }
            Input::Below(Notice::Connected {
                characteristics,
                limit,
            }) if matches!(self.state, State::Searching) => {
                self.connected(now, wiring(&characteristics), limit);
            }
            Input::Below(Notice::Subscribed) => {
                if let State::Linked { talk, .. } = &mut self.state {
                    if talk.phase == Phase::Subscribing {
                        talk.phase = Phase::Settling {
                            until: now + SETTLE,
                        };
                    }
                }
            }
            Input::Below(Notice::Written) => self.written(now),
            Input::Below(Notice::Notified {
                characteristic,
                value,
            }) => self.notified(now, characteristic, &value),
            Input::Below(Notice::Disconnected(ending)) => self.disconnected(now, ending),
            Input::Below(Notice::Connected { .. }) | Input::Tick => {}
        }
        self.advance(now);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        match &self.state {
            State::Resting { until } => self.wanted.then_some(*until),
            State::Searching => None,
            State::Linked { talk, .. } => talk.next_wake(),
            State::Releasing { held, cap } => Some(held.release_at(*cap)),
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.wanted && matches!(self.state, State::Searching | State::Linked { .. }) {
            return Err(String::from("已在查找或已连接，却仍记录有开始的要求"));
        }
        if let State::Linked { talk, .. } = &self.state {
            if talk.outbox.iter().any(Bytes::is_empty) {
                return Err(String::from("排队待写入的帧中有空帧"));
            }
            let settled = matches!(talk.phase, Phase::Wanting | Phase::Settled);
            if settled == talk.deadline.is_some() {
                return Err(String::from("得到结果之后不应有时限，没有结果时应有时限"));
            }
        }
        Ok(())
    }
}
