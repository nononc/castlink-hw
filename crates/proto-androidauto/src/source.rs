//! Android Auto 扮演车机的状态机：转接盒对手机扮演车机，手机接入之后开始投屏。
//!
//! 下方是字节流（与手机之间的一条连接）；上方是中间模型的内容源边界（[`SourceEnd`]）：报告能力与手机送来的
//! 内容，接受计划与车机的回馈。
//!
//! 连接：构造时开始监听 [`PORT`]；设定中给出手机的地址时改为主动连接，连接未能建立或断开之后每隔 [`REDIAL`]
//! 再次发起。同一时刻只与一部手机往来：已有连接时，其后建立的连接立即关闭；已有的连接只是在等待手机断开
//! （已经告别，或握手已经失败）时，它由新建立的连接取代。
//!
//! 一条连接依次经过以下各步：
//!
//! 1. 转接盒报告协议的版本（[`VERSION`]），手机答复它的版本与是否相符。不相符时关闭连接。
//! 2. 握手（见 [`crate::secure`]）：转接盒是发起的一方，并出示设定中的证书。握手的每一步交给运行环境执行
//!    （[`Task`]）；一步尚在执行时到达的握手字节留待它完成之后交付。握手失败时，失败的原因记入
//!    [`Source::phone`]，连接关闭。握手完成之后告知手机，此后的消息均加密，只有对方是否仍在的询问及其答复
//!    可以不加密。自连接建立起超过 [`HANDSHAKE_LIMIT`] 握手仍未完成时关闭连接。
//! 3. 手机询问转接盒有哪些服务。转接盒此时向上层报告能力（[`SourceNotice::Offer`]）：能力不取决于手机。
//!    各项服务按会话下达的计划（[`SourceRequest::Start`]）给出，计划下达之前暂缓答复。
//! 4. 计划下达之后答复各项服务（见 [`channel`]）：画面的大小即计划中的大小，须是协议规定的档位之一，
//!    否则以协商失败结束（[`EndReason::NegotiationFailed`]）；每秒的帧数只有 60 与 30 两档，计划中不足 60 时
//!    取 30；计划中有的各路声音、麦克风与输入各是一项服务。手机随后逐一打开各条通道。手机在答复中没有的
//!    通道上发送消息是违反协议。
//!
//! 没有连接、或连接尚未进行到第 3 步时下达的计划已经过时，予以忽略。投屏期间计划变更时，各项服务已经答复，
//! 无法更改。新的计划仍在已答复的各项服务之内时（画面相同；各路声音与麦克风的格式相同，或不再使用；
//! 输入的种类没有增加），投屏不受影响：手机仍按已答复的各项服务送来内容，其中不在新计划之内的由会话丢弃。
//! 否则向手机告别并关闭连接，等待手机重新接入，其间不向上层报告；手机再次询问服务时按新的计划答复。
//! 超过 [`RETURN_LIMIT`] 手机仍未重新询问服务时，以对端不再应答结束（[`EndReason::Timeout`]）。
//!
//! 画面：手机先送来参数集，再逐帧送来画面，每一条均须确认，否则手机不再发送。参数集不论单独到达还是位于
//! 一帧画面之前，均记录在案（见 [`video_framing::sets`]）：齐备且与此前不同时向上层报告一次配置。
//! 画面自关键帧起向上层交付：手机每次开始发送之后、参数集单独更换之后的第一帧须是关键帧；等待关键帧期间
//! 到达的其他画面不交付，并向手机请求关键帧；参数集尚未齐备时到达的画面同样如此。
//! 协议中没有请求关键帧的消息：转接盒接连发出「车机显示自身的界面」与「车机显示投屏」两条通知，手机随之
//! 重新开始编码，送来参数集与关键帧。两次请求至少间隔 [`KEYFRAME_SPACING`]，其间到来的请求合并为一次，
//! 到时补发；其间关键帧已经到达时不再补发。手机请求画面的焦点时，答复当前的焦点：使用者在手机的界面上
//! 要求返回车机自身的界面时，转接盒无从使车机切换界面，投屏仍然继续。
//!
//! 声音：每一路各是一条通道，手机开始发送时向上层报告该路开始出声，停止时报告停止；格式即计划中该路的格式，
//! 各段数据原样交付并逐条确认。手机请求声音的焦点时一概给予；车机无法播放媒体声音期间
//! （[`Feedback::AudioOutput`]），请求长期的焦点得到的答复是「暂时失去」，并在该状态变化时主动告知手机：
//! 手机随之暂停或继续播放。协议中没有压低音量的命令：播报响起时媒体的音量由手机自行压低。
//!
//! 麦克风：手机在麦克风的通道上声明准备接收时，同样答复配置。手机要求使用车机的麦克风时，向上层报告并
//! 指明格式（计划中麦克风的第一种格式）；会话转来的麦克风声音以不超过 [`MICROPHONE_CHUNK`] 的各段发给手机。
//! 手机声明了未确认的段数上限时，达到上限期间的声音不发送。手机要求停止、连接结束时，向上层报告手机停止
//! 使用麦克风。
//!
//! 车机的回馈：触控的位置按计划中的画面大小换算为像素，各个触点的按下、移动与抬起合成协议规定的动作；
//! 按键按下与抬起各发送一次；旋钮以相对量发送；昼夜是传感器的一种，手机订阅之后每次变化时发送；
//! 车机是否正在显示投屏以画面的焦点告知手机。行驶状态同样是传感器的一种：转接盒无从得知车辆是否在行驶，
//! 按设定报告（[`Settings::parked`]）。
//!
//! 存活：握手完成之后每隔 [`PING_EVERY`] 询问手机一次，手机的询问随即答复。连接上超过 [`SUSPECT_AFTER`]
//! 没有字节到达时报告对端可疑，再有字节到达时报告恢复；超过 [`QUIET_LIMIT`] 时以对端不再应答结束。
//!
//! 结束：手机关闭连接或告别时，报告结束（[`EndReason::PeerClosed`]）；手机违反协议、不取走待发送的
//! 字节以致积压超过 [`MOST_UNSENT`]、或消息已无法加密（见 [`Tunnel::failed`]）时，报告结束
//! （[`EndReason::Internal`]）。报告只在已报告过能力的连接上发出：此前结束的连接只是被关闭。会话要求停止（[`SourceRequest::Stop`]）时向手机告别，等待手机断开，
//! 至多 [`LEAVE_LIMIT`]，不报告结束；手机再次接入时重新报告能力。
//!
//! 参照 aasdk 的 `src/Channel/` 与 aa-proxy-rs 的 `src/display.rs`（请求关键帧的做法）写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::net::SocketAddr;
use core::num::NonZeroU32;
use core::time::Duration;

use box_entropy::{Entropy, Random};
use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::capability::{MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::{Input as Entered, InputKinds, Key, Phase, Touch, Turn};
use box_model::status::{EndReason, Liveness};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Job, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};
use video_framing::h264;
use video_framing::sets::Sets;

use crate::message::{
    self, action, audio_focus, audio_wanted, bye, control, driving, input, key, media, navigation,
    sensing, sensor, stream, video_focus, Ack, AudioConfig, AudioFocus, Batch, Choice, Config,
    Event, Keystroke, Microphone, MicrophoneWanted, Offer, Open, Ping, Pointer, Report, Screen,
    SensorWanted, Service, Services, Start, Status, Unit, Version, VideoFocus, VideoFocusWanted,
    Wanted, RATE_SIXTY, RATE_THIRTY,
};
use crate::secure::{Identity, Outcome, Session, Suite, Work, Worked};
use crate::tunnel::Tunnel;
use crate::wire::{self, Message};

