//! 虚拟 iPhone 之上的一层：接受各协议的虚拟手机共用的命令，上报共用的事件（见 [`box_model::peer`]）。
//!
//! 叠在 [`Phone`](super::Phone) 之上使用。连通之前，接入与离开之外的命令不执行。
//!
//! 命令的执行方式：
//!
//! - 接入与离开：接入转接盒，断开。
//! - 画面的配置：把 Annex-B 的参数集写成配置记录后发送。一帧画面：把各单元的起始码换成长度前缀后发送。
//! - 出声：在主声音流上以媒体的用途打开一路，格式取能力表中该用途的输出格式。该路打开之前交来的声音排队，
//!   打开之后依次发送；采样在线上高字节在前。
//! - 使用车机的麦克风：在主声音流上以通话的用途打开一路，并请求麦克风的声音。
//!   主声音流同一时刻只有一种用途：已用于其中一种时，开始另一种的命令不执行。
//! - 压低媒体的音量：本协议中手机不向配件提出该要求，不执行。
//!
//! 事件的来源：
//!
//! - 连通时上报计划：能力表中第一块屏幕的像素尺寸与帧率。能力表先于连通到达，但连通之前上层交来的内容
//!   无法执行，计划因此在连通时上报：上层得知计划之后即可送出内容。
//! - 配件发来的命令。触控屏的报告与上一份比较，得出各触点的按下、移动与抬起，位置换算为画面内的比例；
//!   旋钮的报告得出按键的按下、抬起与旋钮的转动；多媒体键的报告得出按键的按下与抬起；
//!   语音助手的请求视为语音键的按下与抬起；关键帧请求与昼夜模式的变化如实上报；
//!   接管与归还主声音视为媒体一路不能播放与可以播放。
//! - 麦克风的一包声音：采样改为低字节在前之后上报。
//! - 连接断开：不是由离开的命令引起时，先上报转接盒要求停止，再上报断开。
//!   本协议中转接盒以断开连接表示停止，手机无从区分两者。
//!
//! 各份报告按 [`hid`](crate::hid) 中描述符规定的格式另行解析，不借用扮演车机一侧生成报告的代码：
//! 两侧使用同一段代码时，两侧共有的错误无法由用例发现。

use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::mem;

