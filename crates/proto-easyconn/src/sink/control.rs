//! 控制端口：视频配置的协商，车机的触控与按键，以及由此向上层报告的能力与回馈。

use box_model::endpoint::{Feedback, SinkNotice};
use box_model::input::{Input as Entered, Phase, Touch};
use box_types::Instant;
use bytes::Bytes;

use crate::business::{Kind, Packet};
use crate::button::{self, Pressed};
use crate::capture::Config;
use crate::touch;

use super::{Sink, View, SLOTS};

/// 控制端口上的命令。
const CTRL_CAPTURE: u32 = 0x0010;
const CTRL_CAPTURE_REPLY: u32 = 0x0011;
const CTRL_HEARTBEAT: u32 = 0x0040;
const CTRL_HEARTBEAT_REPLY: u32 = 0x0041;
const CTRL_HELLO: u32 = 0x0070;
const CTRL_HELLO_REPLY: u32 = 0x0071;
const CTRL_UNSUPPORTED: u32 = 0x7F02;

impl Sink {
    /// 控制端口：视频尺寸协商、心跳、握手。
    pub(super) fn control(&mut self, packet: Packet) {
        let extra = packet.extra;
        match packet.command {
            CTRL_CAPTURE => match Config::parse(&packet.body) {
                Ok(config) => {
                    self.live.car.configure(config);
                    self.negotiated(&config, extra);
                }
                Err(_) => self.reply_control(CTRL_UNSUPPORTED, extra),
            },
            CTRL_HEARTBEAT => self.reply_control(CTRL_HEARTBEAT_REPLY, extra),
            CTRL_HELLO => self.reply_control(CTRL_HELLO_REPLY, extra),
            touch::COMMAND => match touch::Event::parse(&packet.body) {
                Some(touch::Event::Touch(finger)) => self.finger(finger),
                Some(touch::Event::Key(code)) => self.key(code),
                None => {}
            },
            _ => self.reply_control(CTRL_UNSUPPORTED, extra),
        }
    }

    pub(super) fn feedback(&mut self, feedback: Feedback) {
        self.report(SinkNotice::Feedback(feedback));
    }

    /// 车机报告一根手指的一次变化。车机声明屏幕不可触控时不向上层交付：向上层报告的输入限于报告过的种类。
    fn finger(&mut self, finger: touch::Touch) {
        if !self.live.car.touch() {
            return;
        }
        let Some(view) = self.live.view else {
            return;
        };
        let slot = usize::from(finger.slot);
        let Some(held) = self.live.held.get_mut(slot) else {
            return;
        };
        let point = view.place(finger.x, finger.y);
        let phase = match finger.phase {
            touch::Phase::Down => {
                *held = Some(point);
                Phase::Began
            }
            touch::Phase::Move => {
                if held.is_none() {
                    return;
                }
                *held = Some(point);
                Phase::Moved
            }
            touch::Phase::Up => {
                if held.take().is_none() {
                    return;
                }
                Phase::Ended
            }
        };
        self.feedback(Feedback::Input(Entered::Touch(Touch {
            pointer: u8::try_from(slot).unwrap_or(u8::MAX),
            phase,
            point,
        })));
    }

    /// 车机的一次系统按键：线上不区分按下与抬起，向上层报告为按下后抬起。
    fn key(&mut self, code: u16) {
        if let Some(key) = touch::key(code) {
            for pressed in [true, false] {
                self.feedback(Feedback::Input(Entered::Key { key, pressed }));
            }
        }
    }

    /// 方向盘或面板上一个键的一次动作。计为一次按键时：键向上层报告为按下后抬起，旋钮报告为转过一格。
    pub(super) fn button(&mut self, now: Instant, event: button::Event) {
        if !event.counts() || !self.live.buttons.admits(event.code, now) {
            return;
        }
        match button::pressed(event.code) {
            Some(Pressed::Key(key)) => {
                for pressed in [true, false] {
                    self.feedback(Feedback::Input(Entered::Key { key, pressed }));
                }
            }
            Some(Pressed::Turn(turn)) => self.feedback(Feedback::Input(Entered::Rotary(turn))),
            None => {}
        }
    }

    /// 视图更换：仍处于按下状态的手指在上层一侧被放开，位置为其最后报告的位置。
    pub(super) fn release_held(&mut self) {
        for slot in 0..SLOTS {
            let Some(point) = self.live.held.get_mut(slot).and_then(Option::take) else {
                continue;
            };
            self.feedback(Feedback::Input(Entered::Touch(Touch {
                pointer: u8::try_from(slot).unwrap_or(u8::MAX),
                phase: Phase::Cancelled,
                point,
            })));
        }
    }

    fn reply_control(&mut self, command: u32, extra: u32) {
        if let Some(conn) = self.live.control.as_mut() {
            conn.send(
                Kind::Control,
                &Packet {
                    command,
                    body: Bytes::new(),
                    extra,
                },
            );
        }
    }

    /// 车机在控制端口上给出了视频配置：应答码流尺寸，视图随之确定。
    fn negotiated(&mut self, config: &Config, extra: u32) {
        let Some(wanted) = self.live.car.picture() else {
            return;
        };
        let stream = wanted.stream;
        let body = config.reply(u32::from(stream.width), u32::from(stream.height));
        if let Some(conn) = self.live.control.as_mut() {
            conn.send(
                Kind::Control,
                &Packet {
                    command: CTRL_CAPTURE_REPLY,
                    body,
                    extra,
                },
            );
        }
        let view = View::of(wanted);
        if self.live.view != Some(view) {
            self.release_held();
            self.live.view = Some(view);
        }
        self.offer_if_changed();
    }

    /// 由对车机的了解得出的能力与最近一次报告的不同时，向上层报告一次。车机给出视频配置之前无从报告。
    ///
    /// 新的能力中不再有触控时，仍处于按下状态的手指先被放开：能力报告之后，触控不在计划之内，
    /// 放开的报告无从送达内容源。
    pub(super) fn offer_if_changed(&mut self) {
        let Some(basis) = self.live.car.basis(self.settings.max_frame_rate) else {
            return;
        };
        if self.live.offered == Some(basis) {
            return;
        }
        if !basis.touch {
            self.release_held();
        }
        self.live.offered = Some(basis);
        self.report(SinkNotice::Offer(basis.offer()));
    }
}
