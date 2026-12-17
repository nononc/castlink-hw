//! 各组用例共用的状态机与场景。每组用例只用到其中一部分。
#![allow(dead_code)]

pub mod mux;

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Hostable, LinkProfile, Sim, Trace};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Control, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Passthrough, Segments, Stack,
    Strict, Supply,
};
use bytes::{Bytes, BytesMut};

pub const PORT: u16 = 7000;

pub fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 长度为 `len`、内容随位置变化的字节串。
pub fn pattern(len: usize) -> Bytes {
    let mut bytes = BytesMut::with_capacity(len);
    bytes.extend((0..len).map(pattern_byte));
    bytes.freeze()
}

pub fn pattern_byte(offset: usize) -> u8 {
    (offset % 251) as u8
}

/// 监听一个端口，把每条连接上收到的字节原样送回。
pub struct Echo {
    outputs: VecDeque<OutputOf<Echo>>,
    pending: BTreeMap<ConnId, VecDeque<Bytes>>,
    port: u16,
    /// 入站的各条连接的对端地址，按先后顺序。
    origins: Vec<SocketAddr>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EchoEvent {
    Opened(ConnId),
    PeerClosed(ConnId),
}

pub enum EchoCommand {
    StopListening,
    CloseAll,
}

impl Echo {
    pub fn new(port: u16) -> Self {
        Echo {
            outputs: VecDeque::from([Output::Below(Request::Listen { port })]),
            pending: BTreeMap::new(),
            port,
            origins: Vec::new(),
        }
    }

    pub fn open_connections(&self) -> usize {
        self.pending.len()
    }

    pub fn origins(&self) -> &[SocketAddr] {
        &self.origins
    }
}

impl Machine for Echo {
    type Down = Streams;
    type Up = Control<EchoCommand, EchoEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, from, .. }) => {
                self.pending.insert(conn, VecDeque::new());
                self.origins.push(from);
                self.outputs
                    .push_back(Output::Above(EchoEvent::Opened(conn)));
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                if let Some(queue) = self.pending.get_mut(&conn) {
                    queue.push_back(bytes.freeze());
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                self.pending.remove(&conn);
                self.outputs
                    .push_back(Output::Above(EchoEvent::PeerClosed(conn)));
            }
            Input::Above(EchoCommand::StopListening) => {
                self.outputs
                    .push_back(Output::Below(Request::Unlisten { port: self.port }));
            }
            Input::Above(EchoCommand::CloseAll) => {
                for conn in std::mem::take(&mut self.pending).into_keys() {
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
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
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Some(queue) = self.pending.get_mut(&conn) else {
            return;
        };
        match queue.front_mut() {
            None => {}
            Some(front) if front.len() > budget => out.push(front.split_to(budget)),
            Some(_) => out.extend(queue.pop_front()),
        }
    }
}

/// 连接到目标，发出一段数据，等待收回同样长度的数据。
pub struct Client {
    outputs: VecDeque<OutputOf<Client>>,
    target: SocketAddr,
    payload: Bytes,
    sent: usize,
    received: Vec<u8>,
    conn: Option<ConnId>,
    timeout: Duration,
    deadline: Option<Instant>,
    completed: bool,
    close_when_complete: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientEvent {
    Connected,
    Refused,
    Completed { intact: bool },
    TimedOut,
    PeerClosed { received: usize },
}

pub enum ClientCommand {
    Start,
    Close,
}

impl Client {
    pub fn new(target: SocketAddr, payload: Bytes) -> Self {
        Client {
            outputs: VecDeque::new(),
            target,
            payload,
            sent: 0,
            received: Vec::new(),
            conn: None,
            timeout: Duration::from_secs(30),
            deadline: None,
            completed: false,
            close_when_complete: true,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn keeping_the_connection_open(mut self) -> Self {
        self.close_when_complete = false;
        self
    }

    pub fn received(&self) -> &[u8] {
        &self.received
    }
}

impl Client {
    fn close(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn }));
        }
    }
}

