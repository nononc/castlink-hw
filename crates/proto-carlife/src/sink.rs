//! CarLife 扮演手机的会话状态机：转接盒对车机扮演手机，车机接入后开始投屏。
//!
//! 下方是字节流：手机在六个端口上等待，车机依次在其上各建立一条连接，每条承载一条通道（见 [`crate::wire`]）；
//! 上方是中间模型的接收端边界（[`SinkEnd`]）：接受计划与内容，报告车机的能力与回馈。
//!
//! 六条连接建立之后，车机在命令通道上给出协议的版本，此后的各步均在该通道上进行：
//!
//! 1. 手机回答版本是否相符，并询问车机的各项功能；车机索取手机的设备信息时予以答复。
//! 2. 车机给出认证的挑战时，手机以自身的设备信息算出应答（见 [`crate::auth`]）。
//! 3. 车机在功能表中要求内容加密时，手机向它索取公钥，生成密钥并以该公钥加密之后交给它（见 [`crate::key`]）。
//!    密钥交出之后，手机发出的长度不为零的正文均加密；车机确认收到之后，它发来的同样如此。
//! 4. 车机报告显示区域的大小。车机可接收的内容至此确定，向上层报告一次能力（[`SinkNotice::Offer`]）；
//!    功能表尚未到达时至多等待 [`FEATURES_WITHIN`]。此后车机的报告使能力发生变化时再次报告。
//! 5. 会话下达计划之后，手机把计划中画面的大小告知车机，车机随即要求开始发送画面。
//!
//! 各台车机的能力不同，均由车机自行报告。本端把这些报告累积为对该车机的了解（[`Car`]），
//! 向上层报告的能力与本端的各项做法均由它得出。
//!
//! 画面在画面通道上逐帧推送（见 [`crate::video`]）。该通道的连接上待发送的至多是一帧，上一帧被下层取尽之后
//! 才交出下一帧；其间到达的帧留在缓存之中。缓存以时长计（[`Settings::backlog`]，按计划的帧率换算为帧数），
//! 另有字节数的上限（[`MOST_WAITING`]）：链路短暂停顿之后一同到达的各帧不超过该时长时按序发送，不丢弃任何一帧；
//! 下层取尽一帧随即得到下一帧，不受帧率约束，缓存因此在链路恢复之后排空。超过时缓存的帧全部作废，
//! 向上层请求一个关键帧，此后只等待关键帧：链路持续无法及时发送时，画面落后的时长因此不超过该上限与
//! 正在发送的一帧。车机只凭画面通道判断手机是否仍在：该通道上 [`BEAT`] 之内没有发出任何内容时，发出一个心跳。车机切换到其他界面时要求暂停，
//! 向上层报告画面不再显示；返回时要求开始，画面从一个关键帧恢复。
//!
//! 保存参数集的车机（见 [`crate::car::Profile`]）在一次连接之内只接受一份参数集。会话要求停止时，本端告知车机
//! 手机退出，待车机自行断开（至迟经过 [`LEAVE_WITHIN`] 由本端关闭各条连接），车机随后重新接入：每一次投屏
//! 因此各有一次连接。投屏期间参数集或画面的大小发生变化时，本次投屏到此结束，原因是本端出错
//! （[`EndReason::Internal`]），车机重新接入之后再次开始。
//!
//! 声音经三条声音通道发送（见 `sound`）：媒体、播报各占一条，语音助手与通话共用语音通道。每一路开始时向车机
//! 声明格式，随后是逐包的 PCM，停止时通知车机。排队的声音有上限，链路无法及时发送时丢弃最早的。
//! 车机的麦克风由命令通道上的两条消息开关，录到的声音在语音通道上到达，录音期间向上层交付。
//! 车机失去与重新取得声音的焦点时要求手机停止与继续播放媒体的声音，向上层报告为媒体的声音能否播放。
//!
//! 车机上的触控与按键在触控通道上到达（见 `touch`）：坐标以手机所报告的画面中的像素计，此处换算为画面内的比例。
//!
//! 任何一条连接断开，或车机发来的字节不符合协议时，本次连接到此结束；已向上层报告过能力时，
//! 向上层报告一次结束。车机平时可以不发送任何数据，本端不凭它的沉默判断它已离开。
//!
//! 各步的先后参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeSession.swift` 与
//! `Sources/Sinks/CarLifeSink/CarLifeSinkSession.swift` 写成；车机一侧对各条消息的处理、声音与麦克风的通路
//! 另参照 Apollo-DuerOS 中车机一侧的实现。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

