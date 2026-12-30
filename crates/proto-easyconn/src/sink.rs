//! 亿连扮演手机的会话状态机：转接盒对车机扮演手机，车机接入后开始投屏。
//!
//! 下方是字节流（车机建立四条连接：业务两条、控制一条、视频一条）；上方是中间模型的接收端边界
//! （[`SinkEnd`]）：接受计划与内容，报告车机的能力与回馈。
//!
//! 四条连接分阶段建立，均由车机反向连接：
//!
//! 1. 业务端口（[`BUSINESS`]）上的第一条连接，即车机的请求通道（C2P）。握手在此进行：建链 `0x10000`、
//!    报告能力 `0x10010`、心跳 `0x70000000`。手机对 C2P 严格一问一答。
//! 2. 业务端口上的第二条连接，即手机的下行通道（P2C）：建链 `0x20000`。
//!
//!    业务端口上的一条连接属于哪一种，由它发来的第一个包（建链所用的命令）决定，与它建立的先后无关。
//!    已有请求通道时又建立一条请求通道，表示车机重新开始：先前的投屏到此结束，从新的连接重新开始。
//!
//!    各条连接上均没有验证，本次投屏的车机以请求通道对端的地址为准：已有请求通道时，来自其他地址的连接
//!    不归入本次投屏，也不取代其中的连接，随即关闭（业务端口上的在它发来建链的包时关闭）。请求通道建立时，
//!    此前在控制端口、视频端口上由其他地址建立的连接随之关闭。
//! 3. 控制端口（[`CONTROL`]）：视频尺寸协商 `0x10`、心跳 `0x40`、握手 `0x70`；车机的触控与按键 `0x20` 也经此到达。
//! 4. 视频端口（[`VIDEO`]）：车机发送 `0x72` 请求一帧，手机应答一帧（`[4 字节小端长度][裸 Annex-B]`，
//!    见 [`crate::video`]）：关键帧以参数集开头，访问单元定界符与增强信息不在其中。帧体的字节不复制。
//!    车机的每一个请求都须得到应答，否则它在自身的时限之后断开：没有画面可发时，等待 [`PULL_HOLD`]
//!    之后应答一个空帧（长度为零），车机稍后再次请求。画面静止时两侧如此往复。
//!
//! 各台车机的能力不同，均由车机自行报告：握手中声明的能力，以及控制端口上的视频配置。本端把这些报告累积为
//! 对该车机的了解（[`Car`]），向上层报告的能力与本端的各项做法均由它得出。控制端口上协商出视频尺寸之后，
//! 车机可接收的内容即已确定，向上层报告一次能力（[`SinkNotice::Offer`]）；此后车机的报告使能力发生变化时
//! 再次报告。会话下达计划与画面，画面按车机的请求以拉帧方式发出；本次投屏的第一帧交给视频连接时，
//! 向上层报告一次进展。业务端口的连接断开，或车机发来的字节不符合协议时，
//! 本次投屏到此结束，向上层报告一次结束。会话要求停止时，关闭本次投屏的各条连接，不报告结束；
//! 车机再次接入并协商出尺寸之后重新报告能力。
//!
//! 车机要求手机停止投屏时（[`crate::command::c2p::REQUEST_APP_STOP`]：使用者在车机上退出了投屏，或车机改用其他连接），
//! 予以应答；应答被下层取走之后，至迟经过 [`LEAVE_WITHIN`]，本次投屏结束，结束的原因是对端要求停止
//! （[`EndReason::Requested`]），区别于车机掉线。车机在要求停止之后自行关闭连接时同样如此。
//!
//! 业务端口的两条连接是投屏的基础，控制端口与视频端口的连接则不是：驾驶员在车机上切换到其他界面时，车机关闭
//! 后两条连接而保留业务端口的连接，声音不受影响；回到投屏页面时再重新建立。因此协商出尺寸之后，这两条连接被
//! 车机关闭不视为结束：已缓存的帧作废，处于按下状态的手指被放开，其间到达的画面不接收；车机随后声明应用
//! 处于后台（[`crate::status::Run`]）时持续等待，未声明时等待 [`PICTURE_RETURN_LIMIT`]，车机声明回到前台之后
//! 同样等待该时长，超时才按掉线结束。两条连接均重新建立时，向上层请求一个关键帧，画面从该关键帧恢复。
//! 画面中断超过 [`PICTURE_HIDDEN_AFTER`] 仍未恢复，或车机声明应用处于后台时，向上层报告画面不再显示；
//! 恢复时报告画面重新显示。
//!
//! 正常工作的车机不会长时间没有数据：业务端口与控制端口上各有心跳，视频端口上持续请求帧。本次投屏的各条连接上
//! 达到车机声明的时限（见 [`Car::quiet`]）没有任何数据到达时，按掉线结束；画面不在显示时该时限放宽
//! [`AWAY_MARGIN`]。
//!
//! 车机的每个请求与心跳均有应答，应答排队等待下层取走。车机持续发送而不读取应答时数据仍在到达，上述时限
//! 不起作用：请求通道、下行通道或控制连接上排队的应答超过 [`MOST_UNSENT`] 时，与收到不符合协议的字节相同，
//! 本次投屏到此结束。视频连接上待发送的至多是一帧画面，不在此列。
//!
//! 画面到达的间隔有起伏：链路短暂停顿之后，其间的各帧一同到达，而车机每收到一帧才请求下一帧。
//! 已到达而车机尚未请求的帧留在缓存之中，缓存以时长计（[`Settings::backlog`]，按计划的帧率换算为帧数），
//! 另有字节数的上限（[`MOST_WAITING`]）：不超过该时长的一批帧由车机逐帧请求、按序追上，不丢弃任何一帧；
//! 车机请求下一帧不受帧率约束，缓存因此在它追上之后排空。超过时缓存的帧全部作废，向上层请求一个关键帧，
//! 此后只等待关键帧：车机持续无法及时接收时，画面落后的时长因此不超过该上限与正在发送的一帧。
//!
//! 声音经下行通道发送：每一路开始时向车机声明格式，随后是逐包的裸 PCM，停止时通知车机（见 [`crate::audio`]）。
//! 排队的声音有上限，链路无法及时发送时丢弃最早的。会话下达新的计划时，先前正在播放的各路全部停止。
//!
//! 车机的麦克风（见 [`crate::microphone`]）：会话通知手机需要使用麦克风时，在下行通道上请求车机开始录音；
//! 车机在请求通道上逐包发来录到的声音，每一包均予回执，录音期间向上层交付；会话通知不再使用，或下达新的
//! 计划时，请求车机停止录音。车机在握手中声明没有麦克风时，报告的能力中不含麦克风，也不请求它录音。
//!
//! 车机切换到其他音源时（车机报告声音焦点永久失去，见 [`crate::status`]），音乐音轨上正在播放的一路随即停止，
//! 并向上层报告该路无法播放；车机报告焦点恢复，或该音轨重新开始时，再报告可以播放。
//!
//! 车机的界面在日间与夜间的样式之间切换时（见 [`crate::status::night`]），向上层报告一次明暗；
//! 投屏开始时把车机最近一次报告的明暗再报告一次，它没有报告过时按日间报告。
//!
//! 触控：车机报告的坐标位于它的镜像视图中（见 [`crate::capture::view_size`]），线上的值已减去一段留边，
//! 此处先加上留边，再换算为画面内的比例。一根手指的事件只在其按下到抬起之间向上层交付，未经按下的移动与抬起
//! 被丢弃。视图更换（车机重新协商尺寸，或更换控制连接）时，仍处于按下状态的手指在上层一侧被放开（取消）；
//! 此后不再视为按下，其移动与抬起不再向上层交付，直到重新按下。车机的按键每个包表示一次，向上层报告为
//! 按下后抬起。方向盘与面板上的键、旋钮经请求通道到达（见 [`crate::button`]）：键同样报告为按下后抬起，
//! 旋钮每转过一格报告一次。
//!
//! 本模块分为几个部分：各条连接的建立、归属、超时与结束在本文件；`channels` 是业务端口上的两条连接，
//! `control` 是控制端口上的协商与输入，`picture` 是画面通路的中断、恢复与视频端口，
//! `content` 是会话下达的计划与内容。
//!
//! 参照 CastLink 的 `Sources/Sinks/EasyConnSink/EasyConnReverseSink.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

