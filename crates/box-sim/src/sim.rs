use std::any::Any;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};
use std::fmt::Debug;
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_types::datagram;
use box_types::stream::{self, ConnId, ConnectRequest};
use box_types::{
    Boundary, DoneOf, Either, Input, Instant, Job, Machine, Never, NoticeOf, Output, RequestOf,
    Segments, Strict, Top,
};
use bytes::{Bytes, BytesMut};

use crate::net::{Full, Network};
use crate::rng::Rng;
use crate::trace::{checksum, Step, Trace};

/// 一轮驱动内允许状态机连续产生的动作数。超出即认定状态机无法收敛。
const SETTLE_ACTIONS: usize = 100_000;
/// 同一虚拟时刻允许处理的事件数。超出即认定仿真停滞在同一时刻。
const EVENTS_PER_INSTANT: u64 = 1_000_000;
/// 同一虚拟时刻允许唤醒同一个节点的次数。
const WAKES_PER_INSTANT: u32 = 1_000;
const MAX_NODES: usize = 254;
/// 节点时钟的快慢偏离仿真时间线的上限，以百万分之几计。
const MAX_CLOCK_PPM: u32 = 100_000;
/// [`Sim::harsh`] 中各节点时钟快慢的范围，以百万分之几计。
pub const HARSH_CLOCK_PPM: u32 = 500;

/// 节点编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(u32);

impl NodeId {
    pub fn index(self) -> u32 {
        self.0
    }

    #[cfg(test)]
    pub(crate) fn from_index(index: u32) -> Self {
        NodeId(index)
    }
}

/// 带状态机类型的节点句柄，由 [`Sim::add_node`] 返回。
pub struct Node<M> {
    id: NodeId,
    marker: PhantomData<fn() -> M>,
}

impl<M> Node<M> {
    pub fn id(self) -> NodeId {
        self.id
    }
}

impl<M> Clone for Node<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for Node<M> {}

/// 链路编号。一条链路对应两个节点之间的一条连接。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkId(u32);

impl LinkId {
    pub fn index(self) -> u32 {
        self.0
    }

    #[cfg(test)]
    pub(crate) fn from_index(index: u32) -> Self {
        LinkId(index)
    }
}

/// 链路的一端。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// 发起连接的一端。
    Initiator,
    /// 接受连接的一端。
    Acceptor,
}

impl End {
    fn index(self) -> usize {
        match self {
            End::Initiator => 0,
            End::Acceptor => 1,
        }
    }

    fn opposite(self) -> End {
        match self {
            End::Initiator => End::Acceptor,
            End::Acceptor => End::Initiator,
        }
    }
}

/// 链路的传输特性，两个方向相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkProfile {
    /// 单向时延。建立连接的每一步同样经历该时延。
    pub latency: Duration,
    /// 每块数据在时延之外附加的随机延迟的上限。附加延迟不改变到达的先后。
    pub jitter: Duration,
    /// 一次发送被拆成若干块到达，每块的长度在 1 到该值之间随机选取。
    pub max_chunk: usize,
    /// 单个方向上已发出而未到达的字节数上限。空余不足一块（`max_chunk`）时不向发送方索取数据。
    pub window: usize,
}

impl Default for LinkProfile {
    fn default() -> Self {
        LinkProfile {
            latency: Duration::from_millis(1),
            jitter: Duration::ZERO,
            max_chunk: 1460,
            window: 64 * 1024,
        }
    }
}

impl LinkProfile {
    /// [`sample`](LinkProfile::sample) 的取值范围内最不利的一组：时延与附加延迟最大，块长与窗口最小。
    pub const HARSHEST: LinkProfile = LinkProfile {
        latency: Duration::from_millis(50),
        jitter: Duration::from_millis(50),
        max_chunk: 1,
        window: 2 * 1024,
    };

    /// 从随机序列中抽取一组传输特性：时延 0.1 到 50 毫秒，附加延迟不超过时延，
    /// 块长 1 到 4096 字节，窗口 2 KiB 到 256 KiB 且不小于块长；三者均以较小的值居多。
    pub fn sample(rng: &mut Rng) -> LinkProfile {
        const LATENCY_SCALES: [u64; 4] = [900, 4_900, 19_900, 49_900];
        const CHUNK_SCALES: [u64; 4] = [8, 128, 1460, 4096];
        const WINDOW_SCALES: [u64; 4] = [2 * 1024, 14 * 1024, 62 * 1024, 254 * 1024];
        let latency_scale = pick(rng, LATENCY_SCALES);
        let latency = 100 + rng.below(latency_scale + 1);
        let jitter = rng.below(latency + 1);
        let chunk_scale = pick(rng, CHUNK_SCALES);
        let max_chunk = 1 + rng.below(chunk_scale) as usize;
        let window_scale = pick(rng, WINDOW_SCALES);
        let window = 2048 + rng.below(window_scale + 1) as usize;
        LinkProfile {
            latency: Duration::from_micros(latency),
            jitter: Duration::from_micros(jitter),
            max_chunk,
            window: window.max(max_chunk),
        }
    }

    fn validate(&self) {
        assert!(self.max_chunk >= 1, "max_chunk 至少为 1");
        assert!(self.window >= 1, "window 至少为 1");
    }
}

/// 数据报在途中的遭遇，对所有数据报相同。各种可能以千分之几计。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatagramProfile {
    pub latency: Duration,
    /// 每个数据报在时延之外附加的随机延迟的上限。附加延迟各不相同，到达的先后因此可能与发出的先后不同。
    pub jitter: Duration,
    /// 丢失的可能。
    pub loss: u16,
    /// 送达两份的可能。两份各自经历附加延迟与改坏。
    pub duplicate: u16,
    /// 被改坏一个字节的可能。
    pub garble: u16,
}

impl Default for DatagramProfile {
    fn default() -> Self {
        DatagramProfile {
            latency: Duration::from_millis(1),
            jitter: Duration::ZERO,
            loss: 0,
            duplicate: 0,
            garble: 0,
        }
    }
}

impl DatagramProfile {
    /// 从随机序列中抽取：时延 0.1 到 50 毫秒，附加延迟不超过时延，丢失不超过千分之五十，
    /// 重复不超过千分之二十，改坏不超过千分之十。
    pub fn sample(rng: &mut Rng) -> DatagramProfile {
        let link = LinkProfile::sample(rng);
        DatagramProfile {
            latency: link.latency,
            jitter: link.jitter,
            loss: rng.below(51) as u16,
            duplicate: rng.below(21) as u16,
            garble: rng.below(11) as u16,
        }
    }

    fn validate(&self) {
        for per_mille in [self.loss, self.duplicate, self.garble] {
            assert!(per_mille <= 1000, "可能性以千分之几计，不超过 1000");
        }
    }
}

fn pick(rng: &mut Rng, choices: [u64; 4]) -> u64 {
    choices[rng.below(4) as usize]
}

