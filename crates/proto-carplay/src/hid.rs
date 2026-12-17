//! 配件报告给手机的输入设备（HID）。
//!
//! 共四个设备：触控屏、旋钮、多媒体键、电话键。各有一份描述符，写入 `/info`；此后按描述符规定的格式
//! 把输入逐份报告给手机，每份报告指明所属的设备。
//!
//! 四份描述符与触控报告的字节参照 CastLink 的
//! `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverInfo.swift` 写成，该部分在 CastLink 中改写自
//! CarWithin。出处见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use box_model::input::{Key, Turn};

/// 触控屏同时报告的触点数。
pub const CONTACTS: usize = 2;

/// 四个输入设备。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Touch,
    Knob,
    Media,
    Telephony,
}

impl Device {
    pub const ALL: [Device; 4] = [
        Device::Touch,
        Device::Knob,
        Device::Media,
        Device::Telephony,
    ];

    /// 设备的编号。报告以它指明设备，与 `/info` 中声明的相同。
    pub fn uuid(self) -> &'static str {
        match self {
            Device::Touch => "2a2a2a2a",
            Device::Knob => "2a2a2a2b",
            Device::Media => "2a2a2a2c",
            Device::Telephony => "2a2a2a2d",
        }
    }

    /// 设备的描述符。`width`、`height` 是画面的宽与高，只有触控屏使用：它们是两个方向上坐标的上限。
    pub fn descriptor(self, width: u16, height: u16) -> Vec<u8> {
        match self {
            Device::Touch => touch_descriptor(width, height),
            Device::Knob => KNOB.to_vec(),
            Device::Media => MEDIA.to_vec(),
            Device::Telephony => TELEPHONY.to_vec(),
        }
    }
}

/// 触控屏：每个触点依次为触点序号（0 或 1）、是否按下（1 位，后接 7 位填充）、横坐标、纵坐标（各 16 位）。
///
/// 「触点序号」之后紧跟它自身的取值范围（`15 00 25 01`）。描述符中的取值范围持续生效，离开一个集合之后
/// 也不复位；不写时，第二个触点的该项沿用前一个触点纵坐标的上限，一个 8 位的项因此声明了它无法容纳的范围。
fn touch_descriptor(width: u16, height: u16) -> Vec<u8> {
    let [width_low, width_high] = width.to_le_bytes();
    let [height_low, height_high] = height.to_le_bytes();
    let contact = [
        0x05,
        0x0D,
        0x09,
        0x22,
        0xA1,
        0x02,
        0x09,
        0x38,
        0x15,
        0x00,
        0x25,
        0x01,
        0x75,
        0x08,
        0x95,
        0x01,
        0x81,
        0x02,
        0x15,
        0x00,
        0x25,
        0x01,
        0x09,
        0x33,
        0x75,
        0x01,
        0x95,
        0x01,
        0x81,
        0x02,
        0x95,
        0x07,
        0x81,
        0x03,
        0x05,
        0x01,
        0x26,
        width_low,
        width_high,
        0x09,
        0x30,
        0x75,
        0x10,
        0x95,
        0x01,
        0x81,
        0x02,
        0x26,
        height_low,
        height_high,
        0x09,
        0x31,
        0x81,
        0x02,
        0xC0,
    ];
    let mut descriptor = [0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01].to_vec();
    for _ in 0..CONTACTS {
        descriptor.extend(contact);
    }
    descriptor.push(0xC0);
    descriptor
}

/// 旋钮：「选中」「回主屏」「返回」各一位，5 位填充；横、纵两个方向的位置；相对的滚轮。
const KNOB: &[u8] = &[
    0x05, 0x01, 0x09, 0x08, 0xA1, 0x01, 0x05, 0x09, 0x09, 0x01, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01,
    0x95, 0x01, 0x81, 0x02, 0x05, 0x0C, 0x0A, 0x23, 0x02, 0x0A, 0x24, 0x02, 0x95, 0x02, 0x81, 0x02,
    0x95, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81,
    0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0xC0, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75,
    0x08, 0x95, 0x01, 0x81, 0x06, 0xC0,
];

