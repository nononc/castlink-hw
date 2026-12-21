//! 虚拟 CarLife 手机：按手机一侧的行为实现的对端，供仿真、一致性用例与联调工具使用，不用于设备。
//!
//! 下方左边是字节流，右边是数据报；上方是各协议的虚拟手机共用的命令与事件（见 [`box_model::peer`]）。
//!
//! 接入：它被要求接入时在六个端口上等待连接（见 [`Medium`]），并向转接盒的数据报端口（[`beacon::PORT`]）
//! 发出数据报：转接盒据此得知手机的地址，连接这六个端口。没有连接期间每隔 [`beacon::EVERY`] 发出一个；
//! 连接断开之后间隔 [`beacon::COOLDOWN`] 再发出。被要求离开之后不再等待，也不再发出。
//!
//! 六条连接均建立之后才处理转接盒发来的消息：各条连接建立的先后没有保证。转接盒在命令通道上给出协议的
//! 版本，此后依次：
//!
//! 1. 答复版本相符，询问转接盒的各项功能；转接盒给出统计信息或设备信息时交出自身的设备信息，只交一次。
//! 2. 功能表要求内容加密时索取公钥，生成密钥、以公钥加密之后交给转接盒，此后发出的长度不为零的正文加密；
//!    转接盒确认收到之后，它发来的正文同样加密，此时声明加密就绪。
//! 3. 转接盒报告显示区域的大小：上报一次计划，并答复输出的画面的大小。它与显示区域相同；
//!    设定中另有指定时取指定的大小。
//! 4. 转接盒要求开始之后发送画面：此前交来的各帧排队（至多 [`MOST_WAITING`] 帧），此时依次发出。
//!
//! 版本相符之后每隔 [`BEAT`] 在画面通道上发送一个心跳：转接盒只凭画面通道判断手机是否仍在。
//!
//! 命令的执行方式：
//!
//! - 画面的配置：记下参数集，附在其后的第一个关键帧之前发出；设定为每个关键帧均带有参数集时，
//!   此后的每个关键帧之前均附上。
//! - 一帧画面：转接盒要求暂停期间不发送。
//! - 出声：在设定的一路声音的通道上声明格式，其后逐段发送，停止时告知。没有出声时交来的声音不发送。
//! - 使用车机的麦克风：在命令通道上要求开始或停止录音。
//! - 离开：在命令通道上告知退出，该消息被取走之后断开各条连接。
//! - 压低媒体的音量：本协议中手机不向车机提出该要求，不执行。
//!
//! 版本相符之前，接入与离开之外的命令不予理会。
//!
//! 事件的来源：
//!
//! - 触控：两种写法（[`Action`]、[`Contacts`]）给出的均是当时各个触点的位置，与此前记下的对照，
//!   得出每个触点的变化；位置由像素换算为画面内的比例。前一种写法不带触点的编号，以触点的序号充当。
//! - 按键：每条消息表示一次，上报为按下后抬起；切换焦点的两个键上报为旋钮转过一格。
//! - 关键帧请求：转接盒要求画面从一个关键帧重新开始，或发送期间再次要求开始。
//! - 车机切换到其他界面与返回：转接盒要求暂停，以及暂停之后要求开始。
//! - 媒体一路能否播放：转接盒告知音乐模块空闲或运行。
//! - 车机麦克风的一段声音：使用麦克风期间语音通道上到达的。
//! - 连接并非由离开的命令断开、且此前六条连接均已建立时上报断开；转接盒已报告过显示区域的，先上报它
//!   要求停止：本协议中车机没有结束投屏的消息，手机由连接断开得知。
//!
//! 转接盒发来的消息无法读出时，断开各条连接，上报的方式同上。
//!
//! 封包、消息的正文与内容加密的编解码与扮演车机的一侧共用（各有对照参照字节的用例）；各步的先后、
//! 每一步发送的内容与对触控的处理另行实现，不借用扮演手机的状态机（[`crate::sink`]）的代码：
//! 两处使用同一段代码时，两处共有的错误无法由用例发现。手机一侧各步的先后与该状态机所依据的相同，
//! 出处见该处。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use box_entropy::Entropy;
use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Ratio, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::Size;
use box_types::datagram::{self, Datagrams};
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{
    Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply,
};
use bytes::{Bytes, BytesMut};
use message_coding::Malformed;