/// 新建的链路取得传输特性的方式。
enum Profiles {
    Fixed(LinkProfile),
    /// 每条链路各自从随机序列中抽取。
    Sampled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkInfo {
    pub id: LinkId,
    pub initiator: NodeId,
    pub acceptor: NodeId,
    /// 接受方监听的端口。
    pub port: u16,
}

/// 仿真当前占用的资源。场景结束后各项应回到零。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    pub listeners: usize,
    pub links: usize,
    pub bytes_in_flight: usize,
    pub pending_connects: usize,
    pub armed_wakes: usize,
    pub pending_jobs: usize,
    /// 各个部分绑定的收发数据报的端口数之和。
    pub bound: usize,
    pub datagrams_in_flight: usize,
}

/// 仿真能够承载的状态机：下方是仿真提供的边界（见 [`Network`]），上方只有命令与事件，没有可拉取的通道。
pub trait Hostable:
    Machine<Down: Network, Up: Boundary<Lane: Never, Request: 'static, Notice: Debug + 'static>>
    + 'static
{
}

impl<M> Hostable for M where
    M: Machine<Down: Network, Up: Boundary<Lane: Never, Request: 'static, Notice: Debug + 'static>>
        + 'static
{
}

fn ipv4(index: usize) -> Ipv4Addr {
    assert!(index < MAX_NODES, "节点数量超出上限");
    Ipv4Addr::new(192, 0, 2, (index + 1) as u8)
}

/// 状态机接受的命令的类型。
pub type CommandOf<M> = RequestOf<<M as Machine>::Up>;
/// 状态机上报的事件的类型。
pub type EventOf<M> = NoticeOf<<M as Machine>::Up>;

/// 状态机给出的一项动作，其中的事件与计算已由 [`Holder`] 收下。
enum Emitted {
    /// 向网络提出的要求，以及提出它的部分（见 [`Network`]）。
    Net(usize, RequestOf<Full>),
    /// 事件的 `Debug` 输出。
    Event(String),
    /// 计算的编号。
    Job(u64),
}

/// 节点自身的时钟。它相对仿真的时间线可以偏快或偏慢，状态机得到的时刻取自它。
#[derive(Clone, Copy)]
struct Clock {
    /// 仿真时间线上最近一次设定快慢的时刻。
    since: Instant,
    /// 该时刻该时钟的读数。
    reading: Instant,
    /// 每经过一百万个单位的时间，该时钟比仿真的时间线多走的单位数。
    ppm: i32,
}

const MILLION: u128 = 1_000_000;

impl Clock {
    const TRUE: Clock = Clock {
        since: Instant::ORIGIN,
        reading: Instant::ORIGIN,
        ppm: 0,
    };

    /// 每一百万个单位的时间内该时钟走过的单位数。
    fn pace(&self) -> u128 {
        (MILLION as i128 + i128::from(self.ppm)) as u128
    }

    /// 仿真的时间线到达 `at` 时该时钟的读数。
    fn read(&self, at: Instant) -> Instant {
        let elapsed = (at - self.since).as_nanos();
        self.reading + nanos(elapsed * self.pace() / MILLION)
    }

    /// 该时钟的读数达到 `reading` 时，仿真时间线上最早的时刻。
    fn reaches(&self, reading: Instant) -> Instant {
        let ahead = (reading - self.reading).as_nanos();
        self.since + nanos((ahead * MILLION).div_ceil(self.pace()))
    }

    /// 自 `at` 起改用新的快慢，读数从此刻的值继续递增。
    fn retune(&mut self, at: Instant, ppm: i32) {
        self.reading = self.read(at);
        self.since = at;
        self.ppm = ppm;
    }
}

fn nanos(count: u128) -> Duration {
    const PER_SECOND: u128 = 1_000_000_000;
    Duration::new((count / PER_SECOND) as u64, (count % PER_SECOND) as u32)
}

/// 仿真与节点上的状态机之间的一层。时刻一律按仿真的时间线给出，由 [`Holder`] 转换为节点自身时钟的读数。
trait Hosted {
    fn clock(&self) -> &Clock;
    fn clock_mut(&mut self) -> &mut Clock;
    fn deliver(&mut self, now: Instant, part: usize, notice: NoticeOf<Full>);
    fn tick(&mut self, now: Instant);
    fn command(&mut self, now: Instant, command: Box<dyn Any>);
    fn finish_job(&mut self, now: Instant, ticket: u64);
    fn poll_output(&mut self, now: Instant) -> Option<Emitted>;
    fn poll_transmit(
        &mut self,
        now: Instant,
        part: usize,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
    );
    fn next_wake(&self) -> Option<Instant>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

struct Holder<M: Machine> {
    machine: Strict<M>,
    clock: Clock,
    events: Vec<EventOf<M>>,
    /// 已计算完毕、尚未送回状态机的结果。
    finished: BTreeMap<u64, DoneOf<M>>,
    next_ticket: u64,
}

impl<M: Hostable> Hosted for Holder<M> {
    fn clock(&self) -> &Clock {
        &self.clock
    }

    fn clock_mut(&mut self) -> &mut Clock {
        &mut self.clock
    }

    fn deliver(&mut self, now: Instant, part: usize, notice: NoticeOf<Full>) {
        let Some(notice) = <M::Down as Network>::narrow(part, notice) else {
            panic!("仿真向状态机交付了它的下方边界上没有的报告");
        };
        self.machine
            .handle(self.clock.read(now), Input::Below(notice));
    }

    fn tick(&mut self, now: Instant) {
        self.machine.handle(self.clock.read(now), Input::Tick);
    }

    fn command(&mut self, now: Instant, command: Box<dyn Any>) {
        let command = command
            .downcast::<CommandOf<M>>()
            .expect("命令的类型由节点句柄保证");
        self.machine
            .handle(self.clock.read(now), Input::Above(*command));
    }

    fn finish_job(&mut self, now: Instant, ticket: u64) {
        let done = self
            .finished
            .remove(&ticket)
            .expect("计算的编号由仿真自行排定");
        self.machine.handle(self.clock.read(now), Input::Done(done));
    }

