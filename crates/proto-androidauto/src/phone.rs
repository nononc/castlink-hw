//! 虚拟手机：按手机一侧的行为与转接盒往来，供仿真、一致性用例与联调工具使用。
//!
//! 下方是字节流，上方是各协议的虚拟手机共用的命令与事件（见 [`box_model::peer`]）。
//!
//! 接入：连接转接盒，答复它报告的版本，应答握手并出示设定中的证书，握手完成之后询问各项服务。
//! 得到各项服务之后上报计划（画面的大小与每秒的帧数），逐一打开各条通道：画面与各路声音的通道上声明
//! 准备发送，麦克风的通道上声明准备接收，输入的通道上声明需要全部按键，传感器的通道上订阅行驶状态与昼夜。
//!
//! 命令的执行方式：
//!
//! - 画面的配置与一帧画面：转接盒答复配置之后在画面的通道上开始发送，此前交来的排队。每一段数据须得到
//!   确认：未确认的段数达到转接盒声明的上限时，其后的数据排队，确认到达之后依次发出。
//! - 出声：请求声音的焦点，在媒体的通道上开始发送；没有媒体一路时采用播报一路。转接盒尚未答复该通道的
//!   配置时，答复到达之后开始。停止出声时，此前交来的声音全部发出之后停止发送；没有出声时交来的声音不发送。
//! - 使用车机的麦克风：在麦克风的通道上要求开始或停止；转接盒答复该通道的配置之前交来的，答复之后发出。
//! - 离开：向转接盒告别，得到答复之后断开。
//! - 压低媒体的音量：本协议中手机不向车机提出该要求，不执行。
//!
//! 事件的来源：
//!
//! - 触控、按键与旋钮：输入的通道上的报告。触控的位置由像素换算为画面内的比例。
//! - 昼夜：传感器的取值，与此前不同时上报。
//! - 画面的焦点：转接盒主动告知「车机显示自身的界面」之后 [`FOCUS_HOLD`] 之内又告知「车机显示投屏」的，
//!   是一次关键帧请求；超过该时长仍未告知的，上报车机切换到了其他界面，此后告知「车机显示投屏」时
//!   上报车机返回。
//! - 声音的焦点：转接盒主动告知失去焦点时上报媒体一路不能播放，主动告知取得焦点时上报可以播放。
//! - 麦克风的一段声音：逐段确认并上报。
//! - 转接盒告别时上报它要求停止；连接断开而不是由离开的命令引起时上报断开。
//!
//! 转接盒送来的消息无法读出、握手失败、各帧不合规则或消息已无法加密（见 [`Tunnel::failed`]）时，断开连接并
//! 上报断开：用例由此得知，不致无声地略过。
//! 握手失败时可以有一条待发给转接盒的告警：它被取走之后才断开。
//!
//! 各种消息的读写与车机一侧共用（见 [`crate::message`]）：每一种消息逐字节的写法由对照消息定义写出的
//! 例子另行核对。按键的键码在此处另列一张表，不借用车机一侧的表。

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::SocketAddr;
use core::time::Duration;

use box_entropy::{Entropy, Random};
use box_model::audio::Lane;
use box_model::input::{Key, Phase, Ratio, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::Size;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};

use message_coding::Malformed;

use crate::message::{
    self, action, audio_focus, audio_wanted, bye, codec, control, input, media, sensing, sensor,
    stream, video_focus, Ack, AudioFocus, Batch, Binding, Choice, Config, Event, MicrophoneWanted,
    Offer, Open, Report, SensorWanted, Services, Start, Status, Version, VideoFocus, Wanted,
    RATE_SIXTY,
};
use crate::secure::{Identity, Outcome, Session, Suite, Work};
use crate::source::{Finished, Task};
use crate::tunnel::Tunnel;
use crate::wire::{self, Message};

/// 转接盒告知「车机显示自身的界面」之后，该时长之内又告知「车机显示投屏」的，视为一次关键帧请求。
pub const FOCUS_HOLD: Duration = Duration::from_secs(1);
/// 手机声明的麦克风声音未确认的段数上限。
const MICROPHONE_UNACKED: u32 = 8;