impl Machine for Client {
    type Down = Streams;
    type Up = Control<ClientCommand, ClientEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(ClientCommand::Start) => {
                self.outputs.push_back(Output::Below(Request::Connect {
                    request: ConnectRequest(1),
                    to: self.target,
                }));
                self.deadline = Some(now + self.timeout);
            }
            Input::Above(ClientCommand::Close) => {
                self.close();
                self.deadline = None;
            }
            Input::Below(Notice::Connected { conn, .. }) => {
                self.conn = Some(conn);
                self.outputs
                    .push_back(Output::Above(ClientEvent::Connected));
            }
            Input::Below(Notice::ConnectFailed { .. }) => {
                self.deadline = None;
                self.outputs.push_back(Output::Above(ClientEvent::Refused));
            }
            Input::Below(Notice::Data { bytes, .. }) => {
                self.received.extend_from_slice(&bytes);
                if !self.completed && self.received.len() >= self.payload.len() {
                    self.completed = true;
                    self.deadline = None;
                    self.outputs
                        .push_back(Output::Above(ClientEvent::Completed {
                            intact: self.received == self.payload,
                        }));
                    if self.close_when_complete {
                        self.close();
                    }
                }
            }
            Input::Below(Notice::Closed { .. }) => {
                self.conn = None;
                self.deadline = None;
                self.outputs
                    .push_back(Output::Above(ClientEvent::PeerClosed {
                        received: self.received.len(),
                    }));
            }
            Input::Tick => {
                if self.deadline.is_some_and(|deadline| now >= deadline) {
                    self.deadline = None;
                    self.outputs.push_back(Output::Above(ClientEvent::TimedOut));
                    self.close();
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
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.conn != Some(conn) {
            return;
        }
        let end = self.payload.len().min(self.sent + budget);
        out.push(self.payload.slice(self.sent..end));
        self.sent = end;
    }

    fn next_wake(&self) -> Option<Instant> {
        self.deadline
    }
}

/// 监听一个端口，向接入的对端持续发送 [`pattern_byte`] 序列。
pub struct Source {
    outputs: VecDeque<OutputOf<Source>>,
    conn: Option<ConnId>,
    handed_out: usize,
    largest_budget: usize,
}

impl Source {
    pub fn new(port: u16) -> Self {
        Source {
            outputs: VecDeque::from([Output::Below(Request::Listen { port })]),
            conn: None,
            handed_out: 0,
            largest_budget: 0,
        }
    }

    /// 已经交给运行环境的字节数。
    pub fn handed_out(&self) -> usize {
        self.handed_out
    }

    pub fn largest_budget(&self) -> usize {
        self.largest_budget
    }
}

impl Machine for Source {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => self.conn = Some(conn),
            Input::Below(Notice::Closed { .. }) => self.conn = None,
            _ => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        if self.conn != Some(conn) {
            return;
        }
        self.largest_budget = self.largest_budget.max(budget);
        let len = budget.min(4096);
        let mut bytes = BytesMut::with_capacity(len);
        bytes.extend((self.handed_out..self.handed_out + len).map(pattern_byte));
        self.handed_out += len;
        out.push(bytes.freeze());
    }
}

/// 连接到 [`Source`]，核对收到的字节是否按序、无缺失。
pub struct Sink {
    outputs: VecDeque<OutputOf<Sink>>,
    target: SocketAddr,
    received: usize,
    in_order: bool,
    closed: bool,
}

impl Sink {
    pub fn new(target: SocketAddr) -> Self {
        Sink {
            outputs: VecDeque::new(),
            target,
            received: 0,
            in_order: true,
            closed: false,
        }
    }

    pub fn received(&self) -> usize {
        self.received
    }

    pub fn in_order(&self) -> bool {
        self.in_order
    }

    pub fn closed(&self) -> bool {
        self.closed
    }
}

impl Machine for Sink {
    type Down = Streams;
    type Up = Control<(), ()>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(()) => self.outputs.push_back(Output::Below(Request::Connect {
                request: ConnectRequest(1),
                to: self.target,
            })),
            Input::Below(Notice::Data { bytes, .. }) => {
                for byte in bytes.iter() {
                    if *byte != pattern_byte(self.received) {
                        self.in_order = false;
                    }
                    self.received += 1;
                }
            }
            Input::Below(Notice::Closed { .. }) => self.closed = true,
            _ => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 监听一个端口，接受连接后既不发送也不关闭。`closing` 为真时接受后立即关闭。
pub struct Mute {
    outputs: VecDeque<OutputOf<Mute>>,
    closing: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MuteEvent {
    PeerClosed,
}

impl Mute {
    pub fn new(port: u16) -> Self {
        Mute {
            outputs: VecDeque::from([Output::Below(Request::Listen { port })]),
            closing: false,
        }
    }