    fn poll_output(&mut self, now: Instant) -> Option<Emitted> {
        Some(match self.machine.poll_output(self.clock.read(now))? {
            Output::Below(request) => {
                let (part, request) = <M::Down as Network>::widen(request);
                Emitted::Net(part, request)
            }
            Output::Above(event) => {
                let text = format!("{event:?}");
                self.events.push(event);
                Emitted::Event(text)
            }
            Output::Job(job) => {
                let ticket = self.next_ticket;
                self.next_ticket += 1;
                self.finished.insert(ticket, job.run());
                Emitted::Job(ticket)
            }
        })
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        part: usize,
        conn: ConnId,
        budget: usize,
        out: &mut Segments,
    ) {
        if let Some(lane) = <M::Down as Network>::lane(part, conn) {
            self.machine
                .poll_transmit(self.clock.read(now), lane, budget, out, &mut Top);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        self.machine
            .next_wake()
            .map(|reading| self.clock.reaches(reading))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Slot {
    name: String,
    address: Ipv4Addr,
    machine: Box<dyn Hosted>,
    /// 监听中的端口，以及监听它的部分（见 [`Network`]）。
    listeners: BTreeMap<u16, usize>,
    /// 收发数据报的端口，以及绑定它的各个部分：一个端口可以由几个部分各自绑定。
    bound: BTreeSet<(u16, usize)>,
    /// 各个端口加入的多播组。多播组按端口加入，不区分是哪一个部分提出的。
    joined: BTreeSet<(u16, IpAddr)>,
    conns: BTreeMap<ConnId, Held>,
    next_conn: u32,
    wake: Option<Armed>,
    wakes_this_instant: u32,
    /// 该节点重新上电的次数。此前排定、须交付给它的状态机的事件凭它识别，重新上电之后不再交付。
    life: u32,
}

/// 节点上的一条连接。
#[derive(Clone, Copy)]
struct Held {
    link: LinkId,
    end: End,
    /// 建立该连接的部分。
    part: usize,
}

/// 已排定的唤醒。
#[derive(Clone, Copy)]
struct Armed {
    /// 状态机要求的时刻，已转换到仿真的时间线上。用于判断它的要求是否变化。
    requested: Instant,
    /// 实际唤醒的时刻：不早于排定时的当前时刻。
    at: Instant,
    sequence: u64,
}

struct Endpoint {
    node: NodeId,
    conn: ConnId,
    /// 该端的状态机仍持有该连接。
    open: bool,
}

enum Item {
    Chunk(Bytes),
    Fin,
}

/// 流向链路某一端的数据。
struct Flow {
    in_transit: VecDeque<Item>,
    bytes_in_flight: usize,
    last_arrival: Instant,
    stalled: bool,
    /// 停滞期间已到交付时刻而未交付的块数。
    held: usize,
    /// 每一块数据被改坏一个字节的可能，以千分之几计。
    garble: u16,
}

impl Flow {
    fn new(now: Instant) -> Self {
        Flow {
            in_transit: VecDeque::new(),
            bytes_in_flight: 0,
            last_arrival: now,
            stalled: false,
            held: 0,
            garble: 0,
        }
    }
}

struct Link {
    info: LinkInfo,
    profile: LinkProfile,
    ends: [Endpoint; 2],
    /// 下标与 [`End::index`] 一致：`toward[i]` 是流向 `ends[i]` 的数据。
    toward: [Flow; 2],
}

enum Action {
    Arrive {
        link: LinkId,
        toward: End,
    },
    ConnectArrive {
        from: Asker,
        to: SocketAddr,
        /// 该连接建立之后所用的传输特性。建立连接的每一步同样经历它的时延。
        profile: LinkProfile,
    },
    ConnectReply {
        to: Asker,
        link: Option<LinkId>,
    },
    JobDone {
        node: NodeId,
        ticket: u64,
        /// 交出该计算时节点是第几次上电。
        life: u32,
    },
    DatagramArrive {
        node: NodeId,
        port: u16,
        from: SocketAddr,
        payload: Bytes,
    },
}

/// 一次连接请求的出处：节点、其中提出请求的部分、该部分选取的请求编号，以及提出请求时节点是第几次上电。
#[derive(Clone, Copy)]
struct Asker {
    node: NodeId,
    part: usize,
    request: ConnectRequest,
    life: u32,
}

/// 下一件到达时刻的事件。
enum Due {
    Queued,
    Wake(NodeId),
}

struct Scheduled {
    at: Instant,
    sequence: u64,
    action: Action,
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.sequence == other.sequence
    }
}

impl Eq for Scheduled {}

impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Scheduled {
    /// 时刻较早的、同一时刻中先排入的位于堆顶。
    fn cmp(&self, other: &Self) -> Ordering {
        (other.at, other.sequence).cmp(&(self.at, self.sequence))
    }
}

/// 确定性仿真：在单个线程内驱动若干状态机，并模拟它们之间的连接。
///
/// 时间是虚拟的，只在处理事件时前进。全部随机量取自一个由种子决定的序列，
/// 因此相同的种子与相同的操作序列给出完全相同的经过（见 [`Trace::digest`]）。
pub struct Sim {
    now: Instant,
    sequence: u64,
    rng: Rng,
    slots: Vec<Slot>,
    links: BTreeMap<LinkId, Link>,
    next_link: u32,
    queue: BinaryHeap<Scheduled>,
    profiles: Profiles,
    job_delay: Duration,
    job_jitter: Duration,
    pending_connects: usize,
    pending_jobs: usize,
    datagrams: DatagramProfile,
    datagrams_in_flight: usize,
    /// 此后加入的节点，时钟的快慢在正负该值（百万分之几）之内抽取。零表示均与仿真的时间线一致。
    clock_spread: u32,
    trace: Trace,
    events_this_instant: u64,
    /// 拉取待发数据时反复使用的容器。
    scratch: Segments,
}

impl Sim {
    pub fn new(seed: u64) -> Self {
        Sim {
            now: Instant::ORIGIN,
            sequence: 0,
            rng: Rng::new(seed),
            slots: Vec::new(),
            links: BTreeMap::new(),
            next_link: 0,
            queue: BinaryHeap::new(),
            profiles: Profiles::Fixed(LinkProfile::default()),
            job_delay: Duration::from_millis(1),
            job_jitter: Duration::ZERO,
            pending_connects: 0,
            pending_jobs: 0,
            datagrams: DatagramProfile::default(),
            datagrams_in_flight: 0,
            clock_spread: 0,
            trace: Trace::default(),
            events_this_instant: 0,
            scratch: Segments::new(),
        }
    }

    /// 一切由种子决定的仿真：每条链路各自抽取传输特性，数据报在途中的遭遇也抽取，
    /// 各节点时钟的快慢在正负百万分之 [`HARSH_CLOCK_PPM`] 之内抽取，计算的结果经过 1 到 21 毫秒才送回。
    pub fn harsh(seed: u64) -> Self {
        let mut sim = Sim::new(seed);
        sim.sample_profiles();
        sim.sample_datagram_profile();
        sim.sample_clocks(HARSH_CLOCK_PPM);
        sim.set_job_delay(Duration::from_millis(1), Duration::from_millis(20));
        sim
    }

    pub fn now(&self) -> Instant {
        self.now
    }

    pub fn trace(&self) -> &Trace {
        &self.trace
    }

    /// 设定经过至多保留最近的项数，`0` 表示一项也不保留。不设定时为 [`DEFAULT_TRACE_LIMIT`](crate::DEFAULT_TRACE_LIMIT)。
    /// 摘要不受影响。
    pub fn set_trace_limit(&mut self, limit: usize) {
        self.trace.set_limit(limit);
    }

    /// 设定此后新建链路的传输特性。已有的链路不变。
    pub fn set_default_profile(&mut self, profile: LinkProfile) {
        profile.validate();
        self.profiles = Profiles::Fixed(profile);
    }

    /// 此后每条新建的链路各自抽取传输特性（见 [`LinkProfile::sample`]），抽取的结果由种子决定。
    pub fn sample_profiles(&mut self) {
        self.profiles = Profiles::Sampled;
    }

    /// 设定此后发出的数据报在途中的遭遇。
    pub fn set_datagram_profile(&mut self, profile: DatagramProfile) {
        profile.validate();
        self.datagrams = profile;
    }

    /// 抽取一组数据报在途中的遭遇（见 [`DatagramProfile::sample`]），抽取的结果由种子决定。
    pub fn sample_datagram_profile(&mut self) {
        self.datagrams = DatagramProfile::sample(&mut self.rng);
    }

    pub fn datagram_profile(&self) -> DatagramProfile {
        self.datagrams
    }

    fn next_profile(&mut self) -> LinkProfile {
        match self.profiles {
            Profiles::Fixed(profile) => profile,
            Profiles::Sampled => LinkProfile::sample(&mut self.rng),
        }
    }

    /// 设定状态机交出的计算送回结果所需的时长：固定的 `delay` 加上不超过 `jitter` 的随机时长。
    pub fn set_job_delay(&mut self, delay: Duration, jitter: Duration) {
        self.job_delay = delay;
        self.job_jitter = jitter;
    }

    /// 加入一个节点，并取出状态机构造时已排定的动作。
    pub fn add_node<M: Hostable>(&mut self, name: &str, machine: M) -> Node<M> {
        let address = ipv4(self.slots.len());
        let id = NodeId(self.slots.len() as u32);
        let mut clock = Clock::TRUE;
        if self.clock_spread > 0 {
            let spread = u64::from(self.clock_spread);
            let ppm = self.rng.below(2 * spread + 1) as i64 - spread as i64;
            clock.retune(self.now, ppm as i32);
        }
        self.slots.push(Slot {
            name: name.to_owned(),
            address,
            machine: Box::new(Holder {
                machine: Strict::named(name, machine),
                clock,
                events: Vec::new(),
                finished: BTreeMap::new(),
                next_ticket: 0,
            }),
            listeners: BTreeMap::new(),
            bound: BTreeSet::new(),
            joined: BTreeSet::new(),
            conns: BTreeMap::new(),
            next_conn: 0,
            wake: None,
            wakes_this_instant: 0,
            life: 0,
        });
        self.settle(id);
        Node {
            id,
            marker: PhantomData,
        }
    }

    /// 节点断电后立即重新上电：它的状态机换为 `machine`，并取出其构造时已排定的动作。
    ///
    /// 此前的状态机连同它尚未被取走的事件、排定的唤醒、尚未送回的计算一并失去；它监听的端口、收发数据报的端口
    /// 不再有效；它的各条连接上在途的数据丢弃，对端得知连接关闭——真实的对端要到它向重新上电的一方发送数据、
    /// 收到复位时才得知，此处不模拟其间的时延。节点的地址不变，它的时钟不受影响。
    /// 发往该节点、尚在途中的数据报仍然到达：新的状态机在相应的端口上收发数据报时会收到它们。
    pub fn power_cycle<M: Hostable>(&mut self, node: Node<M>, machine: M) {
        let id = node.id;
        self.trace.record(self.now, id, Step::PowerCycle);
        let links: Vec<LinkId> = self
            .links
            .values()
            .filter(|link| link.ends.iter().any(|end| end.node == id))
            .map(|link| link.info.id)
            .collect();
        // 先清除该节点自身的连接：复位链路时只有对端得知连接关闭。
        self.slot_mut(id).conns.clear();
        for link in links {
            self.reset_link(link);
        }
        let slot = self.slot_mut(id);
        slot.listeners.clear();
        slot.bound.clear();
        slot.joined.clear();
        slot.life += 1;
        slot.machine = Box::new(Holder {
            machine: Strict::named(&slot.name, machine),
            clock: *slot.machine.clock(),
            events: Vec::new(),
            finished: BTreeMap::new(),
            next_ticket: 0,
        });
        self.settle(id);
    }

    /// 节点自身时钟此刻的读数，即它的状态机此刻被调用时得到的时刻。
    pub fn clock(&self, node: NodeId) -> Instant {
        self.slot(node).machine.clock().read(self.now)
    }

    /// 设定节点的时钟相对仿真时间线的快慢：每经过一百万个单位的时间多走 `ppm` 个单位，负数表示偏慢。
    /// 读数从此刻的值继续递增。不设定时与仿真的时间线一致。
    pub fn set_clock_rate(&mut self, node: NodeId, ppm: i32) {
        assert!(
            ppm.unsigned_abs() <= MAX_CLOCK_PPM,
            "时钟的快慢不超过正负百万分之 {MAX_CLOCK_PPM}"
        );
        let now = self.now;
        self.slot_mut(node).machine.clock_mut().retune(now, ppm);
        self.rearm(node);
    }

    /// 此后加入的每个节点各自在正负 `within_ppm` 之内抽取时钟的快慢，抽取的结果由种子决定。
    pub fn sample_clocks(&mut self, within_ppm: u32) {
        assert!(
            within_ppm <= MAX_CLOCK_PPM,
            "时钟的快慢不超过正负百万分之 {MAX_CLOCK_PPM}"
        );
        self.clock_spread = within_ppm;
    }

    /// 节点的地址。其他节点以它为目标发起连接。
    pub fn address(&self, node: NodeId) -> IpAddr {
        IpAddr::V4(self.slot(node).address)
    }

    /// 第 `index` 个（从 0 起计）加入的节点的地址。地址只取决于加入的先后，在节点加入之前即可得知，
    /// 互相需要对方地址的状态机可以据此构造。
    pub fn nth_address(index: usize) -> IpAddr {
        IpAddr::V4(ipv4(index))
    }

    /// 向节点的状态机下达一条命令。
    pub fn command<M: Hostable>(&mut self, node: Node<M>, command: CommandOf<M>) {
        let now = self.now;
        self.trace.record(now, node.id, Step::Command);
        self.slot_mut(node.id)
            .machine
            .command(now, Box::new(command));
        self.settle(node.id);
    }

    /// 取走节点的状态机自上次调用以来上报的事件。
    pub fn take_events<M: Hostable>(&mut self, node: Node<M>) -> Vec<EventOf<M>> {
        let holder = self
            .slot_mut(node.id)
            .machine
            .as_any_mut()
            .downcast_mut::<Holder<M>>()
            .expect("状态机的类型由节点句柄保证");
        std::mem::take(&mut holder.events)
    }

    /// 查看节点的状态机。
    pub fn machine<M: Hostable>(&self, node: Node<M>) -> &M {
        self.slot(node.id)
            .machine
            .as_any()
            .downcast_ref::<Holder<M>>()
            .expect("状态机的类型由节点句柄保证")
            .machine
            .inner()
    }

    /// 处理到 `deadline` 为止的全部事件，并把虚拟时钟推进到 `deadline`。
    pub fn run_until(&mut self, deadline: Instant) {
        while let Some((at, due)) = self.next_due() {
            if at > deadline {
                break;
            }
            self.dispatch(at, due);
        }
        self.advance_to(deadline);
    }

    pub fn run_for(&mut self, duration: Duration) {
        self.run_until(self.now + duration);
    }

    /// 处理事件直到没有任何已排定的事件，或虚拟时间经过了 `limit`。
    ///
    /// 返回 `true` 表示已无事件可处理，此时虚拟时钟停在最后一个事件发生的时刻。
    pub fn run_until_quiet(&mut self, limit: Duration) -> bool {
        let deadline = self.now + limit;
        loop {
            match self.next_due() {
                None => return true,
                Some((at, _)) if at > deadline => {
                    self.advance_to(deadline);
                    return false;
                }
                Some((at, due)) => self.dispatch(at, due),
            }
        }
    }

    /// 现存的链路，按建立的先后排列。
    pub fn links(&self) -> Vec<LinkInfo> {
        self.links.values().map(|link| link.info).collect()
    }

    pub fn link_profile(&self, link: LinkId) -> LinkProfile {
        self.link(link).profile
    }

    pub fn set_link_profile(&mut self, link: LinkId, profile: LinkProfile) {
        profile.validate();
        self.link_mut(link).profile = profile;
    }

    /// 流向 `toward` 一端的数据已发出而未到达的字节数。
    pub fn bytes_in_flight(&self, link: LinkId, toward: End) -> usize {
        self.link(link).toward[toward.index()].bytes_in_flight
    }

    /// 复位链路：两端立即得知连接关闭，在途的数据丢弃。
    pub fn reset_link(&mut self, link: LinkId) {
        let Some(mut removed) = self.links.remove(&link) else {
            panic!("链路 {} 不存在", link.0);
        };
        let now = self.now;
        self.trace
            .record(now, removed.info.initiator, Step::LinkReset { link });
        let mut notified = Vec::new();
        for end in &mut removed.ends {
            if end.open {
                end.open = false;
                // 发起方的连接在应答送达之前尚未登记，此时由应答一步报告连接失败。
                if let Some(held) = self.slots[end.node.0 as usize].conns.remove(&end.conn) {
                    notified.push((end.node, held.part, end.conn));
                }
            }
        }
        for (node, part, conn) in notified {
            self.trace.record(now, node, Step::Closed { conn });
            let closed = stream::Notice::Closed { conn };
            self.slot_mut(node)
                .machine
                .deliver(now, part, Either::Left(closed));
            self.settle(node);
        }
    }

    /// 停止交付流向 `toward` 一端的数据。数据留在途中，发送方的窗口不再释放。
    pub fn stall(&mut self, link: LinkId, toward: End) {
        self.link_mut(link).toward[toward.index()].stalled = true;
    }

    /// 恢复交付。停滞期间已到交付时刻的数据立即按原有次序交付。
    pub fn resume(&mut self, link: LinkId, toward: End) {
        let flow = &mut self.link_mut(link).toward[toward.index()];
        flow.stalled = false;
        let held = std::mem::take(&mut flow.held);
        for _ in 0..held {
            self.schedule(self.now, Action::Arrive { link, toward });
        }
    }

    /// 此后流向 `toward` 一端的每一块数据，以千分之 `per_mille` 的可能被改坏一个字节；长度不变，
    /// 改动哪一个字节、改为何值由种子决定。真实的字节流不会如此，它用于检查状态机面对对端发来的任意字节时的表现。
    pub fn garble(&mut self, link: LinkId, toward: End, per_mille: u16) {
        assert!(per_mille <= 1000, "可能性以千分之几计，不超过 1000");
        self.link_mut(link).toward[toward.index()].garble = per_mille;
    }

    pub fn census(&self) -> Census {
        Census {
            listeners: self.slots.iter().map(|slot| slot.listeners.len()).sum(),
            links: self.links.len(),
            bytes_in_flight: self
                .links
                .values()
                .flat_map(|link| link.toward.iter())
                .map(|flow| flow.bytes_in_flight)
                .sum(),
            pending_connects: self.pending_connects,
            armed_wakes: self.slots.iter().filter(|slot| slot.wake.is_some()).count(),
            pending_jobs: self.pending_jobs,
            bound: self.slots.iter().map(|slot| slot.bound.len()).sum(),
            datagrams_in_flight: self.datagrams_in_flight,
        }
    }

    fn slot(&self, node: NodeId) -> &Slot {
        &self.slots[node.0 as usize]
    }

    fn slot_mut(&mut self, node: NodeId) -> &mut Slot {
        &mut self.slots[node.0 as usize]
    }

    fn link(&self, link: LinkId) -> &Link {
        self.links
            .get(&link)
            .unwrap_or_else(|| panic!("链路 {} 不存在", link.0))
    }

    fn link_mut(&mut self, link: LinkId) -> &mut Link {
        self.links
            .get_mut(&link)
            .unwrap_or_else(|| panic!("链路 {} 不存在", link.0))
    }

    fn schedule(&mut self, at: Instant, action: Action) {
        debug_assert!(at >= self.now);
        self.sequence += 1;
        self.queue.push(Scheduled {
            at,
            sequence: self.sequence,
            action,
        });
    }

    fn advance_to(&mut self, at: Instant) {
        if at > self.now {
            self.now = at;
            self.events_this_instant = 0;
            for slot in &mut self.slots {
                slot.wakes_this_instant = 0;
            }
        }
    }

    /// 下一件到达时刻的事件及其时刻。同一时刻的各事件按排定的先后顺序处理。
    fn next_due(&mut self) -> Option<(Instant, Due)> {
        // 链路已不存在的到达事件不再有任何作用，也不应推动时钟。
        while self.queue.peek().is_some_and(|scheduled| {
            matches!(scheduled.action, Action::Arrive { link, .. } if !self.links.contains_key(&link))
        }) {
            self.queue.pop();
        }
        let queued = self
            .queue
            .peek()
            .map(|scheduled| (scheduled.at, scheduled.sequence));
        let wake = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                slot.wake
                    .map(|armed| (armed.at, armed.sequence, NodeId(index as u32)))
            })
            .min();
        match (queued, wake) {
            (None, None) => None,
            (Some((at, _)), None) => Some((at, Due::Queued)),
            (None, Some((at, _, node))) => Some((at, Due::Wake(node))),
            (Some(queued), Some((at, sequence, node))) => {
                if (at, sequence) < queued {
                    Some((at, Due::Wake(node)))
                } else {
                    Some((queued.0, Due::Queued))
                }
            }
        }
    }