use box_model::audio::Lane;
use box_model::input::{Key, Phase, Ratio, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::Size;
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use bytes::Bytes;
use video_framing::annex_b::annex_b_to_length_prefixed;
use video_framing::config::avc_record;

use super::{Command, Event, Sound};
use crate::audio;
use crate::hid::{Device, CONTACTS};
use crate::modes;
use crate::plist::Value;
use crate::streams::Kind;

/// 出声所用的流的编号。
const SOUNDING: u64 = 2;
/// 使用麦克风所用的流的编号。
const LISTENING: u64 = 3;

/// 旋钮报告第一个字节中各键所占的位。
const KNOB_KEYS: [(u8, Key); 3] = [(0x01, Key::Select), (0x02, Key::Home), (0x04, Key::Back)];
/// 多媒体键报告的取值从 1 起依次表示的键；取值为 0 表示没有键按下。
const MEDIA_KEYS: [Key; 5] = [
    Key::Play,
    Key::Pause,
    Key::PlayPause,
    Key::Next,
    Key::Previous,
];

/// 主声音流当前的用途。
enum Main {
    /// 出声。
    Sounding {
        channels: u8,
        /// 该路打开之前排队的声音；打开之后没有。
        waiting: Option<Vec<Command>>,
    },
    /// 使用车机的麦克风。
    Listening,
}

/// 一次接入期间的状态。
#[derive(Default)]
struct Visit {
    /// 已收到接入的命令，此后尚未离开。
    joined: bool,
    linked: bool,
    /// 配件应答的能力表；到达之前没有。
    table: Option<Value>,
    main: Option<Main>,
    /// 触控屏最近一份报告中各触点的位置；未按下的触点没有。
    contacts: [Option<(u16, u16)>; CONTACTS],
    /// 旋钮最近一份报告的第一个字节。
    knob: u8,
    /// 多媒体键最近一份报告的取值。
    media: u8,
    night: bool,
}

/// 每个采样的两个字节对调：线上高字节在前，虚拟手机共用的命令与事件中低字节在前。
fn swapped(mut samples: Vec<u8>) -> Vec<u8> {
    let (pairs, _) = samples.as_chunks_mut::<2>();
    for pair in pairs {
        pair.reverse();
    }
    samples
}

/// 能力表中第一块屏幕的像素尺寸与帧率。
fn screen(table: &Value) -> Option<(Size, u8)> {
    let display = table.get("displays")?.as_array()?.first()?;
    let number = |key| display.get(key).and_then(Value::as_i64);
    let size = Size {
        width: u16::try_from(number("widthPixels")?).ok()?,
        height: u16::try_from(number("heightPixels")?).ok()?,
    };
    Some((size, u8::try_from(number("maxFPS")?).ok()?))
}

impl Visit {
    /// 主声音流空闲时，以给定的用途打开它的请求：格式取能力表中该用途的输出格式。
    fn sound(&self, purpose: &str, connection: u64, microphone: bool) -> Option<Sound> {
        if self.main.is_some() {
            return None;
        }
        let uses = self.table.as_ref()?.get("audioFormats")?.as_array()?;
        let entry = uses.iter().find(|entry| {
            entry.get("type").and_then(Value::as_i64) == Some(Kind::Main.number())
                && entry.get("audioType").and_then(Value::as_str) == Some(purpose)
        })?;
        let format = audio::Format::of_bit(entry.get("audioOutputFormats")?.bits64()?)?;
        Some(Sound {
            kind: Kind::Main,
            purpose: purpose.to_string(),
            format,
            connection,
            microphone,
        })
    }

    /// 连通之后的一条命令需要虚拟 iPhone 立即执行的内容。
    fn carry_out(&mut self, command: PhoneCommand) -> Option<Command> {
        match command {
            PhoneCommand::Configure(sets) => avc_record(&sets).ok().map(Command::Configure),
            PhoneCommand::Picture { data, .. } => {
                let units = annex_b_to_length_prefixed(&data).ok()?;
                Some(Command::Picture(units.freeze()))
            }
            PhoneCommand::SoundStart => {
                let sound = self.sound("media", SOUNDING, false)?;
                self.main = Some(Main::Sounding {
                    channels: sound.format.channels,
                    waiting: Some(Vec::new()),
                });
                Some(Command::OpenSound(sound))
            }
            PhoneCommand::Sound(samples) => {
                let Some(Main::Sounding { channels, waiting }) = &mut self.main else {
                    return None;
                };
                let frames = samples.len().checked_div(2 * usize::from(*channels))?;
                let play = Command::Play {
                    kind: Kind::Main,
                    samples: Bytes::from(swapped(samples)),
                    frames: u32::try_from(frames).ok()?,
                };
                match waiting {
                    Some(waiting) => {
                        waiting.push(play);
                        None
                    }
                    None => Some(play),
                }
            }
            PhoneCommand::SoundStop => {
                self.main
                    .take_if(|main| matches!(main, Main::Sounding { .. }))?;
                Some(Command::CloseSound(Kind::Main))
            }
            PhoneCommand::Listen(true) => {
                let sound = self.sound("telephony", LISTENING, true)?;
                self.main = Some(Main::Listening);
                Some(Command::OpenSound(sound))
            }
            PhoneCommand::Listen(false) => {
                self.main.take_if(|main| matches!(main, Main::Listening))?;
                Some(Command::CloseSound(Kind::Main))
            }
            PhoneCommand::Join | PhoneCommand::Leave | PhoneCommand::Quiet(_) => None,
        }
    }

    /// 触控屏的一份报告：每个触点 6 字节，依次为触点序号、是否按下、横坐标、纵坐标（各 16 位，小端）。
    fn touched(&mut self, report: &[u8], seen: &mut Vec<PhoneEvent>) -> Option<()> {
        let (size, _) = screen(self.table.as_ref()?)?;
        let (contacts, _) = report.as_chunks::<6>();
        for &[slot, down, x_low, x_high, y_low, y_high] in contacts {
            let (x, y) = (
                u16::from_le_bytes([x_low, x_high]),
                u16::from_le_bytes([y_low, y_high]),
            );
            let before = self.contacts.get_mut(usize::from(slot))?;
            let now = (down & 1 == 1).then_some((x, y));
            let phase = match (*before, now) {
                (None, Some(_)) => Phase::Began,
                (Some(from), Some(to)) if from != to => Phase::Moved,
                (Some(_), None) => Phase::Ended,
                _ => continue,
            };
            *before = now;
            seen.push(PhoneEvent::Touched {
                pointer: slot,
                phase,
                x: Ratio::of(u32::from(x), u32::from(size.width)).0,
                y: Ratio::of(u32::from(y), u32::from(size.height)).0,
            });
        }
        Some(())
    }

    /// 旋钮的一份报告：第一个字节是各键的状态，第四个字节是滚轮转过的格数，顺时针为正。
    fn knob(&mut self, report: &[u8], seen: &mut Vec<PhoneEvent>) -> Option<()> {
        let &[keys, _, _, wheel] = report.first_chunk::<4>()?;
        for (bit, key) in KNOB_KEYS {
            if (keys ^ self.knob) & bit != 0 {
                let pressed = keys & bit != 0;
                seen.push(PhoneEvent::Pressed { key, pressed });
            }
        }
        self.knob = keys;
        let steps = i8::from_le_bytes([wheel]);
        let turn = if steps > 0 {
            Turn::Clockwise
        } else {
            Turn::CounterClockwise
        };
        seen.extend((0..steps.unsigned_abs()).map(|_| PhoneEvent::Turned(turn)));
        Some(())
    }

    /// 多媒体键的一份报告：一个字节，取值表示当前按下的键。
    fn media(&mut self, report: &[u8], seen: &mut Vec<PhoneEvent>) -> Option<()> {
        let &value = report.first()?;
        let key = |value: u8| MEDIA_KEYS.get(usize::from(value).checked_sub(1)?).copied();
        let (released, pressed) = (key(self.media), key(value));
        if released != pressed {
            let event = |key, pressed| PhoneEvent::Pressed { key, pressed };
            seen.extend(released.map(|key| event(key, false)));
            seen.extend(pressed.map(|key| event(key, true)));
        }
        self.media = value;
        Some(())
    }

    /// 配件在事件连接上发来的一条命令。
    fn commanded(&mut self, command: &Value, seen: &mut Vec<PhoneEvent>) -> Option<()> {
        let params = command.get("params");
        match command.get("type")?.as_str()? {
            "hidSendReport" => {
                let Some(Value::Data(report)) = command.get("hidReport") else {
                    return None;
                };
                let uuid = command.get("uuid")?.as_str()?;
                let mut devices = Device::ALL.into_iter();
                match devices.find(|device| device.uuid() == uuid)? {
                    Device::Touch => self.touched(report, seen),
                    Device::Knob => self.knob(report, seen),
                    Device::Media => self.media(report, seen),
                    Device::Telephony => None,
                }
            }
            "forceKeyFrame" => {
                seen.push(PhoneEvent::KeyframeAsked);
                Some(())
            }
            "setNightMode" => {
                let Some(Value::Bool(night)) = params?.get("nightMode") else {
                    return None;
                };
                if mem::replace(&mut self.night, *night) != *night {
                    seen.push(PhoneEvent::Night(*night));
                }
                Some(())
            }
            "requestSiri" => {
                let pressed = match params?.get("siriAction")?.as_i64()? {
                    2 => true,
                    3 => false,
                    _ => return None,
                };
                let key = Key::Voice;
                seen.push(PhoneEvent::Pressed { key, pressed });
                Some(())
            }
            "changeModes" => {
                let available = if *command == modes::take_main_audio() {
                    false
                } else if *command == modes::untake_main_audio() {
                    true
                } else {
                    return None;
                };
                let lane = Lane::Media;
                seen.push(PhoneEvent::Output { lane, available });
                Some(())
            }
            _ => None,
        }
    }

    /// 虚拟 iPhone 上报的一件事：需要它随即执行的命令加入 `asked`，需要上报的事件加入 `seen`。
    fn saw(&mut self, event: Event, asked: &mut Vec<Command>, seen: &mut Vec<PhoneEvent>) {
        match event {
            Event::Informed(table) => self.table = Some(table),
            Event::Linked => {
                self.linked = true;
                let screen = self.table.as_ref().and_then(screen);
                seen.extend(
                    screen.map(|(size, frame_rate)| PhoneEvent::Planned { size, frame_rate }),
                );
            }
            Event::Commanded(command) => {
                self.commanded(&command, seen);
            }
            Event::SoundOpened(_) => {
                if let Some(Main::Sounding { waiting, .. }) = &mut self.main {
                    asked.extend(waiting.take().into_iter().flatten());
                }
            }
            Event::SoundRefused(_) => self.main = None,
            Event::Voice(packet) => seen.push(PhoneEvent::Voice(swapped(packet.payload))),
            Event::Paired(_) | Event::Heard(_) | Event::Ended => {}
        }
    }
}

/// 把各协议的虚拟手机共用的命令转换为虚拟 iPhone 的命令，把它上报的事件转换为共用的事件。
#[derive(Default)]
pub struct Interpreter {
    visit: Visit,
    outputs: VecDeque<OutputOf<Interpreter>>,
}

impl Interpreter {
    pub fn new() -> Self {
        Interpreter::default()
    }

    fn command(&mut self, command: PhoneCommand) -> Option<Command> {
        match command {
            PhoneCommand::Join => {
                self.visit.joined = true;
                Some(Command::Dial)
            }
            PhoneCommand::Leave => {
                self.visit = Visit::default();
                Some(Command::HangUp)
            }
            _ if !self.visit.linked => None,
            command => self.visit.carry_out(command),
        }
    }

    fn event(&mut self, event: Event) {
        let (mut asked, mut seen) = (Vec::new(), Vec::new());
        if event == Event::Ended {
            if mem::take(&mut self.visit).joined {
                seen.push(PhoneEvent::Stopped);
            }
            seen.push(PhoneEvent::Gone);
        } else {
            self.visit.saw(event, &mut asked, &mut seen);
        }
        self.outputs.extend(asked.into_iter().map(Output::Below));
        self.outputs.extend(seen.into_iter().map(Output::Above));
    }
}

impl Machine for Interpreter {
    type Down = Control<Command, Event>;
    type Up = Control<PhoneCommand, PhoneEvent>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(command) => {
                let asked = self.command(command);
                self.outputs.extend(asked.map(Output::Below));
            }
            Input::Below(event) => self.event(event),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}