/// 多媒体键：一个字节，取值为下列用法的序号——无、播放、暂停、播放或暂停、下一曲、上一曲、搜索。
const MEDIA: &[u8] = &[
    0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x15, 0x00, 0x25, 0x06, 0x05, 0x0C, 0x0A, 0x00, 0x00, 0x0A,
    0xB0, 0x00, 0x0A, 0xB1, 0x00, 0x0A, 0xCD, 0x00, 0x0A, 0xB5, 0x00, 0x0A, 0xB6, 0x00, 0x0A, 0x9E,
    0x02, 0x75, 0x08, 0x95, 0x01, 0x81, 0x00, 0xC0,
];

/// 电话键：一个字节，取值为下列用法的序号——无、接听或挂断、闪断、挂断、静音、0 到 9、星号、井号、删除。
const TELEPHONY: &[u8] = &[
    0x05, 0x0B, 0x09, 0x07, 0xA1, 0x01, 0x15, 0x00, 0x25, 0x11, 0x05, 0x0B, 0x09, 0x00, 0x09, 0x20,
    0x09, 0x21, 0x09, 0x26, 0x09, 0x2F, 0x09, 0xB0, 0x09, 0xB1, 0x09, 0xB2, 0x09, 0xB3, 0x09, 0xB4,
    0x09, 0xB5, 0x09, 0xB6, 0x09, 0xB7, 0x09, 0xB8, 0x09, 0xB9, 0x09, 0xBA, 0x09, 0xBB, 0x05, 0x07,
    0x09, 0x2A, 0x75, 0x08, 0x95, 0x01, 0x81, 0x00, 0xC0,
];

/// 触控报告中的一个触点：在画面上的像素位置，以及是否按下。刚抬起的触点报告其抬起时的位置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contact {
    pub x: u16,
    pub y: u16,
    pub down: bool,
}

/// 一份触控报告：每个触点 6 字节——触点序号、是否按下、横坐标、纵坐标（小端）。空闲的触点报告为抬起。
pub fn touch_report(contacts: &[Option<Contact>; CONTACTS]) -> [u8; 6 * CONTACTS] {
    let mut report = [0; 6 * CONTACTS];
    let (slots, _) = report.as_chunks_mut::<6>();
    for ((slot, bytes), contact) in (0..).zip(slots).zip(contacts) {
        let contact = contact.unwrap_or_default();
        let [x_low, x_high] = contact.x.to_le_bytes();
        let [y_low, y_high] = contact.y.to_le_bytes();
        *bytes = [slot, u8::from(contact.down), x_low, x_high, y_low, y_high];
    }
    report
}

/// 按一次键或转动一格需要报告的两份：先报告 `pressed`，随即报告 `released`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Click {
    pub device: Device,
    pub pressed: &'static [u8],
    pub released: &'static [u8],
}

impl Click {
    fn knob(pressed: &'static [u8]) -> Click {
        Click {
            device: Device::Knob,
            pressed,
            released: &[0, 0, 0, 0],
        }
    }

    fn media(pressed: &'static [u8]) -> Click {
        Click {
            device: Device::Media,
            pressed,
            released: &[0],
        }
    }
}

/// 按一次该键需要报告的内容。这些设备上没有的键没有。
pub fn click(key: Key) -> Option<Click> {
    Some(match key {
        Key::Select => Click::knob(&[1, 0, 0, 0]),
        Key::Home => Click::knob(&[2, 0, 0, 0]),
        Key::Back => Click::knob(&[4, 0, 0, 0]),
        Key::Play => Click::media(&[1]),
        Key::Pause | Key::Stop => Click::media(&[2]),
        Key::PlayPause => Click::media(&[3]),
        Key::Next => Click::media(&[4]),
        Key::Previous => Click::media(&[5]),
        _ => return None,
    })
}

/// 旋钮转动一格需要报告的内容：滚轮字节为正一或负一。
pub fn turned(turn: Turn) -> Click {
    Click::knob(match turn {
        Turn::Clockwise => &[0, 0, 0, 0x01],
        Turn::CounterClockwise => &[0, 0, 0, 0xFF],
    })
}