    fn dispatch(&mut self, at: Instant, due: Due) {
        self.advance_to(at);
        self.events_this_instant += 1;
        assert!(
            self.events_this_instant <= EVENTS_PER_INSTANT,
            "虚拟时钟停在 {:?} 不再前进：同一时刻的事件没有终止",
            self.now.since_origin()
        );
        match due {
            Due::Wake(node) => self.wake(node),
            Due::Queued => {
                let Some(scheduled) = self.queue.pop() else {
                    return;
                };
                match scheduled.action {
                    Action::Arrive { link, toward } => self.arrive(link, toward),
                    Action::ConnectArrive { from, to, profile } => {
                        self.connect_arrive(from, to, profile)
                    }
                    Action::ConnectReply { to, link } => self.connect_reply(to, link),
                    Action::JobDone { node, ticket, life } => self.job_done(node, ticket, life),
                    Action::DatagramArrive {
                        node,
                        port,
                        from,
                        payload,
                    } => self.datagram_arrive(node, port, from, payload),
                }
            }
        }
    }

    /// 取尽节点的动作与待发送的数据，直到状态机不再有动作，然后重新排定它的唤醒。
    fn settle(&mut self, node: NodeId) {
        let mut actions = 0;
        self.drain(node, &mut actions);
        loop {
            let mut progressed = false;
            let conns: Vec<ConnId> = self.slot(node).conns.keys().copied().collect();
            for conn in conns {
                while self.pull(node, conn) {
                    progressed = true;
                    self.count_action(node, &mut actions);
                }
            }
            // 每一轮拉取之后都再取一次动作，状态机收到下一项输入时动作总是已经取尽。
            progressed |= self.drain(node, &mut actions);
            if !progressed {
                break;
            }
        }
        self.rearm(node);
    }