/// 监听的端口。
pub const PORT: u16 = 5288;
/// 转接盒报告的协议版本。
pub const VERSION: Version = Version { major: 1, minor: 6 };

/// 各项服务的通道号。
pub mod channel {
    /// 画面。
    pub const VIDEO: u8 = 1;
    /// 媒体的声音。
    pub const MEDIA: u8 = 2;
    /// 播报的声音。
    pub const GUIDANCE: u8 = 3;
    /// 输入。
    pub const INPUT: u8 = 4;
    /// 传感器。
    pub const SENSORS: u8 = 5;
    /// 麦克风。
    pub const MICROPHONE: u8 = 6;
}

/// 自连接建立至握手完成的最长时间。
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
/// 握手完成之后询问手机是否仍在的间隔。
pub const PING_EVERY: Duration = Duration::from_secs(2);
/// 连接上超过该时长没有字节到达时，报告对端可疑。
pub const SUSPECT_AFTER: Duration = Duration::from_secs(5);
/// 连接上超过该时长没有字节到达时，以对端不再应答结束。
pub const QUIET_LIMIT: Duration = Duration::from_secs(10);
/// 手机尚未取走的待发送字节数上限。
pub const MOST_UNSENT: usize = 1024 * 1024;
/// 一步握手尚在执行时，留待交付的握手字节数上限。
pub const MOST_HANDSHAKE: usize = 64 * 1024;
/// 两次关键帧请求的最短间隔。
pub const KEYFRAME_SPACING: Duration = Duration::from_secs(2);
/// 告别之后等待手机断开的最长时间。
pub const LEAVE_LIMIT: Duration = Duration::from_secs(2);
/// 计划变更、连接关闭之后，等待手机重新询问服务的最长时间。
pub const RETURN_LIMIT: Duration = Duration::from_secs(15);
/// 主动连接未能建立或断开之后，再次发起的间隔。
pub const REDIAL: Duration = Duration::from_secs(2);
/// 发给手机的一段麦克风声音的字节数上限。
pub const MICROPHONE_CHUNK: usize = 8 * 1024;
/// 写出确认与存活的询问所用的缓冲的容量：二者均不超过该长度。
const SCRATCH: usize = 32;
/// 尚未确认的数据至多几段：画面。
const VIDEO_UNACKED: u32 = 1;
/// 尚未确认的数据至多几段：声音。
const AUDIO_UNACKED: u32 = 10;

/// 可输出的各种画面大小：协议规定的档位中横向的三种。
pub const SIZES: [Size; 3] = [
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
/// 媒体声音的格式。
pub const MEDIA: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
/// 播报与麦克风的格式。
pub const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

/// 转接盒一侧的设定。
pub struct Settings {
    /// 本次运行的随机数种子，取自操作系统。
    pub seed: [u8; 32],
    /// 握手时出示的证书与私钥。
    pub identity: Identity,
    /// 握手中提出的各种加密方式，依优先的次序。为空时取默认的次序。
    pub suites: Vec<Suite>,
    /// 在手机上显示的名称。
    pub name: String,
    /// 车机自身的说明。
    pub unit: Unit,
    /// 屏幕的物理宽度，单位为毫米：向手机报告的像素密度由它与画面的宽算出。不在 2 与 500 之间时
    /// 按默认的像素密度报告（见 [`density`]）。
    pub width_mm: u16,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
    /// 向手机报告车辆停驻、没有任何限制。为假时报告车辆行驶期间的各项限制：转接盒无从得知车辆是否在行驶。
    pub parked: bool,
    /// 手机的地址：给出时主动连接手机，不监听。
    pub dial: Option<SocketAddr>,
}

/// 对手机的了解，供运行日志说明。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Phone {
    /// 手机答复的协议版本。
    pub version: Option<Version>,
    /// 握手商定的加密方式。
    pub suite: Option<Suite>,
    /// 手机报告的名称。
    pub name: String,
    /// 最近一次握手失败的原因。握手再次完成时清除。
    pub failure: Option<String>,
}

/// 一条连接交出的计算：握手的一步。
pub struct Task {
    conn: ConnId,
    work: Work,
}

impl Task {
    /// 连接 `conn` 上握手的一步。
    pub fn new(conn: ConnId, work: Work) -> Task {
        Task { conn, work }
    }
}

impl Finished {
    /// 所属的连接与该步的结果。
    pub fn into_parts(self) -> (ConnId, Worked) {
        (self.conn, self.worked)
    }
}

impl fmt::Debug for Task {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Task({:?}, {:?})", self.conn, self.work)
    }
}

/// [`Task`] 的结果，及其所属的连接。
#[derive(Debug)]
pub struct Finished {
    conn: ConnId,
    worked: Worked,
}

impl Job for Task {
    type Done = Finished;

    fn run(self) -> Finished {
        Finished {
            conn: self.conn,
            worked: self.work.run(),
        }
    }
}

/// 握手的进行情况。
struct Shake {
    /// 握手的状态。一步正在执行时由该步持有，此处没有。
    session: Option<Box<Session>>,
    /// 一步执行期间到达、留待交付的握手字节。
    queued: Vec<u8>,
}

/// 手机使用车机的麦克风的情况。
#[derive(Default)]
struct Listening {
    open: bool,
    /// 本次使用的编号。
    session: i32,
    /// 尚未确认的段数上限；手机没有声明上限时没有。
    limit: Option<NonZeroU32>,
    /// 已发出、尚未确认的段数。
    unacked: u32,
}

/// 请求关键帧的节奏。
#[derive(Default)]
struct Pace {
    /// 最近一次请求的时刻。
    last: Option<Instant>,
    /// 有一次请求留待补发。
    pending: bool,
}

/// 投屏期间的状态。
struct Serving {
    /// 各项服务答复时所依据的计划。
    plan: Plan,
    /// 手机已声明准备在画面的通道上发送。
    watching: bool,
    /// 手机在画面、媒体与播报的通道上本次发送的编号；尚未开始或已经停止时没有。
    video: Option<i32>,
    media: Option<i32>,
    guidance: Option<i32>,
    listening: Listening,
    /// 画面的码流至此的参数集。
    sets: Sets,
    /// 下一幅向上层交付的画面必须是关键帧。
    awaiting_keyframe: bool,
    pace: Pace,
    /// 手机订阅了昼夜。
    night_wanted: bool,
    /// 此刻处于按下状态的各个触点：编号与位置。
    pointers: Vec<Pointer>,
}

/// 按计划 `plan` 答复的各项服务中是否有通道 `channel`：计划中有的画面、各路声音、麦克风与输入各占一条，
/// 传感器的通道总在其内。
fn offered(plan: &Plan, channel: u8) -> bool {
    let inputs = plan.inputs;
    match channel {
        channel::VIDEO => plan.video.is_some(),
        channel::MEDIA => plan.audio.media.is_some(),
        channel::GUIDANCE => plan.audio.guidance.is_some(),
        channel::INPUT => inputs.touch || inputs.keys || inputs.rotary,
        channel::SENSORS => true,
        channel::MICROPHONE => !plan.microphone.is_empty(),
        _ => false,
    }
}

impl Serving {
    /// 答复的各项服务中是否有通道 `channel`。
    fn offers(&self, channel: u8) -> bool {
        offered(&self.plan, channel)
    }