mod handshake;
mod picture;
mod sound;
mod touch;

use alloc::collections::VecDeque;
use alloc::string::String;
use core::time::Duration;

use box_entropy::Entropy;
use box_model::capability::Plan;
use box_model::endpoint::{Feedback, SinkEnd, SinkNotice, SinkRequest};
use box_model::input::Point;
use box_model::status::EndReason;
use box_model::video::Size;
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Pool, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::car::{Basis, Car};
use crate::cipher::Cipher;
use crate::message::{phone, Device, Module, MOST_CONTACTS};
use crate::wire::{self, Channel, Decoder, Message};

use picture::Picture;
use sound::Track;

/// 画面通道上没有发出任何内容达到该时长时，发出一个心跳。
pub const BEAT: Duration = Duration::from_secs(1);
/// 车机报告显示区域的大小之后，至多等待该时长：它的功能表仍未到达时，按已知的各项报告能力。
pub const FEATURES_WITHIN: Duration = Duration::from_secs(1);
/// 向车机告别之后，至多经过该时长即关闭各条连接：车机收到最后一条消息之后通常随即自行断开，
/// 它迟迟不断开时不为它一直等待。
pub const LEAVE_WITHIN: Duration = Duration::from_secs(2);

/// 为画面通道缓存的画面的时长上限的通常取值。
///
/// 无线链路上其他无线电占用射频时，画面的到达或发送停顿一两百毫秒，其间的各帧随后一同到达或一同等待发送。
/// 上限容纳 200 毫秒的停顿与缓存排空期间到达的帧，而链路持续无法及时发送时画面落后的时长仍以它为限。
/// 每秒 60 帧时为 15 帧，30 帧时为 8 帧。
pub const BACKLOG: Duration = Duration::from_millis(250);

/// 为画面通道缓存的帧的字节数上限：缓存中已有帧时，加入一帧之后的字节数不得超过该值。
///
/// 缓存的字节数约为码率与 [`Settings::backlog`] 之积：码率为 20 Mbit/s、时长为 250 毫秒时约 0.6 MiB。
/// 该上限是其三倍有余，容纳其中较大的关键帧。缓存中只有一帧时不受该上限约束：缓存所占的内存不超过该值与
/// 单独一帧二者中较大的。
pub const MOST_WAITING: usize = 2 * 1024 * 1024;

/// 一次连接中的通道数。
const CHANNELS: usize = Channel::ALL.len();
/// 同时识别的手指数：编号从 0 开始。
const SLOTS: usize = MOST_CONTACTS;
/// 车机发来的一条消息的正文的字节数上限。车机发送的最长的消息是它的统计信息与麦克风的声音。
const MOST_INBOUND: usize = 64 * 1024;
/// 各条消息的包头所在的块的容量：每个包头至多 12 字节。
const HEADERS: usize = 1024;
/// 加密之后的正文所在的块的容量：通常的一帧画面可以容纳于一块之内，更长的正文另占一块。
const SEALED: usize = 256 * 1024;

/// 通道在各个数组中的位置。
fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 与车机之间的连接所经的介质。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Medium {
    /// 网络。
    #[default]
    Network,
    /// USB 上的复用通道。
    Multiplexed,
}

impl Medium {
    /// 车机在该介质上为 `channel` 所连接的端口。
    pub const fn port(self, channel: Channel) -> u16 {
        let base = match channel {
            Channel::Command => 7200,
            Channel::Video => 8200,
            Channel::Media => 9200,
            Channel::Guidance => 9201,
            Channel::Voice => 9202,
            Channel::Touch => 9300,
        };
        match self {
            Medium::Network => base + 40,
            Medium::Multiplexed => base + 10,
        }
    }

