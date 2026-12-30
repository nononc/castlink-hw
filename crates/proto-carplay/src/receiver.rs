//! CarPlay 扮演车机的会话状态机：转接盒对手机扮演车机，手机接入后开始投屏。
//!
//! 下方是字节流（手机建立的各条连接）、数据报（时间同步与声音）与配对记录（[`Records`]）；上方是中间模型的
//! 内容源边界（[`SourceEnd`]）：报告能力与手机送来的内容，接受计划。
//!
//! 各端口在构造时即开始监听或绑定。手机建立的连接有三种，各使用一个端口：
//!
//! 1. 控制端口（[`CONTROL`]）：承载配对与验证，此后的请求均加密（见 [`crate::control`]）。一条控制连接通过验证
//!    即构成一次呼叫；手机再建立一条控制连接并通过验证时，新的呼叫取代当前呼叫：被取代的呼叫名下的连接
//!    全部关闭，不向上层报告结束。早于当前呼叫的控制连接建立的连接已被手机放弃，即使随后通过验证也不能
//!    取代当前呼叫，予以关闭。另一部手机的控制连接通过验证时，当前呼叫的手机在 [`ALIVE`] 之内有字节到达的，
//!    同样不能取代当前呼叫，予以关闭：两部手机在连接被关闭之后都会重新接入，任由后到的一部取代时，二者
//!    相互取代，投屏无法持续；当前呼叫的手机超过该时间没有字节到达时，另一部手机可以取代它。
//!    等待计划的呼叫没有字节到达，只按上述规则时，两部手机仍会每隔 [`ALIVE`] 相互取代一次：取代了另一部手机的
//!    呼叫因此在 [`TENURE`] 之内不被另一部手机取代，被取代的手机在此期间得不到接纳，不再接连重新接入。
//!    手机的接入只在它构成呼叫时记入配对记录：被关闭的连接不改变记录。
//!    未通过验证的连接至多保留 [`MOST_UNVERIFIED`] 条，超出时关闭其中最早的一条。
//!    配对与验证中的公钥运算交给运行环境执行（[`Task`]）。已配对的手机有变化时，把整份记录交给下层保存。
//!    连接被关闭的手机随即再来，每秒数十次；得不到应答的手机则等待一分钟左右。呼叫存续不足 [`BRIEF`]
//!    即由手机断开控制连接、或因手机违反协议而结束时（以一部真实的手机联调时，配件无法完成会话内的配件认证的，
//!    手机即如此），以及一条连接通过验证之后因属于另一部手机而被关闭时，同样的过程会周而复始：来自该地址的
//!    下一次验证因此推迟到约定的时刻才开始（[`RETURN_AFTER`]），其间该连接得不到应答，接连如此时推迟的时长
//!    逐次加长。来自该地址的呼叫存续满 [`BRIEF`] 之后，不论它如何结束，推迟的时长从头算起。
//!    配对的第 1 步不需要口令即可提出，却要配件作两次大数的幂运算：[`SETUP_WINDOW`] 之内至多开始
//!    [`MOST_SETUPS`] 次配对，超出时关闭提出配对的连接。验证不受此限。
//!    会话内的配件认证同样不需要验证即可提出，每次要配件作一次密钥协商、要配件身份作一次签名：
//!    [`ATTEST_WINDOW`] 之内各条连接合计至多受理 [`MOST_ATTESTS`] 次，同时等待配件身份答复的至多
//!    [`MOST_ATTESTING`] 次；不受理时不作任何计算，按配件身份无法给出答复应答，连接不被关闭。
//! 2. 事件端口（[`EVENTS`]）：呼叫建立会话（不带流的 `SETUP`）时，配件在应答中给出该端口；手机随后建立连接，
//!    配件在该连接上发送命令（见 [`crate::events`]）。
//! 3. 画面端口（[`SCREEN`]）：手机在带流的 `SETUP` 中请求打开画面流，配件在应答中给出该端口；手机随后建立
//!    连接并发送画面（见 [`crate::screen`]）。同一次呼叫中再次打开画面流时，先前的画面连接被关闭。
//!
//! 当前呼叫尚未开放的端口上建立的连接立即关闭；同一端口上再建立一条连接时，新连接取代先前的连接。
//!
//! 能力与计划：配件的能力不取决于手机，手机按配件在能力表中报告的屏幕参数生成画面。呼叫建立后，向上层报告
//! 能力（[`SourceNotice::Offer`]）；能力表以及建立会话、打开流的应答均按会话下达的计划
//! （[`SourceRequest::Start`]）生成，计划尚未下达时，当前呼叫的此类请求暂缓应答，待计划下达后应答。
//! 能力表只应答给当前呼叫；其他连接请求能力表时，关闭该连接。计划中没有画面，或画面尺寸超出手机可生成的范围
//! （见 [`info::SIZES`]）时，以协商失败结束（[`EndReason::NegotiationFailed`]）。
//! 没有呼叫时下达的计划已经过时，予以忽略。
//!
//! 投屏期间计划变更时，当前呼叫所依据的能力表已经失效：关闭其名下的连接，等待该手机重新接入并构成新的呼叫，
//! 其间不向上层报告，另一部手机的控制连接通过验证时予以关闭；超过 [`RETURN_LIMIT`] 仍未接入时，
//! 以对端不再应答结束（[`EndReason::Timeout`]）。
//!
//! 呼叫与计划齐备之后，手机应当随即打开画面流。以一部真实的手机联调时见到过另一种情形：手机保持连接、
//! 应答各项请求，却始终不打开画面流，也不会自行离开；手机不待邀请自行再来时即是如此，是否另有其他起因
//! 尚未查明。因此自二者齐备起超过 [`SCREEN_LIMIT`] 画面流仍未打开时，同样以对端不再应答结束，
//! 使上层得以重新开始。画面流打开过之后不再按该时限计时：手机此后可以关闭画面流而保留呼叫。
//!
//! 手机离开时未必关闭连接：它离开了无线网络的覆盖范围或断电时，各条连接只是不再有字节到达。画面流打开过之后，
//! 当前呼叫名下的连接超过 [`QUIET_LIMIT`] 没有字节到达时，同样以对端不再应答结束。以一部真实的手机联调时，
//! 投屏期间控制连接上每 2 秒有一条请求到达，画面连接上至少每秒有一条记录到达。
//!
//! 画面：参数集齐备时以及此后每次变化时，向上层报告一次配置。画面自关键帧起向上层交付；参数集单独更换
//! （未随一帧画面一同到达）之后，同样等待下一个关键帧。等待关键帧期间收到无法解码的画面时，向手机请求关键帧。
//!
//! 车机的回馈经当前呼叫的事件连接发送给手机：
//!
//! - 触控转换为触控屏的报告（见 [`crate::touch`]），位置按计划中的画面尺寸换算为像素。
//! - 按键与旋钮各转换为「按下、随即归位」两份报告（见 [`crate::hid`]），在按下时发送；抬起时不再发送。
//!   语音键不使用报告：按下与松开各发送一条命令。
//! - 请求关键帧：是否发送、此后是否重试由 [`crate::keyframes`] 决定。此时没有事件连接的，记为待发送，
//!   事件连接建立时发送。
//! - 昼夜模式：变化时通知手机。已记录的昼夜模式不随呼叫结束而清除，每条事件连接建立后首先发送一次。
//! - 车机无法播放媒体声音（车机切换到了其他音源）：从手机接管主声音（见 [`crate::modes`]），手机随之停止
//!   播放；恢复后归还。持有主声音期间，每条事件连接建立后首先发送一次「接管」；当前呼叫中发送过「接管」
//!   而此时并未持有的，新的事件连接上发送一次「归还」，因为先前连接上排队的命令未必已送达手机。
//!   手机在当前呼叫的控制连接上声明主声音归配件之后，又声明归手机，表示用户在手机界面上收回了主声音：
//!   此后不再视为持有，也不再发送「归还」。手机声明归配件之前的声明不视为收回：发送「接管」的同时，
//!   手机可能因其他原因发来一条主声音仍归手机的声明；呼叫更换后，须由手机在新的呼叫中重新声明。
//!   是否持有主声音不延续到下一次投屏。其他各路声音能否播放不通知手机：来电与语音助手只是借用主声音，
//!   协议中没有禁止借用的表达方式。
//! - 车机是否正在显示投屏不通知手机。
//!
//! 没有事件连接时收到的触控与按键无法发送，也不保留：此时按下的手指作废，直到其抬起为止均被忽略。
//! 事件连接断开时仍处于按下状态的手指同样作废，下一条事件连接上首先发送一份所有触点均已抬起的报告。
//! 手机不接收事件连接上的命令、排队的命令过多时，以当前呼叫的连接违反协议结束。
//!
//! 声音（见 [`crate::audio`]）：手机在带流的 `SETUP` 中请求打开一路声音，配件在应答中给出该种流的数据端口与
//! 控制端口（见 [`sound_ports`]），二者均为数据报端口。每种流同时至多打开一路，再次打开时先前的一路被关闭；
//! 手机指定的格式无法识别时不打开。只接收来自当前呼叫的手机地址的包；无法解密的包、时间戳不晚于上一包的包
//! 被丢弃。一路声音向上层交付时采用计划中该路（流的种类与用途对应哪一路声音见 [`streams::lane`]）的格式：
//! 手机指定的格式未经压缩时，须与该格式相同，各包改为低字节在前之后交付；手机指定的格式是 Opus 时，各包
//! 解码为该格式之后交付（见 `audio_coding`），与手机编码时的采样率无关，解码器无法给出该格式时不交付，
//! 无法解码的包被丢弃，未到达的包不作补偿。其他情形之下该路的包只接收、不交付。
//! 第一包之前报告该路开始出声，流关闭（`TEARDOWN`、同种流再次打开、呼叫结束）时报告该路停止。
//! 两种流对应同一路声音时，先出声的一种占用该路，在它关闭之前另一种的声音不向上层交付。
//! 控制端口上收到的数据报不作处理。手机查询各路声音的近况（`/feedback`）时，应答每一路最近接收的一包的
//! 时间戳与当前时刻。
//!
//! 麦克风：麦克风的声音与手机的声音同属一路流，格式相同，报告的能力中因此声明麦克风与语音助手、通话两路
//! 共用格式。手机在一路声音上请求车机麦克风的声音（见 [`streams::Audio::microphone`]）时，向上层报告手机
//! 开始使用麦克风，并指明向车机索取的格式：手机指定的格式未经压缩时即为该格式，它须是计划中麦克风的格式
//! 之一；手机指定的格式是 Opus 时，计划中该路的格式是麦克风的格式之一时取该格式，否则取麦克风的各种格式中
//! 声道数相符、编码器接受的第一种。没有这样的格式时不报告，也不发送：该路的声音仍然打开，手机已打开的
//! 各路声音中记明该项请求未获接受（见 [`Receiver::sounds`]）。该路关闭、手机明确撤回请求或呼叫
//! 结束时，报告手机停止使用麦克风。同种流再次打开且向车机索取的格式不变时不重复报告，格式更换时先报告
//! 停止、再按新的格式报告开始。会话转来的麦克风声音封包（见 [`crate::audio::Sender`]）之后，从该路的
//! 数据端口发送到手机给出的端口：手机指定的格式未经压缩时，一段声音转换为线上的字节序之后封装为一包，
//! 手机在请求中指定了每包的采样帧数时则每满一包封装一次，余下的留待下一段到达；
//! 手机指定的格式是 Opus 时，每满 20 毫秒编码为一包，余下的留待下一段到达，时间戳按手机指定的采样率
//! 递增。没有任何一路在请求，或数据不是整数个采样帧时，不发送。
//!
//! 时间同步（见 [`crate::timing`]）使用数据报端口 [`TIMING`]，每次呼叫各有一只时钟，起点为运行环境给出的时刻。
//! 只处理来自当前呼叫的手机地址的报文：手机询问时间时应答；手机在建立会话时给出了它的时间同步端口的，
//! 此后只处理来自该端口的报文，并且每隔 [`crate::timing::INTERVAL`] 向该端口询问一次，按应答校正时钟。
//!
//! 结束：当前呼叫的控制连接被手机关闭时，向上层报告结束（[`EndReason::PeerClosed`]）；当前呼叫的任一连接上
//! 收到违反协议的字节，或手机不取走控制连接上的应答、积压超过 [`MOST_UNSENT`] 时，同样报告结束
//! （[`EndReason::Internal`]）。画面流中的一条记录开始到达之后经过 [`RECORD_LIMIT`] 仍未到齐时也是如此：
//! 记录的长度一旦读错，此后到达的字节全部被当作该记录的正文，画面不再出现，而连接本身并无异样。
//! 报告结束之后，当前呼叫名下的连接全部关闭，计划作废；下一次呼叫建立时重新报告能力。
//! 事件连接、画面连接被手机关闭不视为结束：手机可以重新建立连接，也可以用 `TEARDOWN` 关闭
//! 画面流而保留呼叫。会话要求停止（[`SourceRequest::Stop`]）时同样关闭当前呼叫名下的连接、计划作废，
//! 但不报告结束。
//!
//! 未通过验证的连接不属于任何呼叫：这类连接上收到违反协议的字节或被手机关闭时，只关闭该连接本身；
//! 呼叫结束、会话要求停止、计划变更均不影响这类连接。
//!
//! 本模块分为几个部分：会话状态机本身（各个端口、计划、向上层的报告与结束）在本文件；
//! `call` 是一次呼叫及其名下的事件连接、画面流、各路声音、麦克风与时间同步；`viewing` 是画面连接上
//! 画面的解析；`desk` 是已建立的各条连接及其归属。
//!
//! 参照 CastLink 的 `Sources/MediaSources/CarPlayLoopback/CarPlayLoopbackSource.swift` 与同目录的
//! `CallDesk.swift` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

