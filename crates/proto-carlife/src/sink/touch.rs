//! 车机上的触控与按键。
//!
//! 触控的坐标以手机告知车机的画面中的像素计，此处换算为画面内的比例。车机以三种写法报告触控：
//!
//! - 一个动作码加一至两个触点（[`Action`]），或一个动作码加全部触点（[`Contacts`]）：按下与移动时给出的是
//!   当时全部触点的位置，与此前记下的各个触点对照，得出每个触点的变化；
//! - 车机自行辨认手势之后的各条消息：按下、移动、抬起，以及单击与双击。长按的消息在手指停留片刻时发出，
//!   此处视为按下；双击的消息在第二次点击抬起时发出，其第一次点击已作为单击报告过，此处同样视为一次点击。
//!
//! 一根手指的变化只在其按下到抬起之间向上层交付：未经按下的抬起被略去，已按下的手指再次「按下」视为移动。
//! 画面的大小重新告知车机、车机要求暂停时，仍处于按下状态的手指在上层一侧被放开（取消）。
//!
//! 车机的按键每条消息表示一次，向上层报告为按下后抬起；切换焦点的两个键报告为旋钮转过一格。

use box_model::endpoint::Feedback;
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::video::Size;

use crate::message::{car as from_car, key, Action, Contacts, Pressed, Spot};

use super::{Sink, SLOTS};

/// 画面的左上角：尚未填入的触点所取的位置。
const ORIGIN: Point = Point {
    x: Ratio(0),
    y: Ratio(0),
};

/// 像素坐标在画面内所占的比例。画面之外的坐标取边界。
fn point(size: Size, x: i32, y: i32) -> Point {
    let along = |position: i32, extent: u16| {
        // 负的坐标位于画面之外的一侧：取起点。
        let position = u32::try_from(position).unwrap_or(0);
        Ratio::of(position, u32::from(extent))
    };
    Point {
        x: along(x, size.width),
        y: along(y, size.height),
    }
}

impl Sink {
    fn touch(&mut self, pointer: usize, phase: Phase, point: Point) {
        let pointer = u8::try_from(pointer).unwrap_or(u8::MAX);
        self.feedback(Feedback::Input(Input::Touch(Touch {
            pointer,
            phase,
            point,
        })));
    }

    /// 编号为 `pointer` 的手指位于 `point`：尚未按下时报告按下，已按下而位置有变时报告移动。
    fn press(&mut self, pointer: usize, point: Point) {
        let Some(slot) = self.live.held.get_mut(pointer) else {
            return;
        };
        match slot.replace(point) {
            None => self.touch(pointer, Phase::Began, point),
            Some(before) if before != point => self.touch(pointer, Phase::Moved, point),
            Some(_) => {}
        }
    }

    /// 编号为 `pointer` 的手指离开屏幕。它处于按下状态时，先移动到 `at`（给出且与此前不同时），
    /// 再以 `phase` 报告离开；未按下时不报告。
    fn lift(&mut self, pointer: usize, at: Option<Point>, phase: Phase) {
        let Some(before) = self.live.held.get_mut(pointer).and_then(Option::take) else {
            return;
        };
        let last = at.unwrap_or(before);
        if last != before {
            self.touch(pointer, Phase::Moved, last);
        }
        self.touch(pointer, phase, last);
    }

    /// 全部触点当时的位置：其中的各个触点按下或移动，不在其中而仍处于按下状态的手指抬起。
    fn all(&mut self, contacts: &[(usize, Point)]) {
        for pointer in 0..SLOTS {
            let present = contacts.iter().any(|(id, _)| *id == pointer);
            if !present {
                self.lift(pointer, None, Phase::Ended);
            }
        }
        for (pointer, point) in contacts {
            self.press(*pointer, *point);
        }
    }

    /// 仍处于按下状态的手指在上层一侧被放开。
    pub(super) fn release_held(&mut self) {
        for pointer in 0..SLOTS {
            self.lift(pointer, None, Phase::Cancelled);
        }
    }

