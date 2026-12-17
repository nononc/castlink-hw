//! 虚拟亿连车机之上的一层：接受各协议的虚拟车机共用的命令，上报共用的事件（见 [`box_model::peer`]）。
//!
//! 叠在 [`Car`](super::Car) 之上使用。
//!
//! 命令的执行方式：
//!
//! - 报到与离开：接入转接盒，断开。
//! - 触控：位置是画面（车机的镜像视图）内的像素，减去视图在屏区内的留边之后在控制连接上发送。
//!   尺寸协商完成之前没有视图，不发送。
//! - 按键：按下时发送一个系统按键的包；本协议的按键不区分按下与抬起，抬起时不发送。没有键码的键不发送。
//! - 切换到其他界面：关闭视频连接与控制连接，随后报告处于后台；返回时先报告处于前台，再重新建立两条连接。
//!   只在连通期间可以切换，只在切换之后可以返回。
//! - 停止或恢复请求画面：连通期间它始终保持一帧的请求，收到一帧之后请求下一帧；停止期间不提出新的请求。
//! - 麦克风的一段声音：手机请求录制期间，在请求通道上发送一包；其余时间不发送。
//! - 媒体一路不能播放、恢复为可以播放：报告声音焦点永久失去、获得。其他各路不处理。
//! - 明暗：在请求通道上发送一条明暗通知。
//! - 旋钮：每转过一格，在请求通道上发送一次实体按键的点按，键码为向前或向后移动焦点。
//!
//! 事件的来源：
//!
//! - 尺寸协商完成时上报画面尺寸，即手机应答的码流尺寸；与上一次上报的尺寸相同时不重复上报。
//! - 每一帧画面：其中有不依赖其他帧的片时为关键帧。
//! - 音轨的开始、数据与停止：音乐音轨上报为媒体一路，播报音轨上报为播报一路，其余音轨不上报。
//! - 手机请求开始、停止录制麦克风。
//! - 连接断开：不是由离开的命令引起时，先上报转接盒结束了本次投屏，再上报断开。
//!   本协议中转接盒以断开连接表示结束，车机无从区分两者。
//!
//! 键码表另行列出，不借用扮演手机一侧读取键码的代码：两侧使用同一段代码时，两侧共有的错误无法由用例发现。

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::mem;

use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::video::Size;
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;
use video_framing::{annex_b, h264};

use super::{Command, Event, Manner};
use crate::audio::Track;
use crate::business::Packet;
use crate::button::{self, Action};
use crate::capture::view_offset;
use crate::command::c2p;
use crate::status::{focus_body, night_body, run_body, Focus, Run};
use crate::touch;

/// 各个键的线上键码。
const KEY_CODES: [(Key, u16); 13] = [
    (Key::Home, 0x412),
    (Key::Menu, 0x413),
    (Key::Back, 0x414),
    (Key::VolumeUp, 0x415),
    (Key::VolumeDown, 0x416),
    (Key::Play, 0x417),
    (Key::Pause, 0x418),
    (Key::Stop, 0x419),
    (Key::Next, 0x420),
    (Key::Previous, 0x421),
    (Key::Rewind, 0x422),
    (Key::FastForward, 0x423),
    (Key::Mute, 0x424),
];

/// 音轨在中间模型中对应哪一路声音。扮演手机的一侧不使用的音轨没有对应的一路。
fn lane(track: Track) -> Option<Lane> {
    match track {
        Track::Music => Some(Lane::Media),
        Track::Prompt => Some(Lane::Guidance),
        Track::Recognition | Track::Talkie => None,
    }
}

/// 请求通道上的一条车机状态通知。
fn status(body: Bytes) -> Command {
    Command::Ask(Packet {
        command: c2p::CAR_STATUS,
        body,
        extra: 0,
    })
}

/// 一帧画面中是否有不依赖其他帧的片。
fn is_keyframe(picture: &[u8]) -> bool {
    annex_b::units(picture)
        .filter_map(Result::ok)
        .filter_map(|unit| picture.get(unit.start))
        .any(|header| h264::unit_type(*header) == h264::IDR)
}

/// 一次接入期间的状态。
#[derive(Default)]
struct Visit {
    /// 已收到报到的命令，此后尚未离开。
    joined: bool,
    /// 四条连接均已建立。
    linked: bool,
    /// 已切换到其他界面，尚未重新连通。
    away: bool,
    /// 手机应答的码流尺寸；尺寸协商完成之前没有。
    stream: Option<Size>,
    /// 已请求一帧画面，尚未收到。
    awaited: bool,
    /// 被要求暂不请求画面。
    held: bool,
    /// 手机已请求录制麦克风。
    recording: bool,
}

impl Visit {
    /// 连通且未被要求暂停时，保持一帧的请求。
    fn want(&mut self, asked: &mut Vec<Command>) {
        if self.linked && !self.held && !self.awaited {
            self.awaited = true;
            asked.push(Command::Pull);
        }
    }

    /// 画面内的一次触控在线上的形式。`screen` 是车机请求的屏幕尺寸。
    fn touch(&self, screen: (u32, u32), touch: (u8, Phase, u16, u16)) -> Option<Command> {
        let (pointer, phase, x, y) = touch;
        let stream = self.stream?;
        let stream = (u32::from(stream.width), u32::from(stream.height));
        let (left, top) = view_offset(screen, stream);
        let along =
            |position: u16, margin: u32| i16::try_from(i64::from(position) - i64::from(margin));
        let phase = match phase {
            Phase::Began => touch::Phase::Down,
            Phase::Moved => touch::Phase::Move,
            Phase::Ended | Phase::Cancelled => touch::Phase::Up,
        };
        Some(Command::Enter(touch::Event::Touch(touch::Touch {
            phase,
            x: along(x, left).ok()?,
            y: along(y, top).ok()?,
            slot: u16::from(pointer),
        })))
    }
}