    /// 计划 `plan` 是否在已答复的各项服务之内：画面相同；各路声音的格式相同，麦克风仍可采用已答复的格式；
    /// 输入的种类均已答复。不再使用的部分可以缺席。
    fn covers(&self, plan: &Plan) -> bool {
        let video = plan.video.is_none() || plan.video == self.plan.video;
        let sound = |lane| {
            let wanted = plan.audio.get(lane);
            wanted.is_none() || wanted == self.plan.audio.get(lane)
        };
        let answered = self.plan.microphone.first();
        let microphone = plan.microphone.is_empty()
            || answered.is_some_and(|format| plan.microphone.contains(format));
        let inputs = plan.inputs.common(self.plan.inputs) == plan.inputs;
        video && sound(Lane::Media) && sound(Lane::Guidance) && microphone && inputs
    }

    /// 画面通道上到达的一段码流：参数集，或一帧画面。须向上层交付的内容逐项交给 `report`；
    /// 返回是否须向手机请求关键帧。
    fn watch(
        &mut self,
        now: Instant,
        data: Bytes,
        mut report: impl FnMut(Content),
    ) -> Result<bool, video_framing::Error> {
        let seen = self.sets.observe(&data)?;
        let complete = self.sets.complete();
        if seen.changed {
            self.awaiting_keyframe |= !seen.picture;
            if complete {
                report(Content::VideoConfig(VideoConfig {
                    codec: Codec::H264,
                    parameter_sets: self.sets.annex_b(),
                }));
            }
        }
        if !seen.picture {
            return Ok(false);
        }
        if !complete {
            // 没有参数集的画面无从解码：手机重新开始编码时再次送来参数集。
            return Ok(true);
        }
        if seen.keyframe {
            self.pace.pending = false;
        } else if self.awaiting_keyframe {
            return Ok(true);
        }
        self.awaiting_keyframe = false;
        report(Content::Video(VideoFrame {
            data,
            keyframe: seen.keyframe,
            received: now,
        }));
        Ok(false)
    }
}

/// 一条连接进行到何处。
enum Stage {
    /// 已报告版本，等待手机的答复。
    Version,
    Handshake(Shake),
    /// 握手已经完成，等待手机询问服务。
    Secured,
    /// 已向上层报告能力，等待计划。
    Waiting,
    Serving(Box<Serving>),
    /// 已向手机告别，或握手已经失败：等待手机断开，至该时刻为止。
    Leaving(Instant),
}

/// 与手机之间的连接。
struct Link {
    conn: ConnId,
    tunnel: Tunnel,
    stage: Stage,
    /// 连接建立的时刻。
    since: Instant,
    /// 最近一次有字节到达的时刻。
    heard: Instant,
    /// 下一次询问手机是否仍在的时刻。
    ping: Instant,
    /// 已向上层报告能力：此后该连接结束时须报告结束。
    offered: bool,
    /// 已向上层报告对端可疑。
    suspect: bool,
    /// 写出每一帧的确认与存活的询问所用的缓冲：反复使用，稳定之后不分配内存。
    scratch: BytesMut,
}

impl Link {
    fn send(&mut self, channel: u8, id: u16, body: &[u8]) {
        self.tunnel.send(channel, false, id, &[body]);
    }

    fn is_serving(&self) -> bool {
        matches!(self.stage, Stage::Serving(_))
    }

    fn serving(&mut self) -> Option<&mut Serving> {
        match &mut self.stage {
            Stage::Serving(serving) => Some(serving),
            _ => None,
        }
    }
}

/// 计划变更之后等待手机重新询问服务。
struct Away {
    since: Instant,
    plan: Plan,
}

/// Android Auto 扮演车机的状态机。
pub struct Source {
    settings: Settings,
    entropy: Entropy,
    outputs: VecDeque<OutputOf<Source>>,
    link: Option<Link>,
    away: Option<Away>,
    /// 主动连接：下一次发起的时刻。正在发起或已经连接时没有。
    redial: Option<Instant>,
    /// 已发起的连接请求的个数。
    dialed: u32,
    /// 车机界面为夜间。
    night: bool,
    /// 车机没有在显示投屏。
    hidden: bool,
    /// 车机无法播放媒体声音。
    muted: bool,
    phone: Phone,
}

/// 转接盒可输出的内容：不取决于手机。
pub fn offer() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            sizes: Sizes::Listed(SIZES.to_vec()),
            max_frame_rate: 60,
        }),
        audio: PerLane {
            media: vec![MEDIA],
            guidance: vec![SPEECH],
            voice: Vec::new(),
            call: Vec::new(),
        },
        microphone: MicrophoneAccepted::Listed(vec![SPEECH]),
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 按键对应的键码。
fn code(key: Key) -> u32 {
    match key {
        Key::Back => key::BACK,
        Key::Home => key::HOME,
        Key::Menu => key::MENU,
        Key::Up => key::UP,
        Key::Down => key::DOWN,
        Key::Left => key::LEFT,
        Key::Right => key::RIGHT,
        Key::Select => key::SELECT,
        Key::VolumeUp => key::VOLUME_UP,
        Key::VolumeDown => key::VOLUME_DOWN,
        Key::Mute => key::MUTE,
        Key::Play => key::PLAY,
        Key::Pause => key::PAUSE,
        Key::PlayPause => key::PLAY_PAUSE,
        Key::Stop => key::STOP,
        Key::Next => key::NEXT,
        Key::Previous => key::PREVIOUS,
        Key::Rewind => key::REWIND,
        Key::FastForward => key::FAST_FORWARD,
        Key::Voice => key::VOICE,
        Key::Call => key::CALL,
        Key::HangUp => key::END_CALL,
    }
}

/// 转接盒报告给手机的全部按键。
const KEYS: [Key; 22] = [
    Key::Back,
    Key::Home,
    Key::Menu,
    Key::Up,
    Key::Down,
    Key::Left,
    Key::Right,
    Key::Select,
    Key::VolumeUp,
    Key::VolumeDown,
    Key::Mute,
    Key::Play,
    Key::Pause,
    Key::PlayPause,
    Key::Stop,
    Key::Next,
    Key::Previous,
    Key::Rewind,
    Key::FastForward,
    Key::Voice,
    Key::Call,
    Key::HangUp,
];

/// 声音的格式在服务说明中的写法。
fn described(format: Format) -> AudioConfig {
    AudioConfig {
        rate: format.sample_rate,
        bits: 16,
        channels: u32::from(format.channels),
    }
}

/// 画面大小为 `size`、物理宽度为 `width_mm` 毫米的屏幕的像素密度，即每英寸的像素数：手机据以决定界面上
/// 各项的大小。宽度不在 2 与 500 之间时视为未知：高 480 的画面按 140 计，其余按高成比例，
/// 界面上各项的大小因此不随画面的档位而变。
pub fn density(size: Size, width_mm: u16) -> u32 {
    let (width, height) = (u32::from(size.width), u32::from(size.height));
    match u32::from(width_mm) {
        // 一英寸为 25.4 毫米；四舍五入。
        known @ 2..=500 => (width * 254 + known * 5) / (known * 10),
        _ => height * 7 / 24,
    }
}

/// 此刻距起点的微秒数：消息中的时间戳。
fn stamp(now: Instant) -> u64 {
    let elapsed = now.saturating_duration_since(Instant::ORIGIN).as_micros();
    u64::try_from(elapsed).unwrap_or(u64::MAX)
}

