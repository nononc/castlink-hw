//! 画面：车机要求开始、暂停与重新开始，逐帧推送，以及画面通道上的心跳。
//!
//! 交给车机的画面自一个关键帧起，其前须已有参数集。车机要求开始之前到达的帧留在缓存之中，缓存满时作废；
//! 车机要求开始时，缓存中自关键帧起的各帧随即发送，此前丢弃过帧时才向上层请求一个关键帧：内容源的第一帧
//! 本身即是关键帧，通常不必请求。车机暂停之后再次要求开始时，它的解码器已经重建，画面须从一个新的关键帧恢复。

use alloc::collections::VecDeque;
use alloc::string::String;

use box_model::display::Presence;
use box_model::endpoint::{Feedback, SinkNotice};
use box_model::status::{EndReason, Progress};
use box_model::video::VideoFrame;
use box_types::Instant;
use bytes::Bytes;

use crate::car::Profile;
use crate::message::phone;
use crate::video::{self, Lead};
use crate::wire::Channel;

use super::{enqueue, place, Live, Sink, BEAT, MOST_WAITING};

/// 车机对画面的要求。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Flow {
    /// 车机尚未要求发送画面。
    #[default]
    Waiting,
    /// 车机要求发送画面。
    Streaming,
    /// 车机要求暂停：它不在显示投屏的界面。
    Paused,
}

/// 画面通路的状态。
pub(super) struct Picture {
    flow: Flow,
    /// 内容源最近一次给出的参数集。
    sets: Bytes,
    /// 已随本次连接的一个关键帧交给车机的参数集。
    given: Option<Bytes>,
    /// 已到达而尚未交给画面通道的连接的帧：自一个关键帧起。
    backlog: VecDeque<VideoFrame>,
    /// 下一帧须是关键帧：尚无画面，缓存已满而丢弃过帧，或画面须从关键帧恢复。
    awaiting_keyframe: bool,
    /// 已向上层请求关键帧，而关键帧尚未到达。
    asked: bool,
    /// 车机要求开始之前丢弃过帧：它要求开始时须向上层请求一个关键帧。
    missed: bool,
    /// 本次投屏已有画面交给画面通道的连接，并已向上层报告。
    delivered: bool,
}

impl Default for Picture {
    fn default() -> Self {
        Picture {
            flow: Flow::Waiting,
            sets: Bytes::new(),
            given: None,
            backlog: VecDeque::new(),
            awaiting_keyframe: true,
            asked: false,
            missed: false,
            delivered: false,
        }
    }
}

impl Picture {
    /// 本次连接之内是否已有参数集交给车机。
    pub(super) fn given(&self) -> bool {
        self.given.is_some()
    }

    /// 计划中的画面有变化：已缓存的帧作废，等待车机再次要求开始。
    pub(super) fn forget(&mut self) {
        self.flow = Flow::Waiting;
        self.backlog.clear();
        self.awaiting_keyframe = true;
        self.asked = false;
        self.missed = false;
    }

    /// 缓存的各帧的字节数之和。
    fn waiting(&self) -> usize {
        self.backlog.iter().map(|frame| frame.data.len()).sum()
    }

    pub(super) fn check(&self, most: usize) -> Result<(), String> {
        if self.backlog.len() > most {
            return Err(String::from("缓存的帧超过了上限"));
        }
        if self.backlog.len() > 1 && self.waiting() > MOST_WAITING {
            return Err(String::from("缓存的帧的字节数超过了上限"));
        }
        if self.awaiting_keyframe && !self.backlog.is_empty() {
            return Err(String::from("等待关键帧期间仍缓存有帧"));
        }
        if self.flow == Flow::Paused && !self.backlog.is_empty() {
            return Err(String::from("车机要求暂停，却缓存有帧"));
        }
        Ok(())
    }
}

impl Sink {
    /// 缓存的帧数上限：按计划中画面的帧率换算；尚无计划时按向车机声明的帧率上限，计划的帧率不高于它。
    pub(super) fn most_frames(&self) -> usize {
        let planned = self.live.plan.as_ref().and_then(|plan| plan.video);
        let frame_rate = planned.map_or(self.settings.max_frame_rate, |video| video.frame_rate);
        self.settings.frames(frame_rate)
    }

    /// 内容源给出参数集。保存参数集的车机在本次连接之内已得到另一份参数集时，无法改用新的一份：
    /// 本次投屏到此结束。
    pub(super) fn configure(&mut self, sets: Bytes) {
        let kept = self.live.car.profile() == Some(Profile::Kept);
        let given = self.live.picture.given.as_ref();
        if kept && given.is_some_and(|given| *given != sets) {
            return self.end(EndReason::Internal);
        }
        self.live.picture.sets = sets;
    }

