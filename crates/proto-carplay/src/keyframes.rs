//! 向手机请求关键帧，并在请求之后跟踪关键帧是否到达。
//!
//! 手机每收到一次请求都要重建编码器，因此所有关键帧请求都经过此处，能合并的予以合并：
//!
//! - 上一次请求的关键帧尚未到达，且正在跟踪或距上一次请求不足 [`RETRY`]：不再发送，等待的是同一个关键帧。
//! - 一个关键帧到达后不足 [`SPACING`] 又有新的请求：推迟发送，满 [`SPACING`] 时补发一次，其间到来的请求
//!   并入该次补发；其间关键帧自行到达或画面连接重新建立时，取消补发。
//! - 其他情况下立即发送。
//!
//! 请求之后，画面连接保持而关键帧始终未到达时：每隔 [`RETRY`] 再请求一次，连同第一次共 [`MOST_REQUESTS`] 次；
//! 关键帧到达后不再请求。全部请求均未等到关键帧时停止发送，直到下一次有新的请求时重新开始。
//! 没有画面连接时不跟踪：画面连接重新建立后，第一帧本身就是关键帧。
//!
//! 画面连接建立之后始终没有画面时：依次经过 [`FIRST_PICTURE_CHECKS`] 中的每一段间隔后各请求一次。
//!
//! 此处只决定发送的时机，不负责发送：[`Chaser::request`] 与 [`Chaser::tick`] 返回是否需要立即发送一条请求。
//!
//! 参照 CastLink 的 `Sources/MediaSources/CarPlayLoopback/KeyframeChaser.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use core::time::Duration;

use box_types::Instant;

/// 请求之后经过该时长关键帧仍未到达时，再请求一次。
pub const RETRY: Duration = Duration::from_secs(1);
/// 一个关键帧到达后该时长之内又有新的请求时：推迟发送，满该时长时补发。
pub const SPACING: Duration = Duration::from_secs(1);
/// 一次未等到关键帧的请求，连同第一次至多发送的次数。
pub const MOST_REQUESTS: u32 = 8;
/// 画面连接建立之后，依次间隔该时长检查是否已有画面，没有时请求一次。
pub const FIRST_PICTURE_CHECKS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(3)];

/// 跟踪一次尚未等到关键帧的请求。
struct Chase {
    /// 到该时刻关键帧仍未到达时再次请求。
    next: Instant,
    /// 剩余可再请求的次数。
    left: u32,
}

/// 跟踪一条尚未出过画面的画面连接。
struct Watch {
    /// 到该时刻仍没有画面时请求一次。
    next: Instant,
    /// 此后各次检查的间隔。
    later: &'static [Duration],
}

/// 决定向手机请求关键帧的时机。
#[derive(Default)]
pub struct Chaser {
    /// 画面连接已建立。
    video: bool,
    /// 已请求，关键帧尚未到达。
    waiting: bool,
    last_sent: Option<Instant>,
    last_keyframe: Option<Instant>,
    chase: Option<Chase>,
    /// 被推迟的请求补发的时刻。
    postponed: Option<Instant>,
    watch: Option<Watch>,
}

impl Chaser {
    pub fn new() -> Self {
        Chaser::default()
    }

    /// 有新的关键帧请求。返回是否需要立即向手机发送一条请求。
    pub fn request(&mut self, now: Instant) -> bool {
        let fresh = self.last_sent.is_some_and(|sent| now < sent + RETRY);
        let recent = self.last_keyframe.map(|arrived| arrived + SPACING);
        let send = if self.waiting {
            self.chase.is_none() && !fresh
        } else if let Some(due) = recent.filter(|due| now < *due) {
            self.postponed.get_or_insert(due);
            return false;
        } else {
            true
        };
        if send {
            self.sent(now);
        }
        self.start_chase(now);
        send
    }

    /// 画面连接已建立。它的第一帧本身就是关键帧：正在跟踪的请求与被推迟的请求均取消。
    pub fn video_started(&mut self, now: Instant) {
        let [first, later @ ..] = &FIRST_PICTURE_CHECKS;
        self.video = true;
        self.chase = None;
        self.postponed = None;
        self.watch = Some(Watch {
            next: now + *first,
            later,
        });
    }

    /// 画面连接已断开。被推迟的请求予以保留，到达其时刻时仍然补发。
    pub fn video_stopped(&mut self) {
        self.video = false;
        self.chase = None;
        self.watch = None;
    }

    /// 画面连接上收到一幅画面。没有画面连接时收到的不计入。
    pub fn picture_arrived(&mut self, now: Instant, keyframe: bool) {
        if !self.video {
            return;
        }
        self.watch = None;
        if keyframe {
            self.waiting = false;
            self.last_keyframe = Some(now);
            self.chase = None;
            self.postponed = None;
        }
    }

