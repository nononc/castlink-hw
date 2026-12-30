//! CarLife 扮演车机的会话状态机：转接盒对手机扮演 CarLife 车机，手机接入之后开始投屏。
//!
//! 下方左边是字节流，右边是数据报；上方是中间模型的内容源边界（[`SourceEnd`]）：报告可输出的内容，
//! 接受计划与车机的回馈，如实报告手机送来的内容。
//!
//! 连接：构造时在数据报端口（[`beacon::PORT`]）上等待。手机发来一个数据报时，把发出它的地址当作手机，
//! 连接该地址上的六个端口（见 [`crate::sink::Medium`]）；六条连接均建立之后，在命令通道上给出协议的版本。
//! 正在连接或已经连接时到达的数据报不作处理；连接断开之后继续等待。
//!
//! 六条连接建立之后依次：
//!
//! 1. 手机答复版本是否相符。相符之后转接盒给出自身的统计信息、设备信息与连接的方式，并向上层报告一次
//!    可输出的内容（[`SourceNotice::Offer`]）。此后手机询问各项功能时予以答复；手机交来它的设备信息时记下。
//! 2. 要求内容加密时，手机索取公钥、交来以公钥加密的密钥；还原之后内容加密随即生效，
//!    收发长度不为零的正文均经过它（见 [`crate::key`]）。
//! 3. 会话下达计划（[`SourceRequest::Start`]）之后，转接盒把计划中画面的大小报告给手机，手机据此输出画面；
//!    要求内容加密时须待手机声明加密就绪。手机报告它实际输出的画面：与计划中的大小相同时要求开始发送画面，
//!    不同时以协商失败结束本次投屏——手机是否按所报告的大小输出画面尚未以真实的手机核对。
//! 4. 画面在画面通道上逐帧到达。转接盒从中取出参数集，向上层报告一次（[`Content::VideoConfig`]），
//!    此后逐帧报告不含参数集的画面（[`Content::Video`]）。保存参数集的手机只在第一个关键帧中给出参数集。
//! 5. 媒体、播报、语音三条声音通道上，手机先声明格式再逐段发送 PCM，转接盒向上层报告各路的起播、
//!    每一段与停止。该协议中车机无从指定声音的格式：手机声明的格式与计划中该路的格式不同时，
//!    报告的是手机声明的格式。手机要求使用车机的麦克风时向上层报告，录音期间把会话交来的声音
//!    在语音通道上发往手机。
//!
//! 会话交来的回馈转给手机：触控、按键与旋钮在触控通道上发送；界面隐藏与显示时要求手机暂停与开始发送画面；
//! 需要关键帧时要求画面从一个关键帧重新开始，两次要求至少相隔 [`KEYFRAME_SPACING`]，其间到来的请求合并为一次，
//! 到时补发，其间关键帧已经到达或界面隐藏时不再补发；媒体一路无法播放时要求手机暂停媒体的声音。
//!
//! 转接盒只凭画面通道判断手机是否仍在：版本相符 [`crate::head_unit::WATCH_AFTER`] 之后，每隔
//! [`crate::head_unit::WATCH_EVERY`] 查看一次，连续三次查看之间画面通道上均没有数据到达时，断开全部连接。
//! 手机每隔一秒在画面通道上发送一个心跳。
//!
//! 版本相符之前没有向上层报告过能力：其间命令通道之外的各条通道上到达的内容不予理会，
//! 会话下达的计划同样不予理会。
//!
//! 画面与声音的数据位于下层交来的缓冲区之中，向上层报告时不复制；发往手机的各条消息写在取自内存池的
//! 一段之中。投屏稳定之后，收取画面与声音、送出麦克风的声音均不分配内存。
//!
//! 任何一条连接断开，或手机发来的字节不符合协议时，本次连接到此结束；已向上层报告过能力时，
//! 向上层报告一次结束（[`SourceNotice::Ended`]）。每一次投屏各用一次连接：会话要求停止时断开各条连接，
//! 不报告结束，手机重新接入之后再次得到能力。
//!
//! 各步的先后与对各条消息的处理参照 Apollo-DuerOS 中车机一侧的实现写成，认证的一步参照 CastLink 的
//! `Sources/Simulation/VirtualCarLifeCar.swift`。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::string::String;
use core::convert::Infallible;
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use alloc::vec::Vec;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{Bounds, MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::{Input as InputEvent, InputKinds, Key, Phase, Ratio, Touch, Turn};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{
    Both, Either, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Pool, Segments, Supply,
};
use bytes::BytesMut;

use crate::beacon;
use crate::cipher::{Cipher, KEY};
use crate::head_unit::{MOST_FORMAT, MOST_PICTURE, MOST_SOUND, WATCH_AFTER, WATCH_EVERY};
use crate::key::Private;
use crate::message::{
    self, car, key, phone, Action, Contact, Contacts, Device, Encoder, Feature, Matched, Module,
    Pcm, Pressed, Sound, Spot, Version,
};
use crate::sink::Medium;
use crate::wire::{self, Channel, Decoder, Message};

/// 连续多少次查看之间画面通道上没有数据到达时断开。
const STRIKES: u8 = 3;
/// 一次连接中的通道数。
const CHANNELS: usize = Channel::ALL.len();
/// 手机在 `channel` 上发来的一条消息的正文的字节数上限：画面通道上是画面的一帧，三条声音通道上是一包声音，
/// 命令与触控通道上是包头的长度字段所能表示的最大值。包头声明的长度超出该值时连接结束，
/// 各条通道上等待到齐的字节因此各有与其内容相称的上限。
const fn most_inbound(channel: Channel) -> usize {
    match channel {
        Channel::Video => MOST_PICTURE,
        Channel::Media | Channel::Guidance | Channel::Voice => MOST_SOUND,
        Channel::Command | Channel::Touch => u16::MAX as usize,
    }
}

/// 发往手机的各条消息所在的内存池中每个块的字节数。发往手机的最长的消息是麦克风的一段声音。
const OUTGOING: usize = 64 * 1024;

/// 两次要求手机的画面自关键帧重新开始至少相隔的时长：手机每收到一次要求即重新开始编码。
/// 其间到来的请求合并为一次，满该时长时补发；其间关键帧已经到达时不再补发。
pub const KEYFRAME_SPACING: Duration = Duration::from_secs(1);

/// 向手机要求的画面各边的像素数下限。
pub const LEAST_SIDE: u16 = 16;

/// 手机可提供声音的各种采样率，按优先顺序。
const RATES: [u32; 6] = [48_000, 44_100, 32_000, 24_000, 16_000, 8_000];

/// 连接请求的编号中通道的编号所占的位数。
const CHANNEL_BITS: u32 = 3;

/// 通道在各个数组中的位置。
fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 第 `round` 轮连接中 `channel` 的连接请求的编号：低位是通道的编号，其上是轮数。
fn request_of(round: u32, channel: Channel) -> ConnectRequest {
    ConnectRequest(round << CHANNEL_BITS | u32::from(channel.number()))
}

/// 一路声音可采用的格式：各种采样率之下，先是 `first` 个声道，再是另一种声道数。
fn formats(first: u8) -> Vec<Format> {
    let other = if first == 1 { 2 } else { 1 };
    RATES
        .into_iter()
        .flat_map(|sample_rate| {
            [first, other].map(|channels| Format {
                sample_rate,
                channels,
            })
        })
        .collect()
}

/// 包头中的长度为 `length` 的一条消息是否在为它准备的缓冲之内：画面至多一帧，一包声音须小于上限，
/// 声明格式的消息至多一个上限。
fn fits(channel: Channel, id: u32, length: usize) -> bool {
    match (channel, Sound::on(channel)) {
        (Channel::Video, _) => length <= MOST_PICTURE,
        (_, Some(ids)) if id == ids.data => length < MOST_SOUND,
        (_, Some(ids)) if id == ids.start => length <= MOST_FORMAT,
        _ => true,
    }
}

/// 数据中各个 4 字节起始码的位置。
fn starts(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    data.windows(4)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 0, 1])
        .map(|(at, _)| at)
}