    /// 端口所承载的通道。不是该介质上的端口时没有。
    pub fn channel(self, port: u16) -> Option<Channel> {
        Channel::ALL
            .into_iter()
            .find(|channel| self.port(*channel) == port)
    }

    /// 手机向车机报告的连接方式。
    pub const fn kind(self) -> u32 {
        match self {
            Medium::Network => Module::WIRELESS,
            Medium::Multiplexed => Module::MULTIPLEXED,
        }
    }
}

/// 转接盒一侧的设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 报告给车机的手机信息。认证的应答由其中的品牌、型号与接口级别的文本算出。
    pub phone: Device,
    /// 与车机之间的连接所经的介质。
    pub medium: Medium,
    /// 向车机声明的每秒帧数上限。
    pub max_frame_rate: u8,
    /// 画面通道的连接无法及时发送时为它缓存的画面的时长上限：按画面的帧率换算为帧数。
    /// 待发送的一帧须先经过缓存：至少一帧。
    pub backlog: Duration,
    /// 一条声音通道的连接无法及时发送时为它排队的声音包数上限。
    pub sound_backlog: usize,
    /// 随机数的种子，取自操作系统：内容加密的密钥由它生成。
    pub seed: [u8; 32],
}

impl Settings {
    /// 通常的设定。`seed` 是取自操作系统的随机字节。
    pub fn new(seed: [u8; 32]) -> Self {
        Settings {
            phone: Device {
                os: String::from("Android"),
                brand: String::from("CastLink"),
                model: String::from("Relay"),
                release: String::from("11"),
                sdk: String::from("30"),
                level: 30,
                app: String::from("4.0.0"),
                ..Device::default()
            },
            medium: Medium::default(),
            max_frame_rate: 30,
            backlog: BACKLOG,
            sound_backlog: 50,
            seed,
        }
    }

    /// 画面为每秒 `frame_rate` 帧时缓存的帧数上限：[`Settings::backlog`] 之内的帧数，不足一帧的部分计为一帧，至少一帧。
    fn frames(&self, frame_rate: u8) -> usize {
        let micros = self.backlog.as_micros() * u128::from(frame_rate);
        let frames = micros.div_ceil(1_000_000);
        usize::try_from(frames).unwrap_or(usize::MAX).max(1)
    }
}

/// 一条连接的收发状态。
struct Conn {
    id: ConnId,
    decoder: Decoder,
    outbox: Segments,
}

impl Conn {
    fn new(id: ConnId, channel: Channel) -> Self {
        Conn {
            id,
            decoder: Decoder::new(channel, MOST_INBOUND),
            outbox: Segments::new(),
        }
    }
}

/// 内容加密的进展。
enum Secrecy {
    /// 不加密。
    Clear,
    /// 已向车机索取公钥。
    Asked,
    /// 密钥已交给车机：此后发出的正文加密，车机发来的尚未加密。
    Sealing(Cipher),
    /// 车机已确认收到密钥：收发的正文均加密。
    Sealed(Cipher),
}

impl Secrecy {
    /// 加密发出的正文所用的密钥。
    fn sealer(&self) -> Option<&Cipher> {
        match self {
            Secrecy::Sealing(cipher) | Secrecy::Sealed(cipher) => Some(cipher),
            Secrecy::Clear | Secrecy::Asked => None,
        }
    }

    /// 解密车机发来的正文所用的密钥。
    fn opener(&self) -> Option<&Cipher> {
        match self {
            Secrecy::Sealed(cipher) => Some(cipher),
            Secrecy::Clear | Secrecy::Asked | Secrecy::Sealing(_) => None,
        }
    }
}

/// 一条消息的去向与时间戳：通道、消息号、写入包头的时间戳。
type Heading = (Channel, u32, u32);

