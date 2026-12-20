//! 声音与麦克风。
//!
//! 三条声音通道各承载一路正在播放的声音：媒体、播报各占一条，语音助手与通话共用语音通道，后开始的一路取代
//! 先前的一路。每一路开始时向车机声明格式，随后是逐包的 PCM，停止时通知车机；车机只读取停止的消息的包头，
//! 该消息没有正文。语音通道上的声音开始与停止时，另在命令通道上告知车机语音模块的状态：车机据此为它取得与
//! 放弃声音的焦点。
//!
//! 一条声音通道的连接上待发送的至多是一条消息，其余的在队列中等待。队列中的声音有上限，链路无法及时发送时
//! 丢弃最早的一包：短暂中断优于持续积压、声音越来越滞后。开始与停止的消息不丢弃。
//!
//! 车机失去声音的焦点时（例如它自身的其他声音来源开始播放），在命令通道上要求手机停止播放媒体的声音，
//! 重新取得时要求继续：二者向上层报告为媒体的声音当前不能或可以播放。
//!
//! 车机的麦克风由命令通道上的两条消息开关，录到的声音在语音通道上到达。车机的麦克风只提供一种格式
//! （见 [`crate::car::MICROPHONE`]）。

use alloc::collections::VecDeque;
use alloc::string::String;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio};
use box_model::endpoint::Feedback;
use box_types::Instant;
use bytes::{Bytes, BytesMut};

use crate::car::MICROPHONE;
use crate::message::{car as from_car, phone, Module, Pcm, Sound};
use crate::wire::Channel;

use super::{place, Live, Sink};

/// 一包声音的正文的字节数上限：车机拒绝不小于 100 KiB 的一包。超出的一段拆为几包。
const MOST_SOUND: usize = 64 * 1024;

/// 每个采样的位数。
const BITS: u32 = 16;

/// 承载声音的三条通道。
const TRACKS: [Channel; 3] = [Channel::Media, Channel::Guidance, Channel::Voice];

/// 一路声音所用的通道。
const fn channel_of(lane: Lane) -> Channel {
    match lane {
        Lane::Media => Channel::Media,
        Lane::Guidance => Channel::Guidance,
        Lane::Voice | Lane::Call => Channel::Voice,
    }
}

/// 声音通道在 [`Live::tracks`] 中的位置。
fn track(channel: Channel) -> usize {
    TRACKS
        .iter()
        .position(|track| *track == channel)
        .unwrap_or_default()
}

/// 在队列中等待的一条消息。
struct Queued {
    head: Bytes,
    body: Bytes,
    /// 是一包声音：链路无法及时发送时可以丢弃。
    sound: bool,
}

/// 一条声音通道的状态。
#[derive(Default)]
pub(super) struct Track {
    /// 正在该通道上播放的一路。
    owner: Option<Lane>,
    /// 等待交给该通道的连接的各条消息。
    queue: VecDeque<Queued>,
}

impl Track {
    fn sounds(&self) -> usize {
        self.queue.iter().filter(|queued| queued.sound).count()
    }

    pub(super) fn check(&self, most: usize) -> Result<(), String> {
        if self.sounds() > most {
            return Err(String::from("排队的声音超过了上限"));
        }
        Ok(())
    }
}

impl Sink {
    /// 把一条消息排入声音通道 `channel` 的队列。排队的声音已达上限时，丢弃其中最早的一包；
    /// 上限为零时声音一概不排入。
    fn line_up(&mut self, now: Instant, channel: Channel, id: u32, body: Bytes, sound: bool) {
        let heading = (channel, id, self.stamp(now));
        let most = self.settings.sound_backlog;
        let Live {
            tracks, secrecy, ..
        } = &mut self.live;
        let Some(track) = tracks
            .get_mut(track(channel))
            .filter(|_| !sound || most > 0)
        else {
            return;
        };
        if sound && track.sounds() >= most {
            let oldest = track.queue.iter().position(|queued| queued.sound);
            if let Some(oldest) = oldest {
                track.queue.remove(oldest);
            }
        }
        let sealed = self
            .pools
            .seal(secrecy.sealer(), core::slice::from_ref(&body));
        let body = sealed.unwrap_or(body);
        if let Some(head) = self.pools.head(heading, body.len()) {
            track.queue.push_back(Queued { head, body, sound });
        }
    }

    /// 声音通道 `channel` 的连接上没有待发送的内容时，把队列中的下一条消息交给它。
    pub(super) fn play(&mut self, channel: Channel) {
        let Live { conns, tracks, .. } = &mut self.live;
        let conn = conns.get_mut(place(channel)).and_then(Option::as_mut);
        let (Some(conn), Some(track)) = (conn, tracks.get_mut(track(channel))) else {
            return;
        };
        if conn.outbox.is_empty() {
            if let Some(queued) = track.queue.pop_front() {
                conn.outbox.push(queued.head);
                conn.outbox.push(queued.body);
            }
        }
    }

    /// 在命令通道上告知车机某个模块的状态。
    fn tell_module(&mut self, now: Instant, module: u32, status: u32) {
        let body = Module::encode_list(&[Module { module, status }]);
        self.send(now, Channel::Command, phone::MODULES, body);
    }

