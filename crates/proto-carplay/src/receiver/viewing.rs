//! 画面端口上已建立的连接：把收到的字节解密、解析为画面的配置与一帧帧画面，自关键帧起向上层交付。

use core::mem;

use box_model::endpoint::Content;
use box_model::video::{Codec, VideoConfig, VideoFrame};
use box_types::stream::ConnId;
use box_types::Instant;
use video_framing::sets::Sets;
use video_framing::{h264, h265};

use crate::keyframes::Chaser;
use crate::pairing::Shared;
use crate::screen::{self, Item};

use super::RECORD_LIMIT;

/// 画面流出错：无法解密、结构不符，或不是计划中的编码方式。
pub(super) struct Broken;

impl From<screen::Error> for Broken {
    fn from(_: screen::Error) -> Self {
        Broken
    }
}

impl From<video_framing::Error> for Broken {
    fn from(_: video_framing::Error) -> Self {
        Broken
    }
}

/// 画面端口上已建立的连接。
pub(super) struct Viewing {
    pub(super) id: ConnId,
    codec: Codec,
    pub(super) decoder: screen::Decoder,
    sets: Sets,
    /// 下一幅向上层交付的画面必须是关键帧。
    awaiting_keyframe: bool,
    /// 等待该关键帧期间，已为无法解码的画面请求过一次关键帧。
    asked: bool,
    /// 当前尚未到齐的记录开始到达的时刻。
    partial_since: Option<Instant>,
}

impl Viewing {
    pub(super) fn new(id: ConnId, shared: &Shared, connection: u64, codec: Codec) -> Self {
        let syntax = match codec {
            Codec::H264 => h264::SYNTAX,
            Codec::H265 => h265::SYNTAX,
        };
        Viewing {
            id,
            codec,
            decoder: screen::Decoder::new(&screen::Key::derive(shared.as_bytes(), connection)),
            sets: Sets::new(syntax),
            awaiting_keyframe: true,
            asked: false,
            partial_since: None,
        }
    }

    /// 当前尚未到齐的记录须在该时刻之前到齐。没有这样的记录时为 `None`。
    pub(super) fn deadline(&self) -> Option<Instant> {
        Some(self.partial_since? + RECORD_LIMIT)
    }

    /// 把已收到的字节解析为内容，逐项交给 `report`；收到画面时通知 `chaser`。
    /// 返回是否需要立即向手机请求一个关键帧。
    pub(super) fn drain(
        &mut self,
        now: Instant,
        chaser: &mut Chaser,
        mut report: impl FnMut(Content),
    ) -> Result<bool, Broken> {
        let mut ask = false;
        let taken = self.decoder.taken();
        while let Some(item) = self.next_item(now, taken)? {
            let (seen, frame) = match item {
                Item::ParameterSets { codec, annex_b } if codec == self.codec => {
                    (self.sets.observe(&annex_b)?, None)
                }
                Item::ParameterSets { .. } => return Err(Broken),
                Item::Frame(data) => (self.sets.observe(&data)?, Some(data)),
            };
            if seen.changed {
                self.awaiting_keyframe |= !seen.picture;
                if self.sets.complete() {
                    report(Content::VideoConfig(VideoConfig {
                        codec: self.codec,
                        parameter_sets: self.sets.annex_b(),
                    }));
                }
            }
            let Some(data) = frame.filter(|_| seen.picture && self.sets.complete()) else {
                continue;
            };
            chaser.picture_arrived(now, seen.keyframe);
            if self.awaiting_keyframe && !seen.keyframe {
                ask |= !mem::replace(&mut self.asked, true) && chaser.request(now);
                continue;
            }
            self.awaiting_keyframe = false;
            self.asked = false;
            report(Content::Video(VideoFrame {
                data,
                keyframe: seen.keyframe,
                received: now,
            }));
        }
        Ok(ask)
    }

    /// 取出画面流中的下一项；没有下一项时，记下余下的字节所属的记录开始到达的时刻。
    /// `taken` 是本次送入字节之前已取走的记录的条数。
    fn next_item(&mut self, now: Instant, taken: u64) -> Result<Option<Item>, Broken> {
        let item = self.decoder.poll()?;
        if item.is_none() {
            // 本次取走过记录时，余下的字节属于刚开始到达的一条；否则仍是此前未到齐的一条。
            let earlier = self.partial_since.filter(|_| self.decoder.taken() == taken);
            self.partial_since = (self.decoder.pending() > 0).then(|| earlier.unwrap_or(now));
        }
        Ok(item)
    }
}