    pub fn closing_at_once(mut self) -> Self {
        self.closing = true;
        self
    }
}

impl Machine for Mute {
    type Down = Streams;
    type Up = Control<(), MuteEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) if self.closing => {
                self.outputs
                    .push_back(Output::Below(Request::Close { conn }));
            }
            Input::Below(Notice::Closed { .. }) => {
                self.outputs.push_back(Output::Above(MuteEvent::PeerClosed));
            }
            _ => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 只有一个定时器的状态机。
#[derive(Default)]
pub struct Alarm {
    outputs: VecDeque<OutputOf<Alarm>>,
    alarm: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AlarmEvent {
    Fired(Instant),
}

pub enum AlarmCommand {
    Set(Instant),
    Clear,
}

impl Machine for Alarm {
    type Down = Streams;
    type Up = Control<AlarmCommand, AlarmEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(AlarmCommand::Set(at)) => self.alarm = Some(at),
            Input::Above(AlarmCommand::Clear) => self.alarm = None,
            Input::Tick => {
                self.alarm = None;
                self.outputs
                    .push_back(Output::Above(AlarmEvent::Fired(now)));
            }
            Input::Below(_) => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.alarm
    }
}

/// 同时打开若干条连接，在每条上发出一段各不相同的数据，等待原样收回后关闭。
pub struct Fanout {
    outputs: VecDeque<OutputOf<Fanout>>,
    target: SocketAddr,
    flows: Vec<Flow>,
    by_conn: BTreeMap<ConnId, usize>,
}

struct Flow {
    payload: Bytes,
    sent: usize,
    received: Vec<u8>,
    finished: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FanoutEvent {
    Refused { flow: usize },
    Completed { flow: usize, intact: bool },
    PeerClosed { flow: usize },
    AllCompleted,
}

impl Fanout {
    pub fn new(target: SocketAddr, flows: usize, len: usize) -> Self {
        let flows = (0..flows)
            .map(|flow| {
                let mut payload = BytesMut::with_capacity(len);
                payload.extend((0..len).map(|offset| pattern_byte(offset * (flow + 2) + flow)));
                Flow {
                    payload: payload.freeze(),
                    sent: 0,
                    received: Vec::new(),
                    finished: false,
                }
            })
            .collect();
        Fanout {
            outputs: VecDeque::new(),
            target,
            flows,
            by_conn: BTreeMap::new(),
        }
    }
}

impl Machine for Fanout {
    type Down = Streams;
    type Up = Control<(), FanoutEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(()) => {
                for flow in 0..self.flows.len() {
                    self.outputs.push_back(Output::Below(Request::Connect {
                        request: ConnectRequest(flow as u32),
                        to: self.target,
                    }));
                }
            }
            Input::Below(Notice::Connected { request, conn }) => {
                self.by_conn.insert(conn, request.0 as usize);
            }
            Input::Below(Notice::ConnectFailed { request }) => {
                self.outputs.push_back(Output::Above(FanoutEvent::Refused {
                    flow: request.0 as usize,
                }));
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                let Some(&index) = self.by_conn.get(&conn) else {
                    return;
                };
                let flow = &mut self.flows[index];
                flow.received.extend_from_slice(&bytes);
                if flow.received.len() < flow.payload.len() {
                    return;
                }
                flow.finished = true;
                let intact = flow.received == flow.payload;
                self.by_conn.remove(&conn);
                self.outputs
                    .push_back(Output::Above(FanoutEvent::Completed {
                        flow: index,
                        intact,
                    }));
                self.outputs
                    .push_back(Output::Below(Request::Close { conn }));
                if self.flows.iter().all(|flow| flow.finished) {
                    self.outputs
                        .push_back(Output::Above(FanoutEvent::AllCompleted));
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if let Some(flow) = self.by_conn.remove(&conn) {
                    self.outputs
                        .push_back(Output::Above(FanoutEvent::PeerClosed { flow }));
                }
            }
            Input::Below(Notice::Accepted { .. }) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Some(&index) = self.by_conn.get(&conn) else {
            return;
        };
        let flow = &mut self.flows[index];
        let end = flow.payload.len().min(flow.sent + budget);
        out.push(flow.payload.slice(flow.sent..end));
        flow.sent = end;
    }
}

/// 把求和交给运行环境计算，其间正常应答。
#[derive(Default)]
pub struct Worker {
    outputs: VecDeque<OutputOf<Worker>>,
    next_id: u32,
}

pub enum WorkerCommand {
    Sum(Vec<u32>),
    Ping,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WorkerEvent {
    Started { id: u32 },
    Summed { id: u32, total: u64 },
    Pong,
}

pub struct Sum {
    id: u32,
    values: Vec<u32>,
}

impl Job for Sum {
    type Done = (u32, u64);