impl Source {
    pub fn new(settings: Settings) -> Source {
        let mut source = Source {
            entropy: Entropy::new(settings.seed),
            outputs: VecDeque::new(),
            link: None,
            away: None,
            redial: None,
            dialed: 0,
            night: false,
            hidden: false,
            muted: false,
            phone: Phone::default(),
            settings,
        };
        match source.settings.dial {
            Some(_) => source.dial(),
            None => source.ask(Request::Listen { port: PORT }),
        }
        source
    }

    /// 对手机的了解。
    pub fn phone(&self) -> &Phone {
        &self.phone
    }

    fn ask(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn content(&mut self, content: Content) {
        self.report(SourceNotice::Content(content));
    }

    fn seed(&mut self) -> [u8; 32] {
        let mut seed = [0; 32];
        self.entropy.fill(&mut seed);
        seed
    }

    fn dial(&mut self) {
        if let Some(to) = self.settings.dial {
            self.redial = None;
            self.dialed = self.dialed.wrapping_add(1);
            self.ask(Request::Connect {
                request: ConnectRequest(self.dialed),
                to,
            });
        }
    }

    /// 连接已不存在：主动连接时安排再次发起。
    fn lost(&mut self, now: Instant) {
        self.link = None;
        if self.settings.dial.is_some() {
            self.redial = Some(now + REDIAL);
        }
    }

    /// 一条连接建立。
    fn arrived(&mut self, now: Instant, conn: ConnId) {
        let leaving = |link: &mut Link| matches!(link.stage, Stage::Leaving(_));
        if let Some(link) = self.link.take_if(leaving) {
            // 已有的连接只是在等待手机断开：由新建立的连接取代。
            self.ask(Request::Close { conn: link.conn });
        }
        if self.link.is_some() {
            return self.ask(Request::Close { conn });
        }
        let mut tunnel = Tunnel::new();
        tunnel.send_plain(wire::CONTROL, control::VERSION, &[&VERSION.request()]);
        self.link = Some(Link {
            conn,
            tunnel,
            stage: Stage::Version,
            since: now,
            heard: now,
            ping: now + PING_EVERY,
            offered: false,
            suspect: false,
            scratch: BytesMut::with_capacity(SCRATCH),
        });
    }

    /// 关闭连接。已报告过能力时报告结束，手机使用麦克风期间另报告停止使用。
    fn end(&mut self, now: Instant, reason: EndReason) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        self.ask(Request::Close { conn: link.conn });
        self.finish(&mut link, Some(reason));
        self.lost(now);
    }

    /// 一条连接上的投屏不再继续：报告手机停止使用麦克风；`reason` 给出且已报告过能力时报告结束。
    fn finish(&mut self, link: &mut Link, reason: Option<EndReason>) {
        let listening = link.serving().is_some_and(|serving| serving.listening.open);
        if listening {
            self.content(Content::MicrophoneClose);
        }
        if let (true, Some(reason)) = (link.offered, reason) {
            self.report(SourceNotice::Ended(reason));
        }
        link.offered = false;
    }