    /// 取尽节点的动作并逐项执行。取到过动作时返回 `true`。
    fn drain(&mut self, node: NodeId, actions: &mut usize) -> bool {
        let now = self.now;
        let mut progressed = false;
        while let Some(output) = self.slot_mut(node).machine.poll_output(now) {
            progressed = true;
            self.count_action(node, actions);
            self.apply(node, output);
        }
        progressed
    }

    fn count_action(&self, node: NodeId, actions: &mut usize) {
        *actions += 1;
        assert!(
            *actions <= SETTLE_ACTIONS,
            "节点「{}」的状态机持续产生动作，无法收敛",
            self.slot(node).name
        );
    }

    /// 向状态机索取一次连接上的待发送数据。取到数据时返回 `true`。
    fn pull(&mut self, node: NodeId, conn: ConnId) -> bool {
        let Some(&Held {
            link: link_id,
            end,
            part,
        }) = self.slot(node).conns.get(&conn)
        else {
            return false;
        };
        let toward = end.opposite();
        let link = self.link(link_id);
        let profile = link.profile;
        let budget = profile
            .window
            .saturating_sub(link.toward[toward.index()].bytes_in_flight);
        // 空余不足一块时不索取数据，避免窗口被逐字节地填充。
        if budget < profile.max_chunk.min(profile.window) {
            return false;
        }
        let now = self.now;
        let mut segments = std::mem::take(&mut self.scratch);
        self.slot_mut(node)
            .machine
            .poll_transmit(now, part, conn, budget, &mut segments);
        let len = segments.bytes();
        if len > 0 {
            self.trace.record(
                now,
                node,
                Step::Sent {
                    conn,
                    len: len as u64,
                },
            );
            self.transmit(link_id, toward, segments.parts());
        }
        segments.clear();
        self.scratch = segments;
        len > 0
    }