/// 转接盒扮演 CarLife 车机时所用的设定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 可向手机要求的画面的上限：宽与高各不超过它的宽与高。计划中画面的大小在此之内，
    /// 作为显示区域的大小报告给手机，手机据此输出画面。
    pub largest: Size,
    /// 向手机给出的协议版本。
    pub version: Version,
    /// 与手机之间的连接所经的介质。
    pub medium: Medium,
    /// 向手机声明的每秒帧数上限。
    pub max_frame_rate: u8,
    /// 以全部触点的写法报告触控：每个触点带有编号。否则以一个动作码加一至两个触点的写法报告，
    /// 其中不带触点的编号。
    pub contacts: bool,
    /// 要求内容加密：手机据此在功能表之后交换密钥，此后的正文加密。
    pub encrypts: bool,
    /// 报告给手机的设备信息。
    pub device: Device,
}

impl Settings {
    /// 通常的设定。
    pub fn new(largest: Size) -> Self {
        Settings {
            largest,
            version: Version { major: 1, minor: 0 },
            medium: Medium::default(),
            max_frame_rate: 30,
            contacts: true,
            encrypts: true,
            device: Device {
                os: String::from("Android"),
                manufacturer: String::from("CastLink"),
                model: String::from("Head Unit"),
                ..Device::default()
            },
        }
    }

    /// 可输出的内容：手机可输出 H.264 画面（各边为偶数，不小于 [`LEAST_SIDE`]、不超过设定的上限）、
    /// 媒体与播报、语音三路 PCM 声音，使用车机的麦克风，并接受触控、按键与旋钮。
    fn offer(&self) -> SourceOffer {
        SourceOffer {
            video: Some(VideoOffered {
                codecs: alloc::vec![Codec::H264],
                sizes: Sizes::Within(Bounds {
                    smallest: Size {
                        width: LEAST_SIDE,
                        height: LEAST_SIDE,
                    },
                    even: true,
                    ..Bounds::up_to(self.largest)
                }),
                max_frame_rate: self.max_frame_rate,
            }),
            audio: PerLane {
                media: formats(2),
                guidance: formats(1),
                voice: formats(1),
                call: Vec::new(),
            },
            microphone: MicrophoneAccepted::Listed(alloc::vec![crate::car::MICROPHONE]),
            inputs: InputKinds {
                touch: true,
                keys: true,
                rotary: true,
            },
        }
    }
}

/// 对当前接入的手机的了解：自手机答复版本相符起累积，下一次答复版本相符时重新开始。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Phone {
    /// 手机的设备信息。
    pub device: Option<Device>,
    /// 内容加密已经生效。
    pub sealed: bool,
    /// 画面的大小。手机尚未答复它输出的画面时没有。
    pub picture: Option<Picture>,
}

/// 画面的大小：转接盒按计划报告给手机的，与手机答复它实际输出的。二者不同时本次投屏无法进行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    pub asked: Size,
    pub answered: Size,
}

/// 一条连接的收发状态。
struct Conn {
    id: ConnId,
    decoder: Decoder,
    outbox: Segments,
}

/// 对画面的处理：从到达的帧中取出参数集，判断每一帧是否为关键帧。
#[derive(Default)]
struct Decoding {
    /// 参数集已向上层报告。
    configured: bool,
    /// 界面不在显示投屏：到达的帧不向上层报告。
    pausing: bool,
}

/// 一次连接的进度。
#[derive(Default)]
struct Link {
    conns: [Option<Conn>; CHANNELS],
    /// 已发起而尚未建立的连接数。
    dialing: usize,
    /// 版本已相符。
    matched: bool,
    /// 已向上层报告过可输出的内容。
    offered: bool,
    /// 计划中画面的大小。尚未下达计划时没有。
    planned: Option<Size>,
    /// 手机已确认输出画面的大小：触控的坐标位于其内。尚未确认时没有。
    view: Option<Size>,
    decoding: Decoding,
    /// 下一次查看画面通道的时刻。版本相符之前没有。
    watch: Option<Instant>,
    /// 上一次查看之后画面通道上有数据到达。
    seen: bool,
    /// 连续没有数据到达的查看次数。
    strikes: u8,
    /// 处于按下状态的各个触点：编号与位置，依按下的先后。
    contacts: Vec<Contact>,
    /// 手机已要求使用车机的麦克风，尚未要求停止。
    recording: bool,
    /// 内容加密的密钥。手机交来并还原之后，收发长度不为零的正文均经过它。
    cipher: Option<Cipher>,
    /// 手机已声明加密就绪：此后可以发送显示区域的大小。
    cipher_ready: bool,
    /// 已交给运行环境、结果尚未返回的密钥还原的次数。
    unsealing: u32,
    /// 显示区域的大小已发送。
    encoder_sent: bool,
    /// 计划中每秒的帧数。
    frame_rate: u8,
    /// 上一次要求手机的画面自关键帧重新开始的时刻。
    reset_at: Option<Instant>,
    /// 距上一次要求不足 [`KEYFRAME_SPACING`] 时又需要关键帧：满该时长时补发一次要求。
    reset_owed: bool,
}