/// 发送的消息所用的两个缓冲池。
struct Pools {
    /// 各条消息的包头取自其中。
    headers: Pool,
    /// 内容加密生效时，加密之后的正文位于其中。
    sealed: Pool,
}

impl Pools {
    fn new() -> Self {
        Pools {
            headers: Pool::new(HEADERS),
            sealed: Pool::new(SEALED),
        }
    }

    /// 一条消息的包头。正文共 `body` 字节；超出包头可以表示的范围时没有。
    fn head(&mut self, (channel, id, stamp): Heading, body: usize) -> Option<Bytes> {
        let buffer = self.headers.reserve(channel.header());
        let written = wire::header(channel, id, stamp, body, buffer).is_ok();
        let head = buffer.split().freeze();
        written.then_some(head)
    }

    /// 内容加密生效时，加密之后的正文；不加密或正文的长度为零时没有，正文原样发送。
    ///
    /// 加密须在一段相连且可写的内存上进行：正文的各段先复制到池中相连的一段，再原地加密。
    fn seal(&mut self, cipher: Option<&Cipher>, parts: &[Bytes]) -> Option<Bytes> {
        let plain: usize = parts.iter().map(Bytes::len).sum();
        let cipher = cipher.filter(|_| plain > 0)?;
        let buffer = self.sealed.reserve(Cipher::sealed_len(plain));
        for part in parts {
            buffer.extend_from_slice(part);
        }
        cipher.seal_tail(buffer, 0);
        Some(buffer.split().freeze())
    }
}

/// 把一条消息排入 `outbox`：正文是 `body` 中的各段，取尽。内容加密生效时正文加密。
/// 发送的正文超出 `most` 字节或包头可以表示的范围时不排入，返回 `false`。
fn enqueue(
    pools: &mut Pools,
    cipher: Option<&Cipher>,
    heading: Heading,
    most: usize,
    body: &mut Segments,
    outbox: &mut Segments,
) -> bool {
    if let Some(sealed) = pools.seal(cipher, body.parts()) {
        body.clear();
        body.push(sealed);
    }
    let head = match body.bytes() <= most {
        true => pools.head(heading, body.bytes()),
        false => None,
    };
    if let Some(head) = head.as_ref() {
        outbox.push(head.clone());
        body.transfer(usize::MAX, outbox);
    }
    body.clear();
    head.is_some()
}

/// 一次连接的进度。
struct Live {
    /// 各条通道的连接。
    conns: [Option<Conn>; CHANNELS],
    /// 第一条连接建立的时刻：包头中的时间戳自该时刻起计。
    since: Option<Instant>,
    /// 对当前所连接的车机的了解。
    car: Car,
    /// 最近一次向上层报告的能力所依据的各项。
    offered: Option<Basis>,
    /// 显示区域的大小已知而功能表尚未到达时，到该时刻即报告能力。
    offer_by: Option<Instant>,
    /// 协议的版本相符。
    matched: bool,
    /// 手机的设备信息已交给车机。
    told: bool,
    secrecy: Secrecy,
    /// 本次投屏所按的计划；尚未被要求开始时没有。
    plan: Option<Plan>,
    /// 已告知车机的画面的大小：触控的坐标位于其内。尚未告知时没有。
    view: Option<Size>,
    picture: Picture,
    /// 画面通道上下一次发出心跳的时刻。协议的版本相符之前没有。
    beat: Option<Instant>,
    /// 三条声音通道各自的状态，依媒体、播报、语音的顺序。
    tracks: [Track; 3],
    /// 已要求车机开始录音、尚未要求停止。
    recording: bool,
    /// 车机要求停止播放媒体的声音，此后尚未要求继续。
    media_refused: bool,
    /// 仍处于按下状态的手指各自最后报告的位置。
    held: [Option<Point>; SLOTS],
}