    /// 把若干段字节当作连续的一串，拆成随机大小的块送上链路。
    fn transmit(&mut self, link_id: LinkId, toward: End, parts: &[Bytes]) {
        let profile = self.link(link_id).profile;
        let mut remaining: usize = parts.iter().map(Bytes::len).sum();
        let mut index = 0;
        let mut offset = 0;
        while remaining > 0 {
            let limit = profile.max_chunk.min(remaining) as u64;
            let size = 1 + self.rng.below(limit) as usize;
            let chunk = if parts[index].len() - offset >= size {
                let chunk = parts[index].slice(offset..offset + size);
                offset += size;
                chunk
            } else {
                let mut joined = BytesMut::with_capacity(size);
                while joined.len() < size {
                    let take = (size - joined.len()).min(parts[index].len() - offset);
                    joined.extend_from_slice(&parts[index][offset..offset + take]);
                    offset += take;
                    if offset == parts[index].len() && joined.len() < size {
                        index += 1;
                        offset = 0;
                    }
                }
                joined.freeze()
            };
            if offset == parts[index].len() {
                index += 1;
                offset = 0;
            }
            remaining -= size;
            let jitter_nanos = self.rng.below(profile.jitter.as_nanos() as u64 + 1);
            let earliest = self.now + profile.latency + Duration::from_nanos(jitter_nanos);
            let flow = &mut self.link_mut(link_id).toward[toward.index()];
            let arrival = earliest.max(flow.last_arrival);
            flow.last_arrival = arrival;
            flow.bytes_in_flight += chunk.len();
            flow.in_transit.push_back(Item::Chunk(chunk));
            self.schedule(
                arrival,
                Action::Arrive {
                    link: link_id,
                    toward,
                },
            );
        }
    }

    fn apply(&mut self, node: NodeId, output: Emitted) {
        let now = self.now;
        let (part, request) = match output {
            Emitted::Net(part, Either::Left(request)) => (part, request),
            Emitted::Net(part, Either::Right(request)) => {
                return self.datagram(node, part, request)
            }
            Emitted::Event(text) => return self.trace.record(now, node, Step::Event(text)),
            Emitted::Job(ticket) => {
                self.trace.record(now, node, Step::JobStarted { ticket });
                self.pending_jobs += 1;
                let jitter_nanos = self.rng.below(self.job_jitter.as_nanos() as u64 + 1);
                let at = now + self.job_delay + Duration::from_nanos(jitter_nanos);
                let life = self.slot(node).life;
                return self.schedule(at, Action::JobDone { node, ticket, life });
            }
        };
        match request {
            stream::Request::Listen { port } => {
                self.trace.record(now, node, Step::Listen { port });
                let slot = self.slot_mut(node);
                assert!(
                    slot.listeners.insert(port, part).is_none(),
                    "节点「{}」重复监听端口 {}",
                    slot.name,
                    port
                );
            }
            stream::Request::Unlisten { port } => {
                self.trace.record(now, node, Step::Unlisten { port });
                let slot = self.slot_mut(node);
                assert!(
                    slot.listeners.get(&port) == Some(&part),
                    "节点「{}」停止监听未在监听的端口 {}",
                    slot.name,
                    port
                );
                slot.listeners.remove(&port);
            }
            stream::Request::Connect { request, to } => {
                self.trace.record(now, node, Step::Connect { request, to });
                self.pending_connects += 1;
                let profile = self.next_profile();
                let life = self.slot(node).life;
                self.schedule(
                    now + profile.latency,
                    Action::ConnectArrive {
                        from: Asker {
                            node,
                            part,
                            request,
                            life,
                        },
                        to,
                        profile,
                    },
                );
            }
            stream::Request::Close { conn } => self.close(node, part, conn),
        }
    }