/// 还原手机交来的内容加密密钥：一次 RSA 私钥运算，交给运行环境执行。
pub struct Unseal {
    private: Private,
    /// 手机交来的文本：以公钥加密的密钥。
    text: String,
    /// 交出该计算时连接的轮数。
    round: u32,
}

/// [`Unseal`] 的结果。
pub struct Unsealed {
    round: u32,
    /// 还原所得的密钥。文本无法还原为一把密钥时没有。
    key: Option<[u8; KEY]>,
}

impl Job for Unseal {
    type Done = Unsealed;

    fn run(self) -> Unsealed {
        Unsealed {
            round: self.round,
            key: self.private.unseal(&self.text),
        }
    }
}

/// 只给出连接的轮数：私钥与手机交来的文本不写出。
impl fmt::Debug for Unseal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Unseal")
            .field("round", &self.round)
            .finish_non_exhaustive()
    }
}

/// 同一轮连接上对同一段文本的还原相同。
impl PartialEq for Unseal {
    fn eq(&self, other: &Self) -> bool {
        (self.round, &self.text) == (other.round, &other.text)
    }
}

/// CarLife 扮演车机的会话状态机。
pub struct Source {
    settings: Settings,
    /// 内容加密所用的私钥。没有时无法向手机给出公钥。
    private: Option<Private>,
    outputs: VecDeque<OutputOf<Source>>,
    /// 正在数据报端口上等待。
    listening: bool,
    /// 至今发起连接的轮数。连接请求的编号中带有它（见 [`request_of`]）：此前各轮的请求迟到的结果
    /// 由此辨认，不致当作本轮的。
    round: u32,
    link: Link,
    known: Phone,
    /// 发往手机的各条消息取自其中。
    outgoing: Pool,
}

impl Source {
    /// 构造一台扮演 CarLife 车机的状态机，随即在数据报端口上等待手机。
    ///
    /// `private` 是内容加密所用的私钥（见 [`Private::generate`]）：生成一把私钥耗时较长，
    /// 由调用方在运行期间生成一次，此后构造的各台状态机共用。设定要求内容加密时须给出；
    /// 不要求时可以不给出，手机仍然索取公钥或交来密钥时本次连接结束。
    pub fn new(settings: Settings, private: Option<Private>) -> Source {
        let mut source = Source {
            settings,
            private,
            outputs: VecDeque::new(),
            listening: false,
            round: 0,
            link: Link::default(),
            known: Phone::default(),
            outgoing: Pool::new(OUTGOING),
        };
        source.listen(true);
        source
    }

    /// 扮演 CarLife 车机时所用的设定。
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// 内容加密是否已经生效。
    pub fn sealed(&self) -> bool {
        self.link.cipher.is_some()
    }

