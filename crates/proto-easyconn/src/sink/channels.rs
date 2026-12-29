//! 业务端口上的两条连接：车机的请求通道上的握手、能力报告、心跳与各项通知，以及手机的下行通道的建链。

use box_model::audio::MicrophoneAudio;
use box_model::display::Appearance;
use box_model::endpoint::Feedback;
use box_model::status::EndReason;
use box_types::stream::ConnId;
use box_types::Instant;
use bytes::Bytes;

use crate::audio::{Routing, Track};
use crate::business::{Kind, Packet};
use crate::button;
use crate::client_info::CarInfo;
use crate::command::{c2p, sys};
use crate::status::{self, Focus};

use super::{Sink, LEAVE_WITHIN};

/// 握手所用的命令号（不在业务命令表中，属于会话建立）。
const LINK_C2P: u32 = 0x0001_0000;
const CLIENT_INFO: u32 = 0x0001_0010;
const CLIENT_INFO_REPLY: u32 = 0x0001_0011;
const LINK_P2C: u32 = 0x0002_0000;
const LINK_P2C_REPLY: u32 = 0x0002_0001;
const CAR_HEARTBEAT: u32 = 0x7000_0000;

impl Sink {
    /// 业务端口上一条新连接发来了第一个包：据此确定该连接的种类。已有请求通道而该连接来自其他地址时关闭它。
    /// 请求通道建立时，控制端口、视频端口上已有来自其他地址的连接的，此前的各条连接按先前的投屏结束。
    pub(super) fn opened(&mut self, now: Instant, id: ConnId, packet: Packet) {
        let Some(index) = self.fresh.iter().position(|conn| conn.id == id) else {
            return;
        };
        let conn = self.fresh.remove(index);
        match packet.command {
            _ if self.live.elsewhere(conn.from) => self.close(id),
            LINK_C2P => {
                let strangers = [&self.live.control, &self.live.video];
                let strangers = strangers.into_iter().flatten();
                let strangers = strangers.filter(|other| other.from != conn.from).count();
                if self.live.c2p.is_some() || strangers > 0 {
                    self.end(EndReason::PeerClosed);
                }
                self.live.c2p = Some(conn);
                self.c2p(now, packet);
            }
            LINK_P2C if self.live.c2p.is_some() => {
                if let Some(old) = self.live.p2c.replace(conn) {
                    self.close(old.id);
                }
                self.p2c(packet);
            }
            _ => self.close(id),
        }
    }

    /// 车机的请求通道：严格一问一答。先确定并发出对该请求的应答（单向的命令没有应答），再执行它带来的
    /// 其他动作。应答带回请求中的序号。
    pub(super) fn c2p(&mut self, now: Instant, packet: Packet) {
        let command = packet.command;
        let acknowledged = matches!(
            command,
            LINK_C2P
                | CAR_HEARTBEAT
                | c2p::CAR_RECORD_DATA
                | c2p::CAR_STATUS
                | c2p::AUDIO_CONFIG
                | c2p::NIGHT_MODE
                | c2p::REQUEST_APP_STOP
                | button::COMMAND
        ) || c2p::is_acknowledged_unread(command);
        let reply = if c2p::is_one_way(command) {
            None
        } else if command == CLIENT_INFO {
            let body = self.settings.phone.handshake_body(false);
            Some((CLIENT_INFO_REPLY, body))
        } else if let Some(body) = c2p::answer(command) {
            Some((command.wrapping_add(1), Bytes::from_static(body)))
        } else if acknowledged {
            Some((command.wrapping_add(1), Bytes::new()))
        } else {
            Some((sys::UNSUPPORT, Bytes::new()))
        };
        if let (Some((command, body)), Some(conn)) = (reply, self.live.c2p.as_mut()) {
            let extra = packet.extra;
            conn.send(
                Kind::Business,
                &Packet {
                    command,
                    body,
                    extra,
                },
            );
        }
        match command {
            CLIENT_INFO => {
                if let Ok(info) = CarInfo::parse(&packet.body) {
                    self.live.car.declare(info.declared.clone());
                    self.live.reported = Some(info);
                }
                self.offer_if_changed();
            }
            c2p::CAR_RECORD_DATA if self.live.recording.is_some() => {
                self.feedback(Feedback::Microphone(MicrophoneAudio {
                    data: packet.body,
                    received: now,
                }));
            }
            c2p::CAR_STATUS => {
                if let Some(change) = status::focus(&packet.body) {
                    self.focus(change);
                }
                if let Some(run) = status::run(&packet.body) {
                    self.run(now, run);
                }
            }
            button::COMMAND => {
                if let Some(event) = button::Event::parse(&packet.body) {
                    self.button(now, event);
                }
            }
            c2p::AUDIO_CONFIG => {
                if let Some(routing) = Routing::parse(&packet.body) {
                    self.live.car.route(routing);
                }
            }
            // 应答先交给下层，本次投屏随后结束（见 `Sink::leave_if_answered`）。
            c2p::REQUEST_APP_STOP => {
                self.live.leaving_by.get_or_insert(now + LEAVE_WITHIN);
            }
            c2p::NIGHT_MODE => {
                if let Some(night) = status::night(&packet.body) {
                    let appearance = if night {
                        Appearance::Night
                    } else {
                        Appearance::Day
                    };
                    self.live.appearance = Some(appearance);
                    self.feedback(Feedback::Appearance(appearance));
                }
            }
            _ => {}
        }
    }

    /// 车机的声音焦点发生变化。永久失去时，音乐音轨上正在播放的一路随即停止；短暂失去或被压低时，车机自行
    /// 静音或压低并自行恢复，此处继续正常发送。
    fn focus(&mut self, change: Focus) {
        match change {
            Focus::LostPermanently => {
                if let Some(lane) = self.live.sound.displace(Track::Music) {
                    self.live.silenced = Some(lane);
                    self.feedback(Feedback::AudioOutput {
                        lane,
                        available: false,
                    });
                }
            }
            Focus::Gained => self.audible(),
            Focus::LostTransiently | Focus::Ducked => {}
        }
    }

    /// 音乐音轨恢复可用：先前报告过无法播放的一路，报告一次可以播放。
    pub(super) fn audible(&mut self) {
        if let Some(lane) = self.live.silenced.take() {
            self.feedback(Feedback::AudioOutput {
                lane,
                available: true,
            });
        }
    }

    /// 手机的下行通道：建链，此后车机发来的是对本端请求的应答，不予回复。
    pub(super) fn p2c(&mut self, packet: Packet) {
        if packet.command == LINK_P2C {
            if let Some(conn) = self.live.p2c.as_mut() {
                conn.send(
                    Kind::Business,
                    &Packet {
                        command: LINK_P2C_REPLY,
                        body: Bytes::new(),
                        extra: packet.extra,
                    },
                );
            }
        }
    }
}