    /// 车机要求开始发送画面。画面的大小尚未告知车机时不予理会。
    ///
    /// 第一次要求时，缓存中自关键帧起的各帧随即发送；此前丢弃过帧时向上层请求一个关键帧。
    /// 暂停之后或发送期间再次要求时，车机的解码器已经重建：画面从一个新的关键帧恢复。
    pub(super) fn resume(&mut self, now: Instant) -> Result<(), EndReason> {
        if self.live.view.is_none() {
            return Ok(());
        }
        let before = core::mem::replace(&mut self.live.picture.flow, Flow::Streaming);
        match before {
            Flow::Waiting if self.live.picture.missed => self.request_keyframe(),
            Flow::Waiting => {}
            Flow::Streaming => self.await_keyframe(),
            Flow::Paused => {
                self.feedback(Feedback::Presence(Presence::Shown));
                self.await_keyframe();
            }
        }
        self.serve(now);
        Ok(())
    }

    /// 车机要求暂停：已缓存的帧作废，处于按下状态的手指被放开，向上层报告画面不再显示。
    pub(super) fn pause(&mut self) -> Result<(), EndReason> {
        if self.live.view.is_none() || self.live.picture.flow == Flow::Paused {
            return Ok(());
        }
        self.live.picture.flow = Flow::Paused;
        self.live.picture.backlog.clear();
        self.live.picture.awaiting_keyframe = true;
        self.release_held();
        self.feedback(Feedback::Presence(Presence::Hidden));
        Ok(())
    }

    /// 车机要求画面从一个关键帧重新开始。
    pub(super) fn reset(&mut self) -> Result<(), EndReason> {
        if self.live.picture.flow == Flow::Streaming {
            self.await_keyframe();
        }
        Ok(())
    }

    /// 向上层请求一个关键帧。
    fn request_keyframe(&mut self) {
        self.live.picture.asked = true;
        self.feedback(Feedback::KeyframeNeeded);
    }

    /// 画面须从一个新的关键帧恢复：已缓存的帧作废，向上层请求一个关键帧，此后只等待关键帧。
    fn await_keyframe(&mut self) {
        self.live.picture.backlog.clear();
        self.live.picture.awaiting_keyframe = true;
        self.request_keyframe();
    }

    /// 一帧因画面须自关键帧起而被丢弃：车机已要求发送画面而尚未请求过关键帧时，向上层请求；
    /// 车机尚未要求开始时，待它要求开始时再请求。
    fn miss(&mut self) {
        match self.live.picture.flow {
            Flow::Streaming if !self.live.picture.asked => self.request_keyframe(),
            Flow::Waiting => self.live.picture.missed = true,
            Flow::Streaming | Flow::Paused => {}
        }
    }

    /// 缓存一帧。画面的大小尚未告知车机、车机要求暂停时不接收；尚无参数集时到达的关键帧无从发送，同样不接收。
    /// 缓存已满（帧数达到上限，或加入该帧之后字节数超过 [`MOST_WAITING`]）时丢弃已缓存的全部帧：
    /// 到达的是可以发送的关键帧时画面自它继续，否则此后只等待关键帧。
    pub(super) fn queue(&mut self, frame: VideoFrame) {
        let most = self.most_frames();
        let picture = &mut self.live.picture;
        if self.live.view.is_none() || picture.flow == Flow::Paused {
            return;
        }
        let usable = frame.keyframe && !picture.sets.is_empty();
        if picture.awaiting_keyframe && !usable {
            return self.miss();
        }
        let bytes = picture.waiting() + frame.data.len();
        let full =
            picture.backlog.len() >= most || (bytes > MOST_WAITING && !picture.backlog.is_empty());
        if full {
            picture.backlog.clear();
            if !usable {
                picture.awaiting_keyframe = true;
                return self.miss();
            }
        }
        if frame.keyframe {
            picture.awaiting_keyframe = false;
            picture.asked = false;
            picture.missed = false;
        }
        picture.backlog.push_back(frame);
    }

    /// 车机已要求发送画面、画面通道的连接上没有待发送的内容时，把下一帧交给它。
    ///
    /// 上一帧尚未被下层取尽时不交出下一帧：下层受阻期间，到达的帧留在缓存之中，受缓存上限的约束。
    ///
    /// 关键帧自第一个不依赖此前各帧的片起；参数集在其前给出，保存参数集的车机只在本次连接的第一个关键帧中得到。
    /// 一帧没有可发送的内容时不发送。一帧不是合乎结构的 Annex-B、超出车机的缓冲，或标为关键帧而其中没有
    /// 不依赖此前各帧的片时无法发送：其后的帧所依赖的画面已不完整，向上层请求一个关键帧。
    pub(super) fn serve(&mut self, now: Instant) {
        while self.live.picture.flow == Flow::Streaming {
            let idle = |conn: &super::Conn| conn.outbox.is_empty();
            let video = self.live.conns.get(place(Channel::Video));
            if !video.and_then(Option::as_ref).is_some_and(idle) {
                break;
            }
            let Some(frame) = self.live.picture.backlog.pop_front() else {
                break;
            };
            match self.push(now, &frame) {
                Ok(true) => self.delivered(),
                Ok(false) if !frame.keyframe => {}
                Ok(false) | Err(_) => {
                    self.await_keyframe();
                    break;
                }
            }
        }
    }