mod call;
mod desk;
mod viewing;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::mem;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use box_entropy::Entropy;
use box_model::audio::{Format, Lane, PerLane};
use box_model::capability::{MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::Appearance;
use box_model::endpoint::{Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::InputKinds;
use box_model::status::EndReason;
use box_model::video::Codec;
use box_types::datagram::{self, Datagrams};
use box_types::identity;
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{
    Both, Boundary, Either, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Segments,
    Supply,
};
use bytes::{Bytes, BytesMut};

use crate::control::{Asked, Event, Keys};
use crate::info::{self, Profile};
use crate::modes::{self, Entity};
use crate::pairing::verify::Verified;
use crate::pairing::{Identity, Phones, Work, Worked};
use crate::plist::Value;
use crate::streams::{self, Kind, Opened};
use crate::timing::Stamp;

use self::call::{Aftermath, Call, Greeting};
use self::desk::Desk;

/// 控制端口。
pub const CONTROL: u16 = 7000;
/// 画面端口。
pub const SCREEN: u16 = 7100;
/// 事件端口。
pub const EVENTS: u16 = 7200;
/// 时间同步端口，数据报。
pub const TIMING: u16 = 7010;

const PORTS: [u16; 3] = [CONTROL, SCREEN, EVENTS];

/// 一种声音流的数据端口与控制端口，二者均为数据报端口。
pub fn sound_ports(kind: Kind) -> (u16, u16) {
    match kind {
        Kind::Main => (7300, 7301),
        Kind::Alternate => (7302, 7303),
        Kind::MainHigh => (7304, 7305),
    }
}

/// 未通过验证的控制连接的保留数量上限。
pub const MOST_UNVERIFIED: usize = 4;
/// 一条控制连接上手机尚未取走的应答的字节数上限。
pub const MOST_UNSENT: usize = 1024 * 1024;
/// 呼叫由手机断开、或因手机违反协议而结束时，存续不足该时长的，来自该地址的下一次验证推迟开始。
pub const BRIEF: Duration = Duration::from_secs(10);
/// 来自一个地址的验证推迟开始时，自引起推迟的事件起到开始该次验证的间隔：接连如此时依次取其后的一项，
/// 直至最后一项。以一部真实的手机联调时，验证的第 1 步得不到应答的手机等待 60 秒之后才重新接入。
pub const RETURN_AFTER: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
];
/// 记录的推迟验证的地址的个数上限。超出时移除其中约定的时刻最早的一个。
pub const MOST_LEAVERS: usize = 8;
/// [`SETUP_WINDOW`] 之内开始配对的次数上限。
pub const MOST_SETUPS: usize = 4;
/// 计算配对次数的时间范围。
pub const SETUP_WINDOW: Duration = Duration::from_secs(20);
/// 同时等待配件身份答复的认证的个数上限。已达上限时不受理新的认证，按配件身份无法给出答复应答。
pub const MOST_ATTESTING: usize = 4;
/// [`ATTEST_WINDOW`] 之内受理的配件认证的次数上限，各条连接合计。已达上限时同样不受理。
///
/// 手机每次接入要求一次认证；它接连重新接入时，各次之间的间隔逐次加倍（见 [`RETURN_AFTER`]），
/// 在该时间范围之内不超过五次。
pub const MOST_ATTESTS: usize = 8;
/// 计算配件认证次数的时间范围。
pub const ATTEST_WINDOW: Duration = Duration::from_secs(20);
/// 计划变更、当前呼叫被关闭之后，等待手机重新接入并构成新的呼叫的最长时间。
pub const RETURN_LIMIT: Duration = Duration::from_secs(15);
/// 画面流中的一条记录自开始到达至到齐的最长时间。手机的一条记录是一次写入，应当随即到齐。
pub const RECORD_LIMIT: Duration = Duration::from_secs(5);
/// 呼叫与计划齐备之后，等待手机打开画面流的最长时间。手机通常在一两秒之内打开。
pub const SCREEN_LIMIT: Duration = Duration::from_secs(20);
/// 当前呼叫名下的连接在这段时间之内有字节到达时，另一部手机不能取代该呼叫。以一部真实的手机联调时，
/// 投屏期间控制连接上每 2 秒有一条请求到达，画面连接上至少每秒有一条记录到达。
pub const ALIVE: Duration = Duration::from_secs(6);
/// 取代了另一部手机的呼叫，自它取代起的这段时间之内不被另一部手机取代：呼叫至多每隔该时长更换一次手机。
/// 以一部真实的手机联调时，连接接连被关闭的手机至多 35 秒之后停止重新接入，约 5 分钟之后才再次接入。
pub const TENURE: Duration = Duration::from_secs(45);
/// 画面流打开过之后，当前呼叫名下的连接超过该时长没有字节到达时，以对端不再应答结束。
pub const QUIET_LIMIT: Duration = Duration::from_secs(15);

/// 一个地址上的验证推迟开始的情况。
struct Leaver {
    address: IpAddr,
    /// 接连引起推迟的次数。
    brief: usize,
    /// 在该时刻之前不开始来自该地址的验证。
    until: Instant,
}

/// 刚结束的呼叫。
struct Gone {
    /// 手机的地址。
    address: IpAddr,
    /// 呼叫建立的时刻。
    since: Instant,
    /// 结束出自手机：它断开了控制连接，或违反了协议。
    blamed: bool,
}

/// 计划变更、当前呼叫被关闭之后，正在等待其重新接入的手机。
struct Away {
    /// 当前呼叫被关闭的时刻。
    since: Instant,
    /// 该手机的标识。
    owner: Vec<u8>,
}

/// 配对记录边界：已配对的手机有变化时，上层把整份记录交给下层保存。没有报告，没有通道。
pub enum Records {}

impl Boundary for Records {
    type Request = Phones;
    type Notice = Infallible;
    type Lane = Infallible;
}

/// 一条控制连接交出的计算。
pub struct Task {
    conn: ConnId,
    work: Box<Work>,
}

impl fmt::Debug for Task {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Task({:?})", self.conn)
    }
}

