//! 输入：车机上的触控、按键、旋钮与语音键。

/// 画面内的位置在一条边上所占的比例：0 是起点，65535 是终点。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ratio(pub u16);

impl Ratio {
    /// 长为 `extent` 的边上第 `position` 个像素所占的比例。`position` 超出该边时按终点计。
    pub fn of(position: u32, extent: u32) -> Ratio {
        let last = u64::from(extent.saturating_sub(1)).max(1);
        let position = u64::from(position).min(last);
        let scaled = (position * u64::from(u16::MAX) + last / 2) / last;
        Ratio(u16::try_from(scaled).unwrap_or(u16::MAX))
    }

    /// 该比例在长为 `extent` 的边上对应的像素。
    pub fn on(self, extent: u32) -> u32 {
        let last = u64::from(extent.saturating_sub(1));
        let scaled = (u64::from(self.0) * last + u64::from(u16::MAX) / 2) / u64::from(u16::MAX);
        u32::try_from(scaled).unwrap_or(u32::MAX)
    }
}

/// 画面内的一点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: Ratio,
    pub y: Ratio,
}

/// 一个触点所处的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Began,
    Moved,
    Ended,
    Cancelled,
}

/// 一个触点的一次变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Touch {
    /// 同时处于按下状态的各个触点各占用一个从 0 开始的编号，抬起之后编号可以重新使用。
    pub pointer: u8,
    pub phase: Phase,
    pub point: Point,
}

/// 按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Back,
    Home,
    Menu,
    Up,
    Down,
    Left,
    Right,
    Select,
    VolumeUp,
    VolumeDown,
    Mute,
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    Rewind,
    FastForward,
    /// 唤起语音助手的键。
    Voice,
    /// 接听来电，或拨出电话。
    Call,
    /// 挂断电话。
    HangUp,
}

/// 旋钮转过一格。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Clockwise,
    CounterClockwise,
}

/// 车机上发生的一次输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Touch(Touch),
    Key { key: Key, pressed: bool },
    Rotary(Turn),
}

/// 输入的种类。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputKinds {
    pub touch: bool,
    pub keys: bool,
    pub rotary: bool,
}

impl InputKinds {
    /// 两侧均有的种类。
    pub fn common(self, other: InputKinds) -> InputKinds {
        InputKinds {
            touch: self.touch && other.touch,
            keys: self.keys && other.keys,
            rotary: self.rotary && other.rotary,
        }
    }
}
