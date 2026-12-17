//! 车机在控制端口上回传的触控与按键（控制包命令 `0x20`）。
//!
//! 包体至少十字节，为五个十六位字段，小端：事件种类、横坐标、纵坐标、手指编号、键码；其后可以附有八字节的
//! 时间戳，此处不使用。事件种类 1 表示抬起、2 表示按下、3 表示移动、4 表示系统按键。触控包的键码字段没有
//! 定义，须忽略；按键包的坐标与手指编号没有意义。
//!
//! 坐标是**有符号**的：它不是视图内的位置本身，而是「视图内的位置减去视图在屏区内的留边」（见
//! [`crate::capture::view_offset`]），在视图最左、最上的边缘可能为负数。此处按线上的原值读出；加上留边、
//! 把仍在画面之外的位置限定到边缘，由使用它的一方负责。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnTouch.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use box_model::input::Key;
use bytes::{BufMut, Bytes, BytesMut};

/// 控制端口上触控与按键的命令号。车机发送该种包之后不等待应答，手机不回复任何字节。
pub const COMMAND: u32 = 0x0020;
/// 包体的最少字节数。
pub const MIN_BODY: usize = 10;
/// 接受的手指编号的上限，编号从 0 起。更大的编号不是正常的触控。
pub const MAX_SLOT: u16 = 9;

const UP: u16 = 1;
const DOWN: u16 = 2;
const MOVE: u16 = 3;
const KEY: u16 = 4;

/// 一根手指所处的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// 一根手指的一次变化，坐标是线上的原值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Touch {
    pub phase: Phase,
    pub x: i16,
    pub y: i16,
    /// 手指编号。多指时每根手指各发一包。
    pub slot: u16,
}

/// 控制端口上 `0x20` 的一个包解析之后的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Touch(Touch),
    /// 系统按键的线上键码，见 [`key`]。
    Key(u16),
}

impl Event {
    /// 读取一个包体。不足十字节或事件种类无法识别时为 `None`。
    pub fn parse(body: &[u8]) -> Option<Event> {
        let [k0, k1, x0, x1, y0, y1, s0, s1, c0, c1] = *body.first_chunk::<MIN_BODY>()?;
        let phase = match u16::from_le_bytes([k0, k1]) {
            KEY => return Some(Event::Key(u16::from_le_bytes([c0, c1]))),
            UP => Phase::Up,
            DOWN => Phase::Down,
            MOVE => Phase::Move,
            _ => return None,
        };
        Some(Event::Touch(Touch {
            phase,
            x: i16::from_le_bytes([x0, x1]),
            y: i16::from_le_bytes([y0, y1]),
            slot: u16::from_le_bytes([s0, s1]),
        }))
    }

    /// 写出带时间戳（全零）的十八字节包体，供虚拟车机与用例使用。
    pub fn encode(&self) -> Bytes {
        let mut body = BytesMut::with_capacity(MIN_BODY + 8);
        match *self {
            Event::Touch(touch) => {
                body.put_u16_le(match touch.phase {
                    Phase::Up => UP,
                    Phase::Down => DOWN,
                    Phase::Move => MOVE,
                });
                body.put_i16_le(touch.x);
                body.put_i16_le(touch.y);
                body.put_u16_le(touch.slot);
                body.put_u16_le(0);
            }
            Event::Key(code) => {
                body.put_u16_le(KEY);
                body.put_bytes(0, 6);
                body.put_u16_le(code);
            }
        }
        body.put_bytes(0, 8);
        body.freeze()
    }
}

/// 系统按键的线上键码对应的按键。无法识别的键码、模型中没有的键（电源键 `0x425`）为 `None`。
pub fn key(code: u16) -> Option<Key> {
    Some(match code {
        0x412 => Key::Home,
        0x413 => Key::Menu,
        0x414 => Key::Back,
        0x415 => Key::VolumeUp,
        0x416 => Key::VolumeDown,
        0x417 => Key::Play,
        0x418 => Key::Pause,
        0x419 => Key::Stop,
        0x420 => Key::Next,
        0x421 => Key::Previous,
        0x422 => Key::Rewind,
        0x423 => Key::FastForward,
        0x424 => Key::Mute,
        0x426 => Key::Up,
        0x427 => Key::Down,
        0x428 => Key::Left,
        0x429 => Key::Right,
        _ => return None,
    })
}