    fn run(self) -> (u32, u64) {
        let total = self.values.iter().map(|value| u64::from(*value)).sum();
        (self.id, total)
    }
}

impl Machine for Worker {
    type Down = Streams;
    type Up = Control<WorkerCommand, WorkerEvent>;
    type Job = Sum;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(WorkerCommand::Sum(values)) => {
                let id = self.next_id;
                self.next_id += 1;
                self.outputs
                    .push_back(Output::Above(WorkerEvent::Started { id }));
                self.outputs.push_back(Output::Job(Sum { id, values }));
            }
            Input::Above(WorkerCommand::Ping) => {
                self.outputs.push_back(Output::Above(WorkerEvent::Pong));
            }
            Input::Done((id, total)) => {
                self.outputs
                    .push_back(Output::Above(WorkerEvent::Summed { id, total }));
            }
            Input::Below(_) | Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 在状态机之下垫入一层不做任何处理的链路，两层各包一层次序检查。
pub type Padded<M> = Stack<Strict<Passthrough<Streams>>, Strict<M>>;

pub fn pad<M: Machine<Down = Streams>>(machine: M) -> Padded<M> {
    Stack::new(
        Strict::named("垫层", Passthrough::new()),
        Strict::named("上层", machine),
    )
}

/// 种子为 42 时 [`exchange`] 的摘要。任何目标平台上都必须得到该值。
pub const DIGEST_FOR_SEED_42: u64 = 0x9714_ADF8_9263_1C38;

/// 两个客户端先后与同一个回显服务端收发数据。链路带抖动，并把数据拆成小块。
///
/// `echo` 与 `client` 决定服务端与客户端以何种形式加入仿真，例如在其下垫入其他层。
pub fn exchange<E, C>(seed: u64, echo: impl Fn(Echo) -> E, client: impl Fn(Client) -> C) -> Trace
where
    E: Hostable<Up = <Echo as Machine>::Up>,
    C: Hostable<Up = <Client as Machine>::Up>,
{
    let mut sim = Sim::new(seed);
    sim.set_default_profile(LinkProfile {
        latency: Duration::from_millis(3),
        jitter: Duration::from_millis(2),
        max_chunk: 97,
        window: 4096,
    });
    let server = sim.add_node("server", echo(Echo::new(PORT)));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let first = sim.add_node("first", client(Client::new(address, pattern(5_000))));
    let second = sim.add_node("second", client(Client::new(address, pattern(12_345))));
    let alarm = sim.add_node("alarm", Alarm::default());

    sim.command(alarm, AlarmCommand::Set(at(40)));
    sim.command(first, ClientCommand::Start);
    sim.run_until(at(7));
    sim.command(second, ClientCommand::Start);
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    let completed = [
        ClientEvent::Connected,
        ClientEvent::Completed { intact: true },
    ];
    assert_eq!(sim.take_events(first), completed);
    assert_eq!(sim.take_events(second), completed);
    assert_eq!(sim.census().links, 0);
    sim.trace().clone()
}

/// 收发途中先后发生：服务端停止监听、迟到的客户端被拒绝、链路复位、另一条连接由服务端关闭。
pub fn teardown<E, C>(seed: u64, echo: impl Fn(Echo) -> E, client: impl Fn(Client) -> C) -> Trace
where
    E: Hostable<Up = <Echo as Machine>::Up>,
    C: Hostable<Up = <Client as Machine>::Up>,
{
    let mut sim = Sim::new(seed);
    sim.set_default_profile(LinkProfile {
        latency: Duration::from_millis(20),
        jitter: Duration::from_millis(3),
        max_chunk: 300,
        window: 2_000,
    });
    let server = sim.add_node("server", echo(Echo::new(PORT)));
    let address = SocketAddr::new(sim.address(server.id()), PORT);
    let keep = |machine: Client| client(machine.keeping_the_connection_open());
    let first = sim.add_node("first", keep(Client::new(address, pattern(40_000))));
    let second = sim.add_node("second", keep(Client::new(address, pattern(40_000))));
    sim.command(first, ClientCommand::Start);
    sim.command(second, ClientCommand::Start);
    sim.run_for(Duration::from_millis(150));

    sim.command(server, EchoCommand::StopListening);
    let late = sim.add_node("late", client(Client::new(address, pattern(8))));
    sim.command(late, ClientCommand::Start);
    sim.run_for(Duration::from_millis(100));
    assert_eq!(sim.take_events(late), [ClientEvent::Refused]);

    let link = sim.links()[0].id;
    sim.reset_link(link);
    sim.command(server, EchoCommand::CloseAll);
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    for node in [first, second] {
        let events = sim.take_events(node);
        assert_eq!(events[0], ClientEvent::Connected);
        assert!(matches!(
            events.last(),
            Some(ClientEvent::PeerClosed { .. })
        ));
    }
    assert_eq!(sim.census(), box_sim::Census::default());
    sim.trace().clone()
}
