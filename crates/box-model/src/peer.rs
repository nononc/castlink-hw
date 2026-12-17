//! 虚拟对端的命令与事件。
//!
//! 各种协议的虚拟手机接受同一组命令（[`PhoneCommand`]）、上报同一组事件（[`PhoneEvent`]），虚拟车机亦然，
//! 同一个场景因此可以用于不同的协议。某个协议不具备的功能，其虚拟对端收到相应的命令时不做任何处理。

use alloc::vec::Vec;

use crate::audio::{Format, Lane};
use crate::input::{Key, Phase, Turn};
use crate::video::Size;

/// 对虚拟手机下达的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneCommand {
    /// 连接转接盒并报到。
    Join,
    /// 送出画面的配置：参数集。
    Configure(Vec<u8>),
    /// 送出一帧画面。
    Picture { keyframe: bool, data: Vec<u8> },
    /// 开始出声。
    SoundStart,
    /// 送出一段声音。
    Sound(Vec<u8>),
    /// 停止出声。
    SoundStop,
    /// 把媒体的音量压到百分之几。
    Quiet(u8),
    /// 开始或停止使用车机的麦克风。
    Listen(bool),
    /// 告别并断开。
    Leave,
}

/// 虚拟手机观察到的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneEvent {
    /// 转接盒给出了本次投屏的画面。
    Planned {
        size: Size,
        frame_rate: u8,
    },
    /// 一次触控，位置是画面内的比例。
    Touched {
        pointer: u8,
        phase: Phase,
        x: u16,
        y: u16,
    },
    Pressed {
        key: Key,
        pressed: bool,
    },
    Turned(Turn),
    /// 转接盒请求一个关键帧。
    KeyframeAsked,
    Night(bool),
    /// 车机切换到了其他界面，或返回投屏界面。
    Hidden(bool),
    /// 车机麦克风的一段声音。
    Voice(Vec<u8>),
    /// 车机当前能否播放该路声音。
    Output {
        lane: Lane,
        available: bool,
    },
    /// 转接盒要求停止。
    Stopped,
    /// 连接断开。
    Gone,
}

/// 对虚拟车机下达的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CarCommand {
    /// 出现并报到。
    Arrive,
    /// 一次触控，位置以像素计。
    Tap {
        pointer: u8,
        phase: Phase,
        x: u16,
        y: u16,
    },
    Press {
        key: Key,
        pressed: bool,
    },
    Turn(Turn),
    Dark(bool),
    /// 切换到其他界面，或返回投屏界面。
    Hide(bool),
    /// 停止或恢复请求画面。只对逐帧请求的车机有意义。
    Hold(bool),
    /// 送出一段麦克风的声音。
    Speak(Vec<u8>),
    /// 该路声音当前不能播放，或恢复为可以播放。
    Busy {
        lane: Lane,
        busy: bool,
    },
    /// 告别并断开。
    Leave,
}

/// 虚拟车机观察到的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CarEvent {
    /// 转接盒给出了本次投屏的画面尺寸。
    Began {
        size: Size,
    },
    /// 收到一帧画面。关键帧的内容以参数集开头。
    Picture {
        keyframe: bool,
        data: Vec<u8>,
    },
    SoundStarted {
        lane: Lane,
        format: Format,
    },
    Sound {
        lane: Lane,
        data: Vec<u8>,
    },
    SoundStopped {
        lane: Lane,
    },
    /// 转接盒要求把媒体的音量压到百分之几。
    Quieted(u8),
    /// 转接盒要求打开或关闭麦克风。
    Listening(bool),
    /// 转接盒结束了本次投屏。
    Ended,
    /// 连接断开。
    Gone,
}