mod channels;
mod content;
mod control;
mod picture;

pub use picture::PULL_HOLD;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::IpAddr;
use core::time::Duration;

use box_model::audio::{Format, Lane};
use box_model::capability::Plan;
use box_model::display::Appearance;
use box_model::endpoint::{SinkEnd, SinkNotice, SinkRequest};
use box_model::input::{Point, Ratio};
use box_model::status::EndReason;
use box_model::video::VideoFrame;
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Pool, Segments, Supply};
use bytes::{Bytes, BytesMut};

use crate::audio::{Cushion, Outgoing};
use crate::business::{self, Kind, Packet};
use crate::button::Debounce;
use crate::capture::{view_offset, view_size};
use crate::car::{Basis, Car, Medium, Picture as Wanted, AWAY_MARGIN};
use crate::client_info::{CarInfo, PhoneInfo};
use crate::status::Run;
use crate::touch;

/// 业务端口。车机先后在此建立两条连接：请求通道与下行通道。
pub const BUSINESS: u16 = 10922;
/// 控制端口。
pub const CONTROL: u16 = 10711;
/// 视频端口。
pub const VIDEO: u16 = 10710;

/// 控制端口或视频端口的连接被车机关闭而车机未声明应用处于后台时，等待其重新建立的最长时间；车机声明回到前台之后，同样至多等待该时长。
pub const PICTURE_RETURN_LIMIT: Duration = Duration::from_secs(10);
/// 画面中断达到该时长仍未恢复时，向上层报告画面不再显示。
pub const PICTURE_HIDDEN_AFTER: Duration = Duration::from_millis(1500);
/// 车机要求停止投屏之后，至多经过该时长即结束本次投屏：对它的应答通常随即被下层取走，
/// 下层受阻时不为它一直等待。
pub const LEAVE_WITHIN: Duration = Duration::from_secs(1);

