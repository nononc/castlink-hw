use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_types::attribute::MAX_VALUE;
use box_types::attribute::{central, peripheral, Central, Characteristic, Peripheral, Uuid};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Buf, BufMut, Bytes, BytesMut};

/// 未找到外设时，间隔该时长再次查找。
pub const RESCAN: Duration = Duration::from_millis(500);

/// 两个适配器之间的一项往来：一个字节的种类，两个字节的长度（大端），然后是内容。
/// 该格式只在这两个适配器之间使用。
#[derive(Debug, PartialEq, Eq)]
enum Op {
    /// 外设在中心接入之后交出的内容：服务、单次写入的字节数上限、服务下的特征。
    Listing {
        service: Uuid,
        limit: usize,
        characteristics: Vec<Characteristic>,
    },
    Subscribe(Uuid),
    Subscribed,
    Write(Uuid, BytesMut),
    Written,
    Notify(Uuid, BytesMut),
}

const LISTING: u8 = 1;
const SUBSCRIBE: u8 = 2;
const SUBSCRIBED: u8 = 3;
const WRITE: u8 = 4;
const WRITTEN: u8 = 5;
const NOTIFY: u8 = 6;

const HEADER: usize = 3;
const UUID: usize = 16;
const NOTIFIES: u8 = 1;
const WRITES: u8 = 2;
/// 内容的字节数上限。
const MAX_BODY: usize = UUID + MAX_VALUE;

fn uuid(body: &mut BytesMut) -> Option<Uuid> {
    (body.len() >= UUID).then(|| Uuid(body.get_u128()))
}

impl Op {
    fn encode(&self) -> Bytes {
        let mut body = BytesMut::new();
        let kind = match self {
            Op::Listing {
                service,
                limit,
                characteristics,
            } => {
                body.put_u128(service.0);
                body.put_u16(u16::try_from(*limit).unwrap_or(u16::MAX));
                for characteristic in characteristics {
                    body.put_u128(characteristic.uuid.0);
                    let notifies = if characteristic.notifies { NOTIFIES } else { 0 };
                    let writes = if characteristic.writes { WRITES } else { 0 };
                    body.put_u8(notifies | writes);
                }
                LISTING
            }
            Op::Subscribe(characteristic) => {
                body.put_u128(characteristic.0);
                SUBSCRIBE
            }
            Op::Subscribed => SUBSCRIBED,
            Op::Write(characteristic, value) => {
                body.put_u128(characteristic.0);
                body.put_slice(value);
                WRITE
            }
            Op::Written => WRITTEN,
            Op::Notify(characteristic, value) => {
                body.put_u128(characteristic.0);
                body.put_slice(value);
                NOTIFY
            }
        };
        let mut encoded = BytesMut::with_capacity(HEADER + body.len());
        encoded.put_u8(kind);
        encoded.put_u16(u16::try_from(body.len()).expect("内容的长度可用两个字节表示"));
        encoded.unsplit(body);
        encoded.freeze()
    }

    fn decode(kind: u8, mut body: BytesMut) -> Option<Op> {
        let op = match kind {
            LISTING => {
                let service = uuid(&mut body)?;
                let limit = usize::from((body.len() >= 2).then(|| body.get_u16())?);
                let mut characteristics = Vec::new();
                while !body.is_empty() {
                    let uuid = uuid(&mut body)?;
                    let flags = (!body.is_empty()).then(|| body.get_u8())?;
                    characteristics.push(Characteristic {
                        uuid,
                        notifies: flags & NOTIFIES != 0,
                        writes: flags & WRITES != 0,
                    });
                }
                Op::Listing {
                    service,
                    limit,
                    characteristics,
                }
            }
            SUBSCRIBE => Op::Subscribe(uuid(&mut body)?),
            WRITE => Op::Write(uuid(&mut body)?, body.split()),
            NOTIFY => Op::Notify(uuid(&mut body)?, body.split()),
            SUBSCRIBED => Op::Subscribed,
            WRITTEN => Op::Written,
            _ => return None,
        };
        body.is_empty().then_some(op)
    }
}

/// 连接上的字节不构成一项往来。
#[derive(Debug, PartialEq, Eq)]
struct Malformed;

#[derive(Default)]
struct Decoder {
    buffer: BytesMut,
}

impl Decoder {
    fn push(&mut self, bytes: BytesMut) {
        self.buffer.unsplit(bytes);
    }