    fn datagram(&mut self, node: NodeId, part: usize, request: datagram::Request) {
        let now = self.now;
        match request {
            datagram::Request::Bind { port } => {
                self.trace.record(now, node, Step::Bound { port });
                let slot = self.slot_mut(node);
                assert!(
                    slot.bound.insert((port, part)),
                    "节点「{}」重复绑定端口 {}",
                    slot.name,
                    port
                );
            }
            datagram::Request::Unbind { port } => {
                self.trace.record(now, node, Step::Unbound { port });
                let slot = self.slot_mut(node);
                assert!(
                    slot.bound.remove(&(port, part)),
                    "节点「{}」解除未绑定的端口 {}",
                    slot.name,
                    port
                );
                // 该端口不再有任何部分绑定时，它加入的多播组一并退出。
                if !slot.bound.iter().any(|(bound, _)| *bound == port) {
                    slot.joined.retain(|(bound, _)| *bound != port);
                }
            }
            datagram::Request::Join { port, group } => {
                self.trace.record(now, node, Step::Joined { port, group });
                let slot = self.slot_mut(node);
                assert!(
                    slot.bound.contains(&(port, part)),
                    "节点「{}」在未绑定的端口 {} 上加入多播组",
                    slot.name,
                    port
                );
                assert!(
                    group.is_multicast(),
                    "节点「{}」加入的 {} 不是多播组",
                    slot.name,
                    group
                );
                slot.joined.insert((port, group));
            }
            datagram::Request::Send { port, to, payload } => {
                self.send_datagram(node, part, port, to, payload);
            }
        }
    }

    /// 以千分之 `per_mille` 的可能返回 `true`。可能为零时不动用随机序列。
    fn chance(&mut self, per_mille: u16) -> bool {
        per_mille > 0 && self.rng.below(1000) < u64::from(per_mille)
    }

    fn send_datagram(
        &mut self,
        node: NodeId,
        part: usize,
        port: u16,
        to: SocketAddr,
        payload: Bytes,
    ) {
        let now = self.now;
        let slot = self.slot(node);
        assert!(
            slot.bound.contains(&(port, part)),
            "节点「{}」从未绑定的端口 {} 发出数据报",
            slot.name,
            port
        );
        assert!(
            payload.len() <= datagram::MAX_PAYLOAD,
            "节点「{}」发出的数据报有 {} 字节，超出上限 {}",
            slot.name,
            payload.len(),
            datagram::MAX_PAYLOAD
        );
        let from = SocketAddr::new(IpAddr::V4(slot.address), port);
        let len = payload.len() as u64;
        self.trace
            .record(now, node, Step::DatagramSent { port, to, len });
        let profile = self.datagrams;
        if self.chance(profile.loss) {
            return self.trace.record(now, node, Step::DatagramLost { to });
        }
        // 发往多播组的，加入了该组的各个节点（包括发出的一方）各收到一份；途中的遭遇对各份相同，时延各自抽取。
        let targets: Vec<NodeId> = if to.ip().is_multicast() {
            let member = (to.port(), to.ip());
            let members = self.slots.iter().enumerate();
            let members = members.filter(|(_, slot)| slot.joined.contains(&member));
            members.map(|(index, _)| NodeId(index as u32)).collect()
        } else {
            self.node_at(to.ip()).into_iter().collect()
        };
        if targets.is_empty() {
            return;
        }
        let copies = if self.chance(profile.duplicate) {
            self.trace
                .record(now, node, Step::DatagramDuplicated { to });
            2
        } else {
            1
        };
        for _ in 0..copies {
            let mut payload = payload.clone();
            if !payload.is_empty() && self.chance(profile.garble) {
                let offset = self.rng.below(len);
                let mut damaged = BytesMut::from(&payload[..]);
                damaged[offset as usize] ^= 1 + self.rng.below(255) as u8;
                payload = damaged.freeze();
                self.trace
                    .record(now, node, Step::DatagramGarbled { to, offset });
            }
            for target in &targets {
                let jitter_nanos = self.rng.below(profile.jitter.as_nanos() as u64 + 1);
                self.datagrams_in_flight += 1;
                self.schedule(
                    now + profile.latency + Duration::from_nanos(jitter_nanos),
                    Action::DatagramArrive {
                        node: *target,
                        port: to.port(),
                        from,
                        payload: payload.clone(),
                    },
                );
            }
        }
    }

    fn datagram_arrive(&mut self, node: NodeId, port: u16, from: SocketAddr, payload: Bytes) {
        let now = self.now;
        self.datagrams_in_flight -= 1;
        let binders = self.slot(node).bound.range((port, 0)..=(port, usize::MAX));
        let parts: Vec<usize> = binders.map(|(_, part)| *part).collect();
        if parts.is_empty() {
            return self
                .trace
                .record(now, node, Step::DatagramUnclaimed { port });
        }
        self.trace.record(
            now,
            node,
            Step::DatagramReceived {
                port,
                from,
                len: payload.len() as u64,
                checksum: checksum(&payload),
            },
        );
        // 绑定该端口的各个部分各得一份，自左至右依次交付。
        for part in parts {
            self.slot_mut(node).machine.deliver(
                now,
                part,
                Either::Right(datagram::Notice::Received {
                    port,
                    from,
                    payload: BytesMut::from(&payload[..]),
                }),
            );
            self.settle(node);
        }
    }

    /// 地址为 `address` 的节点。
    fn node_at(&self, address: IpAddr) -> Option<NodeId> {
        self.slots
            .iter()
            .position(|slot| IpAddr::V4(slot.address) == address)
            .map(|index| NodeId(index as u32))
    }

    fn job_done(&mut self, node: NodeId, ticket: u64, life: u32) {
        let now = self.now;
        self.pending_jobs -= 1;
        // 交出该计算的状态机已随断电失去。
        if self.slot(node).life != life {
            return;
        }
        self.trace.record(now, node, Step::JobDone { ticket });
        self.slot_mut(node).machine.finish_job(now, ticket);
        self.settle(node);
    }

    fn close(&mut self, node: NodeId, part: usize, conn: ConnId) {
        let now = self.now;
        let slot = self.slot_mut(node);
        let held = slot.conns.get(&conn).filter(|held| held.part == part);
        let Some(&Held {
            link: link_id, end, ..
        }) = held
        else {
            panic!("节点「{}」关闭不存在的连接 {}", slot.name, conn.0);
        };
        slot.conns.remove(&conn);
        self.trace.record(now, node, Step::Close { conn });
        let toward = end.opposite();
        let link = self.link_mut(link_id);
        link.ends[end.index()].open = false;
        if !link.ends[toward.index()].open {
            self.links.remove(&link_id);
            return;
        }
        let latency = link.profile.latency;
        let flow = &mut link.toward[toward.index()];
        let arrival = (now + latency).max(flow.last_arrival);
        flow.last_arrival = arrival;
        flow.in_transit.push_back(Item::Fin);
        self.schedule(
            arrival,
            Action::Arrive {
                link: link_id,
                toward,
            },
        );
    }