/// [`Task`] 的结果，及其所属的连接。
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

/// 转接盒一侧的设定。
pub struct Settings {
    /// 在手机上显示的名称。
    pub name: String,
    /// 设备标识，格式同以冒号分隔的 MAC 地址。
    pub device_id: String,
    /// 配件的长期身份。
    pub identity: Identity,
    /// 配对口令。
    pub pin: String,
    /// 本次运行的随机数种子，取自操作系统。
    pub seed: [u8; 32],
    /// 屏幕的物理宽度，单位为毫米。
    pub width_mm: u16,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
    /// 单调时刻的起点（[`Instant::ORIGIN`]）对应的时刻，采用时间同步所用的表示，由运行环境给出。
    pub epoch: Stamp,
}

/// 从手机接管主声音的进度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// 未接管：主声音按常规归手机。
    Not,
    /// 须向手机发送「接管」，手机尚未确认。
    Asked,
    /// 当前呼叫的手机已声明主声音归配件。
    Held,
}

impl Hold {
    /// 手机声明主声音的归属之后的进度。
    fn told(self, owner: Option<Entity>) -> Hold {
        match (self, owner) {
            (Hold::Asked, Some(Entity::Accessory)) => Hold::Held,
            (Hold::Held, Some(Entity::Phone)) => Hold::Not,
            (hold, _) => hold,
        }
    }

