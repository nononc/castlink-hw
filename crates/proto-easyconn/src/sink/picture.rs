//! 画面通路：控制端口与视频端口的连接中断与恢复，以及车机每请求一帧、应答一帧的视频端口。

use box_model::display::Presence;
use box_model::endpoint::{Feedback, SinkNotice};
use box_model::status::{EndReason, Progress};
use box_model::video::VideoFrame;
use box_types::Instant;

use crate::business::Packet;
use crate::video;

use super::{Picture, Sink, Waiting};

/// 视频端口上车机请求一帧。
const VIDEO_PULL: u32 = 0x0072;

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
    pub(super) fn video(&mut self, packet: Packet) {
        if packet.command == VIDEO_PULL {
            self.live.wanted = self.live.wanted.saturating_add(1);
            self.serve();
        }
    }

    /// 缓存一帧。缓存已满时丢弃已缓存的全部帧并请求一个关键帧，此后只等待关键帧。
    pub(super) fn queue(&mut self, frame: VideoFrame) {
        if self.live.picture != Picture::Showing {
            return;
        }
        if self.live.awaiting_keyframe && !frame.keyframe {
            return;
        }
        if self.live.backlog.len() == self.settings.backlog {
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
    pub(super) fn serve(&mut self) {
        while self.live.wanted > 0 {
            let Some(conn) = self.live.video.as_mut() else {
                return;
            };
            if !conn.outbox.is_empty() {
                return;
            }
            let Some(Waiting { frame, sets }) = self.live.backlog.pop_front() else {
                return;
            };
            match video::frame_with(&sets, &frame.data, &mut self.headers, &mut conn.outbox) {
                Ok(0) => {}
                Ok(_) => {
                    self.live.wanted -= 1;
                    self.delivered();
                }
                Err(_) => return self.await_keyframe(),
            }
        }
    }

    /// 一帧画面已交给视频连接：本次投屏的第一帧向上层报告一次。
    fn delivered(&mut self) {
        if !self.live.delivered {
            self.live.delivered = true;
            self.report(SinkNotice::Progress(Progress::FirstPicture));
        }
    }
}