/// 虚拟手机的设定。
pub struct Settings {
    /// 随机数种子。
    pub seed: [u8; 32],
    /// 握手时出示的证书与私钥。
    pub identity: Identity,
    /// 握手中接受的各种加密方式。为空时全部接受。
    pub suites: Vec<Suite>,
    /// 手机的名称。
    pub name: String,
    /// 转接盒的地址与端口。
    pub to: SocketAddr,
}

/// 键码对应的按键。此处不识别的键码没有。
fn named(code: u32) -> Option<Key> {
    Some(match code {
        3 => Key::Home,
        4 => Key::Back,
        5 => Key::Call,
        6 => Key::HangUp,
        19 => Key::Up,
        20 => Key::Down,
        21 => Key::Left,
        22 => Key::Right,
        23 => Key::Select,
        24 => Key::VolumeUp,
        25 => Key::VolumeDown,
        82 => Key::Menu,
        84 => Key::Voice,
        85 => Key::PlayPause,
        86 => Key::Stop,
        87 => Key::Next,
        88 => Key::Previous,
        89 => Key::Rewind,
        90 => Key::FastForward,
        126 => Key::Play,
        127 => Key::Pause,
        164 => Key::Mute,
        _ => return None,
    })
}

/// 旋钮的键码。
const ROTARY: u32 = 65_536;

/// 一条由手机发送数据的通道。
struct Flow {
    channel: u8,
    /// 转接盒答复的未确认段数上限，零表示没有限制。转接盒尚未答复配置、或答复尚未准备好时没有。
    granted: Option<u32>,
    /// 已发出、尚未确认的段数。
    unacked: u32,
    /// 命令要求在该通道上发送：画面始终如此，声音自出声至停止出声。
    wanted: bool,
    /// 已开始发送。
    started: bool,
    /// 本次发送的编号。
    session: i32,
    /// 排队的各段：消息号与正文。
    queue: VecDeque<(u16, Vec<u8>)>,
}

impl Flow {
    fn new(channel: u8, wanted: bool) -> Flow {
        Flow {
            channel,
            granted: None,
            unacked: 0,
            wanted,
            started: false,
            session: 0,
            queue: VecDeque::new(),
        }
    }
}

/// 转接盒的各项服务中与虚拟手机有关的部分。
#[derive(Default)]
struct Running {
    video: Option<Flow>,
    media: Option<Flow>,
    guidance: Option<Flow>,
    microphone: Option<u8>,
    /// 转接盒已答复麦克风通道的配置。
    audible: bool,
    /// 转接盒答复麦克风通道的配置之前交来的要求：开始或停止使用麦克风。
    wanted: Option<bool>,
    input: Option<u8>,
    sensors: Option<u8>,
    /// 画面的大小，即触摸屏的大小。
    size: Option<Size>,
    /// 出声所用的通道：媒体，或播报。
    sounding: Option<Lane>,
    /// 转接盒告知「车机显示自身的界面」的时刻；已上报车机切换到其他界面之后仍保留。
    native: Option<Instant>,
    /// 已上报车机切换到了其他界面。
    hidden: bool,
    night: bool,
    /// 麦克风声音的发送编号。
    listening: i32,
}

/// 握手的进行情况。
struct Shake {
    /// 握手的状态。一步正在执行时由该步持有，此处没有。
    session: Option<Box<Session>>,
    /// 一步执行期间到达、留待交付的握手字节。
    queued: Vec<u8>,
}

enum Stage {
    /// 等待转接盒报告版本。
    Version,
    Handshake(Shake),
    /// 握手已由手机一侧完成，等待转接盒的通知。
    Finishing,
    /// 握手已经失败：待发出的字节（其中可以有一条告警）被取走之后断开。
    Failed,
    /// 已询问各项服务。
    Asking,
    Running(Box<Running>),
    /// 已告别，等待答复。
    Leaving,
}

struct Link {
    conn: ConnId,
    tunnel: Tunnel,
    stage: Stage,
}

impl Link {
    fn send(&mut self, channel: u8, id: u16, body: &[u8]) {
        self.tunnel.send(channel, false, id, &[body]);
    }

    fn running(&mut self) -> Option<&mut Running> {
        match &mut self.stage {
            Stage::Running(running) => Some(running),
            _ => None,
        }
    }
}

/// 虚拟手机。
pub struct Phone {
    settings: Settings,
    entropy: Entropy,
    outputs: VecDeque<OutputOf<Phone>>,
    link: Option<Link>,
    /// 正在连接转接盒。
    connecting: bool,
    requests: u32,
}