    /// [`next_wake`](Chaser::next_wake) 给出的时刻已到。返回是否需要立即向手机发送一条请求。
    pub fn tick(&mut self, now: Instant) -> bool {
        let postponed = self.postponed.take_if(|due| now >= *due).is_some();
        let again = self.again(now);
        let unprompted = self.unprompted(now);
        let send = postponed || again || unprompted;
        if send {
            self.sent(now);
        }
        if postponed {
            self.start_chase(now);
        }
        send
    }

    /// 最迟需要再次调用 [`tick`](Chaser::tick) 的时刻。
    pub fn next_wake(&self) -> Option<Instant> {
        let chase = self.chase.as_ref().map(|chase| chase.next);
        let watch = self.watch.as_ref().map(|watch| watch.next);
        [self.postponed, chase, watch].into_iter().flatten().min()
    }

    /// 内部的条件是否成立；不成立时返回说明。
    pub fn check(&self) -> Result<(), &'static str> {
        if self.chase.is_some() && !(self.waiting && self.video) {
            Err("未请求关键帧或没有画面连接，却在跟踪请求")
        } else if self.postponed.is_some() && self.waiting {
            Err("已请求的关键帧尚未到达，却另有一次被推迟的请求")
        } else if self.watch.is_some() && !self.video {
            Err("没有画面连接，却在等待第一幅画面")
        } else {
            Ok(())
        }
    }

    /// 已发送一条请求。被推迟的请求并入其中。
    fn sent(&mut self, now: Instant) {
        self.last_sent = Some(now);
        self.waiting = true;
        self.postponed = None;
    }

    /// 刚刚请求过，或已请求的关键帧尚未到达：画面连接已建立且尚未跟踪时，开始跟踪。
    fn start_chase(&mut self, now: Instant) {
        if self.video && self.chase.is_none() {
            self.chase = Some(Chase {
                next: now + RETRY,
                left: MOST_REQUESTS - 1,
            });
        }
    }

    /// 正在跟踪的请求到达其时刻：仍可再请求时再请求一次，否则停止跟踪。
    fn again(&mut self, now: Instant) -> bool {
        let Some(chase) = self.chase.as_mut().filter(|chase| now >= chase.next) else {
            return false;
        };
        let Some(left) = chase.left.checked_sub(1) else {
            self.chase = None;
            return false;
        };
        chase.left = left;
        chase.next = now + RETRY;
        true
    }

    /// 画面连接建立之后到达检查时刻仍没有画面：请求一次；此后仍有待检查的时刻时继续等待。
    fn unprompted(&mut self, now: Instant) -> bool {
        let Some(watch) = self.watch.as_mut().filter(|watch| now >= watch.next) else {
            return false;
        };
        match watch.later {
            [wait, later @ ..] => {
                watch.next = now + *wait;
                watch.later = later;
            }
            [] => self.watch = None,
        }
        true
    }
}

#[cfg(test)]
impl Chaser {
    /// 内部条件不成立的一例：已请求的关键帧尚未到达，却另有一次被推迟的请求。
    pub(crate) fn broken() -> Self {
        Chaser {
            waiting: true,
            postponed: Some(Instant::ORIGIN),
            ..Chaser::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broken(change: impl FnOnce(&mut Chaser)) -> Result<(), &'static str> {
        let mut chaser = Chaser::new();
        change(&mut chaser);
        chaser.check()
    }

    #[test]
    fn a_chase_without_a_request_or_without_a_screen_does_not_pass() {
        let chase = || {
            Some(Chase {
                next: Instant::ORIGIN,
                left: 1,
            })
        };
        let unasked = broken(|chaser| {
            chaser.video = true;
            chaser.chase = chase();
        });
        let unseen = broken(|chaser| {
            chaser.waiting = true;
            chaser.chase = chase();
        });
        let sound = broken(|chaser| {
            chaser.video = true;
            chaser.waiting = true;
            chaser.chase = chase();
        });

        for refused in [unasked, unseen] {
            assert_eq!(refused, Err("未请求关键帧或没有画面连接，却在跟踪请求"));
        }
        assert_eq!(sound, Ok(()));
    }

    #[test]
    fn a_postponed_request_beside_an_unanswered_one_does_not_pass() {
        let both = Chaser::broken().check();

        assert_eq!(both, Err("已请求的关键帧尚未到达，却另有一次被推迟的请求"));
        assert_eq!(
            broken(|chaser| chaser.postponed = Some(Instant::ORIGIN)),
            Ok(())
        );
    }

    #[test]
    fn a_watch_for_the_first_picture_without_a_screen_does_not_pass() {
        let watch = || {
            Some(Watch {
                next: Instant::ORIGIN,
                later: &[],
            })
        };
        let unseen = broken(|chaser| chaser.watch = watch());
        let sound = broken(|chaser| {
            chaser.video = true;
            chaser.watch = watch();
        });

        assert_eq!(unseen, Err("没有画面连接，却在等待第一幅画面"));
        assert_eq!(sound, Ok(()));
    }
}
