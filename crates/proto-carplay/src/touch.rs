//! 触点：把车机上各根手指的变化，记录为触控屏每份报告中各触点的状态。
//!
//! 每份报告都包含全部触点的当前状态，因此须记录每根手指最近的位置以及是否处于按下状态；若只报告刚发生变化的
//! 手指，其余手指会被报告为抬起，双指手势随之中断。
//!
//! 车机给手指的编号不等于报告中触点的序号：编号不一定从零开始，也不一定连续。按下时，编号对应的槽位空闲则
//! 使用该槽位，否则使用序号最小的空闲槽位；抬起时释放槽位。同时按下的手指多于槽位时，后按下的手指无处安放，
//! 直到其抬起为止均被忽略；其间出现空闲槽位也不再接纳，否则手机会看到一根在移动途中突然按下的手指。
//!
//! 参照 CastLink 的 `Sources/MediaSources/CarPlayLoopback/EventBox.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::collections::BTreeSet;

use box_model::input::Phase;

use crate::hid::{touch_report, Contact, CONTACTS};

/// 一根手指与其按下位置的横向、纵向距离均不超过该像素数时，视为未离开按下位置：手指按住不动时，触控屏报告的位置也会有几个像素的抖动。
pub const HOME_SLACK: u16 = 8;

/// 一次变化之后需要报告给手机的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update {
    /// 包含全部触点的报告。
    pub report: [u8; 6 * CONTACTS],
    /// 处于按下状态的触点：第 n 位对应第 n 个触点。
    pub down: u8,
    /// 本次变化只是已按下的手指发生移动，没有手指按下或抬起。
    pub pure_move: bool,
    /// 上一份报告必须保留，不能被本份报告替换：手机尚未见到该手指离开其按下位置，
    /// 而上一份报告中它离按下位置比本份报告中更远。
    pub keeps_previous: bool,
}

/// 一根已按下的手指的按下位置，以及手机是否已见到它离开该位置。
///
/// 报告无法及时发送时，排队中的纯移动报告只保留最新的一份。一根手指按下、拖出、又回到按下位置，若这些报告
/// 都在排队，保留的将是回到按下位置的一份：手机看到的是在同一位置按下并抬起，手势变成一次点击。
#[derive(Clone, Copy)]
struct Press {
    x: u16,
    y: u16,
    /// 最近一份报告中它与按下位置的距离。
    far: u16,
    /// 包含它离开按下位置的报告中，已有一份无法再被替换。
    shown: bool,
}

impl Press {
    fn at(x: u16, y: u16) -> Self {
        Press {
            x,
            y,
            far: 0,
            shown: false,
        }
    }

    fn distance(&self, x: u16, y: u16) -> u16 {
        x.abs_diff(self.x).max(y.abs_diff(self.y))
    }
}

/// 一个触点槽位的当前内容。
#[derive(Clone, Copy, Default)]
struct Seat {
    /// 最近报告的状态；抬起之后保留抬起时的位置。
    contact: Option<Contact>,
    /// 占用该槽位的手指的编号。
    finger: Option<u8>,
    press: Option<Press>,
}

/// 各触点的当前状态。
#[derive(Default)]
pub struct Contacts {
    seats: [Seat; CONTACTS],
    /// 按下时无处安放的手指：直到其抬起为止均被忽略。
    turned_away: BTreeSet<u8>,
}

impl Contacts {
    pub fn new() -> Self {
        Contacts::default()
    }