impl Phone {
    pub fn new(settings: Settings) -> Phone {
        Phone {
            entropy: Entropy::new(settings.seed),
            settings,
            outputs: VecDeque::new(),
            link: None,
            connecting: false,
            requests: 0,
        }
    }

    fn see(&mut self, event: PhoneEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    fn seed(&mut self) -> [u8; 32] {
        let mut seed = [0; 32];
        self.entropy.fill(&mut seed);
        seed
    }

    fn close(&mut self) {
        if let Some(link) = self.link.take() {
            self.outputs
                .push_back(Output::Below(Request::Close { conn: link.conn }));
        }
    }

    /// 交出握手的一步。
    fn shake(&mut self, work: Work) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let queued = match &mut link.stage {
            Stage::Handshake(shake) => core::mem::take(&mut shake.queued),
            _ => Vec::new(),
        };
        link.stage = Stage::Handshake(Shake {
            session: None,
            queued,
        });
        let task = Task::new(link.conn, work);
        self.outputs.push_back(Output::Job(task));
    }

    /// 握手的一段字节。握手已经结束时是错误。
    fn shaking(&mut self, bytes: &[u8]) -> Result<(), Malformed> {
        let Some(link) = self.link.as_mut() else {
            return Ok(());
        };
        match &mut link.stage {
            Stage::Version => {
                let work = Work::accept(
                    self.seed(),
                    self.settings.identity.clone(),
                    &self.settings.suites,
                    bytes.to_vec(),
                );
                self.shake(work);
            }
            Stage::Handshake(shake) => match shake.session.take() {
                // 一步正在执行：留待它完成之后交付。
                None => shake.queued.extend_from_slice(bytes),
                Some(session) => {
                    let work = Work::advance(self.seed(), session, bytes.to_vec());
                    self.shake(work);
                }
            },
            _ => return Err(Malformed),
        }
        Ok(())
    }

    /// 握手的一步已经完成。
    fn worked(&mut self, finished: Finished) {
        let (conn, worked) = finished.into_parts();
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
        match worked.outcome {
            Outcome::Pending(session) if shake.queued.is_empty() => shake.session = Some(session),
            Outcome::Pending(session) => {
                let queued = core::mem::take(&mut shake.queued);
                let work = Work::advance(self.seed(), session, queued);
                self.shake(work);
            }
            Outcome::Established(keys) => {
                link.tunnel.secure(*keys);
                link.stage = Stage::Finishing;
            }
            Outcome::Failed(_) => link.stage = Stage::Failed,
        }
    }