use crate::beacon;
use crate::cipher::Cipher;
use crate::key as exchange;
use crate::message::{
    self, car, key, phone, Action, Contacts, Device, Encoder, Feature, Matched, Module, Pcm,
    Pressed, Sound, Version,
};
use crate::sink::Medium;
use crate::wire::{self, Channel, Decoder, Message};

/// 相邻两个心跳的间隔。
pub const BEAT: Duration = Duration::from_secs(1);
/// 转接盒要求开始发送画面之前，至多排队的帧数：超出时丢弃最早的一帧。
pub const MOST_WAITING: usize = 64;

/// 转接盒发来的一条消息的正文的字节数上限。
const MOST_INBOUND: usize = 1 << 20;
/// 一次连接中的通道数。
const CHANNELS: usize = Channel::ALL.len();

/// 通道在各个数组中的位置。
fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 虚拟手机的各项做法。各部手机在这些方面各不相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manner {
    /// 与转接盒之间的连接所经的介质。
    pub medium: Medium,
    /// 手机的设备信息。
    pub device: Device,
    /// 输出的画面的大小。没有时与转接盒报告的显示区域相同。
    pub size: Option<Size>,
    /// 出声时所用的一路。通话一路在本协议中没有通道：设定为它时不出声。
    pub lane: Lane,
    /// 出声时声明的格式。
    pub sound: Format,
    /// 每个关键帧均带有参数集。否则只有配置之后的第一个关键帧带有。
    pub repeats: bool,
    /// 随机数的种子：内容加密的密钥由它生成。
    pub seed: [u8; 32],
}

impl Default for Manner {
    fn default() -> Self {
        Manner {
            medium: Medium::Network,
            device: Device {
                os: String::from("Android"),
                brand: String::from("Example"),
                manufacturer: String::from("Example"),
                model: String::from("Phone"),
                release: String::from("14"),
                sdk: String::from("34"),
                level: 34,
                app: String::from("1.0"),
            },
            size: None,
            lane: Lane::Media,
            sound: Format {
                sample_rate: 48_000,
                channels: 2,
            },
            repeats: false,
            seed: [0; 32],
        }
    }
}

/// 一条连接的收发状态。
struct Conn {
    id: ConnId,
    decoder: Decoder,
    outbox: Segments,
}

/// 内容加密的进度。
#[derive(Default)]
enum Secrecy {
    /// 没有加密。
    #[default]
    Clear,
    /// 已向转接盒索取公钥。
    Asked,
    /// 密钥已交给转接盒：发出的正文加密；转接盒尚未确认，它发来的正文尚未加密。
    Sealing(Cipher),
    /// 转接盒已确认：收发的正文均加密。
    Sealed(Cipher),
}

/// 转接盒对画面的要求。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Flow {
    /// 尚未要求开始。
    #[default]
    Waiting,
    /// 要求发送。
    Streaming,
    /// 要求暂停。
    Paused,
}

/// 处于按下状态的一个触点：编号，以及它在画面内的位置。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Finger {
    id: u8,
    x: u16,
    y: u16,
}