/// 请求通道、下行通道与控制连接上，车机尚未取走的应答的字节数上限。
pub const MOST_UNSENT: usize = 1024 * 1024;

/// 为车机缓存的画面的时长上限的通常取值。
///
/// 无线链路上其他无线电占用射频时，画面的到达停顿一两百毫秒，其间的各帧随后一同到达；停顿期间车机的请求
/// 得到空帧，它稍后才再次请求，其间又有帧到达。上限容纳 200 毫秒的停顿与车机再次请求之前到达的帧，
/// 而车机持续无法及时接收时画面落后的时长仍以它为限。每秒 60 帧时为 15 帧，30 帧时为 8 帧。
pub const BACKLOG: Duration = Duration::from_millis(250);

/// 为车机缓存的帧的字节数上限：缓存中已有帧时，加入一帧之后的字节数不得超过该值。
///
/// 缓存的字节数约为码率与 [`Settings::backlog`] 之积：码率为 20 Mbit/s、时长为 250 毫秒时约 0.6 MiB。
/// 该上限是其三倍有余，容纳其中较大的关键帧。缓存中只有一帧时不受该上限约束：缓存所占的内存不超过该值与单独一帧二者中较大的。
pub const MOST_WAITING: usize = 2 * 1024 * 1024;

/// 同时识别的手指数：编号从 0 开始。
const SLOTS: usize = touch::MAX_SLOT as usize + 1;
/// 业务端口上已建立而尚未发来数据的连接的保留数量上限。车机一次投屏只在业务端口上建立两条连接。
const FRESH: usize = 2;
/// 各帧的长度字段所在的块的容量：每个长度字段 4 字节。
const HEADERS: usize = 256;

/// 车机的镜像视图：触控坐标位于该空间内。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct View {
    width: u32,
    height: u32,
    /// 视图在屏幕区域中的留边。线上的坐标减去了该值。
    offset_x: u32,
    offset_y: u32,
}

impl View {
    /// 车机要求该画面时的视图。
    fn of(wanted: Wanted) -> View {
        let requested = wanted.requested;
        let stream = (
            u32::from(wanted.stream.width),
            u32::from(wanted.stream.height),
        );
        let (width, height) = view_size(requested, stream);
        let (offset_x, offset_y) = view_offset(requested, stream);
        View {
            width,
            height,
            offset_x,
            offset_y,
        }
    }

    /// 线上的坐标对应画面内的哪一点：先加上留边，之后仍为负值时取边界。
    fn place(&self, x: i16, y: i16) -> Point {
        let along = |wire: i16, offset: u32, extent: u32| {
            let position = (i64::from(wire) + i64::from(offset)).max(0);
            Ratio::of(u32::try_from(position).unwrap_or(u32::MAX), extent)
        };
        Point {
            x: along(x, self.offset_x, self.width),
            y: along(y, self.offset_y, self.height),
        }
    }
}