    /// 对当前接入的手机的了解。手机离开之后保留，至下一次手机答复版本相符为止。
    pub fn phone(&self) -> &Phone {
        &self.known
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    /// 开始或停止在数据报端口上等待。
    fn listen(&mut self, listening: bool) {
        if core::mem::replace(&mut self.listening, listening) == listening {
            return;
        }
        let port = beacon::PORT;
        let request = match listening {
            true => datagram::Request::Bind { port },
            false => datagram::Request::Unbind { port },
        };
        self.outputs
            .push_back(Output::Below(Either::Right(request)));
    }

    fn connected(&self) -> bool {
        self.link.conns.iter().all(Option::is_some)
    }

    fn channel_of(&self, id: ConnId) -> Option<Channel> {
        Channel::ALL.into_iter().find(|channel| {
            let conn = self
                .link
                .conns
                .get(place(*channel))
                .and_then(Option::as_ref);
            conn.is_some_and(|conn| conn.id == id)
        })
    }

    /// 在 `channel` 上发送一条消息。该通道的连接尚未建立时不发送。内容加密生效之后，长度不为零的正文加密。
    ///
    /// 包头与正文写在取自内存池的一段之中，正文在其中原地加密：稳定之后发送不分配内存。
    fn send(&mut self, channel: Channel, id: u32, body: &[u8]) {
        let Link { conns, cipher, .. } = &mut self.link;
        let Some(conn) = conns.get_mut(place(channel)).and_then(Option::as_mut) else {
            return;
        };
        let cipher = cipher.as_ref().filter(|_| !body.is_empty());
        let length = match cipher {
            Some(_) => Cipher::sealed_len(body.len()),
            None => body.len(),
        };
        let wire = self.outgoing.reserve(channel.header() + length);
        if wire::header(channel, id, 0, length, wire).is_err() {
            return;
        }
        let from = wire.len();
        wire.extend_from_slice(body);
        if let Some(cipher) = cipher {
            cipher.seal_tail(wire, from);
        }
        conn.outbox.push(wire.split().freeze());
    }

    fn command(&mut self, id: u32, body: &[u8]) {
        self.send(Channel::Command, id, body);
    }

    /// 连接位于 `phone` 的手机上的六个端口：新的一轮连接。已在连接或已连接时不重复连接。
    fn arrive_at(&mut self, phone: IpAddr) {
        if self.link.dialing > 0 || self.link.conns.iter().any(Option::is_some) {
            return;
        }
        self.link.dialing = CHANNELS;
        self.round = self.round.wrapping_add(1) & (u32::MAX >> CHANNEL_BITS);
        for channel in Channel::ALL {
            let to = SocketAddr::new(phone, self.settings.medium.port(channel));
            let request = request_of(self.round, channel);
            self.outputs
                .push_back(Output::Below(Either::Left(Request::Connect {
                    request,
                    to,
                })));
        }
    }

    /// 本轮连接中该请求所属的通道：本轮的连接尚未全部建立，且该通道的连接尚未建立时才有。
    /// 此前各轮的请求、本轮已经结束之后到达的结果均不属于本轮。
    fn dialing(&self, request: ConnectRequest) -> Option<Channel> {
        let channel = Channel::ALL
            .into_iter()
            .find(|channel| request_of(self.round, *channel) == request)?;
        let vacant = self.link.conns.get(place(channel))?.is_none();
        (self.link.dialing > 0 && vacant).then_some(channel)
    }

    /// 一条连接已建立。不属于本轮的随即关闭；本轮的六条均建立之后给出协议的版本。
    fn dialed(&mut self, request: ConnectRequest, id: ConnId) {
        let Some(channel) = self.dialing(request) else {
            return self.close(id);
        };
        self.link.dialing -= 1;
        if let Some(slot) = self.link.conns.get_mut(place(channel)) {
            *slot = Some(Conn {
                id,
                decoder: Decoder::new(channel, most_inbound(channel)),
                outbox: Segments::new(),
            });
        }
        if self.connected() {
            let version = self.settings.version.encode();
            self.command(car::VERSION, &version);
        }
    }

    fn close(&mut self, id: ConnId) {
        self.outputs
            .push_back(Output::Below(Either::Left(Request::Close { conn: id })));
    }

    /// 本次连接到此结束：关闭各条连接，回到等待手机接入的状态。已向上层报告过能力时，报告一次结束。
    fn end(&mut self, reason: EndReason) {
        let ended = core::mem::take(&mut self.link);
        for conn in ended.conns.into_iter().flatten() {
            self.close(conn.id);
        }
        if ended.offered {
            self.report(SourceNotice::Ended(reason));
        }
    }

    /// 手机答复版本相符：给出统计信息、设备信息与连接的方式，并向上层报告一次可输出的内容。
    fn matched(&mut self, now: Instant) {
        self.known = Phone::default();
        self.link.matched = true;
        self.link.watch = Some(now + WATCH_AFTER);
        self.link.seen = true;
        self.command(car::STATISTICS, &message::with_text("castlink"));
        self.command(car::DEVICE, &self.settings.device.encode());
        let connection = Module {
            module: Module::CONNECTION,
            status: self.settings.medium.kind(),
        };
        self.command(car::MODULE, &connection.encode());
        self.link.offered = true;
        let offer = self.settings.offer();
        self.report(SourceNotice::Offer(offer));
    }

    /// 手机交来它的设备信息。
    fn introduced(&mut self, body: &[u8]) {
        match Device::parse(body) {
            Ok(device) => self.known.device = Some(device),
            Err(_) => self.end(EndReason::Internal),
        }
    }

    /// 手机询问各项功能：给出麦克风可用、声音经本协议的通道，以及是否要求内容加密。
    fn features(&mut self) {
        let listed = [
            (Feature::MICROPHONE, 0),
            (Feature::SOUND_PATH, 0),
            (Feature::ENCRYPTION, i32::from(self.settings.encrypts)),
        ];
        let listed = listed.map(|(name, value)| Feature { name, value });
        self.command(car::FEATURES, &Feature::encode_list(&listed));
    }

    /// 手机索取公钥：给出内容加密所用的公钥文本。没有私钥时本次连接结束。
    fn give_public_key(&mut self) {
        let Some(private) = &self.private else {
            return self.end(EndReason::Internal);
        };
        if let Some(text) = private.public_text() {
            self.command(car::PUBLIC_KEY, &message::with_text(&text));
        }
    }

    /// 手机交来以公钥加密的内容加密密钥：还原是一次私钥运算，交给运行环境执行（[`Unseal`]）。
    /// 正文不是文本、或没有私钥时本次连接结束。
    fn keyed(&mut self, body: &[u8]) {
        let (Ok(text), Some(private)) = (message::text(body), &self.private) else {
            return self.end(EndReason::Internal);
        };
        let job = Unseal {
            private: private.clone(),
            text: String::from(text),
            round: self.round,
        };
        self.link.unsealing += 1;
        self.outputs.push_back(Output::Job(job));
    }

    /// 还原的结果返回：内容加密随即生效，确认收到。还原所得不是一把密钥时，双方所持的不是同一把，
    /// 本次连接结束。交出该计算的连接已经结束时，结果不予理会。
    fn unsealed(&mut self, unsealed: Unsealed) {
        if unsealed.round != self.round || self.link.unsealing == 0 {
            return;
        }
        self.link.unsealing -= 1;
        match unsealed.key {
            Some(key) => {
                self.link.cipher = Some(Cipher::new(&key));
                self.known.sealed = true;
                self.command(car::KEY_RECEIVED, &[]);
            }
            None => self.end(EndReason::Internal),
        }
    }

    /// 会话下达计划：记下计划中画面的大小，到可以发送时把它报告给手机。
    /// 没有向上层报告过能力时，计划无从执行，不予理会。
    fn start(&mut self, plan: Plan) {
        if !self.link.offered {
            return;
        }
        let Some(video) = plan.video else {
            // 手机须得知画面的大小才开始投屏：计划中没有画面时以协商失败结束。
            return self.end(EndReason::NegotiationFailed);
        };
        self.link.planned = Some(video.size);
        self.link.frame_rate = video.frame_rate;
        self.tell_size();
    }

    /// 要求内容加密时，须待加密就绪才可以发送。
    fn encryption_ready(&self) -> bool {
        !self.settings.encrypts || self.link.cipher_ready
    }

    /// 计划已下达且加密已就绪时，把显示区域的大小报告给手机，只报告一次。
    fn tell_size(&mut self) {
        let (Some(size), false) = (self.link.planned, self.link.encoder_sent) else {
            return;
        };
        if !self.encryption_ready() {
            return;
        }
        self.link.encoder_sent = true;
        let screen = Encoder {
            width: u32::from(size.width),
            height: u32::from(size.height),
            frame_rate: u32::from(self.link.frame_rate),
        };
        self.command(car::ENCODER, &screen.encode());
    }

    /// 手机报告它实际输出的画面的大小：与计划中的大小相同时要求开始，不同时以协商失败结束。
    fn began(&mut self, body: &[u8]) {
        let Ok(told) = Encoder::parse(body) else {
            return self.end(EndReason::Internal);
        };
        let (Ok(width), Ok(height)) = (u16::try_from(told.width), u16::try_from(told.height))
        else {
            return self.end(EndReason::Internal);
        };
        let size = Size { width, height };
        self.known.picture = self.link.planned.map(|asked| Picture {
            asked,
            answered: size,
        });
        if self.link.planned != Some(size) {
            return self.end(EndReason::NegotiationFailed);
        }
        self.link.view = Some(size);
        self.command(car::START, &[]);
    }

    /// 会话交来车机一侧的回馈：触控、按键与旋钮发往手机；界面的显示与隐藏要求手机开始或暂停发送画面；
    /// 需要关键帧时要求手机的画面从一个关键帧重新开始；车机麦克风的声音与声音的焦点转告手机。
    fn feedback(&mut self, now: Instant, feedback: Feedback) {
        match feedback {
            Feedback::Input(InputEvent::Touch(touch)) => self.tap(touch),
            Feedback::Input(InputEvent::Key { key, pressed: true }) => self.press(key),
            Feedback::Input(InputEvent::Rotary(turn)) => self.turn(turn),
            Feedback::Presence(presence) => self.show(presence),
            Feedback::KeyframeNeeded => self.request_keyframe(now),
            Feedback::Microphone(audio) => self.microphone(audio),
            Feedback::AudioOutput { lane, available } => self.focus(lane, available),
            Feedback::Input(InputEvent::Key { pressed: false, .. }) | Feedback::Appearance(_) => {}
        }
    }

    /// 车机麦克风录到的一段声音：手机已要求录音时，在语音通道上发往手机。
    fn microphone(&mut self, audio: MicrophoneAudio) {
        if self.link.recording {
            self.send(Channel::Voice, car::MICROPHONE, &audio.data);
        }
    }

    /// 车机能否播放某一路声音：媒体一路无法播放时要求手机暂停媒体的声音，恢复时要求继续。其余各路不予处理。
    fn focus(&mut self, lane: Lane, available: bool) {
        if lane != Lane::Media {
            return;
        }
        let music = Module {
            module: Module::MUSIC,
            status: if available {
                Module::RUNNING
            } else {
                Module::IDLE
            },
        };
        self.command(car::MODULE, &music.encode());
    }

    /// 手机要求或停止使用车机的麦克风：向上层报告开启或关闭。
    fn want_microphone(&mut self, wanted: bool) {
        if wanted && !self.link.recording {
            self.link.recording = true;
            self.report(SourceNotice::Content(Content::MicrophoneOpen {
                format: crate::car::MICROPHONE,
            }));
        } else if !wanted && self.link.recording {
            self.link.recording = false;
            self.report(SourceNotice::Content(Content::MicrophoneClose));
        }
    }

    /// 一次触控。坐标以画面内的比例给出，此处按已确认的画面的大小换算为像素。
    /// 画面的大小尚未确认时无从换算，不予发送。
    fn tap(&mut self, touch: Touch) {
        let Some(view) = self.link.view else {
            return;
        };
        let pixel = |ratio: Ratio, extent: u16| {
            u16::try_from(ratio.on(u32::from(extent))).unwrap_or(extent)
        };
        let (x, y) = (
            pixel(touch.point.x, view.width),
            pixel(touch.point.y, view.height),
        );
        let contacts = &mut self.link.contacts;
        let index = contacts
            .iter()
            .position(|contact| contact.id == touch.pointer);
        let contact = Contact {
            id: touch.pointer,
            x,
            y,
        };
        let (kind, index) = match (touch.phase, index) {
            (Phase::Began, None) => {
                contacts.push(contact);
                match contacts.len() {
                    1 => (Action::DOWN, 0),
                    others => (Action::ANOTHER_DOWN, others - 1),
                }
            }
            (Phase::Began | Phase::Moved, Some(index)) => {
                if let Some(slot) = contacts.get_mut(index) {
                    *slot = contact;
                }
                (Action::MOVE, 0)
            }
            (Phase::Ended, Some(index)) => {
                if let Some(slot) = contacts.get_mut(index) {
                    *slot = contact;
                }
                match contacts.len() {
                    1 => (Action::UP, 0),
                    _ => (Action::ANOTHER_UP, index),
                }
            }
            (Phase::Cancelled, Some(_)) => (Action::CANCEL, 0),
            (Phase::Moved | Phase::Ended | Phase::Cancelled, None) => return,
        };
        let code = kind | i32::try_from(index).unwrap_or_default() << 8;
        let (id, body) = if self.settings.contacts {
            (car::CONTACTS, Contacts::new(code, contacts).encode())
        } else {
            let spot = |contact: &Contact| Spot {
                x: i32::from(contact.x),
                y: i32::from(contact.y),
            };
            let action = Action {
                code,
                first: contacts.first().map(spot),
                second: contacts.get(1).map(spot),
            };
            (car::ACTION, action.encode())
        };
        match kind {
            Action::UP | Action::CANCEL => contacts.clear(),
            Action::ANOTHER_UP => {
                contacts.remove(index);
            }
            _ => {}
        }
        self.send(Channel::Touch, id, &body);
    }

    /// 一次按键。未知的键不予发送。
    fn press(&mut self, pressed: Key) {
        let code = match pressed {
            Key::Home => key::HOME,
            Key::Back => key::BACK,
            Key::Select => key::SELECT,
            Key::Left => key::LEFT,
            Key::Right => key::RIGHT,
            Key::Up => key::UP,
            Key::Down => key::DOWN,
            Key::VolumeUp => key::VOLUME_UP,
            Key::VolumeDown => key::VOLUME_DOWN,
            Key::Mute => key::MUTE,
            Key::Play => key::PLAY,
            Key::Stop => key::STOP,
            Key::Next => key::NEXT_TRACK,
            Key::Previous => key::PREVIOUS_TRACK,
            Key::Voice => key::VOICE,
            Key::Call => key::CALL,
            Key::HangUp => key::HANG_UP,
            _ => return,
        };
        self.send(Channel::Touch, car::KEY, &Pressed(code).encode());
    }

    /// 旋钮转过一格：切换焦点。
    fn turn(&mut self, turn: Turn) {
        let code = match turn {
            Turn::Clockwise => key::NEXT_ITEM,
            Turn::CounterClockwise => key::PREVIOUS_ITEM,
        };
        self.send(Channel::Touch, car::KEY, &Pressed(code).encode());
    }

    /// 界面显示或隐藏投屏：隐藏时要求手机暂停发送画面，到达的帧不再报告；显示时要求开始。
    fn show(&mut self, presence: Presence) {
        match presence {
            Presence::Hidden => {
                self.link.decoding.pausing = true;
                self.link.reset_owed = false;
                self.link.contacts.clear();
                self.command(car::PAUSE, &[]);
            }
            Presence::Shown => {
                self.link.decoding.pausing = false;
                self.command(car::START, &[]);
            }
        }
    }

    /// 需要一个关键帧：要求手机的画面从一个关键帧重新开始。界面正隐藏、或画面的大小尚未确认时不必请求。
    /// 距上一次要求不足 [`KEYFRAME_SPACING`] 时留待补发。
    fn request_keyframe(&mut self, now: Instant) {
        if self.link.decoding.pausing || self.link.view.is_none() {
            return;
        }
        if self.reset_due(now) {
            self.reset(now);
        } else {
            self.link.reset_owed = true;
        }
    }

    /// 距上一次要求手机的画面自关键帧重新开始已满 [`KEYFRAME_SPACING`]，或尚未要求过。
    fn reset_due(&self, now: Instant) -> bool {
        let last = self.link.reset_at;
        last.is_none_or(|last| now.saturating_duration_since(last) >= KEYFRAME_SPACING)
    }

    /// 要求手机的画面自关键帧重新开始。
    fn reset(&mut self, now: Instant) {
        self.link.reset_at = Some(now);
        self.link.reset_owed = false;
        self.command(car::RESET, &[]);
    }

    /// 留待补发的要求已满 [`KEYFRAME_SPACING`] 时补发。
    fn catch_up(&mut self, now: Instant) {
        if self.link.reset_owed && self.reset_due(now) {
            self.reset(now);
        }
    }

    /// 命令通道上手机发来一条消息。六条连接尚未全部建立时，转接盒尚未给出版本：此时到达的消息不予理会。
    fn commanded(&mut self, now: Instant, id: u32, body: &[u8]) {
        match id {
            _ if !self.connected() => {}
            phone::MATCH => match Matched::parse(body) {
                Ok(Matched(true)) if !self.link.matched => self.matched(now),
                _ => self.end(EndReason::Internal),
            },
            _ if !self.link.matched => {}
            phone::DEVICE => self.introduced(body),
            phone::FEATURES_WANTED => self.features(),
            phone::PUBLIC_KEY_WANTED => self.give_public_key(),
            phone::KEY => self.keyed(body),
            phone::CIPHER_READY => {
                self.link.cipher_ready = true;
                self.tell_size();
            }
            phone::ENCODER_READY => self.began(body),
            phone::MICROPHONE_START | phone::MICROPHONE_WAKE => self.want_microphone(true),
            phone::MICROPHONE_END => self.want_microphone(false),
            phone::EXIT => self.end(EndReason::PeerClosed),
            _ => {}
        }
    }

    /// 画面通道上到达一条消息。正文为空的是心跳。
    fn pictured(&mut self, now: Instant, body: BytesMut) {
        self.link.seen = true;
        if body.is_empty() || self.link.decoding.pausing || self.link.view.is_none() {
            return;
        }
        let body = body.freeze();
        let kind = |data: &[u8]| data.get(4).map(|header| header & 0x1F);
        // 第一个单元是序列参数集（类型 7）时，其后第三个起始码之前是参数集，之后是画面；
        // 其后没有第三个起始码时，整段都是参数集，没有画面。
        let picture = if kind(&body) == Some(7) {
            let end = starts(&body).nth(2);
            let sets = end.map_or_else(|| body.clone(), |end| body.slice(..end));
            if !core::mem::replace(&mut self.link.decoding.configured, true) {
                self.report(SourceNotice::Content(Content::VideoConfig(VideoConfig {
                    codec: Codec::H264,
                    parameter_sets: sets,
                })));
            }
            match end {
                Some(end) => body.slice(end..),
                None => return,
            }
        } else {
            body
        };
        if !self.link.decoding.configured {
            // 参数集尚未到达：不以参数集开头的帧无从解码，丢弃。
            return;
        }
        // 向上层报告的画面不含参数集：以不依赖此前各帧的片（类型 5）开头的是关键帧。
        let keyframe = kind(&picture) == Some(5);
        if keyframe {
            self.link.reset_owed = false;
        }
        self.report(SourceNotice::Content(Content::Video(VideoFrame {
            data: picture,
            keyframe,
            received: now,
        })));
    }

    /// 声音通道上到达一条消息。开始声明格式，其后逐段是 PCM，停止时通知上层。
    fn sounded(&mut self, now: Instant, channel: Channel, lane: Lane, id: u32, body: BytesMut) {
        let Some(ids) = Sound::on(channel) else {
            return;
        };
        if id == ids.start {
            let Ok(pcm) = Pcm::parse(&body) else {
                return self.end(EndReason::Internal);
            };
            let channels = u8::try_from(pcm.channels).unwrap_or(u8::MAX);
            self.report(SourceNotice::Content(Content::AudioStart {
                lane,
                format: Format {
                    sample_rate: pcm.sample_rate,
                    channels,
                },
            }));
        } else if id == ids.data {
            self.report(SourceNotice::Content(Content::Audio(AudioFrame {
                lane,
                data: body.freeze(),
                received: now,
            })));
        } else if !body.is_empty() {
            // 开始与数据之外的消息只读包头：带有正文时，其后的字节无从解读。
            self.end(EndReason::Internal);
        } else if id == ids.stop {
            self.report(SourceNotice::Content(Content::AudioStop { lane }));
        }
    }

    /// 手机在某条连接上发来字节。
    fn data(&mut self, now: Instant, id: ConnId, bytes: BytesMut) {
        let Some(channel) = self.channel_of(id) else {
            return;
        };
        if let Some(conn) = self
            .link
            .conns
            .get_mut(place(channel))
            .and_then(Option::as_mut)
        {
            conn.decoder.push(bytes);
        }
        while self.channel_of(id) == Some(channel) {
            let conn = self.link.conns.get_mut(place(channel));
            let polled = conn
                .and_then(Option::as_mut)
                .map(|conn| conn.decoder.poll());
            let Some(Ok(Some(Message { id, mut body, .. }))) = polled else {
                if matches!(polled, Some(Err(_))) {
                    self.end(EndReason::Internal);
                }
                break;
            };
            if let Some(cipher) = self.link.cipher.as_ref().filter(|_| !body.is_empty()) {
                if cipher.open(&mut body).is_err() {
                    self.end(EndReason::Internal);
                    break;
                }
            }
            if !fits(channel, id, body.len()) {
                self.end(EndReason::Internal);
                break;
            }
            match channel {
                Channel::Command => self.commanded(now, id, &body),
                // 版本相符之前没有向上层报告过能力：其余各条通道上到达的内容不予理会。
                _ if !self.link.matched => {}
                Channel::Video => self.pictured(now, body),
                Channel::Media => self.sounded(now, channel, Lane::Media, id, body),
                Channel::Guidance => self.sounded(now, channel, Lane::Guidance, id, body),
                Channel::Voice => self.sounded(now, channel, Lane::Voice, id, body),
                Channel::Touch => {}
            }
        }
    }

    /// 一条连接被关闭，或已失效：本次连接到此结束。该连接的编号此后不再有效，只关闭其余各条。
    fn closed(&mut self, id: ConnId) {
        let Some(channel) = self.channel_of(id) else {
            return;
        };
        if let Some(slot) = self.link.conns.get_mut(place(channel)) {
            *slot = None;
        }
        self.end(EndReason::PeerClosed);
    }

    /// 查看画面通道上是否有数据到达。
    fn watch(&mut self, now: Instant) {
        if !self.link.watch.is_some_and(|watch| now >= watch) {
            return;
        }
        self.link.watch = Some(now + WATCH_EVERY);
        if core::mem::take(&mut self.link.seen) {
            self.link.strikes = 0;
            return;
        }
        self.link.strikes += 1;
        if self.link.strikes >= STRIKES {
            self.end(EndReason::Timeout);
        }
    }

    /// 会话要求停止：断开各条连接，回到等待手机接入的状态。CarLife 每一次投屏各用一次连接：
    /// 手机据连接断开得知本次投屏结束，随后重新接入、再次得到能力。这不是对端离开，不向上层报告结束。
    fn stop(&mut self) {
        let ended = core::mem::take(&mut self.link);
        for conn in ended.conns.into_iter().flatten() {
            self.close(conn.id);
        }
    }
}

impl Machine for Source {
    type Down = Both<Streams, Datagrams>;
    type Up = SourceEnd;
    type Job = Unseal;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(Notice::Connected { request, conn })) => {
                self.dialed(request, conn);
            }
            Input::Below(Either::Left(Notice::ConnectFailed { request })) => {
                // 本轮的一条连接未能建立：本轮到此结束，已建立的各条随之关闭。
                if self.dialing(request).is_some() {
                    self.end(EndReason::PeerClosed);
                }
            }
            Input::Below(Either::Left(Notice::Data { conn, bytes })) => self.data(now, conn, bytes),
            Input::Below(Either::Left(Notice::Closed { conn })) => self.closed(conn),
            Input::Below(Either::Left(Notice::Accepted { conn, .. })) => self.close(conn),
            Input::Below(Either::Right(datagram::Notice::Received { from, .. })) => {
                if self.listening {
                    self.arrive_at(from.ip());
                }
            }
            Input::Above(SourceRequest::Start(plan)) => self.start(plan),
            Input::Above(SourceRequest::Stop(_)) => self.stop(),
            Input::Above(SourceRequest::Feedback(feedback)) => self.feedback(now, feedback),
            Input::Done(unsealed) => self.unsealed(unsealed),
            Input::Tick => {}
        }
        self.watch(now);
        self.catch_up(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        let owed = self.link.reset_at.filter(|_| self.link.reset_owed);
        let catch_up = owed.map(|last| last + KEYFRAME_SPACING);
        [self.link.watch, catch_up].into_iter().flatten().min()
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: Either<ConnId, Infallible>,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let Either::Left(conn) = lane;
        for slot in self.link.conns.iter_mut().flatten() {
            if slot.id == conn {
                slot.outbox.transfer(budget, out);
            }
        }
    }

    fn check(&self) -> Result<(), String> {
        let link = &self.link;
        if link.planned.is_some() && !link.offered {
            return Err(String::from("没有向上层报告过能力，却记录有计划"));
        }
        if link.view.is_some() && link.planned.is_none() {
            return Err(String::from("没有计划，却已确认画面的大小"));
        }
        if link.decoding.configured && link.view.is_none() {
            return Err(String::from("画面的大小尚未确认，却已向上层报告参数集"));
        }
        if link.view.is_none() && !link.contacts.is_empty() {
            return Err(String::from(
                "画面的大小尚未确认，却记录有处于按下状态的触点",
            ));
        }
        if link.reset_owed
            && (link.reset_at.is_none() || link.decoding.pausing || link.view.is_none())
        {
            return Err(String::from(
                "没有要求过关键帧、界面正隐藏或画面的大小尚未确认，却有待补发的关键帧请求",
            ));
        }
        if link.watch.is_some() != link.matched {
            return Err(String::from("查看画面通道的时刻与协议的版本是否相符不一致"));
        }
        let vacant = link.conns.iter().filter(|conn| conn.is_none()).count();
        if link.dialing != 0 && link.dialing != vacant {
            return Err(String::from("正在建立的连接数与尚未建立连接的通道数不一致"));
        }
        if link.dialing == 0 && vacant != 0 && vacant != CHANNELS {
            return Err(String::from(
                "没有正在建立的连接，却只有一部分通道建立了连接",
            ));
        }
        if link.matched && vacant != 0 {
            return Err(String::from("六条连接尚未全部建立，版本却已相符"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! 内部条件的核对：投屏经过的各个状态满足这些条件，条件被破坏时能够发现。

    use super::*;

    const VIEW: Size = Size {
        width: 1280,
        height: 720,
    };

    fn source() -> Source {
        let mut random = box_entropy::Entropy::new([0; 32]);
        let private = Private::generate(&mut random).expect("私钥可以生成");
        Source::new(Settings::new(VIEW), Some(private))
    }

    fn conn(channel: Channel) -> Option<Conn> {
        Some(Conn {
            id: ConnId(u32::from(channel.number())),
            decoder: Decoder::new(channel, most_inbound(channel)),
            outbox: Segments::new(),
        })
    }

    /// 六条连接均已建立。
    fn connected(source: &mut Source) {
        source.link.conns = Channel::ALL.map(conn);
    }

    /// 版本已相符，能力已向上层报告。
    fn offered(source: &mut Source) {
        connected(source);
        source.link.matched = true;
        source.link.watch = Some(Instant::ORIGIN + WATCH_AFTER);
        source.link.offered = true;
    }

    /// 计划已下达，手机已确认画面的大小。
    fn showing(source: &mut Source) {
        offered(source);
        source.link.planned = Some(VIEW);
        source.link.view = Some(VIEW);
    }

    fn broken(reach: fn(&mut Source), change: impl FnOnce(&mut Source)) -> Result<(), String> {
        let mut source = source();
        reach(&mut source);
        assert_eq!(source.check(), Ok(()));
        change(&mut source);
        source.check()
    }

    fn unfit(text: &str) -> Result<(), String> {
        Err(String::from(text))
    }

    #[test]
    fn the_states_a_projection_passes_through_satisfy_the_check() {
        let waiting = source();
        let mut dialing = source();
        dialing.link.dialing = CHANNELS;
        let mut halfway = source();
        halfway.link.dialing = CHANNELS - 2;
        halfway.link.conns[place(Channel::Command)] = conn(Channel::Command);
        halfway.link.conns[place(Channel::Touch)] = conn(Channel::Touch);
        let mut linked = source();
        connected(&mut linked);
        let mut known = source();
        offered(&mut known);
        let mut planned = source();
        offered(&mut planned);
        planned.link.planned = Some(VIEW);
        let mut touched = source();
        showing(&mut touched);
        touched.link.decoding.configured = true;
        touched.link.contacts.push(Contact { id: 3, x: 7, y: 9 });

        for sound in [waiting, dialing, halfway, linked, known, planned, touched] {
            assert_eq!(sound.check(), Ok(()));
        }
    }

    #[test]
    fn a_plan_or_a_confirmed_size_without_what_precedes_it_does_not_pass() {
        assert_eq!(
            broken(showing, |source| source.link.offered = false),
            unfit("没有向上层报告过能力，却记录有计划")
        );
        assert_eq!(
            broken(showing, |source| source.link.planned = None),
            unfit("没有计划，却已确认画面的大小")
        );
    }

    #[test]
    fn parameter_sets_or_contacts_without_a_confirmed_size_do_not_pass() {
        let configured = |source: &mut Source| source.link.decoding.configured = true;
        assert_eq!(
            broken(offered, configured),
            unfit("画面的大小尚未确认，却已向上层报告参数集")
        );
        let held = |source: &mut Source| source.link.contacts.push(Contact { id: 0, x: 1, y: 1 });
        assert_eq!(
            broken(offered, held),
            unfit("画面的大小尚未确认，却记录有处于按下状态的触点")
        );
    }

    #[test]
    fn a_keyframe_request_owed_when_none_could_be_sent_does_not_pass() {
        let text = "没有要求过关键帧、界面正隐藏或画面的大小尚未确认，却有待补发的关键帧请求";
        let owed = |source: &mut Source| {
            source.link.reset_at = Some(Instant::ORIGIN);
            source.link.reset_owed = true;
        };
        assert_eq!(broken(showing, owed), Ok(()));
        assert_eq!(
            broken(showing, |source| source.link.reset_owed = true),
            unfit(text)
        );
        let hidden = |source: &mut Source| {
            owed(source);
            source.link.decoding.pausing = true;
        };
        assert_eq!(broken(showing, hidden), unfit(text));
        assert_eq!(broken(offered, owed), unfit(text));
    }

    #[test]
    fn a_watch_that_does_not_fit_whether_the_version_matched_does_not_pass() {
        let text = "查看画面通道的时刻与协议的版本是否相符不一致";
        assert_eq!(
            broken(offered, |source| source.link.watch = None),
            unfit(text)
        );
        let early = |source: &mut Source| source.link.watch = Some(Instant::ORIGIN);
        assert_eq!(broken(connected, early), unfit(text));
    }

    #[test]
    fn connections_that_do_not_fit_the_round_in_progress_do_not_pass() {
        // 正在建立的连接数多于或少于尚未建立连接的通道数。
        let text = "正在建立的连接数与尚未建立连接的通道数不一致";
        let dialing = |source: &mut Source| source.link.dialing = 1;
        assert_eq!(broken(connected, dialing), unfit(text));
        let short = |source: &mut Source| {
            source.link.dialing = CHANNELS - 1;
        };
        assert_eq!(broken(|_| {}, short), unfit(text));

        // 没有正在建立的连接，却只有一部分通道建立了连接。
        let partial = |source: &mut Source| source.link.conns[place(Channel::Voice)] = None;
        assert_eq!(
            broken(connected, partial),
            unfit("没有正在建立的连接，却只有一部分通道建立了连接")
        );

        // 版本相符须在六条连接均建立之后。
        let early = |source: &mut Source| {
            source.link.conns[place(Channel::Voice)] = None;
            source.link.dialing = 1;
        };
        assert_eq!(
            broken(offered, early),
            unfit("六条连接尚未全部建立，版本却已相符")
        );
    }
}