/// 一次连接的进度。
#[derive(Default)]
struct Link {
    conns: [Option<Conn>; CHANNELS],
    /// 转接盒给出的版本已答复。
    matched: bool,
    /// 设备信息已交给转接盒。
    introduced: bool,
    /// 转接盒的设备信息。
    car: Option<Device>,
    secrecy: Secrecy,
    /// 已答复转接盒的画面的大小：触控的坐标位于其内。转接盒尚未报告显示区域时没有。
    view: Option<Size>,
    flow: Flow,
    /// 转接盒要求开始之前交来的各帧。
    waiting: VecDeque<Bytes>,
    /// 配置中给出的参数集。
    sets: Option<Vec<u8>>,
    /// 配置之后尚未有关键帧带上参数集。
    fresh: bool,
    /// 正在出声。
    sounding: bool,
    /// 正在使用车机的麦克风。
    listening: bool,
    /// 下一个心跳发出的时刻。版本相符之前没有。
    beat: Option<Instant>,
    /// 处于按下状态的各个触点，依按下的先后。
    held: Vec<Finger>,
}

/// 虚拟 CarLife 手机。
pub struct Phone {
    boxed: IpAddr,
    manner: Manner,
    entropy: Entropy,
    outputs: VecDeque<OutputOf<Phone>>,
    /// 已被要求接入，尚未被要求离开。
    joined: bool,
    /// 下一个数据报发出的时刻。没有被要求接入、或已有连接时没有。
    next_call: Option<Instant>,
    link: Link,
    /// 已告知退出、等待该消息被取走的各条连接。
    parting: [Option<Conn>; CHANNELS],
}

impl Phone {
    /// `boxed` 是转接盒的地址。
    pub fn new(boxed: IpAddr, manner: Manner) -> Self {
        Phone {
            boxed,
            entropy: Entropy::new(manner.seed),
            manner,
            outputs: VecDeque::new(),
            joined: false,
            next_call: None,
            link: Link::default(),
            parting: Default::default(),
        }
    }

    /// 内容加密是否已经生效：转接盒已确认收到密钥。
    pub fn sealed(&self) -> bool {
        matches!(self.link.secrecy, Secrecy::Sealed(_))
    }

    /// 转接盒在设备信息中报告的内容。尚未收到时没有。
    pub fn car(&self) -> Option<&Device> {
        self.link.car.as_ref()
    }