    /// 转接盒的各项服务：上报计划，逐一打开各条通道。
    fn served(&mut self, services: Services) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let mut running = Running::default();
        let mut planned = None;
        for service in services.services {
            let channel = service.channel;
            match service.offer {
                Offer::Video(configs) => {
                    let Some(config) = configs.first() else {
                        continue;
                    };
                    let Some((width, height)) = message::tier_size(config.tier) else {
                        continue;
                    };
                    let size = Size { width, height };
                    let frame_rate = if config.rate == RATE_SIXTY { 60 } else { 30 };
                    running.size = Some(size);
                    running.video = Some(Flow::new(channel, true));
                    planned = Some(PhoneEvent::Planned { size, frame_rate });
                }
                Offer::Audio { stream, .. } if stream == stream::MEDIA => {
                    running.media = Some(Flow::new(channel, false));
                }
                Offer::Audio { stream, .. } if stream == stream::GUIDANCE => {
                    running.guidance = Some(Flow::new(channel, false));
                }
                Offer::Microphone(_) => running.microphone = Some(channel),
                Offer::Input { .. } => running.input = Some(channel),
                Offer::Sensors(_) => running.sensors = Some(channel),
                _ => continue,
            }
            let open = Open {
                priority: 0,
                channel,
            };
            link.tunnel
                .send(channel, true, control::OPEN, &[&open.write()]);
        }
        link.stage = Stage::Running(Box::new(running));
        if let Some(planned) = planned {
            self.see(planned);
        }
    }

    /// 一条通道已经打开：在其上声明准备发送、声明需要的按键或订阅传感器。
    fn opened(&mut self, channel: u8) {
        let Some(link) = self.link.as_mut() else {
            return;
        };
        let Some(running) = link.running() else {
            return;
        };
        let flows = [&running.video, &running.media, &running.guidance];
        let flow = flows
            .into_iter()
            .flatten()
            .any(|flow| flow.channel == channel);
        let video = running
            .video
            .as_ref()
            .is_some_and(|flow| flow.channel == channel);
        if flow || running.microphone == Some(channel) {
            let kind = if video { codec::H264 } else { codec::PCM };
            link.send(channel, media::SETUP, &Choice(kind).write());
        } else if running.input == Some(channel) {
            let codes = [
                3, 4, 5, 6, 19, 20, 21, 22, 23, 24, 25, 82, 84, 85, 86, 87, 88, 89, 90,
            ];
            let codes = [&codes[..], &[126, 127, 164, ROTARY]].concat();
            link.send(channel, input::BINDING, &Binding { codes }.write());
        } else if running.sensors == Some(channel) {
            for kind in [sensing::DRIVING, sensing::NIGHT] {
                let wanted = SensorWanted { kind, period: 0 };
                link.send(channel, sensor::WANTED, &wanted.write());
            }
        }
    }

    /// 通道 `channel` 上由手机发送数据的一路。
    fn flow(running: &mut Running, channel: u8) -> Option<&mut Flow> {
        [
            &mut running.video,
            &mut running.media,
            &mut running.guidance,
        ]
        .into_iter()
        .flatten()
        .find(|flow| flow.channel == channel)
    }

    /// 一条通道上此刻可以进行的各步：开始发送，发出排队的各段直至未确认的段数达到上限，
    /// 排队的各段发完之后停止发送。
    fn advance(link: &mut Link, channel: u8) {
        loop {
            let Some(flow) = link
                .running()
                .and_then(|running| Phone::flow(running, channel))
            else {
                return;
            };
            let Some(limit) = flow.granted else {
                return;
            };
            if !flow.started {
                if !flow.wanted {
                    return;
                }
                flow.started = true;
                flow.session += 1;
                let start = Start {
                    session: flow.session,
                    index: 0,
                };
                link.send(channel, media::START, &start.write());
            } else if flow.queue.is_empty() {
                if flow.wanted {
                    return;
                }
                flow.started = false;
                link.send(channel, media::STOP, &[]);
            } else if limit > 0 && flow.unacked >= limit {
                return;
            } else if let Some((id, body)) = flow.queue.pop_front() {
                flow.unacked += 1;
                link.send(channel, id, &body);
            }
        }
    }

    /// 排入一段待发送的数据。命令没有要求在该通道上发送时不排入。
    fn queue(&mut self, channel: Option<u8>, id: u16, body: Vec<u8>) {
        let (Some(link), Some(channel)) = (self.link.as_mut(), channel) else {
            return;
        };
        if let Some(flow) = link
            .running()
            .and_then(|running| Phone::flow(running, channel))
            .filter(|flow| flow.wanted)
        {
            flow.queue.push_back((id, body));
        }
        Phone::advance(link, channel);
    }

    /// 开始或停止在出声所用的通道上发送。
    fn sound(&mut self, wanted: bool) {
        let channel = self.sounding();
        let (Some(link), Some(channel)) = (self.link.as_mut(), channel) else {
            return;
        };
        if let Some(flow) = link
            .running()
            .and_then(|running| Phone::flow(running, channel))
        {
            flow.wanted = wanted;
        }
        Phone::advance(link, channel);
    }

    /// 带有时间戳的一段数据。
    fn stamped(now: Instant, data: &[u8]) -> Vec<u8> {
        let elapsed = now.saturating_duration_since(Instant::ORIGIN).as_micros();
        let stamp = u64::try_from(elapsed).unwrap_or(u64::MAX);
        [&stamp.to_be_bytes()[..], data].concat()
    }

    /// 出声所用的通道。
    fn sounding(&mut self) -> Option<u8> {
        let running = self.link.as_mut()?.running()?;
        let flow = match running.sounding? {
            Lane::Media => running.media.as_ref(),
            _ => running.guidance.as_ref(),
        };
        flow.map(|flow| flow.channel)
    }

    fn command(&mut self, now: Instant, command: PhoneCommand) {
        match command {
            PhoneCommand::Join => {
                if self.link.is_none() && !self.connecting {
                    self.connecting = true;
                    self.requests = self.requests.wrapping_add(1);
                    self.outputs.push_back(Output::Below(Request::Connect {
                        request: ConnectRequest(self.requests),
                        to: self.settings.to,
                    }));
                }
            }
            PhoneCommand::Configure(sets) => {
                let channel = self.video();
                self.queue(channel, media::CODEC, sets);
            }
            PhoneCommand::Picture { data, .. } => {
                let channel = self.video();
                self.queue(channel, media::DATA, Phone::stamped(now, &data));
            }
            PhoneCommand::SoundStart => {
                let Some(link) = self.link.as_mut() else {
                    return;
                };
                let Some(running) = link.running() else {
                    return;
                };
                let lane = if running.media.is_some() {
                    Lane::Media
                } else {
                    Lane::Guidance
                };
                running.sounding = Some(lane);
                let wanted = Choice(audio_wanted::GAIN).write();
                link.send(wire::CONTROL, control::AUDIO_FOCUS_WANTED, &wanted);
                self.sound(true);
            }
            PhoneCommand::Sound(data) => {
                let channel = self.sounding();
                self.queue(channel, media::DATA, Phone::stamped(now, &data));
            }
            PhoneCommand::SoundStop => self.sound(false),
            PhoneCommand::Listen(open) => {
                let Some(link) = self.link.as_mut() else {
                    return;
                };
                let Some(running) = link.running() else {
                    return;
                };
                let Some(channel) = running.microphone else {
                    return;
                };
                if running.audible {
                    Phone::listen(link, channel, open);
                } else {
                    running.wanted = Some(open);
                }
            }
            PhoneCommand::Leave => {
                let Some(link) = self.link.as_mut() else {
                    return;
                };
                if link.tunnel.secured() {
                    link.send(wire::CONTROL, control::BYE, &Choice(bye::USER).write());
                    link.stage = Stage::Leaving;
                } else {
                    self.close();
                }
            }
            PhoneCommand::Quiet(_) => {}
        }
    }

    /// 要求开始或停止使用车机的麦克风。
    fn listen(link: &mut Link, channel: u8, open: bool) {
        let wanted = MicrophoneWanted {
            open,
            unacked: MICROPHONE_UNACKED,
        };
        link.send(channel, media::MICROPHONE_WANTED, &wanted.write());
    }

    /// 画面的通道。
    fn video(&mut self) -> Option<u8> {
        let running = self.link.as_mut()?.running()?;
        running.video.as_ref().map(|flow| flow.channel)
    }

    /// 转接盒的一条消息。无法读出时返回错误。
    fn message(&mut self, now: Instant, message: Message) -> Result<(), Malformed> {
        let Some(link) = self.link.as_mut() else {
            return Ok(());
        };
        let whole = message.channel == wire::CONTROL || message.shared;
        let body = &message.body[..];
        if whole {
            match message.id {
                control::VERSION if matches!(link.stage, Stage::Version) => {
                    let version = Version::read(body).ok_or(Malformed)?;
                    let answer = version.answer(Version::MATCH);
                    link.tunnel
                        .send_plain(wire::CONTROL, control::VERSION_ANSWER, &[&answer]);
                }
                control::HANDSHAKE => self.shaking(body)?,
                control::AUTHENTICATED if matches!(link.stage, Stage::Finishing) => {
                    let wanted = Wanted {
                        name: self.settings.name.clone(),
                        label: String::new(),
                    };
                    link.send(wire::CONTROL, control::SERVICES_WANTED, &wanted.write());
                    link.stage = Stage::Asking;
                }
                control::SERVICES if matches!(link.stage, Stage::Asking) => {
                    self.served(Services::read(body)?);
                }
                control::OPENED => {
                    if Status::read(body)? == Status::SUCCESS {
                        self.opened(message.channel);
                    }
                }
                control::PING => link
                    .tunnel
                    .send_plain(wire::CONTROL, control::PONG, &[body]),
                control::AUDIO_FOCUS => {
                    let focus = AudioFocus::read(body)?;
                    let available =
                        matches!(focus.state, audio_focus::GAIN | audio_focus::GAIN_TRANSIENT);
                    if focus.unsolicited {
                        self.see(PhoneEvent::Output {
                            lane: Lane::Media,
                            available,
                        });
                    }
                }
                control::BYE => {
                    link.send(wire::CONTROL, control::BYE_ANSWER, &[]);
                    self.see(PhoneEvent::Stopped);
                }
                control::BYE_ANSWER if matches!(link.stage, Stage::Leaving) => self.close(),
                _ => {}
            }
            return Ok(());
        }
        let channel = message.channel;
        let Some(running) = link.running() else {
            return Ok(());
        };
        let flowing = Phone::flow(running, channel).is_some();
        if flowing {
            match message.id {
                media::CONFIG => {
                    let config = Config::read(body)?;
                    if let Some(flow) = Phone::flow(running, channel) {
                        flow.granted = config.ready.then_some(config.unacked);
                    }
                    Phone::advance(link, channel);
                }
                media::ACK => {
                    let ack = Ack::read(body)?;
                    if let Some(flow) = Phone::flow(running, channel) {
                        flow.unacked = flow.unacked.saturating_sub(ack.count);
                    }
                    Phone::advance(link, channel);
                }
                media::VIDEO_FOCUS => self.focused(now, VideoFocus::read(body)?),
                _ => {}
            }
        } else if running.microphone == Some(channel) {
            match message.id {
                media::CONFIG => {
                    let config = Config::read(body)?;
                    running.audible = config.ready;
                    let wanted = running.wanted.take_if(|_| config.ready);
                    if let Some(open) = wanted {
                        Phone::listen(link, channel, open);
                    }
                }
                media::MICROPHONE => {
                    running.listening = message::Microphone::read(body)?.session;
                }
                media::DATA => {
                    let (_, data) = message::stamped(&message.body).ok_or(Malformed)?;
                    let ack = Ack {
                        session: running.listening,
                        count: 1,
                    };
                    link.send(channel, media::ACK, &ack.write());
                    self.see(PhoneEvent::Voice(data.to_vec()));
                }
                _ => {}
            }
        } else if running.input == Some(channel) && message.id == input::REPORT {
            let size = running.size;
            self.entered(size, Report::read(body)?.event);
        } else if running.sensors == Some(channel) && message.id == sensor::BATCH {
            if let Some(night) = Batch::read(body)?.night {
                if core::mem::replace(&mut running.night, night) != night {
                    self.see(PhoneEvent::Night(night));
                }
            }
        }
        Ok(())
    }

    /// 转接盒告知画面的焦点。
    fn focused(&mut self, now: Instant, focus: VideoFocus) {
        let Some(running) = self.link.as_mut().and_then(Link::running) else {
            return;
        };
        if !focus.unsolicited {
            return;
        }
        if focus.mode != video_focus::PROJECTED {
            running.native.get_or_insert(now);
            return;
        }
        if running.native.take().is_none() {
            return;
        }
        let event = if core::mem::take(&mut running.hidden) {
            PhoneEvent::Hidden(false)
        } else {
            PhoneEvent::KeyframeAsked
        };
        self.see(event);
    }

    /// 车机上的一次输入。
    fn entered(&mut self, size: Option<Size>, event: Event) {
        match event {
            Event::Touch {
                action,
                index,
                pointers,
            } => {
                let pointer = usize::try_from(index)
                    .ok()
                    .and_then(|index| pointers.get(index));
                let (Some(pointer), Some(size)) = (pointer, size) else {
                    return;
                };
                let phase = match action {
                    action::DOWN | action::POINTER_DOWN => Phase::Began,
                    action::MOVED => Phase::Moved,
                    action::UP | action::POINTER_UP => Phase::Ended,
                    _ => return,
                };
                self.see(PhoneEvent::Touched {
                    pointer: u8::try_from(pointer.id).unwrap_or(u8::MAX),
                    phase,
                    x: Ratio::of(pointer.x, u32::from(size.width)).0,
                    y: Ratio::of(pointer.y, u32::from(size.height)).0,
                });
            }
            Event::Keys(strokes) => {
                for stroke in strokes {
                    if let Some(key) = named(stroke.code) {
                        self.see(PhoneEvent::Pressed {
                            key,
                            pressed: stroke.down,
                        });
                    }
                }
            }
            Event::Relative(changes) => {
                for (code, delta) in changes {
                    let turn = if delta.is_positive() {
                        Turn::Clockwise
                    } else {
                        Turn::CounterClockwise
                    };
                    for _ in 0..delta.unsigned_abs().min(64) {
                        if code == ROTARY {
                            self.see(PhoneEvent::Turned(turn));
                        }
                    }
                }
            }
        }
    }
}