    /// 已到齐的下一项往来。不足一项时为 `None`。
    ///
    /// 不构成一项往来时报错，已到达的字节随之丢弃，此后不再给出任何内容。
    fn next(&mut self) -> Option<Result<Op, Malformed>> {
        let [kind, high, low] = *self.buffer.first_chunk::<HEADER>()?;
        let length = usize::from(u16::from_be_bytes([high, low]));
        if length > MAX_BODY {
            self.buffer.clear();
            return Some(Err(Malformed));
        }
        if self.buffer.len() < HEADER + length {
            return None;
        }
        self.buffer.advance(HEADER);
        let body = self.buffer.split_to(length);
        let op = Op::decode(kind, body);
        if op.is_none() {
            self.buffer.clear();
        }
        Some(op.ok_or(Malformed))
    }
}

/// 一条已建立的连接：它的编号、已收到而尚未构成一项的字节、排队待发送的字节。
struct Wire {
    conn: ConnId,
    decoder: Decoder,
    outbox: Segments,
}

impl Wire {
    fn new(conn: ConnId) -> Self {
        Wire {
            conn,
            decoder: Decoder::default(),
            outbox: Segments::new(),
        }
    }

    fn send(&mut self, op: &Op) {
        self.outbox.push(op.encode());
    }
}

/// 把仿真中的一条连接作为低功耗蓝牙上的一条连接，中心一端。
///
/// 上层要求查找外设时，它连接 [`Advertiser`] 所等待的地址：连接失败，或连接到的不是所查找的服务时，均间隔 [`RESCAN`] 重试。
/// 连接断开、连接上的字节被改坏，对上层而言都是连接已断开。链路的时延与停滞因此对应蓝牙上的时延与停滞。
pub struct Scanner {
    outputs: VecDeque<OutputOf<Scanner>>,
    peer: SocketAddr,
    /// 上层正在查找或已经连接的服务。
    wanted: Option<Uuid>,
    /// 已发出而尚无结果的连接请求。
    dialing: Option<ConnectRequest>,
    requests: u32,
    wire: Option<Wire>,
    /// 外设已交出特征，上层已得知连接建立。
    listed: bool,
    rescan_at: Option<Instant>,
}

impl Scanner {
    /// `peer` 是 [`Advertiser`] 所在的地址及其等待的端口。
    pub fn new(peer: SocketAddr) -> Self {
        Scanner {
            outputs: VecDeque::new(),
            peer,
            wanted: None,
            dialing: None,
            requests: 0,
            wire: None,
            listed: false,
            rescan_at: None,
        }
    }

    fn dial(&mut self) {
        self.requests += 1;
        let request = ConnectRequest(self.requests);
        self.dialing = Some(request);
        self.rescan_at = None;
        self.outputs.push_back(Output::Below(Request::Connect {
            request,
            to: self.peer,
        }));
    }

    /// 放弃已建立的连接。上层已得知连接建立时，告知它连接已断开，并且不再查找；否则稍后重新查找。
    fn drop_wire(&mut self, now: Instant, close: bool) {
        let Some(wire) = self.wire.take() else {
            return;
        };
        if close {
            self.outputs
                .push_back(Output::Below(Request::Close { conn: wire.conn }));
        }
        if self.listed {
            self.listed = false;
            self.wanted = None;
            self.outputs
                .push_back(Output::Above(central::Notice::Disconnected(
                    central::Ending::Lost,
                )));
        } else if self.wanted.is_some() {
            self.rescan_at = Some(now + RESCAN);
        }
    }

    fn received(&mut self, now: Instant, op: Op) {
        let notice = match op {
            Op::Listing {
                service,
                limit,
                characteristics,
            } if !self.listed && self.wanted == Some(service) => {
                self.listed = true;
                central::Notice::Connected {
                    characteristics,
                    limit,
                }
            }
            Op::Subscribed if self.listed => central::Notice::Subscribed,
            Op::Written if self.listed => central::Notice::Written,
            Op::Notify(characteristic, value) if self.listed => central::Notice::Notified {
                characteristic,
                value,
            },
            _ => return self.drop_wire(now, true),
        };
        self.outputs.push_back(Output::Above(notice));
    }
}

