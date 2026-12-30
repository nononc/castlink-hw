//! 浏览器接收端的状态机：在一个端口上提供接收页面，把投屏的画面与声音发给打开页面的各个浏览器，
//! 并把它们的触控交给上层。
//!
//! 下方是字节流；上方是中间模型的接收端边界（[`SinkEnd`]）。
//!
//! 构造之后即在给定的端口上监听；没有给出端口时不监听，状态机此后不做任何事。没有浏览器时只占用
//! 监听的端口：不保留画面，没有缓冲区，也没有定时的唤醒。
//!
//! 每条连接上先读取一个 HTTP 请求：
//!
//! - `GET /`：应答接收页面（见 [`crate::page`]），随后关闭连接。
//! - `GET /stream`：升级为 WebSocket，此后该连接属于一个浏览器（下称观众）。
//! - 其他路径应答 404，其他方法应答 405。
//!
//! 请求不以本机的地址打开（`Host` 须为一个 IPv4 地址，其后可以有端口）时应答 403：别处的网页因此
//! 无法借一个解析到本机的域名读取画面。升级的请求带有 `Origin` 时，它须与 `Host` 指向同一处。
//!
//! 观众发来的第一条消息（[`Inbound::Ready`]）给出它解码的途径与窗口的大小。此前没有观众时，向上层
//! 报告一次能力（[`SinkNotice::Offer`]）：画面的大小首先取该观众的窗口，按比例缩小到设定的大小之内；
//! 内容源无法提供该大小时（有的协议只有固定的几种画面大小），可以是几种常见的大小之一（见 [`accepted`]），
//! 由页面缩放到窗口之内。其后到来的观众沿用已定的大小，同样由页面缩放。计划中画面的大小由另一个接收端
//! 决定时亦然。会话下达计划与内容之后：
//!
//! - 画面的配置到达时，向每个观众告知格式；以分片的 MP4 播放的观众另得到初始化段（见 [`crate::fmp4`]）。
//! - 每个观众自一个关键帧起接收画面。观众到来时、它需要关键帧时，向上层请求一个关键帧。
//! - 以分片的 MP4 播放的观众只能自关键帧起丢弃已播放的内容：有这样的观众时，相隔若干帧请求一个关键帧，
//!   帧数按计划中每秒的帧数取四秒，不少于 [`KEYFRAME_EVERY`]。
//! - 本次投屏的第一帧画面交给某个观众时，向上层报告一次进展。
//! - 某个观众待发送的数据超过 [`MOST_UNSENT`]、或它尚未取尽的最早一帧画面已等待超过 [`MOST_LATE`] 时，
//!   不再向它追加画面与声音，其余观众不受影响；待发送的数据降到 [`RESUME_UNSENT`]、尚未取走的画面先后
//!   相隔不超过 [`RESUME_LATE`] 之后，它自下一个关键帧起继续接收。上限与恢复的门限之间留有间隔：
//!   在上限附近起伏的观众不致每次略低于上限即请求一个关键帧。字节数的上限约束所占的内存；
//!   时长的上限约束画面落后的时长，与码率无关。
//! - 声音逐段发给各个观众。接收端没有麦克风。
//! - 观众的触控按画面内的比例交给上层；各个观众的触点合用一组编号。观众离开时，它尚未抬起的触点被取消。
//! - 投屏期间会话下达新的计划时，画面没有变化的，配置与各个观众接收的进度均保留；有变化的，各个观众
//!   待新的配置到达时重新被告知格式。某一路声音的格式有变化时，该路停止。
//!
//! 观众的页面每秒发来一条消息；超过 [`SILENCE`] 没有任何消息的观众被关闭。观众的探询（页面的 `ping`
//! 与协议中的 Ping）只在它待发送的数据没有过多（同上）、且没有被告知结束时应答：探询由对端发起，
//! 不取走数据的对端因此无法使待发送的数据不断增长。
//!
//! 最后一个观众离开之后经过 [`LINGER`] 仍没有观众时，向上层报告结束：页面重新载入、网络短暂中断时观众
//! 随即返回，不必为此结束投屏。结束的原因是对端要求停止（[`EndReason::Requested`]）：关闭页面是使用者的
//! 意愿，上层不把它计为失败，观众再来时投屏随即开始。会话要求停止时，告知各个观众本次投屏
//! 已经结束并关闭它们的连接，不报告结束；页面随后自行重新连接，届时再次报告能力。
//!
//! 参照 CastLink 的 `Sources/Sinks/BrowserReceiver` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::time::Duration;

use box_model::audio::{Format, Lane, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoWanted};
use box_model::endpoint::{Content, Feedback, SinkEnd, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Phase, Point, Ratio, Touch};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{self, ConnId, Notice, Streams};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::Bytes;
use link_http::request::{Decoder as Reader, Method, Request};
use link_http::response::{Response, Status};
use link_http::websocket::{self, Message, Opcode, Role};

use crate::fmp4::{self, Track};
use crate::page;
use crate::wire::{self, Decoder, End, Inbound, View};

/// 同时办理的连接数上限，含尚在读取请求的连接与各个观众。
pub const MOST_CONNECTIONS: usize = 12;
/// 观众的个数上限。
pub const MOST_VIEWERS: usize = 4;
/// 一条连接自建立起，至多经过该时长须已办理完毕或成为观众。
pub const PATIENCE: Duration = Duration::from_secs(10);
/// 观众超过该时长没有任何消息时被关闭。
pub const SILENCE: Duration = Duration::from_secs(10);
/// 最后一个观众离开之后，经过该时长仍没有观众时报告结束。
pub const LINGER: Duration = Duration::from_secs(5);
/// 观众发来的一条消息的字节数上限。
pub const MOST_MESSAGE: usize = 16 * 1024;
/// 一个观众待发送的数据超过该字节数时，不再向它追加画面与声音。
pub const MOST_UNSENT: usize = 4 * 1024 * 1024;
/// 待发送的数据超过 [`MOST_UNSENT`] 的观众，待发送的数据降到不多于该字节数时才重新向它追加。
pub const RESUME_UNSENT: usize = MOST_UNSENT / 2;
/// 某个观众尚未取走的画面先后相隔的时长上限：尚未被它取尽的最早一帧画面已等待超过该时长时，不再向它追加。
///
/// 字节数的上限在码率较低时相当于很长的时长（码率为 8 Mbit/s 时 [`MOST_UNSENT`] 约合 4 秒）。
/// 该上限长于无线链路上其他无线电占用射频所致的停顿（一两百毫秒），短暂的停顿因此不致向内容源请求关键帧；
/// 接收页面在画面落后一秒有余时自行跳到最新的画面，更早的内容发给它也不再显示。
pub const MOST_LATE: Duration = Duration::from_secs(1);
/// 不再追加的观众，尚未取走的画面先后相隔不超过该时长时才重新向它追加。
pub const RESUME_LATE: Duration = Duration::from_millis(500);
/// 记录画面排入时刻的间隔：相隔不足该时长排入的各帧按其中最早一帧的时刻计，时长的计量因此精确到该间隔，
/// 而为一个观众记录的时刻不多于 [`MOST_MARKS`] 个。
const MARK_EVERY: Duration = Duration::from_millis(10);
/// 为一个观众记录的时刻的个数上限：[`MOST_LATE`] 之内相隔 [`MARK_EVERY`] 的时刻。
const MOST_MARKS: usize = 101;
/// 同时处于按下状态的触点数上限，各个观众合计。
pub const MOST_POINTERS: u8 = 10;
/// 有观众以分片的 MP4 播放时，相隔至多该帧数请求一个关键帧；计划中每秒的帧数较高时取四秒的帧数。
pub const KEYFRAME_EVERY: u32 = 60;