impl Live {
    fn new() -> Self {
        Live {
            conns: [const { None }; CHANNELS],
            since: None,
            car: Car::default(),
            offered: None,
            offer_by: None,
            matched: false,
            told: false,
            secrecy: Secrecy::Clear,
            plan: None,
            view: None,
            picture: Picture::default(),
            beat: None,
            tracks: [Track::default(), Track::default(), Track::default()],
            recording: false,
            media_refused: false,
            held: [None; SLOTS],
        }
    }

    fn conn_mut(&mut self, channel: Channel) -> Option<&mut Conn> {
        self.conns.get_mut(place(channel))?.as_mut()
    }

    fn has(&self, channel: Channel) -> bool {
        self.conns.get(place(channel)).is_some_and(Option::is_some)
    }

    /// 连接 `id` 所承载的通道。不是本次连接中的连接时没有。
    fn channel_of(&self, id: ConnId) -> Option<Channel> {
        Channel::ALL.into_iter().find(|channel| {
            let conn = self.conns.get(place(*channel)).and_then(Option::as_ref);
            conn.is_some_and(|conn| conn.id == id)
        })
    }
}

/// 已向车机告别、等待车机自行断开的各条连接。
struct Parting {
    conns: [Option<Conn>; CHANNELS],
    /// 至迟在该时刻关闭各条连接。
    by: Instant,
}

/// CarLife 扮演手机的会话状态机。
pub struct Sink {
    settings: Settings,
    outputs: VecDeque<OutputOf<Sink>>,
    live: Live,
    parting: Option<Parting>,
    pools: Pools,
    /// 一帧画面的正文在排入连接之前的各段。
    staging: Segments,
    entropy: Entropy,
}

impl Sink {
    pub fn new(settings: Settings) -> Self {
        let listen = |channel| {
            let port = settings.medium.port(channel);
            Output::Below(Request::Listen { port })
        };
        Sink {
            outputs: Channel::ALL.into_iter().map(listen).collect(),
            live: Live::new(),
            parting: None,
            pools: Pools::new(),
            staging: Segments::new(),
            entropy: Entropy::new(settings.seed),
            settings,
        }
    }

    /// 对当前所连接的车机的了解。没有车机接入时，其中没有任何内容。
    pub fn car(&self) -> &Car {
        &self.live.car
    }