    /// 把一帧排入画面通道的连接。没有可发送的内容时返回 `false`。
    fn push(&mut self, now: Instant, frame: &VideoFrame) -> Result<bool, video::Error> {
        let heading = (Channel::Video, phone::PICTURE, self.stamp(now));
        let kept = self.live.car.profile() == Some(Profile::Kept);
        let Sink {
            live,
            pools,
            staging,
            ..
        } = self;
        let Live {
            conns,
            secrecy,
            picture,
            beat,
            ..
        } = live;
        let Some(conn) = conns
            .get_mut(place(Channel::Video))
            .and_then(Option::as_mut)
        else {
            return Ok(false);
        };
        let lead = match (frame.keyframe, kept && picture.given.is_some()) {
            (false, _) => Lead::Plain,
            (true, false) => Lead::Sets(&picture.sets),
            (true, true) => Lead::Slice,
        };
        let with_sets = matches!(lead, Lead::Sets(_));
        staging.clear();
        if video::body(lead, &frame.data, staging)? == 0 {
            return Ok(false);
        }
        // 车机核对的是包头中的长度：内容加密生效时即密文的长度。
        let sealer = secrecy.sealer();
        if !enqueue(
            pools,
            sealer,
            heading,
            video::MOST,
            staging,
            &mut conn.outbox,
        ) {
            return Err(video::Error::TooLarge);
        }
        if with_sets {
            picture.given = Some(picture.sets.clone());
        }
        *beat = Some(now + BEAT);
        Ok(true)
    }

    /// 一帧画面已交给画面通道的连接：本次投屏的第一帧向上层报告一次。
    fn delivered(&mut self) {
        if !self.live.picture.delivered {
            self.live.picture.delivered = true;
            self.report(SinkNotice::Progress(Progress::FirstPicture));
        }
    }

    /// 画面通道上已有 [`BEAT`] 没有发出任何内容：连接上没有待发送的内容时，发出一个心跳。
    pub(super) fn beat(&mut self, now: Instant) {
        let idle = |conn: &super::Conn| conn.outbox.is_empty();
        let video = self.live.conns.get(place(Channel::Video));
        if video.and_then(Option::as_ref).is_some_and(idle) {
            self.send(now, Channel::Video, phone::HEARTBEAT, Bytes::new());
        }
        self.live.beat = Some(now + BEAT);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use alloc::string::String;

    use super::*;

    fn frame() -> VideoFrame {
        VideoFrame {
            data: Bytes::from_static(b"frame"),
            keyframe: false,
            received: Instant::ORIGIN,
        }
    }

    /// 自关键帧起缓存有 `frames` 帧的画面通路。
    pub(in crate::sink) fn holding(frames: usize) -> Picture {
        Picture {
            awaiting_keyframe: false,
            backlog: (0..frames).map(|_| frame()).collect(),
            ..Picture::default()
        }
    }

    /// 缓存的帧比上限 `most` 多一帧的画面通路。
    fn overfull(most: usize) -> Picture {
        holding(most + 1)
    }

    /// 缓存的各帧长度如 `sizes` 的画面通路。
    fn weighing(sizes: &[usize]) -> Picture {
        let sized = |len: &usize| VideoFrame {
            data: Bytes::from(alloc::vec![0; *len]),
            ..frame()
        };
        Picture {
            awaiting_keyframe: false,
            backlog: sizes.iter().map(sized).collect(),
            ..Picture::default()
        }
    }

    #[test]
    fn more_bytes_than_the_limit_do_not_pass_unless_in_a_single_frame() {
        let half = MOST_WAITING / 2;
        assert_eq!(weighing(&[half, half]).check(3), Ok(()));
        assert_eq!(
            weighing(&[half, half + 1]).check(3),
            Err(String::from("缓存的帧的字节数超过了上限"))
        );
        assert_eq!(weighing(&[MOST_WAITING + 1]).check(3), Ok(()));
    }

    #[test]
    fn frames_up_to_the_limit_pass_and_one_more_does_not() {
        assert_eq!(Picture::default().check(0), Ok(()));
        assert_eq!(holding(3).check(3), Ok(()));
        assert_eq!(
            overfull(3).check(3),
            Err(String::from("缓存的帧超过了上限"))
        );
    }

    #[test]
    fn frames_kept_while_only_a_keyframe_will_do_or_while_the_car_pauses_do_not_pass() {
        let mut awaiting = holding(1);
        awaiting.awaiting_keyframe = true;
        assert_eq!(
            awaiting.check(3),
            Err(String::from("等待关键帧期间仍缓存有帧"))
        );

        let mut paused = holding(1);
        paused.flow = Flow::Paused;
        assert_eq!(
            paused.check(3),
            Err(String::from("车机要求暂停，却缓存有帧"))
        );
        // 车机要求暂停而没有缓存的帧时成立。
        paused.backlog.clear();
        assert_eq!(paused.check(3), Ok(()));
    }
}