    /// 呼叫结束之后的进度：手机此前的确认不再有效。
    fn hung_up(self) -> Hold {
        match self {
            Hold::Held => Hold::Asked,
            hold => hold,
        }
    }

    fn taken(self) -> bool {
        self != Hold::Not
    }
}

/// CarPlay 扮演车机的会话状态机。
pub struct Receiver {
    settings: Settings,
    /// 已配对的手机。
    phones: Phones,
    entropy: Entropy,
    outputs: VecDeque<OutputOf<Receiver>>,
    /// 按会话下达的计划生成的能力表。
    profile: Option<Profile>,
    /// 计划变更、当前呼叫被关闭之后，正在等待其重新接入的手机。
    returning: Option<Away>,
    /// 当前呼叫与计划齐备的时刻：自该时刻起等待手机打开画面流。该呼叫已经打开过画面流时没有。
    expecting: Option<Instant>,
    /// 车机的界面当前处于夜间模式。
    night: bool,
    hold: Hold,
    desk: Desk,
    /// 已向配件身份提出要求、尚未得到全部答复的各次认证，按提出的先后。
    attesting: VecDeque<Attesting>,
    /// 最近几次配对开始的时刻，至多 [`MOST_SETUPS`] 个，早的在前。
    setups: VecDeque<Instant>,
    /// 最近几次受理配件认证的时刻，至多 [`MOST_ATTESTS`] 个，早的在前。
    attests: VecDeque<Instant>,
    /// 推迟验证的各个地址，至多 [`MOST_LEAVERS`] 个。
    leavers: Vec<Leaver>,
    /// 本次调用中结束的呼叫，调用结束之前计入 `leavers`。
    gone: Option<Gone>,
}

/// 一次等待配件身份答复的认证：每次先后提出两项要求，证书与签名。
struct Attesting {
    /// 提出认证的控制连接。
    conn: ConnId,
    /// 证书一项的答复：尚未答复时没有；已答复而无法给出时为空。
    certificate: Option<Option<Bytes>>,
}

impl Receiver {
    /// `phones` 是上一次交给下层保存的配对记录。
    pub fn new(settings: Settings, phones: Phones) -> Self {
        let mut receiver = Receiver {
            entropy: Entropy::new(settings.seed),
            settings,
            phones,
            outputs: VecDeque::new(),
            profile: None,
            returning: None,
            expecting: None,
            night: false,
            hold: Hold::Not,
            desk: Desk::default(),
            attesting: VecDeque::new(),
            setups: VecDeque::new(),
            attests: VecDeque::new(),
            leavers: Vec::new(),
            gone: None,
        };
        for port in PORTS {
            receiver.below(Request::Listen { port });
        }
        receiver.datagram(datagram::Request::Bind { port: TIMING });
        for (data, control) in Kind::ALL.map(sound_ports) {
            receiver.datagram(datagram::Request::Bind { port: data });
            receiver.datagram(datagram::Request::Bind { port: control });
        }
        receiver
    }