/// 接收页面随应答附带的各个头：应答之后关闭连接；浏览器不缓存，不猜测正文的种类；页面不得被其他页面嵌入。
const STANDING: &str = "Connection: close\r\nCache-Control: no-store\r\n\
     X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
     Content-Security-Policy: frame-ancestors 'none'\r\n";

/// 接收端的设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 提供接收页面的端口；没有时不提供。
    pub port: Option<u16>,
    /// 在页面上显示的名称。
    pub name: String,
    /// 画面的大小的上限；观众没有给出窗口的大小时即取该大小。
    pub size: Size,
    /// 每秒的帧数上限。
    pub frame_rate: u8,
}

impl Settings {
    /// 在端口 `port` 上提供，名称为 `name`；画面至多 1920×1080，每秒至多 30 帧。
    pub fn on(port: Option<u16>, name: &str) -> Settings {
        Settings {
            port,
            name: String::from(name),
            size: Size {
                width: 1920,
                height: 1080,
            },
            frame_rate: 30,
        }
    }
}

/// 画面的大小：窗口按比例缩小到 `most` 之内，宽与高各取偶数，且不小于 `least`。
/// 没有给出窗口时取 `most`。
pub fn fitted(view: Option<View>, most: Size, least: u16) -> Size {
    let Some(view) = view else {
        return most;
    };
    // 高为零时按一计：宽也为零时，下面以高为除数。
    let (width, height) = (u64::from(view.width), u64::from(view.height.max(1)));
    let (most_wide, most_tall) = (u64::from(most.width), u64::from(most.height));
    // 两条边各自缩小的比例中较小的一个；窗口不大于上限时不放大。
    let (scaled_wide, scaled_tall) = if width * most_tall > height * most_wide {
        (most_wide.min(width), height * most_wide.min(width) / width)
    } else {
        (
            width * most_tall.min(height) / height,
            most_tall.min(height),
        )
    };
    let even = |side: u64, most: u16| {
        let side = u16::try_from(side).unwrap_or(most).min(most);
        (side & !1).max(least & !1)
    };
    Size {
        width: even(scaled_wide, most.width),
        height: even(scaled_tall, most.height),
    }
}

/// 只有固定的几种画面大小的内容源通常也能提供的大小，由小到大。
pub const COMMON: [Size; 3] = [
    Size {
        width: 800,
        height: 480,
    },
    Size {
        width: 1280,
        height: 720,
    },
    Size {
        width: 1920,
        height: 1080,
    },
];

/// 接收端可以接收的各种画面大小，依优先的次序。
///
/// 首先是按窗口得出的大小（见 [`fitted`]）。其后是 [`COMMON`] 中不超出 `most` 的各种，由页面缩放到窗口之内：
/// 有一边不小于按窗口得出的大小的（显示时不必放大）在前，由小到大；其余的在后，由大到小。
pub fn accepted(view: Option<View>, most: Size, least: u16) -> Vec<Size> {
    let wanted = fitted(view, most, least);
    let within = |size: &Size| size.width <= most.width && size.height <= most.height;
    let enough = |size: &Size| size.width >= wanted.width || size.height >= wanted.height;
    let common = COMMON
        .iter()
        .filter(|size| within(size) && **size != wanted);
    let larger = common.clone().filter(|size| enough(size));
    let smaller = common.rev().filter(|size| !enough(size));
    core::iter::once(&wanted)
        .chain(larger)
        .chain(smaller)
        .copied()
        .collect()
}

/// 一个观众处于按下状态的一个触点。
struct Pressed {
    /// 页面给出的编号。
    id: i64,
    /// 交给上层的编号。
    pointer: u8,
    point: Point,
}

/// 一个观众：升级为 WebSocket 的一条连接。
struct Viewer {
    frames: websocket::Decoder,
    /// 它解码的途径；尚未就绪时没有。
    decoder: Option<Decoder>,
    /// 当前的画面配置已告知它。
    informed: bool,
    /// 它正在接收画面：自某个关键帧起，其后的每一帧均已交给它。
    following: bool,
    /// 已为它请求过关键帧，此后它尚未接上。
    asked: bool,
    pressed: Vec<Pressed>,
    /// 已告知它本次投屏结束：待发送的数据取尽之后关闭。
    closing: bool,
}

/// 一条连接所处的步骤。
enum Stage {
    /// 请求尚未到齐。
    Reading(Reader),
    /// 应答尚未被取尽：取尽之后关闭。
    Answering,
    Viewing(Viewer),
}

struct Conn {
    stage: Stage,
    unsent: Segments,
    /// 到该时刻关闭：读取请求与应答的期限，或观众没有消息的期限。
    until: Instant,
    /// 某一帧画面到达时待发送的数据过多（见 [`Conn::behind`]），此后尚未降到恢复的门限。
    held: bool,
    /// 已被下层取走的字节数。
    taken: u64,
    /// 尚未被取尽的各帧画面排入的时刻，先后相隔不少于 [`MARK_EVERY`]。
    marks: VecDeque<Mark>,
}

/// 若干帧相继排入的画面：其中最早一帧排入的时刻，以及最后一帧的末尾在该连接发出的全部字节中的位置。
struct Mark {
    queued: Instant,
    end: u64,
}