/// 画面通路（控制端口与视频端口的连接）的当前状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Picture {
    /// 车机正在请求画面，或本次投屏尚未进行到该阶段。
    Showing,
    /// 两条连接中有一条被车机关闭，车机未说明原因。
    Interrupted { since: Instant },
    /// 车机声明它的投屏应用处于后台。
    Away,
    /// 车机声明已回到前台，等待它重新建立两条连接。
    Returning { since: Instant },
}

/// 转接盒一侧的设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 报告给车机的手机信息。
    pub phone: PhoneInfo,
    /// 与车机之间的连接是无线的还是有线的。
    pub medium: Medium,
    /// 向车机声明的每秒帧数上限。
    pub max_frame_rate: u8,
    /// 车机不能及时接收时为它缓存的画面的时长上限：按画面的帧率换算为帧数，至少一帧。
    pub backlog: Duration,
    /// 下行通道无法及时发送时为它排队的声音包数上限。
    pub sound_backlog: usize,
    /// 一条音轨起播之前垫入的静音时长。`None` 表示不垫入。
    pub cushion: Option<Cushion>,
}

impl Settings {
    /// 画面为每秒 `frame_rate` 帧时缓存的帧数上限：[`Settings::backlog`] 之内的帧数，不足一帧的部分计为一帧，至少一帧。
    fn frames(&self, frame_rate: u8) -> usize {
        let micros = self.backlog.as_micros() * u128::from(frame_rate);
        let frames = micros.div_ceil(1_000_000);
        usize::try_from(frames).unwrap_or(usize::MAX).max(1)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            phone: PhoneInfo::default(),
            medium: Medium::default(),
            max_frame_rate: 30,
            backlog: BACKLOG,
            sound_backlog: 50,
            cushion: Some(Cushion::STANDARD),
        }
    }
}

/// 一条连接的收发状态。
struct Conn {
    id: ConnId,
    /// 对端的地址。
    from: IpAddr,
    decoder: business::Decoder,
    outbox: Segments,
}

impl Conn {
    fn new(id: ConnId, from: IpAddr, kind: Kind) -> Self {
        Conn {
            id,
            from,
            decoder: business::Decoder::new(kind),
            outbox: Segments::new(),
        }
    }

    fn send(&mut self, kind: Kind, packet: &Packet) {
        let mut wire = BytesMut::new();
        if business::encode(kind, packet, &mut wire).is_ok() {
            self.outbox.push(wire.freeze());
        }
    }
}

/// 已到达而车机尚未请求的一帧。
struct Waiting {
    frame: VideoFrame,
    /// 与该帧一同发送的参数集：关键帧到达时的参数集；其他帧没有。
    ///
    /// 参数集在该帧到达时即确定：它等待期间内容源给出的新参数集属于此后的关键帧。
    sets: Bytes,
}

impl Waiting {
    /// `frame` 到达时，内容源最近一次给出的参数集是 `sets`。
    fn with(frame: VideoFrame, sets: &Bytes) -> Self {
        let sets = match frame.keyframe {
            true => sets.clone(),
            false => Bytes::new(),
        };
        Waiting { frame, sets }
    }
}