    /// 对车机扮演手机时所用的设定。
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// 内容加密是否已对收发两个方向生效。
    pub fn sealed(&self) -> bool {
        matches!(self.live.secrecy, Secrecy::Sealed(_))
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn feedback(&mut self, feedback: Feedback) {
        self.report(SinkNotice::Feedback(feedback));
    }

    fn close(&mut self, id: ConnId) {
        self.outputs
            .push_back(Output::Below(Request::Close { conn: id }));
    }

    /// 写入包头的时间戳：自本次连接的第一条连接建立起经过的毫秒数，最高位为零。
    fn stamp(&self, now: Instant) -> u32 {
        let elapsed = self.live.since.map_or(Duration::ZERO, |since| now - since);
        (elapsed.as_millis() & 0x7FFF_FFFF) as u32
    }

    /// 在 `channel` 上发送一条消息。该通道的连接尚未建立时不发送。
    fn send(&mut self, now: Instant, channel: Channel, id: u32, body: Bytes) {
        let heading = (channel, id, self.stamp(now));
        let Live { conns, secrecy, .. } = &mut self.live;
        let Some(conn) = conns.get_mut(place(channel)).and_then(Option::as_mut) else {
            return;
        };
        let sealed = self
            .pools
            .seal(secrecy.sealer(), core::slice::from_ref(&body));
        let body = sealed.unwrap_or(body);
        if let Some(head) = self.pools.head(heading, body.len()) {
            conn.outbox.push(head);
            conn.outbox.push(body);
        }
    }

    /// 本次连接到此结束：关闭各条连接，回到等待车机接入的状态。已向上层报告过能力时，报告一次结束。
    fn end(&mut self, reason: EndReason) {
        let ended = core::mem::replace(&mut self.live, Live::new());
        for conn in ended.conns.into_iter().flatten() {
            self.close(conn.id);
        }
        if ended.offered.is_some() {
            self.report(SinkNotice::Ended(reason));
        }
    }

    /// 向车机告别：等待车机收到命令通道上待发送的内容之后自行断开，至迟经过 [`LEAVE_WITHIN`] 关闭各条连接。
    /// 各条连接不随即关闭：它们各自送达车机的先后没有保证，其他连接先行关闭时，车机尚未读到最后一条消息
    /// 即已断开。此后车机发来的内容不再处理，也不向上层报告结束。回到等待车机接入的状态。
    fn part(&mut self, now: Instant) {
        self.dismiss();
        let leaving = core::mem::replace(&mut self.live, Live::new());
        self.parting = Some(Parting {
            conns: leaving.conns,
            by: now + LEAVE_WITHIN,
        });
        self.dismiss_if_left();
    }

    /// 关闭等待车机断开的各条连接。
    fn dismiss(&mut self) {
        let Some(parting) = self.parting.take() else {
            return;
        };
        for conn in parting.conns.into_iter().flatten() {
            self.close(conn.id);
        }
    }

    /// 命令通道的连接已不在时，最后一条消息无从送达，或车机已经断开：关闭等待车机断开的各条连接。
    fn dismiss_if_left(&mut self) {
        let left = |parting: &Parting| {
            let command = parting.conns.get(place(Channel::Command));
            command.is_none_or(Option::is_none)
        };
        if self.parting.as_ref().is_some_and(left) {
            self.dismiss();
        }
    }

    /// 会话要求停止：告知车机手机退出，然后告别。
    fn stop(&mut self, now: Instant) {
        self.send(now, Channel::Command, phone::EXIT, Bytes::new());
        self.part(now);
    }

    /// 车机在某个端口上建立了连接。该通道已有连接时，车机是在重新开始：先前的连接到此结束。
    fn accepted(&mut self, now: Instant, port: u16, id: ConnId) {
        let Some(channel) = self.settings.medium.channel(port) else {
            return self.close(id);
        };
        if self.live.has(channel) {
            self.end(EndReason::PeerClosed);
        }
        self.live.since.get_or_insert(now);
        if let Some(slot) = self.live.conns.get_mut(place(channel)) {
            *slot = Some(Conn::new(id, channel));
        }
    }

    /// 一条连接被车机关闭，或已失效。
    fn closed(&mut self, id: ConnId) {
        if let Some(channel) = self.live.channel_of(id) {
            if let Some(slot) = self.live.conns.get_mut(place(channel)) {
                *slot = None;
            }
            return self.end(EndReason::PeerClosed);
        }
        if let Some(parting) = self.parting.as_mut() {
            for slot in &mut parting.conns {
                if slot.as_ref().is_some_and(|conn| conn.id == id) {
                    *slot = None;
                }
            }
            self.dismiss_if_left();
        }
    }

    /// 车机在某条连接上发来字节。处理一条消息之后，本次连接可能已经结束：其后的字节不再处理。
    fn data(&mut self, now: Instant, id: ConnId, bytes: BytesMut) {
        let Some(channel) = self.live.channel_of(id) else {
            return;
        };
        if let Some(conn) = self.live.conn_mut(channel) {
            conn.decoder.push(bytes);
        }
        while self.live.channel_of(id) == Some(channel) {
            let polled = self.live.conn_mut(channel).map(|conn| conn.decoder.poll());
            match polled {
                Some(Ok(Some(message))) => self.message(now, channel, message),
                Some(Err(_)) => self.end(EndReason::Internal),
                Some(Ok(None)) | None => break,
            }
        }
    }

    /// 车机发来一条消息。内容加密对车机发来的正文生效之后，长度不为零的正文先解密。
    fn message(&mut self, now: Instant, channel: Channel, message: Message) {
        let Message { id, mut body, .. } = message;
        if let Some(cipher) = self.live.secrecy.opener().filter(|_| !body.is_empty()) {
            if cipher.open(&mut body).is_err() {
                return self.end(EndReason::Internal);
            }
        }
        match channel {
            Channel::Command => self.command(now, id, &body),
            Channel::Voice => self.heard(now, id, body),
            Channel::Touch => self.touched(id, &body),
            Channel::Video | Channel::Media | Channel::Guidance => {}
        }
    }

    /// 到达唤醒时刻的处理。
    fn advance(&mut self, now: Instant) {
        if self.live.offer_by.is_some_and(|by| now >= by) {
            self.offer();
        }
        if self.live.beat.is_some_and(|beat| now >= beat) {
            self.beat(now);
        }
        if self
            .parting
            .as_ref()
            .is_some_and(|parting| now >= parting.by)
        {
            self.dismiss();
        }
    }

    /// `channel` 的连接上没有待发送的内容时，把排在其后的下一项交给它。
    fn refill(&mut self, now: Instant, channel: Channel) {
        match channel {
            Channel::Video => self.serve(now),
            Channel::Media | Channel::Guidance | Channel::Voice => self.play(channel),
            Channel::Command | Channel::Touch => {}
        }
    }
}

impl Machine for Sink {
    type Down = Streams;
    type Up = SinkEnd;
    type Job = core::convert::Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { port, conn, .. }) => self.accepted(now, port, conn),
            Input::Below(Notice::Data { conn, bytes }) => self.data(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => self.closed(conn),
            Input::Above(SinkRequest::Start(plan)) => self.start(now, plan),
            Input::Above(SinkRequest::Content(content)) => self.content(now, content),
            Input::Above(SinkRequest::Stop(_)) => self.stop(now),
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
        }
        self.advance(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        let parting = self.parting.as_ref().map(|parting| parting.by);
        [self.live.offer_by, self.live.beat, parting]
            .into_iter()
            .flatten()
            .min()
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<core::convert::Infallible>,
    ) {
        let Some(channel) = self.live.channel_of(lane) else {
            if let Some(parting) = self.parting.as_mut() {
                let conns = parting.conns.iter_mut().flatten();
                for conn in conns.filter(|conn| conn.id == lane) {
                    conn.outbox.transfer(budget, out);
                }
            }
            return;
        };
        let mut left = budget;
        while left > 0 {
            self.refill(now, channel);
            let moved = match self.live.conn_mut(channel) {
                Some(conn) => conn.outbox.transfer(left, out),
                None => 0,
            };
            if moved == 0 {
                break;
            }
            left -= moved;
        }
    }

