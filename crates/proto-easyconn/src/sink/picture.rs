//! 画面通路：控制端口与视频端口的连接中断与恢复，以及车机每请求一帧、应答一帧的视频端口。
//!
//! 车机的每一个请求都须得到应答：它在请求之后的时限之内（它自身声明的时限加一秒）得不到应答时，
//! 关闭视频连接并结束整次投屏。画面静止时内容源不给出新的帧，因此没有画面可发的请求在等待
//! [`PULL_HOLD`] 之后以一个空帧应答（长度为零，没有帧体）：车机得到空帧时等待片刻再次请求。
//! 等待的这段时长使即将到达的一帧仍然作为应答发出，空帧只在确实没有画面时发出。

use box_model::display::Presence;
use box_model::endpoint::{Feedback, SinkNotice};
use box_model::status::{EndReason, Progress};
use box_model::video::VideoFrame;
use box_types::Instant;
use bytes::Bytes;
use core::time::Duration;

use crate::business::Packet;
use crate::video;

use super::{Picture, Sink, Waiting, MOST_WAITING};

/// 视频端口上车机请求一帧。
const VIDEO_PULL: u32 = 0x0072;
/// 车机请求一帧而没有画面可发时，等待该时长仍然没有，即应答一个空帧。
pub const PULL_HOLD: Duration = Duration::from_millis(80);
/// 空帧：长度为零的长度字段，其后没有帧体。
const EMPTY: [u8; 4] = [0; 4];

impl Sink {
    /// 画面通路中断：已缓存的帧作废，处于按下状态的手指被放开。
    pub(super) fn withdraw(&mut self) {
        self.live.backlog.clear();
        self.release_held();
    }

    /// 控制端口或视频端口的连接被车机关闭。尚未协商出尺寸时，本次投屏到此结束；已协商出尺寸时，等待车机重新建立画面通路。
    pub(super) fn picture_closed(&mut self, now: Instant) {
        if self.live.offered.is_none() {
            return self.end(EndReason::PeerClosed);
        }
        self.withdraw();
        if self.live.picture == Picture::Showing {
            self.live.picture = Picture::Interrupted { since: now };
        }
    }

    /// 画面不在显示，而两条连接均已建立：恢复显示，从关键帧恢复画面。
    pub(super) fn resume_if_whole(&mut self) {
        let whole = self.live.control.is_some() && self.live.video.is_some();
        if self.live.picture == Picture::Showing || !whole {
            return;
        }
        self.live.picture = Picture::Showing;
        if self.live.hidden {
            self.live.hidden = false;
            self.feedback(Feedback::Presence(Presence::Shown));
        }
        self.await_keyframe();
    }

    /// 画面须从关键帧恢复：已缓存的帧作废，向上层请求一个关键帧，此后只等待关键帧。
    pub(super) fn await_keyframe(&mut self) {
        self.live.backlog.clear();
        self.live.awaiting_keyframe = true;
        self.feedback(Feedback::KeyframeNeeded);
    }

    /// 向上层报告一次画面不再显示。
    pub(super) fn hide(&mut self) {
        if !self.live.hidden {
            self.live.hidden = true;
            self.feedback(Feedback::Presence(Presence::Hidden));
        }
    }

    /// 视频端口：车机请求一帧。
    pub(super) fn video(&mut self, now: Instant, packet: Packet) {
        if packet.command == VIDEO_PULL {
            self.live.wanted = self.live.wanted.saturating_add(1);
            self.serve(now);
        }
    }

    /// 车机的请求全部作废：视频连接已不在。
    pub(super) fn forget_pulls(&mut self) {
        self.live.wanted = 0;
        self.live.hold = None;
    }

    /// 车机的请求等待已满 [`PULL_HOLD`] 而没有画面可发：应答一个空帧。
    ///
    /// 上一份应答尚未被下层取尽时不应答：视频连接上待发送的至多是一份应答，稍后再次查看。
    pub(super) fn answer_empty(&mut self, now: Instant) {
        let idle = |conn: &&mut super::Conn| conn.outbox.is_empty();
        if let Some(conn) = self.live.video.as_mut().filter(idle) {
            conn.outbox.push(Bytes::from_static(&EMPTY));
            self.live.wanted = self.live.wanted.saturating_sub(1);
        }
        self.live.hold = (self.live.wanted > 0).then_some(now + PULL_HOLD);
    }

    /// 缓存一帧。缓存已满（帧数达到上限，或加入该帧之后字节数超过 [`MOST_WAITING`]）时丢弃已缓存的全部帧：
    /// 到达的是关键帧时画面自它继续，否则请求一个关键帧，此后只等待关键帧。
    pub(super) fn queue(&mut self, frame: VideoFrame) {
        if self.live.picture != Picture::Showing {
            return;
        }
        if self.live.awaiting_keyframe && !frame.keyframe {
            return;
        }
        let bytes = self.live.waiting() + frame.data.len();
        let full = self.live.backlog.len() >= self.most_frames()
            || (bytes > MOST_WAITING && !self.live.backlog.is_empty());
        if full {
            if !frame.keyframe {
                return self.await_keyframe();
            }
            self.live.backlog.clear();
        }
        self.live.awaiting_keyframe = false;
        let waiting = Waiting::with(frame, &self.live.parameter_sets);
        self.live.backlog.push_back(waiting);
    }

    /// 车机已请求且有可用的帧时，把下一帧交给视频连接发送。关键帧附带它到达时的参数集。
    ///
    /// 上一帧尚未被下层取尽时不交出下一帧：下层受阻期间，到达的帧留在缓存之中，受缓存上限的约束，
    /// 视频连接上待发送的至多是一帧。下层取尽之后再次被拉取时交出下一帧。
    ///
    /// 一帧在移除定界符与增强信息之后没有剩余的单元时不发送，车机的请求留给下一帧。
    /// 一帧不是合乎结构的 Annex-B 时无法发送：其后的帧所依赖的画面已不完整，向上层请求一个关键帧。
    ///
    /// 仍有请求没有应答时，应答空帧的时刻自最近一次应答起计；没有应答过时自请求到达起计。
    pub(super) fn serve(&mut self, now: Instant) {
        let mut answered = false;
        while self.live.wanted > 0 {
            let idle = |conn: &&mut super::Conn| conn.outbox.is_empty();
            let Some(conn) = self.live.video.as_mut().filter(idle) else {
                break;
            };
            let Some(Waiting { frame, sets }) = self.live.backlog.pop_front() else {
                break;
            };
            match video::frame_with(&sets, &frame.data, &mut self.headers, &mut conn.outbox) {
                Ok(0) => {}
                Ok(_) => {
                    self.live.wanted -= 1;
                    answered = true;
                    self.delivered();
                }
                Err(_) => {
                    self.await_keyframe();
                    break;
                }
            }
        }
        self.live.hold = match self.live.hold {
            _ if self.live.wanted == 0 => None,
            Some(hold) if !answered => Some(hold),
            _ => Some(now + PULL_HOLD),
        };
    }

    /// 一帧画面已交给视频连接：本次投屏的第一帧向上层报告一次。
    fn delivered(&mut self) {
        if !self.live.delivered {
            self.live.delivered = true;
            self.report(SinkNotice::Progress(Progress::FirstPicture));
        }
    }
}