impl Machine for Scanner {
    type Down = Streams;
    type Up = Central;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(central::Request::Connect { service }) => {
                if self.wanted.replace(service).is_none() {
                    self.dial();
                }
            }
            Input::Above(central::Request::Disconnect) => {
                self.wanted = None;
                self.listed = false;
                self.rescan_at = None;
                self.drop_wire(now, true);
            }
            Input::Above(central::Request::Subscribe { characteristic }) => {
                if let Some(wire) = self.wire.as_mut().filter(|_| self.listed) {
                    wire.send(&Op::Subscribe(characteristic));
                }
            }
            Input::Above(central::Request::Write {
                characteristic,
                value,
            }) => {
                if let Some(wire) = self.wire.as_mut().filter(|_| self.listed) {
                    wire.send(&Op::Write(characteristic, BytesMut::from(&value[..])));
                }
            }
            Input::Below(Notice::Connected { request, conn }) => {
                if self.dialing == Some(request) {
                    self.dialing = None;
                    self.wire = Some(Wire::new(conn));
                } else {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                }
            }
            Input::Below(Notice::ConnectFailed { request }) => {
                if self.dialing == Some(request) {
                    self.dialing = None;
                    self.rescan_at = self.wanted.map(|_| now + RESCAN);
                }
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                let Some(wire) = self.wire.as_mut().filter(|wire| wire.conn == conn) else {
                    return;
                };
                wire.decoder.push(bytes);
                while let Some(decoded) = self.wire.as_mut().and_then(|wire| wire.decoder.next()) {
                    match decoded {
                        Ok(op) => self.received(now, op),
                        Err(Malformed) => self.drop_wire(now, true),
                    }
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.wire.as_ref().is_some_and(|wire| wire.conn == conn) {
                    self.drop_wire(now, false);
                }
            }
            Input::Tick => {
                if self.rescan_at.is_some_and(|at| now >= at) && self.dialing.is_none() {
                    self.dial();
                }
            }
            Input::Below(Notice::Accepted { .. }) => {}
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
        if let Some(wire) = self.wire.as_mut().filter(|wire| wire.conn == lane) {
            wire.outbox.transfer(budget, out);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.rescan_at
    }
}

/// 把仿真中的一条连接作为低功耗蓝牙上的一条连接，外设一端。
///
/// 上层提供服务之后，它在一个端口上等待 [`Scanner`] 接入，连接建立时把服务与特征交给对方。
/// 已有一台中心接入时，再建立的连接被拒绝。中心订阅不存在的通知、写入不可写的特征，或连接上的字节被改坏时，
/// 连接到此结束。
pub struct Advertiser {
    outputs: VecDeque<OutputOf<Advertiser>>,
    port: u16,
    limit: usize,
    served: Option<(Uuid, Vec<Characteristic>)>,
    wire: Option<Wire>,
    /// 已接入的中心订阅了通知的特征。
    subscribed: Vec<Uuid>,
}

impl Advertiser {
    /// `port` 是等待中心接入的端口，`limit` 是告知中心的单次写入字节数上限。
    pub fn new(port: u16, limit: usize) -> Self {
        Advertiser {
            outputs: VecDeque::new(),
            port,
            limit,
            served: None,
            wire: None,
            subscribed: Vec::new(),
        }
    }

    fn drop_wire(&mut self, close: bool) {
        let Some(wire) = self.wire.take() else {
            return;
        };
        self.subscribed.clear();
        if close {
            self.outputs
                .push_back(Output::Below(Request::Close { conn: wire.conn }));
        }
        self.outputs
            .push_back(Output::Above(peripheral::Notice::Disconnected));
    }

    fn find(&self, uuid: Uuid) -> Option<Characteristic> {
        let (_, characteristics) = self.served.as_ref()?;
        characteristics
            .iter()
            .copied()
            .find(|characteristic| characteristic.uuid == uuid)
    }