/// 一次投屏的进度。
struct Live {
    c2p: Option<Conn>,
    p2c: Option<Conn>,
    control: Option<Conn>,
    video: Option<Conn>,
    /// 对当前所连接的车机的了解。
    car: Car,
    /// 车机在握手中的报告，原样保留供查看；本端的做法不取决于它。
    reported: Option<CarInfo>,
    /// 最近一次向上层报告的能力所依据的各项。
    offered: Option<Basis>,
    /// 内容源最近一次给出的参数集：此后到达的关键帧与它一同发送。
    parameter_sets: Bytes,
    /// 已到达而车机尚未请求的帧。
    backlog: VecDeque<Waiting>,
    /// 车机已请求、尚未应答的帧数。
    wanted: u32,
    /// 车机有请求尚未应答时，应答空帧的时刻（见 [`PULL_HOLD`]）。
    hold: Option<Instant>,
    /// 因缓存已满丢弃过帧，关键帧之前的其他帧均无用。
    awaiting_keyframe: bool,
    /// 控制端口上协商出尺寸之后车机的镜像视图。
    view: Option<View>,
    /// 仍处于按下状态的手指各自最后报告的位置。视图更换时被放开的手指不在其中：在车机一侧它们仍处于按下状态，
    /// 在此处已不视为按下，此后的移动与抬起因此不向上层交付，重新按下才视为新的一次。
    held: [Option<Point>; SLOTS],
    /// 排队等待在下行通道上发送的声音。
    sound: Outgoing,
    /// 车机切换到其他音源之后，已向上层报告无法播放的一路。
    silenced: Option<Lane>,
    /// 当前所连接的车机最近一次报告的明暗；它没有报告过时没有。
    appearance: Option<Appearance>,
    picture: Picture,
    /// 已向上层报告画面不再显示。
    hidden: bool,
    /// 已请求车机按该格式开始录音、尚未请求停止。
    recording: Option<Format>,
    /// 本次投屏所按的计划；尚未被要求开始时没有。
    plan: Option<Plan>,
    /// 本次投屏已有画面交给视频连接，并已向上层报告。
    delivered: bool,
    /// 方向盘与面板上切换曲目的几个键的防抖。
    buttons: Debounce,
    /// 车机最近一次在本次投屏的连接上有数据到达的时刻。尚无任何连接发来数据时为 `None`。
    heard: Option<Instant>,
    /// 车机已要求停止投屏：对它的应答被下层取走时，或到该时刻，结束本次投屏。
    leaving_by: Option<Instant>,
}

impl Live {
    fn new(settings: &Settings) -> Self {
        Live {
            c2p: None,
            p2c: None,
            control: None,
            video: None,
            car: Car::default(),
            reported: None,
            offered: None,
            parameter_sets: Bytes::new(),
            backlog: VecDeque::new(),
            wanted: 0,
            hold: None,
            awaiting_keyframe: false,
            view: None,
            held: [None; SLOTS],
            sound: Outgoing::new(settings.sound_backlog, settings.cushion),
            silenced: None,
            appearance: None,
            picture: Picture::Showing,
            hidden: false,
            recording: None,
            plan: None,
            delivered: false,
            buttons: Debounce::default(),
            heard: None,
            leaving_by: None,
        }
    }

    /// 缓存的各帧的字节数之和。
    fn waiting(&self) -> usize {
        self.backlog.iter().map(|kept| kept.frame.data.len()).sum()
    }

    fn conns_mut(&mut self) -> impl Iterator<Item = &mut Conn> {
        [
            &mut self.c2p,
            &mut self.p2c,
            &mut self.control,
            &mut self.video,
        ]
        .into_iter()
        .flatten()
    }

    /// 已有请求通道，而 `from` 不是它对端的地址。
    fn elsewhere(&self, from: IpAddr) -> bool {
        self.c2p.as_ref().is_some_and(|car| car.from != from)
    }

    /// 本次投屏的各条连接是否来自不止一个地址。
    fn scattered(&self) -> bool {
        let conns = [&self.c2p, &self.p2c, &self.control, &self.video];
        let mut addresses = conns.into_iter().flatten().map(|conn| conn.from);
        let first = addresses.next();
        addresses.any(|address| Some(address) != first)
    }

    /// 移除对端已关闭的连接，不再关闭它。
    fn forget(&mut self, id: ConnId) {
        for slot in [
            &mut self.c2p,
            &mut self.p2c,
            &mut self.control,
            &mut self.video,
        ] {
            if slot.as_ref().is_some_and(|conn| conn.id == id) {
                *slot = None;
            }
        }
    }
}

/// 亿连扮演手机的会话状态机。
pub struct Sink {
    settings: Settings,
    outputs: VecDeque<OutputOf<Sink>>,
    /// 业务端口上刚建立、尚未发来数据的连接。第一个包决定它是请求通道还是下行通道。
    fresh: Vec<Conn>,
    live: Live,
    /// 各帧的长度字段取自其中。
    headers: Pool,
}