    /// 当前呼叫的手机已打开的各路声音，按打开的顺序排列：供运行环境查看，不改变状态。
    pub fn sounds(&self) -> impl Iterator<Item = Opened> + '_ {
        self.desk.call.iter().flat_map(Call::opened)
    }

    fn below(&mut self, request: Request) {
        let request = Either::Left(Either::Left(request));
        self.outputs.push_back(Output::Below(request));
    }

    fn datagram(&mut self, request: datagram::Request) {
        let request = Either::Left(Either::Right(request));
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    fn close(&mut self, conn: ConnId) {
        self.below(Request::Close { conn });
    }

    /// 向上层报告能力：手机可生成的任意尺寸的画面，两种编码方式均可；各路声音的若干种未压缩格式，
    /// 麦克风与语音助手、通话两路共用格式；触控、按键、旋钮均接受。
    fn offer(&mut self) {
        let pcm = |sample_rate, channels| Format {
            sample_rate,
            channels,
        };
        let stereo = Vec::from([pcm(48_000, 2), pcm(44_100, 2)]);
        let speech = Vec::from([pcm(16_000, 1), pcm(24_000, 1), pcm(8_000, 1)]);
        self.report(SourceNotice::Offer(SourceOffer {
            video: Some(VideoOffered {
                codecs: Vec::from([Codec::H264, Codec::H265]),
                sizes: Sizes::Within(info::SIZES),
                max_frame_rate: info::FASTEST,
            }),
            audio: PerLane {
                media: stereo.clone(),
                guidance: stereo,
                voice: Vec::from([pcm(24_000, 1), pcm(16_000, 1)]),
                call: speech,
            },
            microphone: MicrophoneAccepted::SameAsSpeech,
            inputs: InputKinds {
                touch: true,
                keys: true,
                rotary: true,
            },
        }));
    }

    /// 执行处理一件事附带产生的动作：关闭连接，向上层报告内容。
    fn settle(&mut self, aftermath: Aftermath) {
        for conn in aftermath.closing {
            self.close(conn);
        }
        for content in aftermath.said {
            self.report(SourceNotice::Content(content));
        }
    }

    /// 关闭当前呼叫名下的连接；该呼叫正在出声的各路停止，正在使用的麦克风停止使用。
    fn hang_up(&mut self) {
        let left = self.desk.leave();
        self.hold = self.hold.hung_up();
        self.expecting = None;
        self.settle(left);
    }

    /// 本次投屏不再继续：关闭当前呼叫名下的连接，计划作废。`blamed` 指出结束是否出自手机。
    fn reset(&mut self, blamed: bool) {
        if let Some(call) = &self.desk.call {
            self.gone = Some(Gone {
                address: call.address().ip(),
                since: call.since,
                blamed,
            });
        }
        self.hang_up();
        self.profile = None;
        self.returning = None;
        self.hold = Hold::Not;
    }

    /// 本次投屏到此结束，向上层报告结束。
    fn end(&mut self, reason: EndReason) {
        self.reset(matches!(
            reason,
            EndReason::PeerClosed | EndReason::Internal
        ));
        self.report(SourceNotice::Ended(reason));
    }

    /// 会话下达了计划。
    fn start(&mut self, now: Instant, plan: &Plan) {
        if self.desk.call.is_none() && self.returning.is_none() {
            return;
        }
        let Some(video) = plan.video.filter(|video| info::SIZES.includes(video.size)) else {
            return self.end(EndReason::NegotiationFailed);
        };
        let profile = Profile {
            name: self.settings.name.clone(),
            device_id: self.settings.device_id.clone(),
            size: video.size,
            max_frame_rate: video.frame_rate,
            width_mm: self.settings.width_mm,
            audio: plan.audio.clone(),
            microphone: plan.microphone.clone(),
            hevc: video.codec == Codec::H265,
            right_hand_drive: self.settings.right_hand_drive,
        };
        if self.profile.as_ref() == Some(&profile) {
            return;
        }
        if self.profile.replace(profile).is_some() {
            // 已在等待手机重新接入时没有呼叫：仍等待同一部手机，自先前的时刻起计。
            if let Some(call) = &self.desk.call {
                let owner = call.owner().to_vec();
                self.hang_up();
                self.returning = Some(Away { since: now, owner });
            }
            return;
        }
        // 第一份计划：此刻不在等待手机重新接入，因而有呼叫。
        self.expecting = Some(now);
        let call = self.desk.call.as_mut();
        let held = call.and_then(|call| Some((call.control, call.held.take()?)));
        if let Some((conn, asked)) = held {
            self.reply(now, conn, asked);
            self.serve(now, conn);
        }
    }

    /// 当前呼叫名下的连接至迟须在该时刻之前有字节到达：呼叫与计划齐备、画面流打开过之后才有。
    fn quiet_by(&self) -> Option<Instant> {
        let call = self.desk.call.as_ref()?;
        let opened = self.profile.is_some() && self.expecting.is_none();
        opened.then_some(call.heard + QUIET_LIMIT)
    }

    /// 到达唤醒时刻的处理：等待手机重新接入、等待手机打开画面流、或等待当前呼叫的字节到达超过时限时，
    /// 以对端不再应答结束；需要再次向手机请求关键帧时，发出请求。
    fn advance(&mut self, now: Instant) {
        let returning = self.returning.as_ref();
        let returning = returning.map(|away| away.since + RETURN_LIMIT);
        let expecting = self.expecting.map(|since| since + SCREEN_LIMIT);
        let limits = [returning, expecting, self.quiet_by()];
        if limits.into_iter().flatten().any(|by| now >= by) {
            return self.end(EndReason::Timeout);
        }
        let call = self.desk.call.as_mut();
        let asked = call.map_or(Ok(()), |call| call.advance(now));
        if asked.is_err() {
            return self.end(EndReason::Internal);
        }
        let call = self.desk.call.as_mut();
        if let Some(probe) = call.and_then(|call| call.probe(now)) {
            self.datagram(probe);
        }
    }

    /// 某个数据报端口上收到一份数据报：属于时间同步，或属于某一种声音流。其他端口上收到的不作处理。
    fn received(&mut self, now: Instant, port: u16, from: SocketAddr, payload: BytesMut) {
        let Some(call) = &mut self.desk.call else {
            return;
        };
        if port == TIMING {
            if let Some(reply) = call.timed(now, from, &payload) {
                self.datagram(reply);
            }
            return;
        }
        let sound = Kind::ALL
            .into_iter()
            .find(|kind| sound_ports(*kind).0 == port);
        if let Some(kind) = sound {
            let outputs = &mut self.outputs;
            let report = |content| outputs.push_back(Output::Above(SourceNotice::Content(content)));
            call.sounded(now, kind, from, payload, report);
        }
    }

    /// 会话转来车机的一项回馈。昼夜模式予以记录，变化时才发送；媒体声音能否播放在有计划时予以记录，变化时才发送；
    /// 其他回馈须有呼叫与计划才能发送。
    fn feedback(&mut self, now: Instant, feedback: Feedback) {
        let said = match (feedback, &mut self.desk.call, &self.profile) {
            (Feedback::Appearance(appearance), call, _) => {
                let night = appearance == Appearance::Night;
                let changed = mem::replace(&mut self.night, night) != night;
                let call = call.as_mut().filter(|_| changed);
                call.map_or(Ok(()), |call| call.say(|events| events.night(night)))
            }
            (
                Feedback::AudioOutput {
                    lane: Lane::Media,
                    available,
                },
                call,
                Some(_),
            ) => {
                let changed = self.hold.taken() == available;
                if changed {
                    self.hold = if available { Hold::Not } else { Hold::Asked };
                }
                let call = call.as_mut().filter(|_| changed);
                call.map_or(Ok(()), |call| call.main_audio(!available))
            }
            (Feedback::Microphone(voice), Some(call), _) => {
                let outputs = &mut self.outputs;
                let send =
                    |packet| outputs.push_back(Output::Below(Either::Left(Either::Right(packet))));
                call.speak(&voice.data, send);
                Ok(())
            }
            (feedback, Some(call), Some(profile)) => call.feedback(now, feedback, profile.size),
            _ => Ok(()),
        };
        if said.is_err() {
            self.end(EndReason::Internal);
        }
    }

    /// 手机在某个端口上建立了连接。
    fn accepted(&mut self, now: Instant, port: u16, conn: ConnId, from: SocketAddr) {
        let greeting = Greeting {
            night: self.night,
            main_audio_taken: self.hold.taken(),
        };
        if let Some(refused) = self.desk.admit(port, conn, from, now, greeting) {
            self.close(refused);
        }
    }

    /// 某条连接上收到手机发来的字节。
    fn data(&mut self, now: Instant, conn: ConnId, bytes: BytesMut) {
        if let Some(call) = self.desk.call.as_mut().filter(|call| call.owns(conn)) {
            call.heard = now;
        }
        if let Some(link) = self.desk.link_mut(conn) {
            link.control.push(bytes);
            return self.serve(now, conn);
        }
        let Some(call) = &mut self.desk.call else {
            return;
        };
        let outputs = &mut self.outputs;
        let report = |content| outputs.push_back(Output::Above(SourceNotice::Content(content)));
        if !call.received(now, conn, bytes, report) {
            self.end(EndReason::Internal);
        }
    }

    /// 手机关闭了一条连接。
    fn closed(&mut self, conn: ConnId) {
        let ended = self.desk.is_call(conn);
        self.desk.forget(conn);
        if ended {
            self.end(EndReason::PeerClosed);
        }
    }

    /// 本次调用中结束的呼叫计入推迟验证的各个地址：它存续满 [`BRIEF`] 时，来自该地址的验证不再推迟；
    /// 不足而结束出自手机时，推迟来自该地址的下一次验证。然后把不再推迟的各条连接上的验证交给运行环境。
    fn account(&mut self, now: Instant) {
        if let Some(gone) = self.gone.take() {
            if now.saturating_duration_since(gone.since) >= BRIEF {
                self.leavers.retain(|leaver| leaver.address != gone.address);
            } else if gone.blamed {
                self.rebuff(now, gone.address);
            }
        }
        self.release(now);
    }

    /// 推迟来自 `address` 的下一次验证：接连如此时，推迟的时长逐次加长。
    fn rebuff(&mut self, now: Instant, address: IpAddr) {
        let known = self
            .leavers
            .iter()
            .position(|leaver| leaver.address == address);
        let brief = known.map_or(0, |at| self.leavers.remove(at).brief);
        let crowded = self.leavers.len() >= MOST_LEAVERS;
        let earliest = self.leavers.iter().enumerate();
        let earliest = earliest.min_by_key(|(_, leaver)| leaver.until);
        if let Some((earliest, _)) = earliest.filter(|_| crowded) {
            self.leavers.remove(earliest);
        }
        let waits = RETURN_AFTER;
        let wait = waits.get(brief).or(waits.last()).copied();
        self.leavers.push(Leaver {
            address,
            brief: brief.saturating_add(1),
            until: now + wait.unwrap_or_default(),
        });
    }

    /// 来自 `address` 的验证在哪一时刻之前不开始。没有约定时为 `None`。
    fn deferred(&self, address: IpAddr) -> Option<Instant> {
        let leaver = self.leavers.iter().find(|leaver| leaver.address == address);
        leaver.map(|leaver| leaver.until)
    }

    /// 把约定的时刻已到、或已无约定的各条连接上推迟的验证交给运行环境。
    fn release(&mut self, now: Instant) {
        let leavers = &self.leavers;
        let waits = |address: IpAddr| {
            let leaver = leavers.iter().find(|leaver| leaver.address == address);
            leaver.is_some_and(|leaver| now < leaver.until)
        };
        for link in &mut self.desk.links {
            if waits(link.from.ip()) {
                continue;
            }
            if let Some(work) = link.held.take() {
                let conn = link.id;
                self.outputs.push_back(Output::Job(Task { conn, work }));
            }
        }
    }

    /// 处理一条控制连接上当前可以处理的全部事项。
    fn serve(&mut self, now: Instant, conn: ConnId) {
        loop {
            let may_attest = self.may_attest(now);
            let Some(link) = self.desk.link_mut(conn) else {
                return;
            };
            let keys = Keys {
                identity: &self.settings.identity,
                pin: &self.settings.pin,
                known: &self.phones,
                attesting: may_attest,
            };
            let Some(event) = link.control.poll(&keys, &mut self.entropy) else {
                return;
            };
            let address = link.from.ip();
            match event {
                Event::Send(bytes) => {
                    link.outbox.push(bytes);
                    if link.outbox.bytes() > MOST_UNSENT {
                        return self.broke(conn);
                    }
                }
                Event::Work(work) => {
                    if matches!(*work, Work::Challenge { .. }) && !self.may_set_up(now) {
                        return self.dismiss(conn);
                    }
                    let starting = matches!(*work, Work::Respond { .. });
                    let until = self.deferred(address).filter(|_| starting);
                    if until.is_some_and(|until| now < until) {
                        if let Some(link) = self.desk.link_mut(conn) {
                            link.held = Some(work);
                        }
                        return;
                    }
                    self.outputs.push_back(Output::Job(Task { conn, work }));
                }
                Event::Paired(paired) => {
                    self.record(|phones| phones.remember(&paired.id, paired.key));
                }
                Event::Verified(verified) => self.promote(now, conn, verified),
                Event::Attest(challenge) => self.attest(now, conn, &challenge),
                Event::Asked(asked) => self.asked(now, conn, asked),
                Event::Failed(_) => self.broke(conn),
            }
        }
    }

    /// 此刻可否受理一次配件认证：等待配件身份答复的认证未达 [`MOST_ATTESTING`]，
    /// 且 [`ATTEST_WINDOW`] 之内受理的次数未达 [`MOST_ATTESTS`]。
    fn may_attest(&mut self, now: Instant) -> bool {
        let lapsed = |earliest: &Instant| now >= *earliest + ATTEST_WINDOW;
        while self.attests.front().is_some_and(lapsed) {
            self.attests.pop_front();
        }
        self.attesting.len() < MOST_ATTESTING && self.attests.len() < MOST_ATTESTS
    }

    /// 一条控制连接上的手机要求会话内的配件认证，且已受理：把此刻计入，向配件身份先后要求证书与对
    /// `challenge` 的签名。
    fn attest(&mut self, now: Instant, conn: ConnId, challenge: &[u8]) {
        self.attests.push_back(now);
        let challenge = Bytes::copy_from_slice(challenge);
        for request in [
            identity::Request::Certificate,
            identity::Request::Sign { challenge },
        ] {
            let request = Either::Right(Either::Right(request));
            self.outputs.push_back(Output::Below(request));
        }
        self.attesting.push_back(Attesting {
            conn,
            certificate: None,
        });
    }

    /// 配件身份的一项答复。答复按要求提出的先后到达：属于最早的一次尚未答复完毕的认证。
    fn attested(&mut self, now: Instant, notice: identity::Notice) {
        let Some(earliest) = self.attesting.front_mut() else {
            return;
        };
        let Some(certificate) = earliest.certificate.take() else {
            // 证书一项的答复：记下，等待签名一项。
            earliest.certificate = Some(match notice {
                identity::Notice::Certificate(certificate) => Some(certificate),
                _ => None,
            });
            return;
        };
        let conn = earliest.conn;
        self.attesting.pop_front();
        let signature = match notice {
            identity::Notice::Signature(signature) => Some(signature),
            _ => None,
        };
        self.proved(now, conn, certificate.zip(signature));
    }

    /// 把证书与签名交给提出认证的控制连接；二者有一项无法给出时告知无法认证。该连接已不存在时不处理。
    fn proved(&mut self, now: Instant, conn: ConnId, proof: Option<(Bytes, Bytes)>) {
        if let Some(link) = self.desk.link_mut(conn) {
            let proof = proof
                .as_ref()
                .map(|(certificate, signature)| (&certificate[..], &signature[..]));
            link.control.attested(proof);
            self.serve(now, conn);
        }
    }

    /// 此刻可否再开始一次配对；可以时把此刻计入。
    fn may_set_up(&mut self, now: Instant) -> bool {
        while self
            .setups
            .front()
            .is_some_and(|earliest| now >= *earliest + SETUP_WINDOW)
        {
            self.setups.pop_front();
        }
        if self.setups.len() >= MOST_SETUPS {
            return false;
        }
        self.setups.push_back(now);
        true
    }

    /// 关闭一条不属于任何呼叫的控制连接。
    fn dismiss(&mut self, conn: ConnId) {
        self.desk.forget(conn);
        self.close(conn);
    }

    /// 一条控制连接违反协议。属于当前呼叫时，本次投屏到此结束；否则只关闭该连接。
    fn broke(&mut self, conn: ConnId) {
        if self.desk.is_call(conn) {
            self.end(EndReason::Internal);
        } else {
            self.dismiss(conn);
        }
    }

    /// 修改配对记录；确有变化时交给下层保存。
    fn record(&mut self, change: impl FnOnce(&mut Phones)) {
        let before = self.phones.clone();
        change(&mut self.phones);
        if self.phones != before {
            let kept = Either::Right(Either::Left(self.phones.clone()));
            self.outputs.push_back(Output::Below(kept));
        }
    }

    /// 该控制连接通过验证，构成当前呼叫。先前的呼叫被取代，其名下的连接全部关闭；
    /// 先前没有呼叫、也不在等待手机重新接入时，向上层报告能力。
    /// 该连接早于当前呼叫的控制连接建立时，不能取代当前呼叫，予以关闭；该连接属于另一部手机，
    /// 而当前呼叫的手机在 [`ALIVE`] 之内有字节到达、当前呼叫取代另一部手机不足 [`TENURE`]，
    /// 或正在等待先前的手机重新接入时，同样予以关闭。该手机构成呼叫时，它的接入记入配对记录。
    fn promote(&mut self, now: Instant, conn: ConnId, verified: Verified) {
        let Some(phone) = self.desk.link_mut(conn).map(|link| link.from) else {
            return;
        };
        let arrival = |conn| self.desk.links.iter().position(|link| link.id == conn);
        let call = self.desk.call.as_ref();
        let current = call.map(|call| call.control);
        if current.is_some_and(|current| arrival(conn) < arrival(current)) {
            return self.dismiss(conn);
        }
        let another = call.filter(|call| !call.belongs_to(&verified.phone));
        let kept =
            |call: &Call| now < call.heard + ALIVE || call.tenure.is_some_and(|until| now < until);
        // 同一部手机再次接入时，它取代另一部手机之后余下的期限随之延续。
        let tenure = match another {
            Some(_) => Some(now + TENURE),
            None => call.and_then(|call| call.tenure),
        };
        let awaited = self.returning.as_ref();
        let awaited = awaited.is_some_and(|away| away.owner != verified.phone);
        if another.is_some_and(kept) || awaited {
            // 被关闭的手机随即再来：它的下一次验证推迟开始。
            self.rebuff(now, phone.ip());
            return self.dismiss(conn);
        }
        let expected = current.is_some() || self.returning.take().is_some();
        self.hang_up();
        self.record(|phones| phones.seen(&verified.phone));
        let mut call = Call::new(conn, phone, verified, now, self.settings.epoch);
        call.tenure = tenure;
        self.desk.call = Some(call);
        self.expecting = self.profile.is_some().then_some(now);
        if !expected {
            self.offer();
        }
    }

    /// 手机在一条控制连接上提出一条请求。能力表、建立会话与打开流须按计划应答：计划尚未下达时，
    /// 当前呼叫的请求暂缓应答；能力表只应答给当前呼叫，其他连接请求时关闭该连接。
    fn asked(&mut self, now: Instant, conn: ConnId, asked: Asked) {
        let call = self.desk.call.as_mut();
        let call = call.filter(|call| call.control == conn);
        match (call, &self.profile, &asked) {
            (Some(call), None, Asked::Info | Asked::Setup(_)) => call.held = Some(asked),
            (None, _, Asked::Info) => self.dismiss(conn),
            _ => self.reply(now, conn, asked),
        }
    }

    /// 应答手机在一条控制连接上提出的一条请求。
    fn reply(&mut self, now: Instant, conn: ConnId, asked: Asked) {
        let answer = self.answer(now, conn, asked);
        if let Some(link) = self.desk.link_mut(conn) {
            link.control.answer(answer);
        }
    }

    /// 一条请求的应答。没有内容可应答，或请求不是当前呼叫提出的，为 `None`。
    fn answer(&mut self, now: Instant, conn: ConnId, asked: Asked) -> Option<Value> {
        let call = self.desk.call.as_mut();
        let call = call.filter(|call| call.control == conn)?;
        let mut aftermath = Aftermath::default();
        let answer = match (asked, &self.profile) {
            (Asked::Info, Some(profile)) => Some(info::info(profile)),
            (Asked::Setup(request), Some(profile)) => {
                Some(call.setup(now, &request, profile, &mut aftermath))
            }
            (Asked::Teardown(body), _) => {
                call.teardown(streams::closing(body.as_ref()), &mut aftermath);
                None
            }
            (Asked::Feedback, _) => streams::feedback(call.clock.now(now), &call.heard()),
            (Asked::Command(command), _) => {
                let owner = modes::main_audio(&command).and_then(|said| said.owner());
                self.hold = self.hold.told(owner);
                None
            }
            _ => None,
        };
        if call.screen.is_some() {
            self.expecting = None;
        }
        call.tell_microphone(&mut aftermath);
        self.settle(aftermath);
        answer
    }

    /// 交出一条连接上待发送的字节。
    fn transmit(&mut self, conn: ConnId, budget: usize, out: &mut Segments) {
        if let Some(link) = self.desk.link_mut(conn) {
            link.outbox.transfer(budget, out);
            return;
        }
        let channel = self.desk.call.as_mut();
        let channel = channel.and_then(|call| call.events.as_mut());
        let Some(channel) = channel.filter(|channel| channel.id == conn) else {
            return;
        };
        while channel.outbox.bytes() < budget {
            match channel.events.transmit() {
                Ok(Some(command)) => channel.outbox.push(command),
                Ok(None) => break,
                Err(_) => return self.end(EndReason::Internal),
            }
        }
        channel.outbox.transfer(budget, out);
    }
}