    fn received(&mut self, op: Op) {
        let (notice, answer) = match op {
            Op::Subscribe(characteristic)
                if self
                    .find(characteristic)
                    .is_some_and(|found| found.notifies) =>
            {
                self.subscribed.push(characteristic);
                (
                    peripheral::Notice::Subscribed { characteristic },
                    Op::Subscribed,
                )
            }
            Op::Write(characteristic, value)
                if self.find(characteristic).is_some_and(|found| found.writes) =>
            {
                (
                    peripheral::Notice::Written {
                        characteristic,
                        value,
                    },
                    Op::Written,
                )
            }
            _ => return self.drop_wire(true),
        };
        if let Some(wire) = self.wire.as_mut() {
            wire.send(&answer);
        }
        self.outputs.push_back(Output::Above(notice));
    }
}

impl Machine for Advertiser {
    type Down = Streams;
    type Up = Peripheral;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(peripheral::Request::Serve {
                service,
                characteristics,
            }) => {
                if self.served.replace((service, characteristics)).is_none() {
                    self.outputs
                        .push_back(Output::Below(Request::Listen { port: self.port }));
                }
            }
            Input::Above(peripheral::Request::Notify {
                characteristic,
                value,
            }) => {
                if let Some(wire) = self
                    .wire
                    .as_mut()
                    .filter(|_| self.subscribed.contains(&characteristic))
                {
                    wire.send(&Op::Notify(characteristic, BytesMut::from(&value[..])));
                }
            }
            Input::Above(peripheral::Request::Disconnect) => {
                if let Some(wire) = self.wire.take() {
                    self.subscribed.clear();
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn: wire.conn }));
                }
            }
            Input::Below(Notice::Accepted { conn, .. }) => {
                let Some((service, characteristics)) =
                    self.served.clone().filter(|_| self.wire.is_none())
                else {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                    return;
                };
                let mut wire = Wire::new(conn);
                wire.send(&Op::Listing {
                    service,
                    limit: self.limit,
                    characteristics,
                });
                self.wire = Some(wire);
                self.outputs
                    .push_back(Output::Above(peripheral::Notice::Connected));
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                let Some(wire) = self.wire.as_mut().filter(|wire| wire.conn == conn) else {
                    return;
                };
                wire.decoder.push(bytes);
                while let Some(decoded) = self.wire.as_mut().and_then(|wire| wire.decoder.next()) {
                    match decoded {
                        Ok(op) => self.received(op),
                        Err(Malformed) => self.drop_wire(true),
                    }
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.wire.as_ref().is_some_and(|wire| wire.conn == conn) {
                    self.drop_wire(false);
                }
            }
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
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
        if let Some(wire) = self.wire.as_mut().filter(|wire| wire.conn == lane) {
            wire.outbox.transfer(budget, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_op() -> Vec<Op> {
        let one = Uuid(0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10);
        let two = Uuid(u128::MAX);
        vec![
            Op::Listing {
                service: one,
                limit: 182,
                characteristics: vec![
                    Characteristic {
                        uuid: one,
                        notifies: true,
                        writes: false,
                    },
                    Characteristic {
                        uuid: two,
                        notifies: false,
                        writes: true,
                    },
                ],
            },
            Op::Listing {
                service: two,
                limit: 0,
                characteristics: Vec::new(),
            },
            Op::Subscribe(one),
            Op::Subscribed,
            Op::Write(two, BytesMut::from(&b"abc"[..])),
            Op::Write(one, BytesMut::new()),
            Op::Written,
            Op::Notify(one, BytesMut::from(&[0u8; MAX_VALUE][..])),
        ]
    }

    #[test]
    fn every_op_comes_back_however_the_bytes_are_cut() {
        let ops = every_op();
        let stream: Vec<u8> = ops.iter().flat_map(|op| op.encode()).collect();
        for size in [1, 2, 3, 7, 64, stream.len()] {
            let mut decoder = Decoder::default();
            let mut decoded = Vec::new();
            for piece in stream.chunks(size) {
                decoder.push(BytesMut::from(piece));
                while let Some(op) = decoder.next() {
                    decoded.push(op.expect("每一项均符合格式"));
                }
            }
            assert_eq!(decoded, ops, "每 {size} 字节一段");
        }
    }

    #[test]
    fn bytes_that_are_not_an_op_are_refused() {
        let refused: [&[u8]; 8] = [
            &[0, 0, 0],
            &[7, 0, 0],
            &[SUBSCRIBED, 0, 1, 0],
            &[WRITTEN, 0, 1, 0],
            &[
                SUBSCRIBE, 0, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            &[WRITE, 0, 2, 0, 0],
            &[
                LISTING, 0, 17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
            &[NOTIFY, 0xFF, 0xFF],
        ];

        let following = Op::Subscribed.encode();
        for bytes in refused {
            let mut decoder = Decoder::default();
            decoder.push(BytesMut::from(bytes));
            decoder.push(BytesMut::from(&following[..]));
            assert_eq!(decoder.next(), Some(Err(Malformed)), "{bytes:02x?}");
            assert_eq!(decoder.next(), None, "{bytes:02x?}");
        }
        let mut listing = Op::Listing {
            service: Uuid(1),
            limit: 20,
            characteristics: vec![Characteristic {
                uuid: Uuid(2),
                notifies: true,
                writes: true,
            }],
        }
        .encode()
        .to_vec();
        listing.pop();
        listing[2] -= 1;
        let mut decoder = Decoder::default();
        decoder.push(BytesMut::from(&listing[..]));
        assert_eq!(decoder.next(), Some(Err(Malformed)));
    }
}