    /// 向手机告别，等待它断开。不报告结束。
    fn leave(&mut self, now: Instant) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        if !matches!(link.stage, Stage::Leaving(_)) {
            if link.tunnel.secured() {
                link.send(wire::CONTROL, control::BYE, &Choice(bye::USER).write());
            }
            self.finish(&mut link, None);
            link.stage = Stage::Leaving(now + LEAVE_LIMIT);
        }
        self.link = Some(link);
    }

    /// 连接上到达一段字节。
    fn data(&mut self, now: Instant, conn: ConnId, bytes: bytes::BytesMut) {
        let Some(link) = self.link.as_mut().filter(|link| link.conn == conn) else {
            return;
        };
        link.heard = now;
        if link.suspect {
            link.suspect = false;
            self.report(SourceNotice::Liveness(Liveness::Alive));
        }
        if let Some(link) = self.link.as_mut() {
            link.tunnel.push(bytes);
        }
        while let Some(link) = self.link.as_mut().filter(|link| link.conn == conn) {
            match link.tunnel.receive() {
                Ok(Some(message)) => self.message(now, message),
                Ok(None) => break,
                Err(_) => {
                    self.end(now, EndReason::Internal);
                    break;
                }
            }
        }
    }

    /// 手机的一条消息。
    fn message(&mut self, now: Instant, message: Message) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let whole = message.channel == wire::CONTROL || message.shared;
        // 握手完成之后，只有对方是否仍在的询问及其答复可以不加密。
        let asking = matches!(message.id, control::PING | control::PONG);
        let alive = message.channel == wire::CONTROL && asking;
        if link.tunnel.secured() && !message.sealed && !alive {
            return self.end(now, EndReason::Internal);
        }
        if alive {
            if message.id == control::PING {
                link.tunnel
                    .send_plain(wire::CONTROL, control::PONG, &[&message.body]);
            }
            return;
        }
        match &link.stage {
            Stage::Version => self.versioned(now, &message),
            Stage::Handshake(_) => self.shaking(now, message),
            Stage::Secured | Stage::Waiting | Stage::Serving(_) if whole => {
                self.controlled(now, &message)
            }
            Stage::Serving(_) => self.served(now, message),
            // 握手完成之后、计划下达之前，手机不应当在其他通道上发送。
            Stage::Secured | Stage::Waiting => self.end(now, EndReason::Internal),
            Stage::Leaving(_) => {
                if whole && message.id == control::BYE_ANSWER {
                    self.dropped(now);
                }
            }
        }
    }

    /// 告别已得到答复，或等待手机断开的时限已到：关闭连接。
    fn dropped(&mut self, now: Instant) {
        if let Some(link) = self.link.take() {
            self.ask(Request::Close { conn: link.conn });
            self.lost(now);
        }
    }

    /// 手机对版本的答复。
    fn versioned(&mut self, now: Instant, message: &Message) {
        let answer = (message.id == control::VERSION_ANSWER)
            .then(|| Version::read_answer(&message.body))
            .flatten();
        match answer {
            Some((version, status)) if status != Version::MISMATCH => {
                self.phone.version = Some(version);
                let work = Work::begin(
                    self.seed(),
                    self.settings.identity.clone(),
                    &self.settings.suites,
                );
                self.shake(work, None);
            }
            _ => self.dropped(now),
        }
    }

    /// 交出握手的一步。
    fn shake(&mut self, work: Work, queued: Option<Vec<u8>>) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        link.stage = Stage::Handshake(Shake {
            session: None,
            queued: queued.unwrap_or_default(),
        });
        let conn = link.conn;
        self.outputs.push_back(Output::Job(Task { conn, work }));
    }

    /// 握手期间手机的一条消息。
    fn shaking(&mut self, now: Instant, message: Message) {
        let Some(Link {
            stage: Stage::Handshake(shake),
            ..
        }) = self.link.as_mut()
        else {
            return;
        };
        if message.id != control::HANDSHAKE || message.channel != wire::CONTROL {
            return self.dropped(now);
        }
        let Some(session) = shake.session.take() else {
            // 一步正在执行：留待它完成之后交付。
            if shake.queued.len() + message.body.len() > MOST_HANDSHAKE {
                return self.dropped(now);
            }
            shake.queued.extend_from_slice(&message.body);
            return;
        };
        let work = Work::advance(self.seed(), session, message.body.to_vec());
        self.shake(work, None);
    }

    /// 握手的一步已经完成。
    fn worked(&mut self, now: Instant, conn: ConnId, worked: Worked) {
        let Some(link) = self.link.as_mut().filter(|link| link.conn == conn) else {
            return;
        };
        let Stage::Handshake(shake) = &mut link.stage else {
            return;
        };
        if !worked.outgoing.is_empty() {
            link.tunnel
                .send_plain(wire::CONTROL, control::HANDSHAKE, &[&worked.outgoing]);
        }
        let queued = core::mem::take(&mut shake.queued);
        match worked.outcome {
            Outcome::Pending(session) if queued.is_empty() => shake.session = Some(session),
            Outcome::Pending(session) => {
                let work = Work::advance(self.seed(), session, queued);
                self.shake(work, None);
            }
            Outcome::Established(keys) => {
                self.phone.suite = Some(keys.suite());
                self.phone.failure = None;
                link.tunnel.secure(*keys);
                link.tunnel.send_plain(
                    wire::CONTROL,
                    control::AUTHENTICATED,
                    &[&Status::SUCCESS.write()],
                );
                link.stage = Stage::Secured;
                link.ping = now + PING_EVERY;
            }
            Outcome::Failed(reason) => {
                // 待发出的字节中可以有一条告警：等待手机取走并断开。
                self.phone.failure = Some(reason);
                link.stage = Stage::Leaving(now + LEAVE_LIMIT);
            }
        }
    }

    /// 握手完成之后控制通道上的一条消息，或任一通道上属于各通道共有的一类的消息。
    fn controlled(&mut self, now: Instant, message: &Message) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let body = &message.body[..];
        match message.id {
            control::SERVICES_WANTED if matches!(link.stage, Stage::Secured) => {
                let Ok(wanted) = Wanted::read(body) else {
                    return self.end(now, EndReason::Internal);
                };
                self.phone.name = wanted.name;
                link.stage = Stage::Waiting;
                link.offered = true;
                match self.away.take() {
                    // 计划变更之后手机重新接入：上层已持有能力，按新的计划答复。
                    Some(away) => self.serve(now, away.plan),
                    None => self.report(SourceNotice::Offer(offer())),
                }
            }
            control::OPEN if link.is_serving() => {
                let offered = |serving: &mut Serving| serving.offers(message.channel);
                let offered = link.serving().is_some_and(offered);
                let open = Open::read(body).ok();
                if !offered || open.is_none_or(|open| open.channel != message.channel) {
                    return self.end(now, EndReason::Internal);
                }
                let opened = Status::SUCCESS.write();
                link.tunnel
                    .send(message.channel, true, control::OPENED, &[&opened]);
            }
            control::AUDIO_FOCUS_WANTED => {
                let Ok(Choice(wanted)) = Choice::read(body) else {
                    return self.end(now, EndReason::Internal);
                };
                let state = match wanted {
                    audio_wanted::RELEASE => audio_focus::LOSS,
                    audio_wanted::GAIN if self.muted => audio_focus::LOSS_TRANSIENT,
                    audio_wanted::GAIN => audio_focus::GAIN,
                    _ => audio_focus::GAIN_TRANSIENT,
                };
                let focus = AudioFocus {
                    state,
                    unsolicited: false,
                };
                link.send(wire::CONTROL, control::AUDIO_FOCUS, &focus.write());
            }
            control::NAVIGATION_FOCUS_WANTED => {
                let focus = Choice(navigation::PROJECTED).write();
                link.send(wire::CONTROL, control::NAVIGATION_FOCUS, &focus);
            }
            control::BYE => {
                link.send(wire::CONTROL, control::BYE_ANSWER, &[]);
                // 手机随即断开；答复留待它取走，至多等待 [`LEAVE_LIMIT`]。
                let mut link = self.link.take();
                if let Some(link) = link.as_mut() {
                    self.finish(link, Some(EndReason::PeerClosed));
                    link.stage = Stage::Leaving(now + LEAVE_LIMIT);
                }
                self.link = link;
            }
            // 其余的消息不影响投屏：语音助手开始与结束聆听的通知、此处不识别的消息。
            _ => {}
        }
    }

    /// 按计划答复各项服务，投屏由此开始。
    fn serve(&mut self, now: Instant, plan: Plan) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let mut services = Vec::new();
        if let Some(video) = plan.video {
            let Some(tier) = message::tier_of(video.size.width, video.size.height) else {
                return self.end(now, EndReason::NegotiationFailed);
            };
            let rate = if video.frame_rate >= 60 {
                RATE_SIXTY
            } else {
                RATE_THIRTY
            };
            services.push(Service {
                channel: channel::VIDEO,
                offer: Offer::Video(vec![message::VideoConfig {
                    tier,
                    rate,
                    margin_width: 0,
                    margin_height: 0,
                    density: density(video.size, self.settings.width_mm),
                }]),
            });
        }
        let sounds = [
            (Lane::Media, channel::MEDIA, stream::MEDIA),
            (Lane::Guidance, channel::GUIDANCE, stream::GUIDANCE),
        ];
        for (lane, channel, stream) in sounds {
            if let Some(format) = *plan.audio.get(lane) {
                services.push(Service {
                    channel,
                    offer: Offer::Audio {
                        stream,
                        formats: vec![described(format)],
                    },
                });
            }
        }
        let inputs = plan.inputs;
        if offered(&plan, channel::INPUT) {
            let mut keys = Vec::new();
            if inputs.keys {
                keys.extend(KEYS.map(code));
            }
            if inputs.rotary {
                keys.push(key::ROTARY);
            }
            let screen = plan.video.filter(|_| inputs.touch).map(|video| Screen {
                width: u32::from(video.size.width),
                height: u32::from(video.size.height),
            });
            services.push(Service {
                channel: channel::INPUT,
                offer: Offer::Input { keys, screen },
            });
        }
        services.push(Service {
            channel: channel::SENSORS,
            offer: Offer::Sensors(vec![sensing::DRIVING, sensing::NIGHT]),
        });
        if let Some(format) = plan.microphone.first() {
            services.push(Service {
                channel: channel::MICROPHONE,
                offer: Offer::Microphone(described(*format)),
            });
        }
        let services = Services {
            services,
            unit: self.settings.unit.clone(),
            right_hand_drive: self.settings.right_hand_drive,
            name: self.settings.name.clone(),
        };
        link.send(wire::CONTROL, control::SERVICES, &services.write());
        link.stage = Stage::Serving(Box::new(Serving {
            plan,
            watching: false,
            video: None,
            media: None,
            guidance: None,
            listening: Listening::default(),
            sets: Sets::new(h264::SYNTAX),
            awaiting_keyframe: true,
            pace: Pace::default(),
            night_wanted: false,
            pointers: Vec::new(),
        }));
    }

    /// 会话下达计划。
    fn start(&mut self, now: Instant, plan: Plan) {
        // 正在等待手机重新接入：届时按最新的计划答复。
        if let Some(away) = &mut self.away {
            away.plan = plan;
            return;
        }
        let Some(link) = self.link.as_ref() else {
            return;
        };
        match &link.stage {
            Stage::Waiting => self.serve(now, plan),
            // 新的计划仍在已答复的各项服务之内：投屏不受影响。
            Stage::Serving(serving) if serving.covers(&plan) => {}
            Stage::Serving(_) => {
                // 各项服务已经答复，无法更改：等待手机重新接入，按新的计划答复。
                self.leave(now);
                self.away = Some(Away { since: now, plan });
            }
            _ => {}
        }
    }

    /// 投屏期间手机在某项服务的通道上的一条消息。
    fn served(&mut self, now: Instant, message: Message) {
        let offered = |serving: &mut Serving| serving.offers(message.channel);
        let link = self.link.as_mut();
        if !link.and_then(Link::serving).is_some_and(offered) {
            return self.end(now, EndReason::Internal);
        }
        match message.channel {
            channel::VIDEO => self.pictured(now, message),
            channel::MEDIA => self.sounded(now, Lane::Media, message),
            channel::GUIDANCE => self.sounded(now, Lane::Guidance, message),
            channel::MICROPHONE => self.listened(now, &message),
            channel::INPUT => self.bound(&message),
            _ => self.sensed(now, &message),
        }
    }

    /// 确认一段数据。
    fn acknowledge(link: &mut Link, channel: u8, session: i32) {
        link.scratch.clear();
        Ack { session, count: 1 }.write_onto(&mut link.scratch);
        link.tunnel
            .send(channel, false, media::ACK, &[&link.scratch]);
    }

    /// 手机准备在一条通道上发送或接收：答复配置。
    fn prepared(link: &mut Link, channel: u8, unacked: u32) {
        let config = Config {
            ready: true,
            unacked,
            indices: vec![0],
        };
        link.send(channel, media::CONFIG, &config.write());
    }

    /// 告知手机画面的焦点：车机是否正在显示投屏。
    fn focus(link: &mut Link, mode: u32, unsolicited: bool) {
        let focus = VideoFocus { mode, unsolicited };
        link.send(channel::VIDEO, media::VIDEO_FOCUS, &focus.write());
    }

    fn mode(&self) -> u32 {
        if self.hidden {
            video_focus::NATIVE
        } else {
            video_focus::PROJECTED
        }
    }

    /// 画面通道上的一条消息。
    fn pictured(&mut self, now: Instant, message: Message) {
        let mode = self.mode();
        let Some(mut link) = self.link.take() else {
            return;
        };
        let Some(serving) = link.serving() else {
            self.link = Some(link);
            return;
        };
        let session = serving.video;
        let mut broken = false;
        let mut wanted = false;
        match message.id {
            media::SETUP => {
                serving.watching = true;
                Source::prepared(&mut link, channel::VIDEO, VIDEO_UNACKED);
                Source::focus(&mut link, mode, false);
            }
            media::START => match Start::read(&message.body) {
                Ok(start) => {
                    serving.video = Some(start.session);
                    // 手机重新开始编码：自关键帧起交付。
                    serving.awaiting_keyframe = true;
                }
                Err(_) => broken = true,
            },
            media::STOP => serving.video = None,
            media::CODEC | media::DATA => {
                let data = match message.id {
                    media::CODEC => Some(message.body),
                    _ => message::stamped(&message.body).map(|(_, data)| data),
                };
                match (data, session) {
                    (None, _) => broken = true,
                    // 手机尚未声明开始发送：不予采用。
                    (Some(_), None) => {}
                    (Some(data), Some(session)) => {
                        let watched = serving.watch(now, data, |content| self.content(content));
                        Source::acknowledge(&mut link, channel::VIDEO, session);
                        match watched {
                            Ok(asked) => wanted = asked,
                            Err(_) => broken = true,
                        }
                    }
                }
            }
            media::VIDEO_FOCUS_WANTED => match VideoFocusWanted::read(&message.body) {
                Ok(_) => Source::focus(&mut link, mode, false),
                Err(_) => broken = true,
            },
            _ => {}
        }
        self.link = Some(link);
        if broken {
            self.end(now, EndReason::Internal);
        } else if wanted {
            self.keyframe_wanted(now);
        }
    }

    /// 一路声音的通道上的一条消息。
    fn sounded(&mut self, now: Instant, lane: Lane, message: Message) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        let Some(serving) = link.serving() else {
            self.link = Some(link);
            return;
        };
        let format = *serving.plan.audio.get(lane);
        let sending = match lane {
            Lane::Media => &mut serving.media,
            _ => &mut serving.guidance,
        };
        let session = *sending;
        let mut broken = false;
        match (message.id, format) {
            (media::SETUP, _) => Source::prepared(&mut link, message.channel, AUDIO_UNACKED),
            (media::START, Some(format)) => match Start::read(&message.body) {
                Ok(start) => {
                    if sending.replace(start.session).is_none() {
                        self.content(Content::AudioStart { lane, format });
                    }
                }
                Err(_) => broken = true,
            },
            (media::STOP, _) => {
                if sending.take().is_some() {
                    self.content(Content::AudioStop { lane });
                }
            }
            (media::DATA, _) => match (message::stamped(&message.body), session) {
                (None, _) => broken = true,
                // 手机尚未声明开始发送：不予采用。
                (Some(_), None) => {}
                (Some((_, data)), Some(session)) => {
                    Source::acknowledge(&mut link, message.channel, session);
                    self.content(Content::Audio(AudioFrame {
                        lane,
                        data,
                        received: now,
                    }));
                }
            },
            _ => {}
        }
        self.link = Some(link);
        if broken {
            self.end(now, EndReason::Internal);
        }
    }

    /// 麦克风通道上的一条消息。
    fn listened(&mut self, now: Instant, message: &Message) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        let Some(serving) = link.serving() else {
            self.link = Some(link);
            return;
        };
        let format = serving.plan.microphone.first().copied();
        let listening = &mut serving.listening;
        let mut broken = false;
        match message.id {
            media::SETUP => Source::prepared(&mut link, channel::MICROPHONE, AUDIO_UNACKED),
            media::MICROPHONE_WANTED => match (MicrophoneWanted::read(&message.body), format) {
                (Ok(wanted), Some(format)) => {
                    let was = core::mem::replace(&mut listening.open, wanted.open);
                    if wanted.open && !was {
                        listening.session = listening.session.wrapping_add(1);
                        listening.limit = NonZeroU32::new(wanted.unacked);
                        listening.unacked = 0;
                        self.content(Content::MicrophoneOpen { format });
                    } else if was && !wanted.open {
                        self.content(Content::MicrophoneClose);
                    }
                    let granted = Microphone {
                        status: 0,
                        session: listening.session,
                    };
                    link.send(channel::MICROPHONE, media::MICROPHONE, &granted.write());
                }
                _ => broken = true,
            },
            media::ACK => match Ack::read(&message.body) {
                Ok(ack) => listening.unacked = listening.unacked.saturating_sub(ack.count),
                Err(_) => broken = true,
            },
            _ => {}
        }
        self.link = Some(link);
        if broken {
            self.end(now, EndReason::Internal);
        }
    }

    /// 输入通道上的一条消息：手机声明它需要哪些按键。
    fn bound(&mut self, message: &Message) {
        if let (input::BINDING, Some(link)) = (message.id, self.link.as_mut()) {
            link.send(channel::INPUT, input::BOUND, &Status::SUCCESS.write());
        }
    }

    /// 传感器通道上的一条消息：手机要求开始报告一种传感器。
    fn sensed(&mut self, now: Instant, message: &Message) {
        if message.id != sensor::WANTED {
            return;
        }
        let Ok(wanted) = SensorWanted::read(&message.body) else {
            return self.end(now, EndReason::Internal);
        };
        let (night, parked) = (self.night, self.settings.parked);
        let Some(link) = self.link.as_mut() else {
            return;
        };
        link.send(channel::SENSORS, sensor::STARTED, &Status::SUCCESS.write());
        let batch = match wanted.kind {
            sensing::NIGHT => Batch {
                night: Some(night),
                ..Batch::default()
            },
            sensing::DRIVING => Batch {
                driving: Some(if parked {
                    driving::UNRESTRICTED
                } else {
                    driving::MOVING
                }),
                ..Batch::default()
            },
            _ => return,
        };
        link.send(channel::SENSORS, sensor::BATCH, &batch.write());
        if let Some(serving) = link.serving() {
            serving.night_wanted |= wanted.kind == sensing::NIGHT;
        }
    }

    /// 向手机请求关键帧：两次请求至少间隔 [`KEYFRAME_SPACING`]，其间的请求留待补发。
    fn keyframe_wanted(&mut self, now: Instant) {
        let hidden = self.hidden;
        let Some(mut link) = self.link.take() else {
            return;
        };
        if let Some(serving) = link.serving().filter(|serving| serving.watching) {
            let due = serving
                .pace
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= KEYFRAME_SPACING);
            // 车机没有在显示投屏时不请求：它返回时手机自会重新开始编码。
            if hidden {
                serving.pace.pending = false;
            } else if due {
                serving.pace = Pace {
                    last: Some(now),
                    pending: false,
                };
                Source::focus(&mut link, video_focus::NATIVE, true);
                Source::focus(&mut link, video_focus::PROJECTED, true);
            } else {
                serving.pace.pending = true;
            }
        }
        self.link = Some(link);
    }

    /// 车机的一次触控。
    fn touched(&mut self, now: Instant, touch: Touch) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let Some(serving) = link.serving() else {
            return;
        };
        let Some(size) = serving.plan.video.map(|video| video.size) else {
            return;
        };
        let id = u32::from(touch.pointer);
        let spot = Pointer {
            x: touch.point.x.on(u32::from(size.width)),
            y: touch.point.y.on(u32::from(size.height)),
            id,
        };
        let pointers = &mut serving.pointers;
        // 该触点在各个触点中的序号：尚未按下时，是它按下之后所在的末尾。
        let mut index = 0;
        let mut found = None;
        for pointer in pointers.iter_mut() {
            if pointer.id == id {
                found = Some(pointer);
                break;
            }
            index += 1;
        }
        let action = match (touch.phase, found) {
            (Phase::Began, None) => {
                pointers.push(spot);
                match pointers.len() {
                    1 => action::DOWN,
                    _ => action::POINTER_DOWN,
                }
            }
            // 没有按下的触点的移动与抬起无从表示。
            (_, None) => return,
            // 已按下的触点再次按下按移动计；抬起时的位置即该次变化给出的位置。
            (phase, Some(pointer)) => {
                *pointer = spot;
                let lifted = matches!(phase, Phase::Ended | Phase::Cancelled);
                match (lifted, pointers.len()) {
                    (false, _) => action::MOVED,
                    (true, 1) => action::UP,
                    (true, _) => action::POINTER_UP,
                }
            }
        };
        let report = Report {
            timestamp: stamp(now),
            event: Event::Touch {
                action,
                index,
                pointers: pointers.clone(),
            },
        };
        if matches!(action, action::UP | action::POINTER_UP) {
            pointers.retain(|pointer| pointer.id != id);
        }
        link.send(channel::INPUT, input::REPORT, &report.write());
    }

    /// 车机的一项回馈。
    fn feedback(&mut self, now: Instant, feedback: Feedback) {
        match feedback {
            Feedback::Input(Entered::Touch(touch)) => self.touched(now, touch),
            Feedback::Input(entered) => {
                let event = match entered {
                    Entered::Key { key, pressed } => Event::Keys(vec![Keystroke {
                        code: code(key),
                        down: pressed,
                    }]),
                    Entered::Rotary(turn) => {
                        let delta = match turn {
                            Turn::Clockwise => 1,
                            Turn::CounterClockwise => -1,
                        };
                        Event::Relative(vec![(key::ROTARY, delta)])
                    }
                    Entered::Touch(_) => return,
                };
                let report = Report {
                    timestamp: stamp(now),
                    event,
                };
                if let Some(link) = self.link.as_mut().filter(|link| link.is_serving()) {
                    link.send(channel::INPUT, input::REPORT, &report.write());
                }
            }
            Feedback::KeyframeNeeded => self.keyframe_wanted(now),
            Feedback::Appearance(appearance) => {
                let night = appearance == Appearance::Night;
                if core::mem::replace(&mut self.night, night) == night {
                    return;
                }
                if let Some(link) = self.link.as_mut() {
                    if link.serving().is_some_and(|serving| serving.night_wanted) {
                        let batch = Batch {
                            night: Some(night),
                            ..Batch::default()
                        };
                        link.send(channel::SENSORS, sensor::BATCH, &batch.write());
                    }
                }
            }
            Feedback::Presence(presence) => {
                let hidden = presence == Presence::Hidden;
                if core::mem::replace(&mut self.hidden, hidden) == hidden {
                    return;
                }
                let mode = self.mode();
                let Some(mut link) = self.link.take() else {
                    return;
                };
                if let Some(serving) = link.serving().filter(|serving| serving.watching) {
                    // 手机随画面的焦点停止或重新开始编码：重新开始时先有参数集与关键帧，与一次关键帧请求无异。
                    serving.pace = Pace {
                        last: (!hidden).then_some(now).or(serving.pace.last),
                        pending: false,
                    };
                    Source::focus(&mut link, mode, true);
                }
                self.link = Some(link);
            }
            Feedback::AudioOutput { lane, available } => {
                let muted = !available;
                if lane != Lane::Media || core::mem::replace(&mut self.muted, muted) == muted {
                    return;
                }
                let focus = AudioFocus {
                    state: if muted {
                        audio_focus::LOSS_TRANSIENT
                    } else {
                        audio_focus::GAIN
                    },
                    unsolicited: true,
                };
                if let Some(link) = self.link.as_mut().filter(|link| link.is_serving()) {
                    link.send(wire::CONTROL, control::AUDIO_FOCUS, &focus.write());
                }
            }
            Feedback::Microphone(audio) => {
                let stamp = stamp(now).to_be_bytes();
                let Some(link) = self.link.as_mut() else {
                    return;
                };
                for chunk in audio.data.chunks(MICROPHONE_CHUNK) {
                    let Some(listening) = link
                        .serving()
                        .map(|serving| &mut serving.listening)
                        .filter(|listening| listening.open)
                    else {
                        return;
                    };
                    let unacked = listening.unacked;
                    if listening.limit.is_some_and(|limit| unacked >= limit.get()) {
                        return;
                    }
                    listening.unacked = listening.unacked.saturating_add(1);
                    link.tunnel
                        .send(channel::MICROPHONE, false, media::DATA, &[&stamp, chunk]);
                }
            }
        }
    }

    /// 各项时限。
    fn tick(&mut self, now: Instant) {
        if self.redial.is_some_and(|at| at <= now) {
            self.dial();
        }
        if let Some(away) = &self.away {
            if now.saturating_duration_since(away.since) >= RETURN_LIMIT {
                self.away = None;
                self.report(SourceNotice::Ended(EndReason::Timeout));
            }
        }
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let quiet = now.saturating_duration_since(link.heard);
        let unsecured = matches!(link.stage, Stage::Version | Stage::Handshake(_));
        if link.tunnel.failed() || link.tunnel.unsent() > MOST_UNSENT {
            return self.end(now, EndReason::Internal);
        }
        if let Stage::Leaving(until) = link.stage {
            if until <= now {
                self.dropped(now);
            }
            return;
        }
        if unsecured && now.saturating_duration_since(link.since) >= HANDSHAKE_LIMIT {
            return self.dropped(now);
        }
        if quiet >= QUIET_LIMIT {
            return self.end(now, EndReason::Timeout);
        }
        if !unsecured && link.ping <= now {
            link.ping = now + PING_EVERY;
            // 时间戳以有符号的整数表示。
            let ping = Ping {
                timestamp: i64::try_from(stamp(now)).unwrap_or(i64::MAX),
            };
            link.scratch.clear();
            ping.write_onto(&mut link.scratch);
            link.tunnel
                .send_plain(wire::CONTROL, control::PING, &[&link.scratch]);
        }
        if link.offered && !link.suspect && quiet >= SUSPECT_AFTER {
            link.suspect = true;
            self.report(SourceNotice::Liveness(Liveness::Suspect));
        }
        let due = self
            .link
            .as_mut()
            .and_then(Link::serving)
            .is_some_and(|serving| {
                let spaced = serving
                    .pace
                    .last
                    .is_none_or(|last| now.saturating_duration_since(last) >= KEYFRAME_SPACING);
                serving.pace.pending && spaced
            });
        if due {
            self.keyframe_wanted(now);
        }
    }
}

