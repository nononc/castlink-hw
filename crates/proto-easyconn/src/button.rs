//! 车机的实体按键：方向盘与面板上的键，以及旋钮。
//!
//! 车机在请求通道上发送 [`COMMAND`]，正文是 JSON：`code` 为键码，`type` 为动作（[`Action`]）。手机应答
//! 「命令号加一」，不应答时车机记录一次发送失败。
//!
//! 车机的一次按键可能依次报告按下、抬起、点按三个动作，因此只有点按与长按计为一次按键（[`Event::counts`]）；
//! 切换曲目与播放状态的几个键另有防抖（[`Debounce`]）。车机不声明它具有哪些键，键码在中间模型中有对应
//! 输入的（[`pressed`]）即予转达。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnButton.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::format;
use core::time::Duration;

use box_model::input::{Key, Turn};
use box_types::Instant;
use bytes::Bytes;
use serde_json::Value;

/// 请求通道上实体按键的命令号。
pub const COMMAND: u32 = 0x0001_0350;

/// 旋钮向后、向前转过一格的键码。
pub const FOCUS_BACKWARD: i64 = 0x1101;
pub const FOCUS_FORWARD: i64 = 0x1102;
/// 下一首、上一首、播放与暂停合一的键的键码。
pub const NEXT: i64 = 0x1041;
pub const PREVIOUS: i64 = 0x1042;
pub const PLAY_PAUSE: i64 = 0x1047;

/// 按键的动作。数值是其线上的编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Up = 0,
    Down = 1,
    Click = 2,
    DoubleClick = 3,
    LongPress = 4,
}

impl Action {
    pub const ALL: [Action; 5] = [
        Action::Up,
        Action::Down,
        Action::Click,
        Action::DoubleClick,
        Action::LongPress,
    ];
}

/// 车机报告的一次按键动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub code: i64,
    pub action: Action,
}

impl Event {
    /// 读取一次按键动作。正文不是 JSON 对象、缺少其中一项、某一项不是整数或动作的编号无法识别时为 `None`。
    pub fn parse(body: &[u8]) -> Option<Event> {
        let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
            return None;
        };
        let number = |key: &str| fields.get(key).and_then(Value::as_i64);
        let kind = number("type")?;
        let action = Action::ALL
            .into_iter()
            .find(|action| *action as i64 == kind)?;
        Some(Event {
            code: number("code")?,
            action,
        })
    }

    /// 正文的字节，供虚拟车机与用例使用。
    pub fn encode(&self) -> Bytes {
        Bytes::from(format!(
            r#"{{"code":{},"type":{}}}"#,
            self.code, self.action as i64
        ))
    }

    /// 该动作是否计为一次按键：只有点按与长按。按下与抬起也计入时，车机依次报告按下、抬起、点按的
    /// 一次按键会被计为两次。
    pub fn counts(&self) -> bool {
        matches!(self.action, Action::Click | Action::LongPress)
    }
}

/// 一次按键在中间模型中对应的输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Key(Key),
    Turn(Turn),
}

/// 键码对应的输入。中间模型中没有对应输入的键（导航、对讲、模式等）为 `None`。
pub fn pressed(code: i64) -> Option<Pressed> {
    let key = match code {
        FOCUS_BACKWARD => return Some(Pressed::Turn(Turn::CounterClockwise)),
        FOCUS_FORWARD => return Some(Pressed::Turn(Turn::Clockwise)),
        0x1103 => Key::Left,
        0x1104 => Key::Right,
        0x1105 => Key::Up,
        0x1106 => Key::Down,
        0x1107 => Key::Select,
        0x1030 => Key::Voice,
        0x1040 => Key::Play,
        NEXT => Key::Next,
        PREVIOUS => Key::Previous,
        0x1043 => Key::Pause,
        0x1044 => Key::Stop,
        PLAY_PAUSE => Key::PlayPause,
        0x1050 => Key::VolumeUp,
        0x1051 => Key::VolumeDown,
        0x1080 | 0x1202 => Key::Back,
        0x1200 => Key::Menu,
        0x1201 => Key::Home,
        _ => return None,
    };
    Some(Pressed::Key(key))
}

/// 同一个键在该时长之内再次到达时，不计为又一次按键。
pub const DEBOUNCE: Duration = Duration::from_millis(500);

/// 切换曲目与播放状态的三个键（下一首、上一首、播放与暂停合一的键）的防抖：这几个键重复一次，
/// 曲目多切换一首，或播放状态又切换回去。其他键不防抖。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Debounce {
    /// 三个键各自最近一次计为按键的时刻。
    last: [Option<Instant>; 3],
}

impl Debounce {
    /// 此刻到达的该键是否计为一次按键。
    pub fn admits(&mut self, code: i64, now: Instant) -> bool {
        let slot = [NEXT, PREVIOUS, PLAY_PAUSE]
            .into_iter()
            .position(|guarded| guarded == code)
            .and_then(|index| self.last.get_mut(index));
        let Some(last) = slot else {
            return true;
        };
        if last.is_some_and(|last| now < last + DEBOUNCE) {
            return false;
        }
        *last = Some(now);
        true
    }
}