    fn check(&self) -> Result<(), String> {
        let live = &self.live;
        let basis = live.car.basis();
        match (live.offered, live.offer_by) {
            (Some(_), Some(_)) => {
                return Err(String::from("已向上层报告能力，却仍在等待车机的功能表"));
            }
            (Some(offered), None) if Some(offered) != basis => {
                return Err(String::from("向上层报告的能力与对车机的了解不符"));
            }
            (None, None) if basis.is_some() => {
                return Err(String::from(
                    "显示区域的大小已知，却既未报告能力，也未在等待功能表",
                ));
            }
            (None, Some(_)) if basis.is_none() => {
                return Err(String::from("显示区域的大小未知，却在等待报告能力的时刻"));
            }
            _ => {}
        }
        if live.plan.is_some() && live.offered.is_none() {
            return Err(String::from("没有向上层报告过能力，却记录有计划"));
        }
        if live.view.is_some() && live.plan.is_none() {
            return Err(String::from("没有计划，却已把画面的大小告知车机"));
        }
        if live.view.is_none() && live.held.iter().any(Option::is_some) {
            return Err(String::from(
                "画面的大小尚未告知车机，却记录有处于按下状态的手指",
            ));
        }
        if live.recording && !live.has(Channel::Command) {
            return Err(String::from("没有命令通道，却记录有已要求车机开始的录音"));
        }
        if live.beat.is_some() != live.matched {
            return Err(String::from("发出心跳的时刻与协议的版本是否相符不一致"));
        }
        live.picture.check(self.most_frames())?;
        for track in &live.tracks {
            track.check(self.settings.sound_backlog)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