impl Machine for Phone {
    type Down = Streams;
    type Up = Control<PhoneCommand, PhoneEvent>;
    type Job = Task;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Connected { conn, .. }) => {
                self.connecting = false;
                self.link = Some(Link {
                    conn,
                    tunnel: Tunnel::new(),
                    stage: Stage::Version,
                });
            }
            Input::Below(Notice::ConnectFailed { .. }) => {
                self.connecting = false;
                self.see(PhoneEvent::Gone);
            }
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.outputs
                    .push_back(Output::Below(Request::Close { conn }));
            }
            Input::Below(Notice::Data { conn, bytes }) => {
                if let Some(link) = self.link.as_mut().filter(|link| link.conn == conn) {
                    link.tunnel.push(bytes);
                }
                while let Some(link) = self.link.as_mut().filter(|link| link.conn == conn) {
                    let handled = match link.tunnel.receive() {
                        Ok(Some(message)) => self.message(now, message).is_ok(),
                        Ok(None) => break,
                        Err(_) => false,
                    };
                    if !handled {
                        self.close();
                        self.see(PhoneEvent::Gone);
                    }
                }
            }
            Input::Below(Notice::Closed { conn }) => {
                if self.link.take_if(|link| link.conn == conn).is_some() {
                    self.see(PhoneEvent::Gone);
                }
            }
            Input::Above(command) => self.command(now, command),
            Input::Done(finished) => self.worked(finished),
            Input::Tick => {}
        }
        if self.link.as_ref().is_some_and(|link| link.tunnel.failed()) {
            self.close();
            self.see(PhoneEvent::Gone);
        }
        // 转接盒告知「车机显示自身的界面」已满时限：车机切换到了其他界面。
        let held = self
            .link
            .as_mut()
            .and_then(Link::running)
            .filter(|running| !running.hidden)
            .filter(|running| {
                let since = running.native;
                since.is_some_and(|since| now.saturating_duration_since(since) >= FOCUS_HOLD)
            });
        if let Some(running) = held {
            running.hidden = true;
            self.see(PhoneEvent::Hidden(true));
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
        _above: &mut dyn Supply<core::convert::Infallible>,
    ) {
        let Some(link) = self.link.as_mut().filter(|link| link.conn == lane) else {
            return;
        };
        link.tunnel.transmit(budget, out);
        if matches!(link.stage, Stage::Failed) && link.tunnel.unsent() == 0 {
            self.close();
            self.see(PhoneEvent::Gone);
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let Some(Link {
            stage: Stage::Running(running),
            ..
        }) = &self.link
        else {
            return None;
        };
        running
            .native
            .filter(|_| !running.hidden)
            .map(|since| since + FOCUS_HOLD)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure::forged::Forged;
    use crate::secure::record::tests::at;

    #[test]
    fn a_connection_that_can_no_longer_seal_is_dropped_and_reported() {
        let forged = Forged::new([3; 32], 1024, "Phone").expect("可以生成");
        let mut phone = Phone::new(Settings {
            seed: [1; 32],
            identity: forged.identity().expect("可以使用"),
            suites: Vec::new(),
            name: String::new(),
            to: SocketAddr::from(([192, 168, 1, 1], 5288)),
        });
        let (now, conn) = (Instant::ORIGIN, ConnId(7));
        let request = ConnectRequest(1);
        phone.handle(now, Input::Below(Notice::Connected { request, conn }));
        // 握手已经完成，而加密所用的序号已经用尽：这一状态无法经由往来的消息达到。
        let link = phone.link.as_mut().expect("连接已建立");
        link.tunnel.secure(at(u64::MAX));
        link.stage = Stage::Asking;
        while phone.poll_output(now).is_some() {}
        // 告别无法加密。
        phone.handle(now, Input::Above(PhoneCommand::Leave));
        let closed = phone.poll_output(now);
        assert!(
            matches!(closed, Some(Output::Below(Request::Close { conn: closed })) if closed == conn)
        );
        let gone = phone.poll_output(now);
        assert!(matches!(gone, Some(Output::Above(PhoneEvent::Gone))));
        assert!(phone.poll_output(now).is_none());
    }
}