impl Machine for Receiver {
    type Down = Both<Both<Streams, Datagrams>, Both<Records, identity::Identity>>;
    type Up = SourceEnd;
    type Job = Task;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(Either::Left(notice))) => match notice {
                Notice::Accepted { port, conn, from } => self.accepted(now, port, conn, from),
                Notice::Data { conn, bytes } => self.data(now, conn, bytes),
                Notice::Closed { conn } => self.closed(conn),
                Notice::Connected { .. } | Notice::ConnectFailed { .. } => {}
            },
            Input::Below(Either::Left(Either::Right(datagram::Notice::Received {
                port,
                from,
                payload,
            }))) => self.received(now, port, from, payload),
            Input::Above(SourceRequest::Start(plan)) => self.start(now, &plan),
            Input::Above(SourceRequest::Stop(_)) => self.reset(false),
            Input::Done(Finished { conn, worked }) => {
                if let Some(link) = self.desk.link_mut(conn) {
                    link.control.worked(worked);
                    self.serve(now, conn);
                }
            }
            Input::Above(SourceRequest::Feedback(feedback)) => self.feedback(now, feedback),
            Input::Tick => {}
            Input::Below(Either::Right(Either::Left(never))) => match never {},
            Input::Below(Either::Right(Either::Right(notice))) => self.attested(now, notice),
        }
        self.advance(now);
        self.account(now);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: Either<Either<ConnId, Infallible>, Either<Infallible, Infallible>>,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        match lane {
            Either::Left(Either::Left(conn)) => self.transmit(conn, budget, out),
            Either::Left(Either::Right(never))
            | Either::Right(Either::Left(never) | Either::Right(never)) => match never {},
        }
        self.account(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        let returning = self.returning.as_ref();
        let returning = returning.map(|away| away.since + RETURN_LIMIT);
        let expecting = self.expecting.map(|since| since + SCREEN_LIMIT);
        let call = self.desk.call.as_ref().and_then(Call::next_wake);
        let held = self.desk.links.iter().filter(|link| link.held.is_some());
        let held = held.filter_map(|link| self.deferred(link.from.ip())).min();
        let wakes = [returning, expecting, self.quiet_by(), call, held];
        wakes.into_iter().flatten().min()
    }

    fn check(&self) -> Result<(), String> {
        if self.desk.unverified().count() > MOST_UNVERIFIED {
            return Err(String::from("未通过验证的控制连接超过了上限"));
        }
        if self.desk.doubled() {
            return Err(String::from("同一条连接被记录了两次"));
        }
        if self.setups.len() > MOST_SETUPS {
            return Err(String::from("记录的配对开始的时刻超过了上限"));
        }
        if self.attests.len() > MOST_ATTESTS {
            return Err(String::from("记录的受理配件认证的时刻超过了上限"));
        }
        if self.attesting.len() > MOST_ATTESTING {
            return Err(String::from("等待配件身份答复的认证超过了上限"));
        }
        if self.gone.is_some() {
            return Err(String::from("结束的呼叫尚未计入推迟验证的各个地址"));
        }
        if self.leavers.len() > MOST_LEAVERS {
            return Err(String::from("记录的推迟验证的地址超过了上限"));
        }
        let twice = |at: usize, leaver: &Leaver| {
            let later = self.leavers.iter().skip(at + 1);
            later.clone().any(|other| other.address == leaver.address)
        };
        if self
            .leavers
            .iter()
            .enumerate()
            .any(|(at, leaver)| twice(at, leaver))
        {
            return Err(String::from("同一个地址被记录了两次"));
        }
        let stranded =
            |link: &desk::Link| link.held.is_some() && self.deferred(link.from.ip()).is_none();
        if self.desk.links.iter().any(stranded) {
            return Err(String::from("有验证被推迟，却没有约定开始的时刻"));
        }
        let call = self.desk.call.as_ref().map(|call| call.control);
        let holding = |link: &desk::Link| Some(link.id) == call && link.held.is_some();
        if self.desk.links.iter().any(holding) {
            return Err(String::from("当前呼叫的控制连接上有被推迟的验证"));
        }
        let broken = match (&self.desk.call, &self.profile, &self.returning) {
            (_, None, _) if self.hold.taken() => "没有计划，却持有主声音",
            (None, _, _) if self.hold == Hold::Held => "没有呼叫，却记录了手机对主声音归配件的声明",
            (None, Some(_), None) => "有计划，却没有呼叫，也不在等待手机重新接入",
            (None, None, Some(_)) => "没有计划，却在等待手机重新接入",
            (Some(_), _, Some(_)) => "有呼叫，却仍在等待手机重新接入",
            (Some(call), _, _) if !self.desk.links.iter().any(|link| link.id == call.control) => {
                "当前呼叫的控制连接不在已建立的连接之中"
            }
            (Some(call), Some(_), _) if call.held.is_some() => "计划已经下达，却仍有请求在等待计划",
            (Some(call), None, _) if call.screen.is_some() => "没有计划，却打开了画面流",
            (None, _, _) | (_, None, _) if self.expecting.is_some() => {
                "呼叫与计划并未齐备，却在等待手机打开画面流"
            }
            (Some(call), _, _) if call.screen.is_some() && self.expecting.is_some() => {
                "画面流已经打开，却仍在等待手机打开画面流"
            }
            (Some(call), _, _)
                if call.events.is_some() && (call.lifted.is_some() || call.keyframe_owed) =>
            {
                "有事件连接，却仍有待发送的内容"
            }
            (Some(call), _, _) if call.events.is_some() && self.hold.taken() && !call.took => {
                "持有主声音且有事件连接，却未向当前呼叫的手机发送过接管命令"
            }
            (Some(call), _, _) if !call.sounds_agree() => "正在出声的一路声音没有对应的流",
            (Some(call), _, _) if !call.microphone_agrees() => {
                "麦克风的请求状态与上层已知的状态或已打开的流不一致"
            }
            (Some(call), _, _) if !call.coding_agrees() => {
                "声音的解码器或麦克风的编码器与手机指定的格式不一致"
            }
            (Some(call), _, _) => return call.chaser.check().map_err(String::from),
            (None, _, _) => return Ok(()),
        };
        Err(String::from(broken))
    }
}

#[cfg(test)]
mod tests;