    /// 带有动作码的一次触控。`contacts` 是消息中给出的各个触点，依其中的先后。
    fn acted(&mut self, action: Action, contacts: &[(usize, Point)]) {
        match action.kind() {
            Action::DOWN | Action::MOVE | Action::ANOTHER_DOWN => self.all(contacts),
            Action::UP | Action::CANCEL => {
                let phase = match action.kind() {
                    Action::UP => Phase::Ended,
                    _ => Phase::Cancelled,
                };
                for pointer in 0..SLOTS {
                    let at = contacts.iter().find(|(id, _)| *id == pointer);
                    self.lift(pointer, at.map(|(_, point)| *point), phase);
                }
            }
            Action::ANOTHER_UP => {
                // 抬起的是消息中序号为 `index` 的触点；其余的触点仍处于按下状态。
                let lifted = contacts.get(action.index()).copied();
                for (pointer, point) in contacts {
                    if lifted.is_none_or(|(id, _)| id != *pointer) {
                        self.press(*pointer, *point);
                    }
                }
                if let Some((pointer, point)) = lifted {
                    self.lift(pointer, Some(point), Phase::Ended);
                }
            }
            _ => {}
        }
    }

    /// 一次点击：手指已处于按下状态时在该处抬起，否则按下后随即抬起。
    fn tap(&mut self, point: Point) {
        self.press(0, point);
        self.lift(0, None, Phase::Ended);
    }

    /// 车机上的一次按键。未知的键码被略过。
    fn pressed(&mut self, code: u32) {
        let turned = match code {
            key::NEXT_ITEM => Some(Turn::Clockwise),
            key::PREVIOUS_ITEM => Some(Turn::CounterClockwise),
            _ => None,
        };
        if let Some(turn) = turned {
            return self.feedback(Feedback::Input(Input::Rotary(turn)));
        }
        let key = match code {
            key::HOME => Key::Home,
            key::BACK => Key::Back,
            key::SELECT => Key::Select,
            key::LEFT => Key::Left,
            key::RIGHT => Key::Right,
            key::UP => Key::Up,
            key::DOWN => Key::Down,
            key::VOLUME_UP => Key::VolumeUp,
            key::VOLUME_DOWN => Key::VolumeDown,
            key::MUTE => Key::Mute,
            key::PLAY => Key::Play,
            key::STOP => Key::Stop,
            key::NEXT_TRACK => Key::Next,
            key::PREVIOUS_TRACK => Key::Previous,
            key::VOICE => Key::Voice,
            key::CALL => Key::Call,
            key::HANG_UP => Key::HangUp,
            _ => return,
        };
        for pressed in [true, false] {
            self.feedback(Feedback::Input(Input::Key { key, pressed }));
        }
    }

    /// 触控通道上车机发来一条消息。画面的大小尚未告知车机时，触控无从换算，不予理会；
    /// 正文不合格式的消息被略过。
    pub(super) fn touched(&mut self, id: u32, body: &[u8]) {
        if id == from_car::KEY {
            if let Ok(Pressed(code)) = Pressed::parse(body) {
                self.pressed(code);
            }
            return;
        }
        let Some(size) = self.live.view else {
            return;
        };
        let at = |spot: Spot| point(size, spot.x, spot.y);
        match id {
            from_car::ACTION => {
                let Ok(action) = Action::parse(body) else {
                    return;
                };
                let spots = [action.first, action.second];
                let mut contacts = [(0, ORIGIN); 2];
                let mut count = 0;
                for (pointer, spot) in spots.into_iter().enumerate() {
                    if let (Some(spot), Some(slot)) = (spot, contacts.get_mut(count)) {
                        *slot = (pointer, at(spot));
                        count += 1;
                    }
                }
                self.acted(action, contacts.get(..count).unwrap_or_default());
            }
            from_car::CONTACTS => {
                let Ok(all) = Contacts::parse(body) else {
                    return;
                };
                let mut contacts = [(0, ORIGIN); SLOTS];
                let mut count = 0;
                for contact in all.contacts() {
                    let pointer = usize::from(contact.id);
                    let seen = contacts.iter().take(count).any(|(id, _)| *id == pointer);
                    if let (false, true, Some(slot)) =
                        (seen, pointer < SLOTS, contacts.get_mut(count))
                    {
                        *slot = (
                            pointer,
                            point(size, i32::from(contact.x), i32::from(contact.y)),
                        );
                        count += 1;
                    }
                }
                self.acted(all.action(), contacts.get(..count).unwrap_or_default());
            }
            from_car::DOWN | from_car::MOVE | from_car::LONG_PRESS => {
                if let Ok(spot) = Spot::parse(body) {
                    self.press(0, at(spot));
                }
            }
            from_car::UP => {
                if let Ok(spot) = Spot::parse(body) {
                    self.lift(0, Some(at(spot)), Phase::Ended);
                }
            }
            from_car::CLICK | from_car::DOUBLE_CLICK => {
                if let Ok(spot) = Spot::parse(body) {
                    self.tap(at(spot));
                }
            }
            _ => {}
        }
    }
}