/// 把各协议的虚拟车机共用的命令转换为虚拟亿连车机的命令，把它上报的事件转换为共用的事件。
pub struct Interpreter {
    /// 车机请求的屏幕尺寸。
    screen: (u32, u32),
    visit: Visit,
    outputs: VecDeque<OutputOf<Interpreter>>,
}

impl Interpreter {
    /// `manner` 是其下的虚拟车机所用的设定。
    pub fn new(manner: &Manner) -> Self {
        Interpreter {
            screen: (manner.capture.width, manner.capture.height),
            visit: Visit::default(),
            outputs: VecDeque::new(),
        }
    }

    fn command(&mut self, command: CarCommand, asked: &mut Vec<Command>) {
        let visit = &mut self.visit;
        match command {
            CarCommand::Arrive => {
                visit.joined = true;
                asked.push(Command::Dial);
            }
            CarCommand::Leave => {
                *visit = Visit::default();
                asked.push(Command::HangUp);
            }
            CarCommand::Tap {
                pointer,
                phase,
                x,
                y,
            } => asked.extend(visit.touch(self.screen, (pointer, phase, x, y))),
            CarCommand::Press { key, pressed: true } => {
                let code = KEY_CODES.into_iter().find(|(known, _)| *known == key);
                asked.extend(code.map(|(_, code)| Command::Enter(touch::Event::Key(code))));
            }
            CarCommand::Hide(true) if visit.linked => {
                visit.linked = false;
                visit.away = true;
                visit.awaited = false;
                asked.extend([Command::Leave, status(run_body(Run::Background))]);
            }
            CarCommand::Hide(false) if visit.away => {
                asked.extend([status(run_body(Run::Foreground)), Command::Return]);
            }
            CarCommand::Hold(held) => {
                visit.held = held;
                visit.want(asked);
            }
            CarCommand::Speak(voice) if visit.recording => {
                asked.push(Command::Ask(Packet {
                    command: c2p::CAR_RECORD_DATA,
                    body: Bytes::from(voice),
                    extra: 0,
                }));
            }
            CarCommand::Busy {
                lane: Lane::Media,
                busy,
            } => {
                let focus = if busy {
                    Focus::LostPermanently
                } else {
                    Focus::Gained
                };
                asked.push(status(focus_body(focus)));
            }
            CarCommand::Dark(dark) => {
                asked.push(Command::Ask(Packet {
                    command: c2p::NIGHT_MODE,
                    body: night_body(dark),
                    extra: 0,
                }));
            }
            CarCommand::Turn(turn) => {
                let code = match turn {
                    Turn::Clockwise => button::FOCUS_FORWARD,
                    Turn::CounterClockwise => button::FOCUS_BACKWARD,
                };
                let action = Action::Click;
                asked.push(Command::Ask(Packet {
                    command: button::COMMAND,
                    body: button::Event { code, action }.encode(),
                    extra: 0,
                }));
            }
            CarCommand::Press { pressed: false, .. }
            | CarCommand::Hide(_)
            | CarCommand::Speak(_)
            | CarCommand::Busy { .. } => {}
        }
    }

    fn event(&mut self, event: Event, asked: &mut Vec<Command>, seen: &mut Vec<CarEvent>) {
        let visit = &mut self.visit;
        match event {
            Event::Ended => {
                if mem::take(visit).joined {
                    seen.push(CarEvent::Ended);
                }
                seen.push(CarEvent::Gone);
            }
            Event::Negotiated { width, height } => {
                let size = Size { width, height };
                if visit.stream.replace(size) != Some(size) {
                    seen.push(CarEvent::Began { size });
                }
            }
            Event::Linked => {
                visit.linked = true;
                visit.away = false;
                visit.want(asked);
            }
            Event::Picture(picture) => {
                visit.awaited = false;
                seen.push(CarEvent::Picture {
                    keyframe: is_keyframe(&picture),
                    data: picture.to_vec(),
                });
                visit.want(asked);
            }
            Event::SoundStarted(start) => seen.extend(lane(start.track).map(|lane| {
                let format = Format {
                    sample_rate: start.sample_rate,
                    channels: start.channels,
                };
                CarEvent::SoundStarted { lane, format }
            })),
            Event::Sound { track, data } => seen.extend(lane(track).map(|lane| {
                let data = data.to_vec();
                CarEvent::Sound { lane, data }
            })),
            Event::SoundStopped(track) => {
                seen.extend(lane(track).map(|lane| CarEvent::SoundStopped { lane }));
            }
            Event::Recording(_) => {
                visit.recording = true;
                seen.push(CarEvent::Listening(true));
            }
            Event::RecordingStopped => {
                visit.recording = false;
                seen.push(CarEvent::Listening(false));
            }
            Event::PhoneInfo(_) | Event::Invited { .. } | Event::Answered(_) => {}
        }
    }
}

impl Machine for Interpreter {
    type Down = Control<Command, Event>;
    type Up = Control<CarCommand, CarEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let (mut asked, mut seen) = (Vec::new(), Vec::new());
        match input {
            Input::Above(command) => self.command(command, &mut asked),
            Input::Below(event) => self.event(event, &mut asked, &mut seen),
            Input::Tick => {}
        }
        self.outputs.extend(asked.into_iter().map(Output::Below));
        self.outputs.extend(seen.into_iter().map(Output::Above));
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}