    fn see(&mut self, event: PhoneEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    fn stream(&mut self, request: Request) {
        self.outputs.push_back(Output::Below(Either::Left(request)));
    }

    fn packet(&mut self, request: datagram::Request) {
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

    /// 在 `channel` 上发送一条消息。密钥交给转接盒之后，长度不为零的正文加密。
    fn send(&mut self, now: Instant, channel: Channel, id: u32, body: &[u8]) {
        let Link { conns, secrecy, .. } = &mut self.link;
        let Some(conn) = conns.get_mut(place(channel)).and_then(Option::as_mut) else {
            return;
        };
        let cipher = match secrecy {
            Secrecy::Sealing(cipher) | Secrecy::Sealed(cipher) => Some(&*cipher),
            Secrecy::Clear | Secrecy::Asked => None,
        };
        // 包头中的时间戳以毫秒计，超出 32 位时回绕。
        let stamp = now.since_origin().as_millis() % (1 << 32);
        let stamp = u32::try_from(stamp).unwrap_or_default();
        let mut wire = BytesMut::new();
        let written = match cipher.filter(|_| !body.is_empty()) {
            Some(cipher) => {
                let mut sealed = BytesMut::new();
                cipher.seal(body, &mut sealed);
                wire::encode(channel, id, stamp, &sealed, &mut wire)
            }
            None => wire::encode(channel, id, stamp, body, &mut wire),
        };
        if written.is_ok() {
            conn.outbox.push(wire.freeze());
        }
    }

    fn command(&mut self, now: Instant, id: u32, body: &[u8]) {
        self.send(now, Channel::Command, id, body);
    }

    /// 向转接盒的数据报端口发出一个数据报。
    fn call(&mut self, now: Instant) {
        self.next_call = Some(now + beacon::EVERY);
        self.packet(datagram::Request::Send {
            port: beacon::LOCAL,
            to: SocketAddr::new(self.boxed, beacon::PORT),
            payload: Bytes::from_static(&beacon::PAYLOAD),
        });
    }

    /// 被要求接入：在六个端口上等待连接，并开始发出数据报。
    fn join(&mut self, now: Instant) {
        if core::mem::replace(&mut self.joined, true) {
            return;
        }
        for channel in Channel::ALL {
            let port = self.manner.medium.port(channel);
            self.stream(Request::Listen { port });
        }
        self.packet(datagram::Request::Bind {
            port: beacon::LOCAL,
        });
        self.next_call = Some(now);
    }

    /// 被要求离开：不再等待连接，不再发出数据报；在命令通道上告知退出，该消息被取走之后断开各条连接。
    fn leave(&mut self, now: Instant) {
        if !core::mem::replace(&mut self.joined, false) {
            return;
        }
        for channel in Channel::ALL {
            let port = self.manner.medium.port(channel);
            self.stream(Request::Unlisten { port });
        }
        self.packet(datagram::Request::Unbind {
            port: beacon::LOCAL,
        });
        self.next_call = None;
        self.command(now, phone::EXIT, &[]);
        self.dismiss();
        self.parting = core::mem::take(&mut self.link).conns;
        self.dismiss_if_told();
    }

    /// 断开已告知退出的各条连接。
    fn dismiss(&mut self) {
        for conn in core::mem::take(&mut self.parting).into_iter().flatten() {
            self.stream(Request::Close { conn: conn.id });
        }
    }

    /// 告知退出的消息已被取走，或命令通道的连接已不在时，断开已告知退出的各条连接。
    fn dismiss_if_told(&mut self) {
        let command = self.parting.get(place(Channel::Command));
        let told = command
            .and_then(Option::as_ref)
            .is_none_or(|conn| conn.outbox.is_empty());
        if told {
            self.dismiss();
        }
    }

    /// 断开各条连接，回到没有连接的状态；仍被要求接入时，间隔一段时间之后再次发出数据报。
    ///
    /// `whole` 是此前六条连接是否均已建立：均已建立时上报连接断开；转接盒已报告过显示区域的，
    /// 先上报它要求停止。
    fn hang_up(&mut self, now: Instant, whole: bool) {
        let ended = core::mem::take(&mut self.link);
        for conn in ended.conns.into_iter().flatten() {
            self.stream(Request::Close { conn: conn.id });
        }
        if whole {
            if ended.view.is_some() {
                self.see(PhoneEvent::Stopped);
            }
            self.see(PhoneEvent::Gone);
        }
        if self.joined {
            self.next_call = Some(now + beacon::COOLDOWN);
        }
    }

    /// 转接盒发来的内容不合协议：断开各条连接。
    fn refuse(&mut self, now: Instant) {
        let whole = self.connected();
        self.hang_up(now, whole);
    }

    /// 转接盒在 `port` 上建立了一条连接。没有被要求接入、该端口不承载通道、或该通道已有连接时随即关闭。
    /// 六条连接均建立之后，处理其间已到达的消息。
    fn accepted(&mut self, now: Instant, port: u16, id: ConnId) {
        let channel = self.manner.medium.channel(port).filter(|_| self.joined);
        let slot = channel.and_then(|channel| self.link.conns.get_mut(place(channel)));
        let (Some(channel), Some(slot @ None)) = (channel, slot) else {
            return self.stream(Request::Close { conn: id });
        };
        *slot = Some(Conn {
            id,
            decoder: Decoder::new(channel, MOST_INBOUND),
            outbox: Segments::new(),
        });
        self.next_call = None;
        if self.connected() {
            for channel in Channel::ALL {
                self.read(now, channel);
            }
        }
    }

    /// 一条连接被关闭，或已失效。
    fn closed(&mut self, now: Instant, id: ConnId) {
        if let Some(channel) = self.channel_of(id) {
            let whole = self.connected();
            if let Some(slot) = self.link.conns.get_mut(place(channel)) {
                *slot = None;
            }
            return self.hang_up(now, whole);
        }
        // 已告知退出的连接由转接盒先行断开。
        for slot in &mut self.parting {
            if slot.as_ref().is_some_and(|conn| conn.id == id) {
                *slot = None;
            }
        }
        self.dismiss_if_told();
    }

    /// 转接盒在某条连接上发来字节。六条连接尚未全部建立时只保存。
    fn data(&mut self, now: Instant, id: ConnId, bytes: BytesMut) {
        let Some(channel) = self.channel_of(id) else {
            return;
        };
        let conn = self.link.conns.get_mut(place(channel));
        if let Some(conn) = conn.and_then(Option::as_mut) {
            conn.decoder.push(bytes);
        }
        if self.connected() {
            self.read(now, channel);
        }
    }

    /// 逐条处理 `channel` 上已到达的消息。
    fn read(&mut self, now: Instant, channel: Channel) {
        loop {
            let conn = self.link.conns.get_mut(place(channel));
            let Some(polled) = conn
                .and_then(Option::as_mut)
                .map(|conn| conn.decoder.poll())
            else {
                return;
            };
            let Ok(polled) = polled else {
                return self.refuse(now);
            };
            let Some(Message { id, mut body, .. }) = polled else {
                return;
            };
            if let Secrecy::Sealed(cipher) = &self.link.secrecy {
                if !body.is_empty() && cipher.open(&mut body).is_err() {
                    return self.refuse(now);
                }
            }
            let handled = match channel {
                Channel::Command => self.commanded(now, id, &body),
                Channel::Touch => self.entered(id, &body),
                Channel::Voice => {
                    if id == car::MICROPHONE && self.link.listening {
                        self.see(PhoneEvent::Voice(body.to_vec()));
                    }
                    Ok(())
                }
                Channel::Video | Channel::Media | Channel::Guidance => Ok(()),
            };
            if handled.is_err() {
                return self.refuse(now);
            }
        }
    }

    /// 命令通道上转接盒发来一条消息。版本相符之前，其他消息不予理会；未知的消息一律略过。
    fn commanded(&mut self, now: Instant, id: u32, body: &[u8]) -> Result<(), Malformed> {
        match id {
            car::VERSION => {
                Version::parse(body)?;
                if core::mem::replace(&mut self.link.matched, true) {
                    return Err(Malformed);
                }
                self.link.beat = Some(now + BEAT);
                self.command(now, phone::MATCH, &Matched(true).encode());
                let kind = i32::try_from(self.manner.medium.kind()).unwrap_or_default();
                let own = [Feature {
                    name: Feature::CONNECTION,
                    value: kind,
                }];
                self.command(now, phone::FEATURES_WANTED, &Feature::encode_list(&own));
            }
            _ if !self.link.matched => {}
            car::STATISTICS => self.introduce(now),
            car::DEVICE => {
                self.link.car = Some(Device::parse(body)?);
                self.introduce(now);
            }
            car::FEATURES => {
                let mut encrypts = false;
                Feature::parse_list(body, |feature| {
                    if feature.name == Feature::ENCRYPTION {
                        encrypts = feature.value == 1;
                    }
                })?;
                if encrypts && matches!(self.link.secrecy, Secrecy::Clear) {
                    self.link.secrecy = Secrecy::Asked;
                    self.command(now, phone::PUBLIC_KEY_WANTED, &[]);
                }
            }
            car::PUBLIC_KEY => {
                if !matches!(self.link.secrecy, Secrecy::Asked) {
                    return Err(Malformed);
                }
                let public = message::text(body)?;
                let (key, sealed) =
                    exchange::exchange(public, &mut self.entropy).map_err(|_| Malformed)?;
                self.command(now, phone::KEY, &message::with_text(&sealed));
                self.link.secrecy = Secrecy::Sealing(Cipher::new(&key));
            }
            car::KEY_RECEIVED => match core::mem::take(&mut self.link.secrecy) {
                Secrecy::Sealing(cipher) => {
                    self.link.secrecy = Secrecy::Sealed(cipher);
                    self.command(now, phone::CIPHER_READY, &[]);
                }
                _ => return Err(Malformed),
            },
            car::ENCODER => self.sized(now, body)?,
            car::START => self.start(now),
            car::PAUSE => {
                if self.link.view.is_some() && self.link.flow != Flow::Paused {
                    self.link.flow = Flow::Paused;
                    self.see(PhoneEvent::Hidden(true));
                }
            }
            car::RESET => {
                if self.link.flow == Flow::Streaming {
                    self.see(PhoneEvent::KeyframeAsked);
                }
            }
            car::MODULE => {
                let module = Module::parse(body)?;
                let available = match (module.module, module.status) {
                    (Module::MUSIC, Module::IDLE) => false,
                    (Module::MUSIC, Module::RUNNING) => true,
                    _ => return Ok(()),
                };
                self.see(PhoneEvent::Output {
                    lane: Lane::Media,
                    available,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// 把设备信息交给转接盒，一次连接之内只交一次。
    fn introduce(&mut self, now: Instant) {
        if !core::mem::replace(&mut self.link.introduced, true) {
            let own = self.manner.device.encode();
            self.command(now, phone::DEVICE, &own);
        }
    }

    /// 转接盒报告显示区域的大小：上报一次计划，并答复输出的画面的大小。
    fn sized(&mut self, now: Instant, body: &[u8]) -> Result<(), Malformed> {
        let asked = Encoder::parse(body)?;
        let (Ok(width), Ok(height)) = (u16::try_from(asked.width), u16::try_from(asked.height))
        else {
            return Err(Malformed);
        };
        let shown = Size { width, height };
        let size = self.manner.size.unwrap_or(shown);
        self.link.view = Some(size);
        self.link.held.clear();
        let told = Encoder {
            width: u32::from(size.width),
            height: u32::from(size.height),
            frame_rate: asked.frame_rate,
        };
        self.command(now, phone::ENCODER_READY, &told.encode());
        self.see(PhoneEvent::Planned {
            size: shown,
            frame_rate: u8::try_from(asked.frame_rate).unwrap_or(u8::MAX),
        });
        Ok(())
    }

    /// 转接盒要求开始发送画面。画面的大小尚未答复时不予理会。
    fn start(&mut self, now: Instant) {
        if self.link.view.is_none() {
            return;
        }
        match core::mem::replace(&mut self.link.flow, Flow::Streaming) {
            Flow::Waiting => {}
            Flow::Streaming => self.see(PhoneEvent::KeyframeAsked),
            Flow::Paused => self.see(PhoneEvent::Hidden(false)),
        }
        while let Some(frame) = self.link.waiting.pop_front() {
            self.send(now, Channel::Video, phone::PICTURE, &frame);
        }
    }

    /// 一帧画面。关键帧之前按设定附上参数集；转接盒要求暂停期间不发送，尚未要求开始时排队。
    fn picture(&mut self, now: Instant, keyframe: bool, data: &[u8]) {
        let link = &mut self.link;
        if link.flow == Flow::Paused {
            return;
        }
        let led = keyframe && (link.fresh || self.manner.repeats);
        let frame = match link.sets.as_deref().filter(|_| led) {
            Some(sets) => {
                link.fresh = false;
                Bytes::from([sets, data].concat())
            }
            None => Bytes::copy_from_slice(data),
        };
        if link.flow == Flow::Streaming {
            return self.send(now, Channel::Video, phone::PICTURE, &frame);
        }
        if link.waiting.len() >= MOST_WAITING {
            link.waiting.pop_front();
        }
        link.waiting.push_back(frame);
    }

    /// 出声所用的通道与其上的三种消息。设定的一路在本协议中没有通道时没有。
    fn sounding_on(&self) -> Option<(Channel, Sound)> {
        let channel = match self.manner.lane {
            Lane::Media => Channel::Media,
            Lane::Guidance => Channel::Guidance,
            Lane::Voice => Channel::Voice,
            Lane::Call => return None,
        };
        Some((channel, Sound::on(channel)?))
    }

    /// 上层下达一条命令。版本相符之前，接入与离开之外的命令不予理会。
    fn ordered(&mut self, now: Instant, command: PhoneCommand) {
        match command {
            PhoneCommand::Join => return self.join(now),
            PhoneCommand::Leave => return self.leave(now),
            _ if !self.link.matched => return,
            _ => {}
        }
        match command {
            PhoneCommand::Configure(sets) => {
                self.link.sets = Some(sets);
                self.link.fresh = true;
            }
            PhoneCommand::Picture { keyframe, data } => self.picture(now, keyframe, &data),
            PhoneCommand::SoundStart => {
                let Some((channel, ids)) = self.sounding_on() else {
                    return;
                };
                if !core::mem::replace(&mut self.link.sounding, true) {
                    let format = Pcm {
                        sample_rate: self.manner.sound.sample_rate,
                        channels: u32::from(self.manner.sound.channels),
                        bits: 16,
                    };
                    self.send(now, channel, ids.start, &format.encode());
                }
            }
            PhoneCommand::Sound(data) => {
                if let Some((channel, ids)) = self.sounding_on().filter(|_| self.link.sounding) {
                    self.send(now, channel, ids.data, &data);
                }
            }
            PhoneCommand::SoundStop => {
                let Some((channel, ids)) = self.sounding_on() else {
                    return;
                };
                if core::mem::take(&mut self.link.sounding) {
                    self.send(now, channel, ids.stop, &[]);
                }
            }
            PhoneCommand::Listen(open) => {
                if core::mem::replace(&mut self.link.listening, open) != open {
                    let id = if open {
                        phone::MICROPHONE_START
                    } else {
                        phone::MICROPHONE_END
                    };
                    self.command(now, id, &[]);
                }
            }
            PhoneCommand::Join | PhoneCommand::Leave | PhoneCommand::Quiet(_) => {}
        }
    }

    /// 触控通道上转接盒发来一条消息。
    fn entered(&mut self, id: u32, body: &[u8]) -> Result<(), Malformed> {
        match id {
            car::KEY => {
                let Pressed(code) = Pressed::parse(body)?;
                self.pressed(code);
            }
            car::CONTACTS => {
                let all = Contacts::parse(body)?;
                let spots: Vec<(u8, i32, i32)> = all
                    .contacts()
                    .iter()
                    .map(|contact| (contact.id, i32::from(contact.x), i32::from(contact.y)))
                    .collect();
                self.touched(all.action(), &spots);
            }
            car::ACTION => {
                let action = Action::parse(body)?;
                // 该写法不带触点的编号：以触点的序号充当。
                let spots: Vec<(u8, i32, i32)> = [(0, action.first), (1, action.second)]
                    .into_iter()
                    .filter_map(|(id, spot)| spot.map(|spot| (id, spot.x, spot.y)))
                    .collect();
                self.touched(action, &spots);
            }
            _ => {}
        }
        Ok(())
    }

    /// 带有动作码的一次触控。`spots` 是消息中给出的各个触点：编号与以像素计的位置。
    /// 画面的大小尚未答复时，位置无从换算，不予理会。
    fn touched(&mut self, action: Action, spots: &[(u8, i32, i32)]) {
        let Some(size) = self.link.view else {
            return;
        };
        let along = |position: i32, extent: u16| {
            // 负的坐标位于画面之外：取起点。
            let position = u32::try_from(position).unwrap_or(0);
            Ratio::of(position, u32::from(extent)).0
        };
        let finger = |&(id, x, y): &(u8, i32, i32)| Finger {
            id,
            x: along(x, size.width),
            y: along(y, size.height),
        };
        let told = |finger: Finger, phase: Phase| PhoneEvent::Touched {
            pointer: finger.id,
            phase,
            x: finger.x,
            y: finger.y,
        };
        let mut events = Vec::new();
        let held = &mut self.link.held;
        match action.kind() {
            Action::DOWN | Action::ANOTHER_DOWN | Action::MOVE => {
                for current in spots.iter().map(finger) {
                    match held.iter_mut().find(|before| before.id == current.id) {
                        None => {
                            held.push(current);
                            events.push(told(current, Phase::Began));
                        }
                        Some(before) if *before != current => {
                            *before = current;
                            events.push(told(current, Phase::Moved));
                        }
                        Some(_) => {}
                    }
                }
            }
            Action::UP | Action::CANCEL => {
                let phase = if action.kind() == Action::UP {
                    Phase::Ended
                } else {
                    Phase::Cancelled
                };
                // 消息中给出了该触点最后的位置时取其中的位置，否则取此前记下的位置。
                for before in core::mem::take(held) {
                    let last = spots.iter().map(finger).find(|last| last.id == before.id);
                    events.push(told(last.unwrap_or(before), phase));
                }
            }
            Action::ANOTHER_UP => {
                // 抬起的是消息中序号为 `index` 的触点。
                let lifted = spots.get(action.index()).map(finger);
                let position =
                    lifted.and_then(|lifted| held.iter().position(|before| before.id == lifted.id));
                if let (Some(lifted), Some(position)) = (lifted, position) {
                    held.remove(position);
                    events.push(told(lifted, Phase::Ended));
                }
            }
            _ => {}
        }
        for event in events {
            self.see(event);
        }
    }

    /// 车机上的一次按键。未知的键码被略过。
    fn pressed(&mut self, code: u32) {
        let key = match code {
            key::NEXT_ITEM => return self.see(PhoneEvent::Turned(Turn::Clockwise)),
            key::PREVIOUS_ITEM => return self.see(PhoneEvent::Turned(Turn::CounterClockwise)),
            0x01 => Key::Home,
            0x02 => Key::Call,
            0x03 => Key::HangUp,
            0x0E => Key::Back,
            0x0F => Key::Previous,
            0x10 => Key::Next,
            0x11 => Key::VolumeDown,
            0x12 => Key::VolumeUp,
            0x13 => Key::Mute,
            0x14 => Key::Select,
            0x15 => Key::Left,
            0x16 => Key::Right,
            0x17 => Key::Up,
            0x18 => Key::Down,
            0x1F => Key::Play,
            0x20 => Key::Stop,
            0x21 => Key::Voice,
            _ => return,
        };
        for pressed in [true, false] {
            self.see(PhoneEvent::Pressed { key, pressed });
        }
    }
}

impl Machine for Phone {
    type Down = Both<Streams, Datagrams>;
    type Up = Control<PhoneCommand, PhoneEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => self.ordered(now, command),
            Input::Below(Either::Left(Notice::Accepted { port, conn, .. })) => {
                self.accepted(now, port, conn);
            }
            Input::Below(Either::Left(Notice::Data { conn, bytes })) => self.data(now, conn, bytes),
            Input::Below(Either::Left(Notice::Closed { conn })) => self.closed(now, conn),
            // 手机不主动连接。
            Input::Below(Either::Left(Notice::Connected { conn, .. })) => {
                self.stream(Request::Close { conn });
            }
            Input::Below(Either::Left(Notice::ConnectFailed { .. })) => {}
            // 转接盒不经数据报答复。
            Input::Below(Either::Right(datagram::Notice::Received { .. })) | Input::Tick => {}
        }
        if self.next_call.is_some_and(|at| at <= now) {
            self.call(now);
        }
        if self.link.beat.is_some_and(|at| at <= now) {
            self.link.beat = Some(now + BEAT);
            self.send(now, Channel::Video, phone::HEARTBEAT, &[]);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        [self.next_call, self.link.beat].into_iter().flatten().min()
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
        let (current, parting) = (self.link.conns.iter_mut(), self.parting.iter_mut());
        for slot in current.chain(parting).flatten() {
            if slot.id == conn {
                slot.outbox.transfer(budget, out);
            }
        }
        self.dismiss_if_told();
    }
}