    /// 通道上正在播放的一路开始或停止时，告知车机相应模块的状态。播报没有相应的模块。
    fn tell_playing(&mut self, now: Instant, channel: Channel, playing: bool) {
        let module = match channel {
            Channel::Media => Module::MUSIC,
            Channel::Voice => Module::VOICE,
            _ => return,
        };
        let status = if playing {
            Module::RUNNING
        } else {
            Module::IDLE
        };
        self.tell_module(now, module, status);
    }

    /// 一路声音开始：向车机声明格式。该通道上另有一路正在播放时，先停止原有的一路。
    pub(super) fn sound_start(&mut self, now: Instant, lane: Lane, format: Format) {
        let channel = channel_of(lane);
        let Some(ids) = Sound::on(channel) else {
            return;
        };
        let playing = self
            .live
            .tracks
            .get(track(channel))
            .and_then(|track| track.owner);
        if playing.is_some() {
            self.line_up(now, channel, ids.stop, Bytes::new(), false);
        } else {
            self.tell_playing(now, channel, true);
        }
        let declared = Pcm {
            sample_rate: format.sample_rate,
            channels: u32::from(format.channels),
            bits: BITS,
        };
        self.line_up(now, channel, ids.start, declared.encode(), false);
        if let Some(track) = self.live.tracks.get_mut(track(channel)) {
            track.owner = Some(lane);
        }
    }

    /// 一段声音。该路不是其通道上正在播放的一路时不发送。
    pub(super) fn sound(&mut self, now: Instant, frame: AudioFrame) {
        let channel = channel_of(frame.lane);
        let owner = self
            .live
            .tracks
            .get(track(channel))
            .and_then(|track| track.owner);
        let (Some(ids), true) = (Sound::on(channel), owner == Some(frame.lane)) else {
            return;
        };
        let mut rest = frame.data;
        while !rest.is_empty() {
            let piece = rest.split_to(rest.len().min(MOST_SOUND));
            self.line_up(now, channel, ids.data, piece, true);
        }
    }

    /// 一路声音停止。该路不是其通道上正在播放的一路时不予理会。
    pub(super) fn sound_stop(&mut self, now: Instant, lane: Lane) {
        let channel = channel_of(lane);
        let slot = self.live.tracks.get_mut(track(channel));
        let owned = slot.is_some_and(|track| track.owner == Some(lane));
        let (Some(ids), true) = (Sound::on(channel), owned) else {
            return;
        };
        if let Some(track) = self.live.tracks.get_mut(track(channel)) {
            track.owner = None;
        }
        self.line_up(now, channel, ids.stop, Bytes::new(), false);
        self.tell_playing(now, channel, false);
    }

    /// 停止 `changed` 所指的各路中正在播放的声音。
    pub(super) fn hush(&mut self, now: Instant, changed: impl Fn(Lane) -> bool) {
        for lane in Lane::ALL {
            if changed(lane) {
                self.sound_stop(now, lane);
            }
        }
    }

    /// 车机要求停止或继续播放媒体的声音：与此前不同时，向上层报告媒体的声音当前能否播放。
    pub(super) fn media_output(&mut self, available: bool) {
        if self.live.media_refused == available {
            self.live.media_refused = !available;
            self.feedback(Feedback::AudioOutput {
                lane: Lane::Media,
                available,
            });
        }
    }

    /// 手机需要使用车机的麦克风：要求车机开始录音。车机的麦克风无法提供的格式不要求；已在录音时不重复要求。
    pub(super) fn record(&mut self, now: Instant, format: Format) {
        let able = self.live.car.microphone() && format == MICROPHONE;
        if able && !self.live.recording && self.live.has(Channel::Command) {
            self.live.recording = true;
            self.send(now, Channel::Command, phone::MICROPHONE_START, Bytes::new());
        }
    }

    /// 手机不再使用车机的麦克风：正在录音时，要求车机停止。
    pub(super) fn stop_recording(&mut self, now: Instant) {
        if core::mem::take(&mut self.live.recording) {
            self.send(now, Channel::Command, phone::MICROPHONE_END, Bytes::new());
        }
    }

    /// 语音通道上车机发来一条消息：录音期间，麦克风的声音向上层交付。
    pub(super) fn heard(&mut self, now: Instant, id: u32, body: BytesMut) {
        if id == from_car::MICROPHONE && self.live.recording && !body.is_empty() {
            self.feedback(Feedback::Microphone(MicrophoneAudio {
                data: body.freeze(),
                received: now,
            }));
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use alloc::string::String;

    use super::*;

    fn queued(sound: bool) -> Queued {
        Queued {
            head: Bytes::new(),
            body: Bytes::new(),
            sound,
        }
    }

    /// 排队的声音比上限 `most` 多一包的声音通道。
    pub(in crate::sink) fn overfull(most: usize) -> Track {
        Track {
            owner: Some(Lane::Media),
            queue: (0..=most).map(|_| queued(true)).collect(),
        }
    }

    #[test]
    fn sounds_up_to_the_limit_pass_and_one_more_does_not() {
        let mut track = overfull(4);
        assert_eq!(track.check(5), Ok(()));
        assert_eq!(track.check(4), Err(String::from("排队的声音超过了上限")));

        // 开始与停止的消息不计入上限。
        track.queue = (0..9).map(|index| queued(index < 4)).collect();
        assert_eq!(track.check(4), Ok(()));
    }
}