/// 浏览器接收端的状态机。
pub struct Browser {
    settings: Settings,
    outputs: VecDeque<OutputOf<Browser>>,
    conns: BTreeMap<ConnId, Conn>,
    /// 已向上层报告能力，此后既没有报告结束，也没有被要求停止。
    offered: bool,
    plan: Option<Plan>,
    /// 当前的画面配置，以及由它得出的初始化段所依据的内容（参数集不可用时没有）。
    config: Option<(VideoConfig, Option<Track>)>,
    /// 下一个片段的序号。
    sequence: u32,
    /// 下一个片段在媒体时间线上的时刻。
    decode_time: u64,
    /// 上一帧画面到达的时刻。
    last_frame: Option<Instant>,
    /// 上一个关键帧之后的帧数。
    since_keyframe: u32,
    /// 已因帧数向上层请求关键帧，此后尚未到达。
    refreshing: bool,
    /// 本次投屏已有画面交给某个观众。
    pictured: bool,
    /// 各路声音正在采用的格式。
    sounding: PerLane<Option<Format>>,
    /// 最后一个观众已离开：到该时刻仍没有观众时报告结束。
    leaving_at: Option<Instant>,
}

/// 请求是否以本机的地址打开：`Host` 恰有一个，是一个 IPv4 地址，其后可以有端口。
fn addressed(request: &Request) -> bool {
    let mut hosts = request.headers.iter().filter(|(name, _)| name == "host");
    let (Some((_, host)), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let address = match host.split_once(':') {
        Some((address, port)) if port.parse::<u16>().is_ok() => address,
        Some(_) => return false,
        None => host,
    };
    address.parse::<Ipv4Addr>().is_ok()
}

/// 升级的请求是否出自本页：没有 `Origin`，或它与 `Host` 指向同一处。
fn own(request: &Request) -> bool {
    let host = request.header("host");
    let origin = request.header("origin");
    origin.is_none_or(|origin| origin.strip_prefix("http://") == host)
}

/// 距单调时刻的起点的微秒数。
fn micros(at: Instant) -> u64 {
    u64::try_from(at.since_origin().as_micros()).unwrap_or(u64::MAX)
}

/// 画面内的比例：0 至 1 之间的数换算为 0 至 65535，超出范围的取端点。
fn ratio(part: f64) -> Ratio {
    let scaled = wire::whole(part * f64::from(u16::MAX) + 0.5, u32::from(u16::MAX));
    Ratio(u16::try_from(scaled).unwrap_or(u16::MAX))
}

impl Viewer {
    fn new() -> Self {
        Viewer {
            frames: websocket::Decoder::new(Role::Server, MOST_MESSAGE),
            decoder: None,
            informed: false,
            following: false,
            asked: false,
            pressed: Vec::new(),
            closing: false,
        }
    }

    /// 已就绪且没有被告知结束的观众：计入观众的人数，接收画面与声音。
    fn watching(&self) -> bool {
        self.decoder.is_some() && !self.closing
    }
}

impl Conn {
    fn viewer(&self) -> Option<&Viewer> {
        match &self.stage {
            Stage::Viewing(viewer) => Some(viewer),
            Stage::Reading(_) | Stage::Answering => None,
        }
    }

    fn viewer_mut(&mut self) -> Option<&mut Viewer> {
        match &mut self.stage {
            Stage::Viewing(viewer) => Some(viewer),
            Stage::Reading(_) | Stage::Answering => None,
        }
    }

    /// 待发送的数据过多：不再向它追加画面与声音。待发送的字节数超过 [`MOST_UNSENT`]，或尚未取尽的最早一帧
    /// 画面至 `now` 已等待超过 [`MOST_LATE`] 时如此；此后字节数降到 [`RESUME_UNSENT`]、尚未取走的画面先后
    /// 相隔不超过 [`RESUME_LATE`] 才不再算作过多：在上限附近起伏的观众否则每次略低于上限即重新接收，
    /// 并各请求一个关键帧。
    fn behind(&self, now: Instant) -> bool {
        let unsent = self.unsent.bytes();
        let oldest = self.marks.front().map(|mark| mark.queued);
        let newest = self.marks.back().map(|mark| mark.queued);
        let since = |later: Instant| oldest.map(|oldest| later.saturating_duration_since(oldest));
        let late = since(now).is_some_and(|waited| waited > MOST_LATE);
        let spread = newest.and_then(since);
        let spread = spread.is_some_and(|apart| apart > RESUME_LATE);
        unsent > MOST_UNSENT || late || (self.held && (unsent > RESUME_UNSENT || spread))
    }

    /// 可以应答该观众的探询：待发送的数据没有过多，它也没有被告知结束。
    fn answerable(&self, now: Instant) -> bool {
        !self.behind(now) && self.viewer().is_some_and(|viewer| !viewer.closing)
    }

    /// 一帧画面已在 `now` 排入待发送的数据：记录它的时刻。
    fn mark(&mut self, now: Instant) {
        let end = self.taken + self.unsent.bytes() as u64;
        match self.marks.back_mut() {
            Some(mark) if now.saturating_duration_since(mark.queued) < MARK_EVERY => mark.end = end,
            _ => self.marks.push_back(Mark { queued: now, end }),
        }
    }

    /// 下层取走至多 `budget` 个字节：已被取尽的各帧画面不再记录。
    fn take(&mut self, budget: usize, out: &mut Segments) {
        let before = self.unsent.bytes();
        self.unsent.transfer(budget, out);
        self.taken += (before - self.unsent.bytes()) as u64;
        while self
            .marks
            .front()
            .is_some_and(|mark| mark.end <= self.taken)
        {
            self.marks.pop_front();
        }
    }

    /// 追加一条文本消息。
    fn say(&mut self, text: String) {
        self.unsent
            .push(websocket::header(Opcode::Text, text.len()));
        self.unsent.push(Bytes::from(text));
    }

    /// 追加一条二进制消息：`head` 之后是 `body`，后者不复制。
    fn send(&mut self, head: &[u8], body: Bytes) {
        let len = head.len() + body.len();
        self.unsent.push(websocket::header(Opcode::Binary, len));
        self.unsent.push(Bytes::copy_from_slice(head));
        self.unsent.push(body);
    }
}

impl Browser {
    pub fn new(settings: Settings) -> Self {
        let listen = settings.port.map(|port| stream::Request::Listen { port });
        Browser {
            settings,
            outputs: listen.into_iter().map(Output::Below).collect(),
            conns: BTreeMap::new(),
            offered: false,
            plan: None,
            config: None,
            sequence: 1,
            decode_time: 0,
            last_frame: None,
            since_keyframe: 0,
            refreshing: false,
            pictured: false,
            sounding: PerLane::default(),
            leaving_at: None,
        }
    }

    /// 观众的人数：已就绪且没有被告知结束的。
    pub fn viewers(&self) -> usize {
        let viewers = self.conns.values().filter_map(Conn::viewer);
        viewers.filter(|viewer| viewer.watching()).count()
    }

    /// 正在办理的连接数。
    pub fn connections(&self) -> usize {
        self.conns.len()
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn close(&mut self, conn: ConnId) {
        let close = stream::Request::Close { conn };
        self.outputs.push_back(Output::Below(close));
    }

    /// 向上层报告的能力：画面可取的各种大小由 `view` 得出；各路声音为未压缩的若干种格式；没有麦克风；只有触控。
    fn offer(&self, view: Option<View>) -> SinkOffer {
        let pcm = |sample_rate, channels| Format {
            sample_rate,
            channels,
        };
        let stereo = Vec::from([pcm(48_000, 2), pcm(44_100, 2)]);
        SinkOffer {
            video: Some(VideoWanted {
                codecs: Vec::from([Codec::H264]),
                sizes: accepted(view, self.settings.size, 320),
                max_frame_rate: self.settings.frame_rate,
            }),
            audio: PerLane {
                media: stereo.clone(),
                guidance: stereo,
                voice: Vec::from([pcm(24_000, 1), pcm(16_000, 1)]),
                call: Vec::from([pcm(16_000, 1), pcm(24_000, 1), pcm(8_000, 1)]),
            },
            microphone: Vec::new(),
            inputs: InputKinds {
                touch: true,
                keys: false,
                rotary: false,
            },
        }
    }

    /// 按计划开始，或在投屏期间按新的计划继续。
    ///
    /// 计划中的画面没有变化时，内容源不再给出配置：已有的配置、时间线与各个观众接收的进度均保留，
    /// 格式有变化的各路声音停止，待内容源按新的格式重新开始。画面有变化时，此前的内容一概作废。
    fn start(&mut self, plan: Plan) {
        match self.plan.take() {
            Some(before) if before.video == plan.video => {
                for lane in Lane::ALL {
                    if before.audio.get(lane) != plan.audio.get(lane) {
                        *self.sounding.get_mut(lane) = None;
                    }
                }
            }
            _ => self.forget(),
        }
        self.plan = Some(plan);
    }

    /// 本次投屏的内容作废：计划、配置、时间线与各路声音。
    fn forget(&mut self) {
        self.plan = None;
        self.config = None;
        self.sequence = 1;
        self.decode_time = 0;
        self.last_frame = None;
        self.since_keyframe = 0;
        self.refreshing = false;
        self.pictured = false;
        self.sounding = PerLane::default();
        // 各个观众须重新被告知格式，届时自下一个关键帧起接收。
        for viewer in self.conns.values_mut().filter_map(Conn::viewer_mut) {
            viewer.informed = false;
            viewer.asked = false;
        }
    }

    /// 以 `status` 应答一条正在读取请求的连接，应答取尽之后关闭。
    fn answer(&mut self, conn: ConnId, status: Status) {
        if let Some(visit) = self.conns.get_mut(&conn) {
            visit.unsent.push(Response::bare(status).encode());
            visit.stage = Stage::Answering;
        }
    }

    /// 应答接收页面。页面的原文不复制。
    fn serve_page(&mut self, conn: ConnId) {
        let Some(visit) = self.conns.get_mut(&conn) else {
            return;
        };
        let head = alloc::format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n{STANDING}\r\n",
            page::KIND,
            page::len()
        );
        let (before, after) = page::around();
        visit.unsent.push(Bytes::from(head));
        visit.unsent.push(Bytes::from_static(before.as_bytes()));
        visit.unsent.push(Bytes::from(page::version()));
        visit.unsent.push(Bytes::from_static(after.as_bytes()));
        visit.stage = Stage::Answering;
    }

    /// 一条连接上的请求已到齐。
    fn asked(&mut self, now: Instant, conn: ConnId, request: &Request) {
        let path = request.target.split('?').next().unwrap_or_default();
        if !addressed(request) {
            return self.answer(conn, Status::Forbidden);
        }
        if request.method != Method::Get {
            return self.answer(conn, Status::MethodNotAllowed);
        }
        match path {
            "/" => self.serve_page(conn),
            "/stream" => {
                let Some(key) = websocket::upgrade(request) else {
                    return self.answer(conn, Status::BadRequest);
                };
                if !own(request) {
                    return self.answer(conn, Status::Forbidden);
                }
                let viewing = self.conns.values().filter_map(Conn::viewer).count();
                if viewing >= MOST_VIEWERS {
                    return self.answer(conn, Status::Unavailable);
                }
                if let Some(visit) = self.conns.get_mut(&conn) {
                    visit.unsent.push(websocket::switching(key));
                    visit.stage = Stage::Viewing(Viewer::new());
                    visit.until = now + SILENCE;
                }
            }
            _ => self.answer(conn, Status::NotFound),
        }
    }

    /// 向一个已就绪的观众告知当前的画面格式；以分片的 MP4 播放的观众另得到初始化段。
    /// 尚无配置、或参数集无法用于分片的 MP4 时不告知。
    fn inform(&mut self, conn: ConnId) {
        let (Some((_, track)), Some(plan)) = (&self.config, &self.plan) else {
            return;
        };
        let Some(video) = plan.video else {
            return;
        };
        let Some(visit) = self.conns.get_mut(&conn) else {
            return;
        };
        let Some(decoder) = visit.viewer().and_then(|viewer| viewer.decoder) else {
            return;
        };
        let (size, rate, name) = (video.size, video.frame_rate, &self.settings.name);
        match (decoder, track) {
            (Decoder::Frames, _) => visit.say(wire::format(decoder, "avc1", size, rate, name)),
            (Decoder::Segments, Some(track)) => {
                visit.say(wire::format(decoder, &track.codec(), size, rate, name));
                visit.send(&[wire::INIT], track.init());
            }
            (Decoder::Segments, None) => return,
        }
        if let Some(viewer) = visit.viewer_mut() {
            viewer.informed = true;
            viewer.following = false;
        }
    }

    /// 一个观众就绪：此前没有观众时报告能力；投屏正在进行时告知格式并请求一个关键帧。
    fn ready(&mut self, conn: ConnId, decoder: Decoder, view: Option<View>) {
        let Some(visit) = self.conns.get_mut(&conn) else {
            return;
        };
        let Some(viewer) = visit.viewer_mut() else {
            return;
        };
        if viewer.decoder.is_some() || viewer.closing {
            return;
        }
        viewer.decoder = Some(decoder);
        visit.say(wire::hello(&page::version(), true));
        self.leaving_at = None;
        if !self.offered {
            self.offered = true;
            let offer = self.offer(view);
            self.report(SinkNotice::Offer(offer));
        }
        if self.config.is_some() {
            self.inform(conn);
            self.refresh(conn);
        }
    }

    /// 为一个观众向上层请求关键帧；已为它请求过而它尚未接上时不重复请求。
    fn refresh(&mut self, conn: ConnId) {
        let viewer = self.conns.get_mut(&conn).and_then(Conn::viewer_mut);
        if let Some(viewer) = viewer.filter(|viewer| !viewer.asked) {
            viewer.asked = true;
            self.report(SinkNotice::Feedback(Feedback::KeyframeNeeded));
        }
    }

    /// 各个观众合用的编号中最小的一个空闲的。
    fn free_pointer(&self) -> Option<u8> {
        let viewers = self.conns.values().filter_map(Conn::viewer);
        let used: Vec<u8> = viewers
            .flat_map(|viewer| viewer.pressed.iter().map(|pressed| pressed.pointer))
            .collect();
        (0..MOST_POINTERS).find(|pointer| !used.contains(pointer))
    }

    fn touched(&mut self, pointer: u8, phase: Phase, point: Point) {
        let touch = Touch {
            pointer,
            phase,
            point,
        };
        self.report(SinkNotice::Feedback(Feedback::Input(Entered::Touch(touch))));
    }

    /// 一个观众报告了它此刻处于按下状态的全部触点：与此前的相比，新出现的按下，位置有变的移动，
    /// 不再出现的抬起。
    fn touches(&mut self, conn: ConnId, points: &[wire::Point]) {
        let placed = |point: &wire::Point| Point {
            x: ratio(point.x),
            y: ratio(point.y),
        };
        let Some(viewer) = self.conns.get_mut(&conn).and_then(Conn::viewer_mut) else {
            return;
        };
        let (kept, lifted): (Vec<Pressed>, Vec<Pressed>) = core::mem::take(&mut viewer.pressed)
            .into_iter()
            .partition(|pressed| points.iter().any(|point| point.id == pressed.id));
        viewer.pressed = kept;
        for pressed in lifted {
            self.touched(pressed.pointer, Phase::Ended, pressed.point);
        }
        for point in points {
            let at = placed(point);
            let viewer = self.conns.get_mut(&conn).and_then(Conn::viewer_mut);
            let known = viewer.and_then(|viewer| {
                let pressed = viewer.pressed.iter_mut();
                pressed.into_iter().find(|pressed| pressed.id == point.id)
            });
            match known {
                Some(pressed) if pressed.point == at => {}
                Some(pressed) => {
                    pressed.point = at;
                    let pointer = pressed.pointer;
                    self.touched(pointer, Phase::Moved, at);
                }
                None => {
                    let Some(pointer) = self.free_pointer() else {
                        continue;
                    };
                    let viewer = self.conns.get_mut(&conn).and_then(Conn::viewer_mut);
                    if let Some(viewer) = viewer {
                        viewer.pressed.push(Pressed {
                            id: point.id,
                            pointer,
                            point: at,
                        });
                        self.touched(pointer, Phase::Began, at);
                    }
                }
            }
        }
    }

    /// 观众发来的一条文本消息。无法读出时关闭该观众。
    fn told(&mut self, now: Instant, conn: ConnId, text: &str) {
        match wire::inbound(text) {
            Some(Inbound::Ready { decoder, view }) => self.ready(conn, decoder, view),
            Some(Inbound::Ping { asked }) => {
                let visit = self.conns.get_mut(&conn);
                if let Some(visit) = visit.filter(|visit| visit.answerable(now)) {
                    visit.say(wire::pong(asked, micros(now)));
                }
            }
            Some(Inbound::Touches(points)) => self.touches(conn, &points),
            Some(Inbound::Keyframe) => self.refresh(conn),
            Some(Inbound::Report) => {}
            None => self.drop_conn(now, conn),
        }
    }

    /// 观众的连接上到达了字节：逐条读出消息。
    fn heard(&mut self, now: Instant, conn: ConnId, bytes: &[u8]) {
        let Some(viewer) = self.conns.get_mut(&conn).and_then(Conn::viewer_mut) else {
            return;
        };
        viewer.frames.push(bytes);
        loop {
            let Some(visit) = self.conns.get_mut(&conn) else {
                return;
            };
            let Some(viewer) = visit.viewer_mut() else {
                return;
            };
            match viewer.frames.take() {
                Ok(None) => return,
                Ok(Some(message)) => {
                    visit.until = now + SILENCE;
                    match message {
                        Message::Text(text) => self.told(now, conn, &text),
                        Message::Ping(body) if visit.answerable(now) => {
                            visit
                                .unsent
                                .push(websocket::header(Opcode::Pong, body.len()));
                            visit.unsent.push(body);
                        }
                        Message::Ping(_) => {}
                        Message::Pong(_) => {}
                        Message::Binary(_) | Message::Close => return self.drop_conn(now, conn),
                    }
                }
                Err(_) => return self.drop_conn(now, conn),
            }
        }
    }

    /// 一条连接不复存在：它是观众时，取消它尚未抬起的触点；最后一个观众离开时开始计时。
    fn gone(&mut self, now: Instant, conn: ConnId) {
        let Some(visit) = self.conns.remove(&conn) else {
            return;
        };
        let Stage::Viewing(viewer) = visit.stage else {
            return;
        };
        for pressed in &viewer.pressed {
            self.touched(pressed.pointer, Phase::Cancelled, pressed.point);
        }
        if viewer.watching() && self.viewers() == 0 {
            self.leaving_at = Some(now + LINGER);
        }
    }

    /// 关闭一条连接。
    fn drop_conn(&mut self, now: Instant, conn: ConnId) {
        if self.conns.contains_key(&conn) {
            self.close(conn);
            self.gone(now, conn);
        }
    }

    /// 连接数已满时为新建立的连接腾出位置：关闭尚未交出任何字节的各条连接中期限最早的一条。
    /// 没有这样的连接时为 `false`。
    fn vacate(&mut self, now: Instant) -> bool {
        let idle = |visit: &Conn| matches!(&visit.stage, Stage::Reading(reader) if reader.idle());
        let waiting = self.conns.iter().filter(|(_, visit)| idle(visit));
        let earliest = waiting.min_by_key(|(_, visit)| visit.until);
        let Some(conn) = earliest.map(|(conn, _)| *conn) else {
            return false;
        };
        self.drop_conn(now, conn);
        true
    }

    /// 会话下达了画面的配置：向各个观众告知格式，各个观众自下一个关键帧起接收。
    fn configured(&mut self, config: VideoConfig) {
        let size = self.plan.as_ref().and_then(|plan| plan.video);
        let track = size.and_then(|video| Track::new(&config.parameter_sets, video.size));
        self.config = Some((config, track));
        let watching = |(conn, visit): (&ConnId, &Conn)| {
            let viewer = visit.viewer()?;
            viewer.watching().then_some(*conn)
        };
        let watching: Vec<ConnId> = self.conns.iter().filter_map(watching).collect();
        for conn in watching {
            self.inform(conn);
        }
    }

    /// 会话下达了一帧画面。
    fn pictured(&mut self, now: Instant, frame: &VideoFrame) {
        let Some((config, _)) = &self.config else {
            return;
        };
        // 每秒的帧数取自计划：计划由另一个接收端决定时，它可以高于设定的上限。
        let planned = self.plan.as_ref().and_then(|plan| plan.video);
        let rate = planned.map_or(1, |video| u32::from(video.frame_rate.max(1)));
        // 该帧在媒体时间线上占用的时长：与上一帧相隔的时长，不短于一毫秒，不长于六十分之一秒。
        // 成批到达的帧因此在时间线上只占很短的一段，播放不会由此落后。
        let longest = fmp4::TIMESCALE / rate.max(60);
        let apart = self.last_frame.map(|last| frame.received - last);
        let ticks = apart.map(|apart| apart.as_micros() * u128::from(fmp4::TIMESCALE) / 1_000_000);
        let ticks = ticks.map_or(longest, |ticks| u32::try_from(ticks).unwrap_or(longest));
        let duration = ticks.clamp(fmp4::TIMESCALE / 1000, longest);
        self.last_frame = Some(frame.received);
        self.since_keyframe = if frame.keyframe {
            self.refreshing = false;
            0
        } else {
            self.since_keyframe.saturating_add(1)
        };

        // 两种途径各自的内容只在有观众需要时生成。逐帧解码：关键帧以参数集开头。
        let mut plain: Option<Bytes> = None;
        let mut framed: Option<Option<(Bytes, Bytes)>> = None;
        let stamp = micros(frame.received);
        let (sequence, decode_time) = (self.sequence, self.decode_time);
        let (mut delivered, mut segmented, mut starving) = (false, false, Vec::new());
        for (conn, visit) in &mut self.conns {
            visit.held = visit.behind(now);
            let behind = visit.held;
            let Stage::Viewing(viewer) = &mut visit.stage else {
                continue;
            };
            let Some(decoder) = viewer.decoder.filter(|_| viewer.informed) else {
                continue;
            };
            segmented |= decoder == Decoder::Segments;
            if behind {
                viewer.following = false;
                continue;
            }
            if !viewer.following && !frame.keyframe {
                starving.push(*conn);
                continue;
            }
            match decoder {
                Decoder::Frames => {
                    let body = plain.get_or_insert_with(|| {
                        if frame.keyframe {
                            Bytes::from([&config.parameter_sets[..], &frame.data[..]].concat())
                        } else {
                            frame.data.clone()
                        }
                    });
                    let kind = if frame.keyframe {
                        wire::VIDEO_KEY
                    } else {
                        wire::VIDEO_DELTA
                    };
                    let (head, body) = (wire::timed(kind, stamp), body.clone());
                    visit
                        .unsent
                        .push(websocket::header(Opcode::Binary, head.len() + body.len()));
                    visit.unsent.push(Bytes::copy_from_slice(&head));
                    visit.unsent.push(body);
                }
                Decoder::Segments => {
                    let framed = framed.get_or_insert_with(|| {
                        let sample = fmp4::sample(&frame.data)?.freeze();
                        let len = u32::try_from(sample.len()).ok()?;
                        let head =
                            fmp4::fragment(sequence, decode_time, duration, frame.keyframe, len);
                        Some((head, sample))
                    });
                    let Some((fragment, sample)) = framed.clone() else {
                        continue;
                    };
                    let kind = if frame.keyframe {
                        wire::FRAGMENT_KEY
                    } else {
                        wire::FRAGMENT_DELTA
                    };
                    let head = wire::timed(kind, stamp);
                    let len = head.len() + fragment.len() + sample.len();
                    visit.unsent.push(websocket::header(Opcode::Binary, len));
                    visit.unsent.push(Bytes::copy_from_slice(&head));
                    visit.unsent.push(fragment);
                    visit.unsent.push(sample);
                }
            }
            viewer.following = true;
            viewer.asked = false;
            delivered = true;
            visit.mark(now);
        }
        if matches!(framed, Some(Some(_))) {
            self.sequence = self.sequence.wrapping_add(1);
            self.decode_time = self.decode_time.saturating_add(u64::from(duration));
        }
        for conn in starving {
            self.refresh(conn);
        }
        // 以分片的 MP4 播放的观众只能自关键帧起丢弃已播放的内容：相隔若干帧请求一个关键帧。
        let every = KEYFRAME_EVERY.max(rate * 4);
        if segmented && !self.refreshing && self.since_keyframe >= every {
            self.refreshing = true;
            self.report(SinkNotice::Feedback(Feedback::KeyframeNeeded));
        }
        if delivered && !self.pictured {
            self.pictured = true;
            self.report(SinkNotice::Progress(Progress::FirstPicture));
        }
    }

    /// 会话下达了某一路上的一段声音。
    fn sounded(&mut self, now: Instant, lane: Lane, data: &Bytes, received: Instant) {
        let Some(format) = *self.sounding.get(lane) else {
            return;
        };
        let head = wire::sound(micros(received), format, lane);
        for visit in self.conns.values_mut() {
            let watching = visit.viewer().is_some_and(Viewer::watching);
            if watching && !visit.behind(now) {
                visit.send(&head, data.clone());
            }
        }
    }

    /// 会话下达的一项内容。没有计划时不处理。
    fn content(&mut self, now: Instant, content: Content) {
        if self.plan.is_none() {
            return;
        }
        match content {
            Content::VideoConfig(config) => self.configured(config),
            Content::Video(frame) => self.pictured(now, &frame),
            Content::AudioStart { lane, format } => *self.sounding.get_mut(lane) = Some(format),
            Content::Audio(audio) => {
                self.sounded(now, audio.lane, &audio.data, audio.received);
            }
            Content::AudioStop { lane } => *self.sounding.get_mut(lane) = None,
            // 页面不压低音量；接收端没有麦克风。
            Content::Duck(_) | Content::MicrophoneOpen { .. } | Content::MicrophoneClose => {}
        }
    }

    /// 会话要求停止：告知各个观众本次投屏已经结束，待发送的数据取尽之后关闭它们的连接。
    fn stop(&mut self, now: Instant) {
        let how = if self.pictured {
            End::Stopped
        } else {
            End::NotStarted
        };
        let mut released = Vec::new();
        for visit in self.conns.values_mut() {
            let until = now + PATIENCE;
            let Stage::Viewing(viewer) = &mut visit.stage else {
                continue;
            };
            if viewer.closing {
                continue;
            }
            viewer.closing = true;
            released.append(&mut viewer.pressed);
            visit.say(wire::end(how));
            visit.unsent.push(websocket::header(Opcode::Close, 0));
            visit.until = until;
        }
        for pressed in released {
            self.touched(pressed.pointer, Phase::Cancelled, pressed.point);
        }
        self.forget();
        self.offered = false;
        self.leaving_at = None;
    }

    /// 到达期限的处理：关闭已到期限的各条连接；最后一个观众离开之后的时限已到时报告结束。
    fn expire(&mut self, now: Instant) {
        let late = |(conn, visit): (&ConnId, &Conn)| (visit.until <= now).then_some(*conn);
        let late: Vec<ConnId> = self.conns.iter().filter_map(late).collect();
        for conn in late {
            self.drop_conn(now, conn);
        }
        if self.leaving_at.is_some_and(|at| at <= now) {
            self.leaving_at = None;
            self.offered = false;
            self.forget();
            self.report(SinkNotice::Ended(EndReason::Requested));
        }
    }
}

impl Machine for Browser {
    type Down = Streams;
    type Up = SinkEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => {
                if self.conns.len() >= MOST_CONNECTIONS && !self.vacate(now) {
                    self.close(conn);
                } else {
                    let visit = Conn {
                        stage: Stage::Reading(Reader::new()),
                        unsent: Segments::new(),
                        until: now + PATIENCE,
                        held: false,
                        taken: 0,
                        marks: VecDeque::new(),
                    };
                    self.conns.insert(conn, visit);
                }
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                let read = match self.conns.get_mut(&conn).map(|visit| &mut visit.stage) {
                    Some(Stage::Reading(reader)) => Some(reader.push(&bytes)),
                    Some(Stage::Viewing(_)) => {
                        self.heard(now, conn, &bytes);
                        None
                    }
                    Some(Stage::Answering) | None => None,
                };
                match read {
                    Some(Ok(Some(request))) => self.asked(now, conn, &request),
                    Some(Err(refusal)) => self.answer(conn, refusal.into()),
                    Some(Ok(None)) | None => {}
                }
            }
            Input::Below(Notice::Closed { conn }) => self.gone(now, conn),
            Input::Above(SinkRequest::Start(plan)) => self.start(plan),
            Input::Above(SinkRequest::Content(content)) => self.content(now, content),
            Input::Above(SinkRequest::Stop(_)) => self.stop(now),
            Input::Below(Notice::Connected { .. } | Notice::ConnectFailed { .. }) | Input::Tick => {
            }
        }
        self.expire(now);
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
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Some(visit) = self.conns.get_mut(&lane) else {
            return;
        };
        visit.take(budget, out);
        let finished = match &visit.stage {
            Stage::Answering => true,
            Stage::Viewing(viewer) => viewer.closing,
            Stage::Reading(_) => false,
        };
        if finished && visit.unsent.is_empty() {
            self.drop_conn(now, lane);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let conns = self.conns.values().map(|visit| visit.until);
        conns.chain(self.leaving_at).min()
    }

    /// 连接数与观众的个数不超出上限；触点的编号不重复；计划只在已报告能力期间存在；有观众时已报告能力；
    /// 只有在看的观众被告知过格式；等待观众返回的计时只在已报告能力且没有观众时存在；
    /// 为各个观众记录的画面排入的时刻不超出上限、先后有序，所指的各帧均尚未被取尽。
    fn check(&self) -> Result<(), String> {
        let viewers = || self.conns.values().filter_map(Conn::viewer);
        if self.conns.len() > MOST_CONNECTIONS || viewers().count() > MOST_VIEWERS {
            return Err(String::from("连接数或观众的个数超出上限"));
        }
        let mut pointers: Vec<u8> = viewers()
            .flat_map(|viewer| viewer.pressed.iter().map(|pressed| pressed.pointer))
            .collect();
        let pressed = pointers.len();
        pointers.sort_unstable();
        pointers.dedup();
        if pointers.len() != pressed || pressed > usize::from(MOST_POINTERS) {
            return Err(String::from("触点的编号重复或超出上限"));
        }
        if self.plan.is_some() && !self.offered {
            return Err(String::from("没有报告能力，却有计划"));
        }
        if self.viewers() > 0 && !self.offered {
            return Err(String::from("有观众，却没有报告能力"));
        }
        if viewers().any(|viewer| viewer.informed && !viewer.watching()) {
            return Err(String::from("不在看的观众被告知过格式"));
        }
        if self.leaving_at.is_some() && (!self.offered || self.viewers() > 0) {
            return Err(String::from("没有报告能力或仍有观众，却在等待观众返回"));
        }
        for visit in self.conns.values() {
            let sent = visit.taken + visit.unsent.bytes() as u64;
            let pairs = visit.marks.iter().zip(visit.marks.iter().skip(1));
            let ordered = |(earlier, later): (&Mark, &Mark)| {
                earlier.queued < later.queued && earlier.end < later.end
            };
            let within = |mark: &Mark| visit.taken < mark.end && mark.end <= sent;
            let sound = pairs.clone().all(ordered) && visit.marks.iter().all(within);
            if visit.marks.len() > MOST_MARKS || !sound {
                return Err(String::from(
                    "为观众记录的画面排入的时刻超出上限或与待发送的数据不符",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;

    fn browser() -> Browser {
        Browser::new(Settings::on(Some(8080), "x"))
    }

    fn conn(stage: Stage) -> Conn {
        Conn {
            stage,
            unsent: Segments::new(),
            until: Instant::ORIGIN,
            held: false,
            taken: 0,
            marks: VecDeque::new(),
        }
    }

    /// 一个观众；`ready` 时已就绪。
    fn viewer(ready: bool) -> Viewer {
        let mut viewer = Viewer::new();
        viewer.decoder = ready.then_some(Decoder::Frames);
        viewer
    }

    fn pressed(pointer: u8) -> Pressed {
        let edge = Ratio(0);
        Pressed {
            id: i64::from(pointer),
            pointer,
            point: Point { x: edge, y: edge },
        }
    }

    fn plan() -> Plan {
        Plan {
            video: None,
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds::default(),
        }
    }

    fn broken(browser: &Browser) -> String {
        browser.check().expect_err("应当不合格")
    }

    #[test]
    fn more_connections_or_viewers_than_allowed_do_not_pass() {
        let mut crowded = browser();
        assert_eq!(crowded.check(), Ok(()));
        for id in 0..=MOST_CONNECTIONS {
            let id = u32::try_from(id).expect("很小");
            crowded
                .conns
                .insert(ConnId(id), conn(Stage::Reading(Reader::new())));
        }
        assert_eq!(broken(&crowded), "连接数或观众的个数超出上限");
        crowded.conns.remove(&ConnId(0));
        assert_eq!(crowded.check(), Ok(()), "恰为上限");

        let mut watched = browser();
        watched.offered = true;
        for id in 0..=MOST_VIEWERS {
            let id = u32::try_from(id).expect("很小");
            watched
                .conns
                .insert(ConnId(id), conn(Stage::Viewing(viewer(true))));
        }
        assert_eq!(broken(&watched), "连接数或观众的个数超出上限");
        watched.conns.remove(&ConnId(0));
        assert_eq!(watched.check(), Ok(()), "恰为上限");
    }

    #[test]
    fn pointer_numbers_used_twice_or_too_many_of_them_do_not_pass() {
        let mut doubled = browser();
        doubled.offered = true;
        let mut touching = viewer(true);
        touching.pressed = Vec::from([pressed(3), pressed(3)]);
        doubled
            .conns
            .insert(ConnId(1), conn(Stage::Viewing(touching)));
        assert_eq!(broken(&doubled), "触点的编号重复或超出上限");

        let mut many = browser();
        many.offered = true;
        let mut touching = viewer(true);
        touching.pressed = (0..=MOST_POINTERS).map(pressed).collect();
        many.conns.insert(ConnId(1), conn(Stage::Viewing(touching)));
        assert_eq!(broken(&many), "触点的编号重复或超出上限");
        let viewer = many.conns.get_mut(&ConnId(1)).and_then(Conn::viewer_mut);
        viewer.expect("是观众").pressed.pop();
        assert_eq!(many.check(), Ok(()), "恰为上限");
    }

    #[test]
    fn a_plan_or_viewers_without_an_offer_do_not_pass() {
        let mut planned = browser();
        planned.plan = Some(plan());
        assert_eq!(broken(&planned), "没有报告能力，却有计划");
        planned.offered = true;
        assert_eq!(planned.check(), Ok(()));

        let mut watched = browser();
        watched
            .conns
            .insert(ConnId(1), conn(Stage::Viewing(viewer(true))));
        assert_eq!(broken(&watched), "有观众，却没有报告能力");
        watched.offered = true;
        assert_eq!(watched.check(), Ok(()));
    }

    #[test]
    fn a_viewer_that_is_not_watching_yet_was_told_the_format_does_not_pass() {
        let mut told = browser();
        let mut unready = viewer(false);
        unready.informed = true;
        told.conns.insert(ConnId(1), conn(Stage::Viewing(unready)));
        assert_eq!(broken(&told), "不在看的观众被告知过格式");

        let mut told = browser();
        told.offered = true;
        let mut leaving = viewer(true);
        leaving.informed = true;
        leaving.closing = true;
        told.conns.insert(ConnId(1), conn(Stage::Viewing(leaving)));
        assert_eq!(broken(&told), "不在看的观众被告知过格式");
        let viewer = told.conns.get_mut(&ConnId(1)).and_then(Conn::viewer_mut);
        viewer.expect("是观众").closing = false;
        assert_eq!(told.check(), Ok(()));
    }

    #[test]
    fn a_wait_for_viewers_that_nothing_accounts_for_does_not_pass() {
        let waiting = "没有报告能力或仍有观众，却在等待观众返回";
        let mut unoffered = browser();
        unoffered.leaving_at = Some(Instant::ORIGIN);
        assert_eq!(broken(&unoffered), waiting);
        unoffered.offered = true;
        assert_eq!(unoffered.check(), Ok(()));

        unoffered
            .conns
            .insert(ConnId(1), conn(Stage::Viewing(viewer(true))));
        assert_eq!(broken(&unoffered), waiting);
    }

    /// 一条连接：已被取走 `taken` 个字节，另有 `waiting` 个字节待发送，各帧画面的末尾位于 `ends`，
    /// 排入的时刻依次相隔 [`MARK_EVERY`]。
    fn marked(taken: u64, waiting: usize, ends: impl IntoIterator<Item = u64>) -> Browser {
        let mut visit = conn(Stage::Reading(Reader::new()));
        visit.taken = taken;
        visit.unsent.push(Bytes::from(alloc::vec![0; waiting]));
        for (nth, end) in (0..).zip(ends) {
            let queued = Instant::ORIGIN + MARK_EVERY * nth;
            visit.marks.push_back(Mark { queued, end });
        }
        let mut browser = browser();
        browser.conns.insert(ConnId(1), visit);
        browser
    }

    #[test]
    fn recorded_times_that_are_too_many_or_do_not_match_the_unsent_data_do_not_pass() {
        fn marks(browser: &mut Browser) -> &mut VecDeque<Mark> {
            let visit = browser.conns.get_mut(&ConnId(1)).expect("有该连接");
            &mut visit.marks
        }
        let wrong = "为观众记录的画面排入的时刻超出上限或与待发送的数据不符";
        let most = u64::try_from(MOST_MARKS).expect("很小");

        let mut many = marked(0, MOST_MARKS + 1, 1..=most + 1);
        assert_eq!(broken(&many), wrong);
        marks(&mut many).pop_back();
        assert_eq!(many.check(), Ok(()), "恰为上限");

        let mut together = marked(0, 2, [1, 2]);
        assert_eq!(together.check(), Ok(()));
        let recorded = marks(&mut together);
        recorded[1].queued = recorded[0].queued;
        assert_eq!(broken(&together), wrong, "两个时刻相同");

        assert_eq!(broken(&marked(0, 2, [2, 2])), wrong, "两帧的末尾相同");
        assert_eq!(broken(&marked(5, 2, [5, 6])), wrong, "所指的一帧已被取尽");
        assert_eq!(marked(5, 2, [6, 7]).check(), Ok(()));
        assert_eq!(broken(&marked(5, 2, [6, 8])), wrong, "所指的一帧尚未排入");
    }
}