    fn arrive(&mut self, link_id: LinkId, toward: End) {
        let now = self.now;
        let Some(link) = self.links.get_mut(&link_id) else {
            return;
        };
        let flow = &mut link.toward[toward.index()];
        if flow.stalled {
            flow.held += 1;
            return;
        }
        let Some(item) = flow.in_transit.pop_front() else {
            return;
        };
        let garble = u64::from(flow.garble);
        let receiver_node = link.ends[toward.index()].node;
        let receiver_conn = link.ends[toward.index()].conn;
        let receiver_open = link.ends[toward.index()].open;
        let sender_node = link.ends[toward.opposite().index()].node;
        let sender_open = link.ends[toward.opposite().index()].open;
        match item {
            Item::Chunk(chunk) => {
                flow.bytes_in_flight -= chunk.len();
                // 接收端已自行关闭连接时，在途的数据直接丢弃。
                let held = self.slot(receiver_node).conns.get(&receiver_conn).copied();
                if let Some(held) = held.filter(|_| receiver_open) {
                    let mut bytes = BytesMut::from(&chunk[..]);
                    if garble > 0 && self.rng.below(1000) < garble {
                        let offset = self.rng.below(bytes.len() as u64);
                        bytes[offset as usize] ^= 1 + self.rng.below(255) as u8;
                        let conn = receiver_conn;
                        self.trace
                            .record(now, receiver_node, Step::Garbled { conn, offset });
                    }
                    self.trace.record(
                        now,
                        receiver_node,
                        Step::Received {
                            conn: receiver_conn,
                            len: bytes.len() as u64,
                            checksum: checksum(&bytes),
                        },
                    );
                    self.slot_mut(receiver_node).machine.deliver(
                        now,
                        held.part,
                        Either::Left(stream::Notice::Data {
                            conn: receiver_conn,
                            bytes,
                        }),
                    );
                    self.settle(receiver_node);
                }
                if sender_open {
                    self.settle(sender_node);
                }
            }
            Item::Fin => {
                self.links.remove(&link_id);
                let held = self.slot_mut(receiver_node).conns.remove(&receiver_conn);
                if let Some(held) = held.filter(|_| receiver_open) {
                    self.trace.record(
                        now,
                        receiver_node,
                        Step::Closed {
                            conn: receiver_conn,
                        },
                    );
                    self.slot_mut(receiver_node).machine.deliver(
                        now,
                        held.part,
                        Either::Left(stream::Notice::Closed {
                            conn: receiver_conn,
                        }),
                    );
                    self.settle(receiver_node);
                }
            }
        }
    }

    fn connect_arrive(&mut self, from: Asker, to: SocketAddr, profile: LinkProfile) {
        let now = self.now;
        let accepting = self.node_at(to.ip()).and_then(|node| {
            let part = *self.slot(node).listeners.get(&to.port())?;
            Some((node, part))
        });
        let latency = profile.latency;
        let Some((acceptor, part)) = accepting else {
            self.schedule(
                now + latency,
                Action::ConnectReply {
                    to: from,
                    link: None,
                },
            );
            return;
        };

        let link_id = LinkId(self.next_link);
        self.next_link += 1;
        let initiator_conn = self.allocate_conn(from.node);
        let acceptor_conn = self.allocate_conn(acceptor);
        self.links.insert(
            link_id,
            Link {
                info: LinkInfo {
                    id: link_id,
                    initiator: from.node,
                    acceptor,
                    port: to.port(),
                },
                profile,
                ends: [
                    Endpoint {
                        node: from.node,
                        conn: initiator_conn,
                        open: true,
                    },
                    Endpoint {
                        node: acceptor,
                        conn: acceptor_conn,
                        open: true,
                    },
                ],
                // 流向发起方的数据不早于应答到达，链路特性此后无论如何改动均如此。
                toward: [Flow::new(now + latency), Flow::new(now)],
            },
        );
        // 应答先于接受方可能立即发出的数据或关闭排入，发起方因此总是先得知连接建立。
        self.schedule(
            now + latency,
            Action::ConnectReply {
                to: from,
                link: Some(link_id),
            },
        );
        self.slot_mut(acceptor).conns.insert(
            acceptor_conn,
            Held {
                link: link_id,
                end: End::Acceptor,
                part,
            },
        );
        self.trace.record(
            now,
            acceptor,
            Step::Accepted {
                port: to.port(),
                conn: acceptor_conn,
            },
        );
        // 发起方的端口不在仿真之内。
        let origin = SocketAddr::new(self.address(from.node), 0);
        self.slot_mut(acceptor).machine.deliver(
            now,
            part,
            Either::Left(stream::Notice::Accepted {
                port: to.port(),
                conn: acceptor_conn,
                from: origin,
            }),
        );
        self.settle(acceptor);
    }

    fn connect_reply(&mut self, to: Asker, link: Option<LinkId>) {
        let now = self.now;
        let Asker {
            node,
            part,
            request,
            life,
        } = to;
        self.pending_connects -= 1;
        // 提出请求的状态机已随断电失去：重新上电的一方没有该连接，对端随即得知连接关闭。
        if self.slot(node).life != life {
            if let Some(link) = link.filter(|link| self.links.contains_key(link)) {
                self.reset_link(link);
            }
            return;
        }
        let established = link.and_then(|link_id| {
            let link = self.links.get(&link_id)?;
            let end = &link.ends[End::Initiator.index()];
            end.open.then_some((link_id, end.conn))
        });
        let notice = match established {
            Some((link, conn)) => {
                let end = End::Initiator;
                self.slot_mut(node)
                    .conns
                    .insert(conn, Held { link, end, part });
                self.trace
                    .record(now, node, Step::Connected { request, conn });
                stream::Notice::Connected { request, conn }
            }
            None => {
                self.trace
                    .record(now, node, Step::ConnectFailed { request });
                stream::Notice::ConnectFailed { request }
            }
        };
        self.slot_mut(node)
            .machine
            .deliver(now, part, Either::Left(notice));
        self.settle(node);
    }

    fn allocate_conn(&mut self, node: NodeId) -> ConnId {
        let slot = self.slot_mut(node);
        let conn = ConnId(slot.next_conn);
        slot.next_conn += 1;
        conn
    }

    fn rearm(&mut self, node: NodeId) {
        let wanted = self.slot(node).machine.next_wake();
        let current = self.slot(node).wake.map(|armed| armed.requested);
        if wanted == current {
            return;
        }
        let armed = wanted.map(|requested| {
            self.sequence += 1;
            Armed {
                requested,
                at: requested.max(self.now),
                sequence: self.sequence,
            }
        });
        self.slot_mut(node).wake = armed;
    }

    fn wake(&mut self, node: NodeId) {
        let now = self.now;
        let slot = self.slot_mut(node);
        slot.wake = None;
        slot.wakes_this_instant += 1;
        assert!(
            slot.wakes_this_instant <= WAKES_PER_INSTANT,
            "节点「{}」反复要求立即唤醒，虚拟时钟无法前进",
            slot.name
        );
        self.trace.record(now, node, Step::Tick);
        self.slot_mut(node).machine.tick(now);
        self.settle(node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn happened(per_mille: u16, trials: u32) -> u32 {
        let mut sim = Sim::new(31);
        (0..trials).map(|_| u32::from(sim.chance(per_mille))).sum()
    }

    #[test]
    fn a_chance_of_nothing_never_happens_and_a_chance_of_everything_always_does() {
        assert_eq!(happened(0, 10_000), 0);
        assert_eq!(happened(1000, 10_000), 10_000);
    }

    #[test]
    fn a_chance_happens_about_as_often_as_it_says() {
        let rare = happened(1, 200_000);
        let likely = happened(999, 200_000);

        assert!((150..250).contains(&rare), "{rare}");
        assert!((199_750..199_850).contains(&likely), "{likely}");
    }
}