impl Sink {
    pub fn new(settings: Settings) -> Self {
        let listen = |port| Output::Below(Request::Listen { port });
        Sink {
            outputs: VecDeque::from([listen(BUSINESS), listen(CONTROL), listen(VIDEO)]),
            fresh: Vec::new(),
            live: Live::new(&settings),
            headers: Pool::new(HEADERS),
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

    /// 当前所连接的车机在握手中的报告，包括它的身份与未被识别的键。尚未收到时为 `None`。
    pub fn reported(&self) -> Option<&CarInfo> {
        self.live.reported.as_ref()
    }

    /// 缓存的帧数上限：按计划中画面的帧率换算；尚无计划时按向车机声明的帧率上限，计划的帧率不高于它。
    fn most_frames(&self) -> usize {
        let planned = self.live.plan.as_ref().and_then(|plan| plan.video);
        let frame_rate = planned.map_or(self.settings.max_frame_rate, |video| video.frame_rate);
        self.settings.frames(frame_rate)
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn close(&mut self, id: ConnId) {
        self.outputs
            .push_back(Output::Below(Request::Close { conn: id }));
    }

    fn conn_mut(&mut self, id: ConnId) -> Option<&mut Conn> {
        self.fresh
            .iter_mut()
            .chain(self.live.conns_mut())
            .find(|conn| conn.id == id)
    }

    /// 关闭本次投屏的各条连接，回到等待车机接入的状态。尚未发来数据的新连接不属于本次投屏，予以保留。
    fn hang_up(&mut self) {
        let fresh = Live::new(&self.settings);
        let ended = core::mem::replace(&mut self.live, fresh);
        for conn in [ended.c2p, ended.p2c, ended.control, ended.video]
            .into_iter()
            .flatten()
        {
            self.close(conn.id);
        }
    }

    /// 一次投屏到此结束：关闭仍未断开的连接，向上层报告一次结束。
    fn end(&mut self, reason: EndReason) {
        self.hang_up();
        self.report(SinkNotice::Ended(reason));
    }

    /// 车机的连接断开时结束的原因：车机此前要求过停止投屏时，是它要求停止，否则是它关闭了连接。
    /// 车机在要求停止之后可能不等应答即关闭各条连接。
    fn departure(&self) -> EndReason {
        match self.live.leaving_by {
            Some(_) => EndReason::Requested,
            None => EndReason::PeerClosed,
        }
    }

    /// 车机要求过停止投屏，且对它的应答已被下层取走：结束本次投屏。
    fn leave_if_answered(&mut self) {
        let answered = |conn: &Conn| conn.outbox.is_empty();
        if self.live.leaving_by.is_some() && self.live.c2p.as_ref().is_some_and(answered) {
            self.end(EndReason::Requested);
        }
    }

    /// 车机在某个端口上建立了连接。业务端口上的连接先保留并等待其发来数据，至多保留 [`FRESH`] 条；其他端口上
    /// 新的连接取代先前的连接。投屏进行中控制端口、视频端口上建立连接，同样视为车机有数据到达。
    ///
    /// 各条连接上均没有验证：已有请求通道时，控制端口、视频端口上不是来自车机的地址的连接随即关闭。
    fn accepted(&mut self, now: Instant, port: u16, id: ConnId, from: IpAddr) {
        if port != BUSINESS && self.live.elsewhere(from) {
            return self.close(id);
        }
        if port != BUSINESS && self.live.heard.is_some() {
            self.live.heard = Some(now);
        }
        let replaced = match port {
            BUSINESS => {
                let oldest = (self.fresh.len() == FRESH).then(|| self.fresh.remove(0));
                self.fresh.push(Conn::new(id, from, Kind::Business));
                oldest
            }
            CONTROL => {
                self.release_held();
                self.live
                    .control
                    .replace(Conn::new(id, from, Kind::Control))
            }
            VIDEO => {
                let old = self.live.video.replace(Conn::new(id, from, Kind::Control));
                // 车机此前请求的帧是在先前的连接上请求的。
                self.forget_pulls();
                if old.is_some() && self.live.picture == Picture::Showing {
                    self.await_keyframe();
                }
                old
            }
            _ => return self.close(id),
        };
        if let Some(old) = replaced {
            self.close(old.id);
        }
        self.resume_if_whole();
    }

    /// 车机声明它的投屏应用进入后台，或回到前台。
    fn run(&mut self, now: Instant, run: Run) {
        match (run, self.live.picture) {
            (Run::Background, _) => {
                self.withdraw();
                self.live.picture = Picture::Away;
                self.hide();
            }
            (Run::Foreground, Picture::Away | Picture::Interrupted { .. }) => {
                self.live.picture = Picture::Returning { since: now };
                self.resume_if_whole();
            }
            (Run::Foreground, Picture::Showing | Picture::Returning { .. }) => {}
        }
    }

    /// 到达唤醒时刻的处理：车机无数据的时间过长，或等待画面恢复超过时限时，按掉线结束；画面中断时间过长时向上层报告不再显示。
    fn advance(&mut self, now: Instant) {
        let limit = self.silence_limit();
        if self.live.heard.is_some_and(|heard| now >= heard + limit) {
            return self.end(EndReason::Timeout);
        }
        if self.live.leaving_by.is_some_and(|by| now >= by) {
            return self.end(EndReason::Requested);
        }
        if self.live.hold.is_some_and(|hold| now >= hold) {
            self.answer_empty(now);
        }
        match self.live.picture {
            Picture::Interrupted { since } | Picture::Returning { since }
                if now >= since + PICTURE_RETURN_LIMIT =>
            {
                self.end(EndReason::Timeout);
            }
            Picture::Interrupted { since } if now >= since + PICTURE_HIDDEN_AFTER => self.hide(),
            _ => {}
        }
    }

    /// 车机在某条连接上发来字节。处理完一个包之后，该连接可能已改变角色，也可能已被关闭。
    ///
    /// 每一轮循环或者消耗一个包，或者终止：解码器报错时丢弃已到达的字节，此后不再给出任何包。
    /// 循环次数因此不超过已到达的字节数，与出错之后其他部分的处理无关。
    fn data(&mut self, now: Instant, id: ConnId, bytes: BytesMut) {
        let Some(conn) = self.conn_mut(id) else {
            return;
        };
        conn.decoder.push(bytes);
        while let Some(role) = self.role(id) {
            let polled = self.conn_mut(id).map(|conn| conn.decoder.poll());
            match polled {
                Some(Ok(Some(packet))) => {
                    self.packet(now, role, id, packet);
                    if self.swamped(role, id) {
                        self.end(EndReason::Internal);
                    }
                }
                Some(Err(_)) => self.malformed(role, id),
                Some(Ok(None)) | None => break,
            }
        }
        if self
            .role(id)
            .is_some_and(|role| !matches!(role, Role::Fresh))
        {
            self.live.heard = Some(now);
        }
    }

    /// 承载应答的连接 `id` 上，车机尚未取走的应答超过了 [`MOST_UNSENT`]。视频连接上待发送的是画面，
    /// 至多一帧，其大小不受该上限约束。
    fn swamped(&mut self, role: Role, id: ConnId) -> bool {
        let unsent = |conn: &mut Conn| conn.outbox.bytes();
        !matches!(role, Role::Video) && self.conn_mut(id).map(unsent) > Some(MOST_UNSENT)
    }

    /// 车机可以没有数据到达的最长时间。
    fn silence_limit(&self) -> Duration {
        let quiet = self.live.car.quiet(self.settings.medium);
        if self.live.picture == Picture::Showing {
            quiet
        } else {
            quiet + AWAY_MARGIN
        }
    }

    /// 一条连接上的字节不符合协议。尚未发来过数据的连接只关闭它本身；属于本次投屏的连接，整次投屏到此结束。
    fn malformed(&mut self, role: Role, id: ConnId) {
        if matches!(role, Role::Fresh) {
            self.fresh.retain(|conn| conn.id != id);
            self.close(id);
        } else {
            self.end(EndReason::Internal);
        }
    }

    fn role(&self, id: ConnId) -> Option<Role> {
        let has = |conn: &Option<Conn>| conn.as_ref().is_some_and(|conn| conn.id == id);
        if self.fresh.iter().any(|conn| conn.id == id) {
            Some(Role::Fresh)
        } else if has(&self.live.c2p) {
            Some(Role::C2P)
        } else if has(&self.live.p2c) {
            Some(Role::P2C)
        } else if has(&self.live.control) {
            Some(Role::Control)
        } else if has(&self.live.video) {
            Some(Role::Video)
        } else {
            None
        }
    }

    fn packet(&mut self, now: Instant, role: Role, id: ConnId, packet: Packet) {
        match role {
            Role::Fresh => self.opened(now, id, packet),
            Role::C2P => self.c2p(now, packet),
            Role::P2C => self.p2c(packet),
            Role::Control => self.control(packet),
            Role::Video => self.video(now, packet),
        }
    }
}

#[derive(Clone, Copy)]
enum Role {
    /// 业务端口上尚未发来数据的连接。
    Fresh,
    C2P,
    P2C,
    Control,
    Video,
}

impl Machine for Sink {
    type Down = Streams;
    type Up = SinkEnd;
    type Job = core::convert::Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { port, conn, from }) => {
                self.accepted(now, port, conn, from.ip());
            }
            Input::Below(Notice::Data { conn, bytes }) => self.data(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => match self.role(conn) {
                Some(Role::Fresh) => self.fresh.retain(|fresh| fresh.id != conn),
                Some(Role::C2P | Role::P2C) => {
                    self.live.forget(conn);
                    self.end(self.departure());
                }
                Some(Role::Control) => {
                    self.live.forget(conn);
                    self.picture_closed(now);
                }
                Some(Role::Video) => {
                    self.live.forget(conn);
                    self.forget_pulls();
                    self.picture_closed(now);
                }
                None => {}
            },
            Input::Above(SinkRequest::Start(plan)) => self.start(plan),
            Input::Above(SinkRequest::Content(content)) => self.content(now, content),
            Input::Above(SinkRequest::Stop(_)) => self.hang_up(),
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
        }
        self.advance(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        let silence = self.live.heard.map(|heard| heard + self.silence_limit());
        let picture = match self.live.picture {
            Picture::Interrupted { since } if !self.live.hidden => {
                Some(since + PICTURE_HIDDEN_AFTER)
            }
            Picture::Interrupted { since } | Picture::Returning { since } => {
                Some(since + PICTURE_RETURN_LIMIT)
            }
            Picture::Showing | Picture::Away => None,
        };
        [silence, picture, self.live.hold, self.live.leaving_by]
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
        if let Some(conn) = self.live.p2c.as_mut().filter(|conn| conn.id == lane) {
            self.live.sound.release(now, budget, &mut conn.outbox);
        }
        // 视频连接上的上一帧已被取尽时，车机请求过的下一帧此时交出。
        self.serve(now);
        if let Some(conn) = self.conn_mut(lane) {
            conn.outbox.transfer(budget, out);
        }
        self.leave_if_answered();
    }

    fn check(&self) -> Result<(), String> {
        if self.fresh.len() > FRESH {
            return Err(String::from("业务端口上保留的新连接超过了上限"));
        }
        if self.live.backlog.len() > self.most_frames() {
            return Err(String::from("缓存的帧超过了上限"));
        }
        if self.live.backlog.len() > 1 && self.live.waiting() > MOST_WAITING {
            return Err(String::from("缓存的帧的字节数超过了上限"));
        }
        if self.live.awaiting_keyframe && !self.live.backlog.is_empty() {
            return Err(String::from("等待关键帧期间仍缓存有帧"));
        }
        // 比较能力所依据的各项，不重新写出能力：驱动在每次调用之后核对一次。
        if self.live.offered != self.live.car.basis(self.settings.max_frame_rate) {
            return Err(String::from("向上层报告的能力与对车机的了解不符"));
        }
        if self.live.view.is_none() && self.live.held.iter().any(Option::is_some) {
            return Err(String::from("没有视图，却记录有处于按下状态的手指"));
        }
        if self.live.picture != Picture::Showing && !self.live.backlog.is_empty() {
            return Err(String::from("画面不在显示，却缓存有帧"));
        }
        if self.live.video.is_none() && self.live.wanted > 0 {
            return Err(String::from("没有视频连接，却记录有车机请求过的帧"));
        }
        if self.live.hold.is_some() != (self.live.wanted > 0) {
            return Err(String::from("应答空帧的时刻与车机有无尚未应答的请求不符"));
        }
        if self.live.hidden && self.live.picture == Picture::Showing {
            return Err(String::from("画面在显示，向上层报告的却是不显示"));
        }
        if self.live.recording.is_some() && self.live.p2c.is_none() {
            return Err(String::from("没有下行通道，却记录有已请求车机开始的录音"));
        }
        if self.live.c2p.is_some() && self.live.scattered() {
            return Err(String::from("本次投屏的各条连接来自不止一个地址"));
        }
        if self.live.leaving_by.is_some() && self.live.c2p.is_none() {
            return Err(String::from("没有车机的请求通道，却记录有它停止投屏的要求"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