    /// 记录一根手指的一次变化，`x`、`y` 是它在画面上的像素位置。没有内容需要报告时为 `None`：该手指无处安放，
    /// 它此后的移动与抬起同样如此。
    ///
    /// `replaceable`：上一份报告尚未发送且只是移动——本份报告若同样只是移动，将替换上一份。否则，
    /// 上一份已无法替换，其中的位置视为手机已经见到。
    pub fn apply(
        &mut self,
        finger: u8,
        x: u16,
        y: u16,
        phase: Phase,
        replaceable: bool,
    ) -> Option<Update> {
        if !replaceable {
            self.previous_stays();
        }
        let down = matches!(phase, Phase::Began | Phase::Moved);
        let seated = self
            .seats
            .iter_mut()
            .find(|seat| seat.finger == Some(finger));
        let moved_in_place = match seated {
            Some(seat) => {
                seat.contact = Some(Contact { x, y, down });
                if !down {
                    seat.finger = None;
                    seat.press = None;
                } else if phase == Phase::Began {
                    // 尚未抬起又再次按下：视为一次新的按下。
                    seat.press = Some(Press::at(x, y));
                }
                phase == Phase::Moved
            }
            None if down => {
                if phase == Phase::Moved && self.turned_away.contains(&finger) {
                    return None;
                }
                let Some(seat) = self.free_seat(finger) else {
                    self.turned_away.insert(finger);
                    return None;
                };
                *seat = Seat {
                    contact: Some(Contact { x, y, down: true }),
                    finger: Some(finger),
                    press: Some(Press::at(x, y)),
                };
                self.turned_away.remove(&finger);
                false
            }
            // 无处安放的手指抬起：手机从未见到它，没有内容需要报告。
            None if self.turned_away.remove(&finger) => return None,
            // 未见到按下即抬起的手指：仍然报告一份各触点的当前状态；手机若仍认为它处于按下状态，该报告使其抬起。
            None => false,
        };

        let mut keeps_previous = false;
        let press = self
            .seats
            .iter_mut()
            .filter(|seat| seat.finger == Some(finger))
            .find_map(|seat| seat.press.as_mut());
        match press {
            Some(press) if moved_in_place => {
                let distance = press.distance(x, y);
                // 手机尚未见到它离开按下位置，而上一份报告中它离得更远：若替换上一份，该次离开将不为手机所见。
                keeps_previous = !press.shown && press.far > HOME_SLACK && distance < press.far;
                press.far = distance;
                if keeps_previous {
                    self.previous_stays();
                }
            }
            // 包含按下或抬起的报告不替换上一份，而是排在其后：上一份从此无法替换。
            _ => self.previous_stays(),
        }
        Some(Update {
            report: self.report(),
            down: self.down(),
            pure_move: moved_in_place,
            keeps_previous,
        })
    }

    /// 仍处于按下状态的手指到此作废：自此视为未按下，它们此后的移动与抬起均被忽略，直到重新按下。
    /// 给出一份所有触点均已抬起的报告，用于明确通知手机；原本没有手指处于按下状态时没有。
    pub fn cancel_all(&mut self) -> Option<[u8; 6 * CONTACTS]> {
        let held = self.seats.iter().filter_map(|seat| seat.finger);
        self.turned_away.extend(held);
        let any = self.down() != 0;
        self.seats = Default::default();
        any.then(|| touch_report(&[None; CONTACTS]))
    }

    /// 上一份报告已无法替换：其中各手指离开按下位置的情况视为手机已经见到。
    fn previous_stays(&mut self) {
        for press in self.seats.iter_mut().filter_map(|seat| seat.press.as_mut()) {
            press.shown |= press.far > HOME_SLACK;
        }
    }

    /// 为新按下的手指分配槽位：编号对应的槽位空闲则使用该槽位，否则使用序号最小的空闲槽位。
    fn free_seat(&mut self, finger: u8) -> Option<&mut Seat> {
        let preferred = usize::from(finger);
        let free = |seat: &Seat| seat.finger.is_none();
        let at = if self.seats.get(preferred).is_some_and(free) {
            preferred
        } else {
            self.seats.iter().position(free)?
        };
        self.seats.get_mut(at)
    }

    fn report(&self) -> [u8; 6 * CONTACTS] {
        touch_report(&self.seats.map(|seat| seat.contact))
    }

    fn down(&self) -> u8 {
        (0..)
            .zip(&self.seats)
            .filter(|(_, seat)| seat.contact.is_some_and(|contact| contact.down))
            .fold(0, |mask, (at, _)| mask | 1 << at)
    }
}