impl Machine for Source {
    type Down = Streams;
    type Up = SourceEnd;
    type Job = Task;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Accepted { conn, .. }) => self.arrived(now, conn),
            Input::Below(Notice::Connected { conn, .. }) => self.arrived(now, conn),
            Input::Below(Notice::ConnectFailed { .. }) => self.redial = Some(now + REDIAL),
            Input::Below(Notice::Data { conn, bytes }) => self.data(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => {
                if let Some(mut link) = self.link.take_if(|link| link.conn == conn) {
                    let leaving = matches!(link.stage, Stage::Leaving(_));
                    self.finish(&mut link, (!leaving).then_some(EndReason::PeerClosed));
                    self.lost(now);
                }
            }
            Input::Above(SourceRequest::Start(plan)) => self.start(now, plan),
            Input::Above(SourceRequest::Stop(_)) => {
                self.away = None;
                self.leave(now);
            }
            Input::Above(SourceRequest::Feedback(feedback)) => self.feedback(now, feedback),
            Input::Done(Finished { conn, worked }) => self.worked(now, conn, worked),
            Input::Tick => {}
        }
        self.tick(now);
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
        _above: &mut dyn Supply<core::convert::Infallible>,
    ) {
        if let Some(link) = self.link.as_mut().filter(|link| link.conn == lane) {
            link.tunnel.transmit(budget, out);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let away = self.away.as_ref().map(|away| away.since + RETURN_LIMIT);
        let link = self.link.as_ref().map(|link| {
            let unsecured = matches!(link.stage, Stage::Version | Stage::Handshake(_));
            let mut wake = link.heard + QUIET_LIMIT;
            if let Stage::Leaving(until) = link.stage {
                return until;
            }
            if unsecured {
                wake = wake.min(link.since + HANDSHAKE_LIMIT);
            } else {
                wake = wake.min(link.ping);
            }
            if link.offered && !link.suspect {
                wake = wake.min(link.heard + SUSPECT_AFTER);
            }
            if let Stage::Serving(serving) = &link.stage {
                if let (true, Some(last)) = (serving.pace.pending, serving.pace.last) {
                    wake = wake.min(last + KEYFRAME_SPACING);
                }
            }
            wake
        });
        [self.redial, away, link].into_iter().flatten().min()
    }

    /// 投屏期间握手已经完成，且已向上层报告能力；等待手机重新接入期间没有处于投屏之中的连接；
    /// 只在主动连接时安排再次发起。
    fn check(&self) -> Result<(), String> {
        if let Some(link) = &self.link {
            let served = matches!(link.stage, Stage::Waiting | Stage::Serving(_));
            if served && !link.tunnel.secured() {
                return Err(String::from("握手尚未完成，却已进行到答复服务的一步"));
            }
            if link.offered && !served {
                return Err(String::from("已报告能力的连接应当处于等待计划或投屏之中"));
            }
            if self.away.is_some() && matches!(link.stage, Stage::Serving(_)) {
                return Err(String::from("等待手机重新接入期间不应当有投屏中的连接"));
            }
        }
        if self.redial.is_some() && self.settings.dial.is_none() {
            return Err(String::from("没有给出手机的地址，却安排了主动连接"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure::forged::Forged;
    use crate::secure::record::tests::at;

    /// 一部手机刚建立连接的状态机，以及该连接。
    fn connected() -> (Source, ConnId) {
        let forged = Forged::new([2; 32], 1024, "Car").expect("可以生成");
        let mut source = Source::new(Settings {
            seed: [1; 32],
            identity: forged.identity().expect("可以使用"),
            suites: Vec::new(),
            name: String::new(),
            unit: Unit::default(),
            width_mm: 0,
            right_hand_drive: false,
            parked: false,
            dial: None,
        });
        let (now, conn) = (Instant::ORIGIN, ConnId(7));
        let from = SocketAddr::from(([192, 168, 1, 2], 40_000));
        let port = PORT;
        source.handle(now, Input::Below(Notice::Accepted { port, conn, from }));
        while source.poll_output(now).is_some() {}
        (source, conn)
    }

    /// 没有画面、声音与输入的计划。
    fn plan() -> Plan {
        Plan {
            video: None,
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds::default(),
        }
    }

    #[test]
    fn a_connection_that_can_no_longer_seal_ends_the_projection() {
        let now = Instant::ORIGIN;
        let (mut source, conn) = connected();
        // 握手已经完成，手机已询问各项服务，而加密所用的序号已经用尽：这一状态无法经由往来的消息达到。
        let link = source.link.as_mut().expect("连接已建立");
        link.tunnel.secure(at(u64::MAX));
        link.stage = Stage::Waiting;
        link.offered = true;
        // 各项服务的答复无法加密。
        source.handle(now, Input::Above(SourceRequest::Start(plan())));
        let closed = source.poll_output(now);
        assert!(
            matches!(closed, Some(Output::Below(Request::Close { conn: closed })) if closed == conn)
        );
        let ended = source.poll_output(now);
        let internal = SourceNotice::Ended(EndReason::Internal);
        assert!(matches!(ended, Some(Output::Above(notice)) if notice == internal));
        assert!(source.poll_output(now).is_none());
    }

    #[test]
    fn each_condition_that_is_checked_fails_when_it_does_not_hold() {
        // 以下各种状态均无法经由往来的消息达到。
        let now = Instant::ORIGIN;
        let (mut source, _) = connected();
        assert_eq!(source.check(), Ok(()));
        // 握手尚未完成，却已进行到答复服务的一步。
        source.link.as_mut().expect("连接已建立").stage = Stage::Waiting;
        assert!(source.check().is_err());

        // 已报告能力的连接不处于等待计划或投屏之中。
        let (mut source, _) = connected();
        source.link.as_mut().expect("连接已建立").offered = true;
        assert!(source.check().is_err());

        // 等待手机重新接入期间有投屏中的连接。
        let (mut source, _) = connected();
        let link = source.link.as_mut().expect("连接已建立");
        link.tunnel.secure(at(0));
        link.stage = Stage::Waiting;
        source.serve(now, plan());
        assert_eq!(source.check(), Ok(()));
        let since = now;
        source.away = Some(Away {
            since,
            plan: plan(),
        });
        assert!(source.check().is_err());

        // 没有给出手机的地址，却安排了主动连接。
        let (mut source, _) = connected();
        source.redial = Some(now);
        assert!(source.check().is_err());
    }
}
