//! 一次呼叫：一条通过验证的控制连接，及其名下的事件连接、画面流、各路声音、麦克风与时间同步。
//!
//! 呼叫只记录与处理属于它的内容，不向下层提出要求，也不向上层报告：需要关闭的连接与需要报告的内容
//! 交还给调用方（[`Aftermath`]），需要发送的数据报作为返回值给出。

use alloc::vec::Vec;
use core::mem;
use core::net::SocketAddr;

use audio_coding::{Decoder, Encoder};
use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::endpoint::{Content, Feedback};
use box_model::input::{Input as Entered, Key, Ratio, Touch};
use box_model::video::{Codec, Size};
use box_types::datagram;
use box_types::stream::ConnId;
use box_types::{Instant, Pool, Segments};
use bytes::{Bytes, BytesMut};

use crate::audio;
use crate::control::Asked;
use crate::events::{self, Events};
use crate::hid::{self, CONTACTS};
use crate::info::Profile;
use crate::keyframes::Chaser;
use crate::pairing::verify::Verified;
use crate::pairing::Shared;
use crate::plist::Value;
use crate::streams::{self, Closing, Heard, Kind, Microphone, Opened, Setup, Stream};
use crate::timing::{self, Clock, Stamp};
use crate::touch::Contacts;

use super::viewing::{Broken, Viewing};
use super::{sound_ports, EVENTS, SCREEN, TIMING};

/// 存放声音的池中每个块的容量：可以容纳若干包解码之后的声音与麦克风声音的包。
const SOUND_BLOCK: usize = 64 * 1024;

/// 事件端口上已建立的连接。
pub(super) struct Channel {
    pub(super) id: ConnId,
    pub(super) events: Events,
    pub(super) outbox: Segments,
}

/// 手机请求打开的画面流。
pub(super) struct Picture {
    /// 流的编号，画面的密钥由它派生。
    pub(super) connection: u64,
    /// 计划中的编码方式。
    pub(super) codec: Codec,
    pub(super) viewing: Option<Viewing>,
}

/// 一次呼叫：一条通过验证的控制连接，及其名下的连接。
pub(super) struct Call {
    pub(super) control: ConnId,
    /// 手机的地址，即控制连接的对端地址。
    phone: SocketAddr,
    /// 手机的标识，验证时由手机给出。
    owner: Vec<u8>,
    shared: Shared,
    /// 该呼叫名下的连接上最近一次有字节到达的时刻；尚无字节到达时为呼叫建立的时刻。
    pub(super) heard: Instant,
    /// 该呼叫的手机取代了另一部手机：在该时刻之前不被另一部手机取代。
    pub(super) tenure: Option<Instant>,
    /// 呼叫建立的时刻。
    pub(super) since: Instant,
    pub(super) events: Option<Channel>,
    pub(super) screen: Option<Picture>,
    /// 须按计划应答、而计划尚未下达的请求。
    pub(super) held: Option<Asked>,
    /// 触控屏上各触点的当前状态。
    contacts: Contacts,
    /// 事件连接断开时仍有手指处于按下状态：下一条事件连接上首先发送的、所有触点均已抬起的报告。
    pub(super) lifted: Option<[u8; 6 * CONTACTS]>,
    pub(super) chaser: Chaser,
    /// 需要向手机请求一个关键帧，但没有可用的事件连接。
    pub(super) keyframe_owed: bool,
    pub(super) clock: Clock,
    /// 手机给出了它的时间同步端口：每隔一段时间向该端口询问一次时间。
    probing: Option<Probing>,
    /// 手机已打开的各路声音，每种流至多一路，按打开的顺序排列。
    pub(super) sounds: Vec<Sound>,
    /// 各路声音当前由哪一种流出声。
    pub(super) sounding: PerLane<Option<Kind>>,
    /// 手机正在请求车机麦克风的声音。
    pub(super) uplink: Option<Uplink>,
    /// 上层已知手机正以该格式使用麦克风。
    pub(super) listening: Option<Format>,
    /// 当前呼叫中已向手机发送过接管主声音的命令。
    pub(super) took: bool,
    /// 解码所得的一包采样的存放处，每包重复使用。
    decoded: Vec<u8>,
    /// 解码之后向上层交付的声音与发送给手机的麦克风声音的包取自其中。
    pool: Pool,
}

/// 手机已打开的一路声音。
pub(super) struct Sound {
    pub(super) kind: Kind,
    pub(super) lane: Lane,
    /// 流的编号。
    pub(super) connection: u64,
    /// 手机指定的格式。
    pub(super) wire: audio::Format,
    /// 该路声音向上层交付时所用的格式，即计划中该路的格式：手机指定的格式未经压缩且与之相同，
    /// 或手机指定的格式是 Opus 且可以解码为它时才有。
    pub(super) forward: Option<Format>,
    /// 手机指定的格式是 Opus 且该路向上层交付时：把各包解码为 `forward` 的解码器。
    pub(super) decoder: Option<Decoder>,
    pub(super) receiver: audio::Receiver,
    /// 最近接收的一包的时间戳。
    pub(super) heard: Option<u32>,
    /// 手机打开该路时请求麦克风的声音，而车机的麦克风没有可以按手机指定的格式送回的声音。
    pub(super) refused: bool,
}

/// 把车机麦克风的声音发送给手机。
pub(super) struct Uplink {
    /// 手机提出请求时所用的流的种类。
    pub(super) kind: Kind,
    /// 手机接收麦克风声音的端口。
    pub(super) to: SocketAddr,
    /// 向上层索取的麦克风声音的格式。
    pub(super) format: Format,
    pub(super) sender: audio::Sender,
    /// 手机指定的格式是 Opus 时：编码的一侧。
    pub(super) coding: Option<Coding>,
    /// 手机指定的格式未经压缩、且指定了每包的采样帧数时：分包的一侧。
    pub(super) packing: Option<Packing>,
    /// 已有麦克风的声音发送给手机。
    pub(super) sent: bool,
}

/// 把未压缩的麦克风声音按手机指定的每包采样帧数分包：上层交来的声音长短不一，每满一包发送一次。
pub(super) struct Packing {
    /// 一包的字节数。
    each: usize,
    /// 尚不足一包的采样。
    pub(super) pending: Vec<u8>,
}

impl Packing {
    /// 把 `format` 的声音分为每包 `frames` 个采样帧。一包超出 [`audio::MOST_PAYLOAD`] 时没有。
    pub(super) fn new(format: Format, frames: u32) -> Option<Packing> {
        let frame = 2 * usize::from(format.channels);
        let each = usize::try_from(frames).ok()?.checked_mul(frame)?;
        let fits = (1..=audio::MOST_PAYLOAD).contains(&each);
        fits.then(|| Packing {
            each,
            pending: Vec::with_capacity(each),
        })
    }
}

/// 把麦克风的声音编码为 Opus：上层交来的声音长短不一，每满一包编码一次。
pub(super) struct Coding {
    encoder: Encoder,
    /// 尚不足一包的采样。
    pub(super) pending: Vec<u8>,
    /// 编码所得的一包的存放处。
    packet: Vec<u8>,
    /// 一包在时间戳上所占的采样帧数，按手机指定的采样率计。
    step: u32,
}

impl Coding {
    /// 把 `format` 的声音编码为手机指定的采样率为 `wire_rate` 的 Opus。没有接受该格式的编码器时没有。
    pub(super) fn new(format: Format, wire_rate: u32) -> Option<Coding> {
        let bitrate = audio::opus_bitrate(wire_rate);
        let encoder = Encoder::new(format.sample_rate, format.channels, bitrate)?;
        Some(Coding {
            pending: Vec::with_capacity(encoder.frame_bytes()),
            packet: Vec::with_capacity(audio_coding::MOST_PACKET),
            step: audio_coding::frames_per_packet(wire_rate),
            encoder,
        })
    }
}

/// 事件连接建立后首先发送的内容：车机当前的昼夜模式，以及是否持有主声音。
#[derive(Clone, Copy)]
pub(super) struct Greeting {
    pub(super) night: bool,
    pub(super) main_audio_taken: bool,
}

/// 处理一件事附带产生的动作：需要关闭的连接，以及需要向上层报告的内容。
#[derive(Default)]
pub(super) struct Aftermath {
    pub(super) closing: Vec<ConnId>,
    pub(super) said: Vec<Content>,
}

/// 向手机询问时间。
struct Probing {
    /// 手机的时间同步端口。
    peer: SocketAddr,
    /// 下一次询问的时刻。
    next: Instant,
}

impl Call {
    /// `phone` 是控制连接对端的地址，`epoch` 是单调时刻的起点对应的时刻。
    /// `from` 为控制连接的对端地址，`now` 为呼叫建立的时刻，`epoch` 为时钟的起点。
    pub(super) fn new(
        control: ConnId,
        from: SocketAddr,
        verified: Verified,
        now: Instant,
        epoch: Stamp,
    ) -> Self {
        Call {
            control,
            phone: from,
            owner: verified.phone,
            shared: verified.shared,
            heard: now,
            tenure: None,
            since: now,
            events: None,
            screen: None,
            held: None,
            contacts: Contacts::new(),
            lifted: None,
            chaser: Chaser::new(),
            keyframe_owed: false,
            clock: Clock::new(epoch, Instant::ORIGIN),
            probing: None,
            sounds: Vec::new(),
            sounding: PerLane::default(),
            uplink: None,
            listening: None,
            took: false,
            decoded: Vec::new(),
            pool: Pool::new(SOUND_BLOCK),
        }
    }

    /// 手机的地址。
    pub(super) fn address(&self) -> SocketAddr {
        self.phone
    }

    /// 该呼叫所属的手机的标识。
    pub(super) fn owner(&self) -> &[u8] {
        &self.owner
    }

    /// 该呼叫是否属于标识为 `phone` 的手机。
    pub(super) fn belongs_to(&self, phone: &[u8]) -> bool {
        self.owner == phone
    }

    /// `conn` 是否为该呼叫名下的连接。
    pub(super) fn owns(&self, conn: ConnId) -> bool {
        self.control == conn || self.streams().any(|id| id == conn)
    }

    /// 手机请求打开一路声音：关闭同种流先前打开的一路，记录新的一路，给出应答。手机指定的格式无法识别时不打开。
    /// 手机明确声明不再在该种流上请求麦克风的声音时，无论该路能否打开均予执行。
    fn open_sound(
        &mut self,
        asked: &streams::Audio,
        profile: &Profile,
        aftermath: &mut Aftermath,
    ) -> Option<Value> {
        if asked.withdraws_microphone {
            self.uplink.take_if(|uplink| uplink.kind == asked.kind);
            for sound in &mut self.sounds {
                sound.refused &= sound.kind != asked.kind;
            }
        }
        let wire = asked.format?;
        self.close_sound(asked.kind, aftermath);
        let lane = asked.lane();
        let planned = *profile.audio.get(lane);
        let plain = Format {
            sample_rate: wire.sample_rate,
            channels: wire.channels,
        };
        let connection = asked.connection_id();
        let spoken = asked.microphone.and_then(|port| {
            let spoken = match wire.codec {
                audio::Codec::Pcm => Some((plain, None)),
                audio::Codec::Opus => speaking(planned, profile, wire),
                audio::Codec::AacLc => None,
            };
            let usable = |(format, _): &(Format, _)| profile.microphone.contains(format);
            Some((port, spoken.filter(usable)?))
        });
        let refused = asked.microphone.is_some() && spoken.is_none();
        if let Some((port, (format, coding))) = spoken {
            let mut to = self.phone;
            to.set_port(port);
            // 每包的采样帧数只用于未压缩的声音：Opus 固定为每包 20 毫秒。
            let stated = asked.frames_per_packet.filter(|_| coding.is_none());
            self.uplink = Some(Uplink {
                kind: asked.kind,
                to,
                format,
                sender: audio::Sender::microphone(self.shared.as_bytes(), connection),
                coding,
                packing: stated.and_then(|frames| Packing::new(format, frames)),
                sent: false,
            });
        }
        let decoder = match (wire.codec, planned) {
            (audio::Codec::Opus, Some(planned)) => {
                Decoder::new(planned.sample_rate, planned.channels)
            }
            _ => None,
        };
        let forward = match wire.codec {
            audio::Codec::Pcm => planned.filter(|planned| *planned == plain),
            audio::Codec::Opus => planned.filter(|_| decoder.is_some()),
            audio::Codec::AacLc => None,
        };
        self.sounds.push(Sound {
            kind: asked.kind,
            lane,
            connection,
            wire,
            forward,
            decoder,
            receiver: audio::Receiver::new(self.shared.as_bytes(), connection),
            heard: None,
            refused,
        });
        let (data, control) = sound_ports(asked.kind);
        Some(streams::audio_reply(asked, data, control))
    }

    /// 关闭一种流的声音。该路正在出声时，报告该路停止；手机正在该路上请求麦克风时，撤销该请求。
    fn close_sound(&mut self, kind: Kind, aftermath: &mut Aftermath) {
        let Some(at) = self.sounds.iter().position(|sound| sound.kind == kind) else {
            return;
        };
        let sound = self.sounds.remove(at);
        self.uplink.take_if(|uplink| uplink.kind == kind);
        let owner = self.sounding.get_mut(sound.lane);
        if owner.take_if(|owner| *owner == kind).is_some() {
            let lane = sound.lane;
            aftermath.said.push(Content::AudioStop { lane });
        }
    }

    /// 手机对麦克风的请求与上层已知的状态不一致时：上层已知手机正在使用麦克风的，报告停止使用；
    /// 手机此刻正在请求的，按它请求的格式报告开始使用。请求的格式更换时，二者相继报告。
    pub(super) fn tell_microphone(&mut self, aftermath: &mut Aftermath) {
        let wanted = self.uplink.as_ref().map(|uplink| uplink.format);
        if wanted == self.listening {
            return;
        }
        if self.listening.is_some() {
            aftermath.said.push(Content::MicrophoneClose);
        }
        if let Some(format) = wanted {
            aftermath.said.push(Content::MicrophoneOpen { format });
        }
        self.listening = wanted;
    }

    /// 车机麦克风的一段声音（低字节在前）：封装为发送给手机的包，逐包交给 `send`。没有任何一路在请求，
    /// 或数据不是整数个采样帧时，不封装。
    ///
    /// 手机指定的格式未经压缩时，一段声音封装为一包；手机指定了每包的采样帧数时，每满一包封装一次，
    /// 余下的留待下一段到达。手机指定的格式是 Opus 时，每满一包的采样编码为一包，余下的同样留待下一段。
    pub(super) fn speak(&mut self, voice: &[u8], mut send: impl FnMut(datagram::Request)) {
        let Some(uplink) = self.uplink.as_mut() else {
            return;
        };
        let whole = 2 * usize::from(uplink.format.channels);
        if whole == 0 || !voice.len().is_multiple_of(whole) {
            return;
        }
        let (port, to) = (sound_ports(uplink.kind).0, uplink.to);
        let Uplink {
            format,
            sender,
            coding,
            packing,
            sent,
            ..
        } = uplink;
        let pool = &mut self.pool;
        let mut packed = |packet: Option<BytesMut>| {
            if let Some(packet) = packet {
                let payload = packet.freeze();
                send(datagram::Request::Send { port, to, payload });
                *sent = true;
            }
        };
        let Some(coding) = coding else {
            let mut sealed = |samples: &[u8]| {
                let out = pool.reserve(audio::SMALLEST + samples.len());
                packed(sender.seal_samples(samples, format.channels, out));
            };
            let Some(packing) = packing else {
                return sealed(voice);
            };
            let Packing { each, pending } = packing;
            pending.extend_from_slice(voice);
            let mut packets = pending.chunks_exact(*each);
            (&mut packets).for_each(&mut sealed);
            let packed = pending.len() - packets.remainder().len();
            pending.drain(..packed);
            return;
        };
        let Coding {
            encoder,
            pending,
            packet,
            step,
        } = coding;
        pending.extend_from_slice(voice);
        let each = encoder.frame_bytes().max(whole);
        let mut packets = pending.chunks_exact(each);
        for samples in &mut packets {
            packet.clear();
            if encoder.encode(samples, packet).is_some() {
                let out = pool.reserve(audio::SMALLEST + packet.len());
                packed(sender.seal(packet, *step, out));
            }
        }
        let coded = pending.len() - packets.remainder().len();
        pending.drain(..coded);
    }

    /// 一种声音流的数据端口上收到一包：解密，需要向上层交付的交给 `report`。
    ///
    /// 未压缩的声音在数据报所在的内存中原地解密、原地转换字节序，交付的是其中的一段；
    /// Opus 的声音解码之后复制到池中交付。
    pub(super) fn sounded(
        &mut self,
        now: Instant,
        kind: Kind,
        from: SocketAddr,
        datagram: BytesMut,
        mut report: impl FnMut(Content),
    ) {
        let sound = self.sounds.iter_mut().find(|sound| sound.kind == kind);
        let Some(sound) = sound.filter(|_| from.ip() == self.phone.ip()) else {
            return;
        };
        let Ok(packet) = sound.receiver.open(datagram) else {
            return;
        };
        let newer = |last: u32| packet.timestamp.wrapping_sub(last).cast_signed() > 0;
        if !sound.heard.is_none_or(newer) {
            return;
        }
        sound.heard = Some(packet.timestamp);
        let Some(format) = sound.forward.filter(|_| !packet.payload.is_empty()) else {
            return;
        };
        let lane = sound.lane;
        let owner = self.sounding.get_mut(lane);
        if owner.is_some_and(|owner| owner != kind) {
            return;
        }
        let data = match &mut sound.decoder {
            Some(decoder) => {
                self.decoded.clear();
                if decoder.decode(&packet.payload, &mut self.decoded).is_err() {
                    return;
                }
                self.pool.copy(&self.decoded)
            }
            None => {
                let mut samples = packet.payload;
                if !audio::swap_byte_order(&mut samples, format.channels) {
                    return;
                }
                samples.freeze()
            }
        };
        if owner.replace(kind).is_none() {
            report(Content::AudioStart { lane, format });
        }
        report(Content::Audio(AudioFrame {
            lane,
            data,
            received: now,
        }));
    }

    /// 各路声音的近况，按打开的顺序排列。
    pub(super) fn heard(&self) -> Vec<Heard> {
        let heard = |sound: &Sound| Heard {
            kind: sound.kind,
            sample_rate: sound.wire.sample_rate,
            connection: sound.connection,
            sample_time: sound.heard,
        };
        self.sounds.iter().map(heard).collect()
    }

    /// 手机已打开的各路声音，按打开的顺序排列。
    pub(super) fn opened(&self) -> impl Iterator<Item = Opened> + '_ {
        let asking = |kind: Kind| self.uplink.as_ref().filter(|uplink| uplink.kind == kind);
        self.sounds.iter().map(move |sound| Opened {
            kind: sound.kind,
            lane: sound.lane,
            wire: sound.wire,
            forward: sound.forward,
            microphone: match asking(sound.kind) {
                Some(uplink) => Microphone::Asked(uplink.format),
                None if sound.refused => Microphone::Unusable,
                None => Microphone::Unasked,
            },
            arrived: sound.heard.is_some(),
            delivered: *self.sounding.get(sound.lane) == Some(sound.kind),
            returned: asking(sound.kind).is_some_and(|uplink| uplink.sent),
        })
    }

    /// 每种流至多打开一路；正在出声的每一路声音都由一路已打开、对应该路且向上层交付的流占用。
    pub(super) fn sounds_agree(&self) -> bool {
        let open = |kind: Kind| self.sounds.iter().filter(move |sound| sound.kind == kind);
        let owned = |lane: Lane| match self.sounding.get(lane) {
            Some(owner) => open(*owner).any(|sound| sound.lane == lane && sound.forward.is_some()),
            None => true,
        };
        Kind::ALL.into_iter().all(|kind| open(kind).count() <= 1)
            && Lane::ALL.into_iter().all(owned)
    }

    /// 手机请求麦克风所用的流处于打开状态，其上的请求不是未获接受的；上层已知的请求状态与手机的请求状态一致。
    pub(super) fn microphone_agrees(&self) -> bool {
        let asked = |uplink: &Uplink| self.sounds.iter().find(|sound| sound.kind == uplink.kind);
        let open = |uplink: &Uplink| asked(uplink).is_some_and(|sound| !sound.refused);
        let wanted = self.uplink.as_ref().map(|uplink| uplink.format);
        wanted == self.listening && self.uplink.as_ref().is_none_or(open)
    }

    /// 一路声音有解码器，当且仅当手机指定的格式是 Opus 且该路向上层交付；麦克风有编码的一侧，当且仅当
    /// 手机在其上请求麦克风的一路指定的格式是 Opus，此时留待下一段的采样不足一包。麦克风有分包的一侧时
    /// 没有编码的一侧，留待下一段的采样同样不足一包。
    pub(super) fn coding_agrees(&self) -> bool {
        let opus = |sound: &Sound| sound.wire.codec == audio::Codec::Opus;
        let decoded =
            |sound: &Sound| sound.decoder.is_some() == (opus(sound) && sound.forward.is_some());
        let coded = |uplink: &Uplink| {
            let asked = self.sounds.iter().find(|sound| sound.kind == uplink.kind);
            let coding = uplink.coding.as_ref();
            let short = |coding: &Coding| coding.pending.len() < coding.encoder.frame_bytes();
            let packed =
                |packing: &Packing| coding.is_none() && packing.pending.len() < packing.each;
            asked.is_none_or(|sound| opus(sound) == coding.is_some())
                && coding.is_none_or(short)
                && uplink.packing.as_ref().is_none_or(packed)
        };
        self.sounds.iter().all(decoded) && self.uplink.as_ref().is_none_or(coded)
    }

    /// 呼叫结束时需要向上层报告的内容：正在出声的各路停止，手机正在使用麦克风时报告停止使用。
    pub(super) fn farewell(&self) -> Vec<Content> {
        let sounding = |lane: &Lane| self.sounding.get(*lane).is_some();
        let stopped = Lane::ALL.into_iter().filter(sounding);
        let stopped = stopped.map(|lane| Content::AudioStop { lane });
        let closed = self.listening.map(|_| Content::MicrophoneClose);
        stopped.chain(closed).collect()
    }

    /// 手机关闭若干路流，或全部流。
    pub(super) fn teardown(&mut self, closing: Closing, aftermath: &mut Aftermath) {
        let (screen, kinds) = match closing {
            Closing::Everything => (true, Vec::from(Kind::ALL)),
            Closing::These { screen, audio } => (screen, audio),
        };
        if screen {
            aftermath.closing.extend(self.hide());
        }
        for kind in kinds {
            self.close_sound(kind, aftermath);
        }
    }

    /// 手机在建立会话时给出了它的时间同步端口（没有时为零）：自此向该端口询问时间；没有时不询问。
    fn probe_at(&mut self, now: Instant, port: u16) {
        let mut peer = self.phone;
        peer.set_port(port);
        self.probing = (port != 0).then_some(Probing { peer, next: now });
    }

    /// 到达向手机询问时间的时刻：给出需要发送的报文，并确定下一次询问的时刻。
    pub(super) fn probe(&mut self, now: Instant) -> Option<datagram::Request> {
        let probing = self.probing.as_mut();
        let probing = probing.filter(|probing| now >= probing.next)?;
        probing.next = now + timing::INTERVAL;
        Some(datagram::Request::Send {
            port: TIMING,
            to: probing.peer,
            payload: Bytes::copy_from_slice(&self.clock.ask(now)),
        })
    }

    /// 时间同步端口上收到一份报文。不是来自当前呼叫的手机时不处理；手机给出过时间同步端口的，只处理来自该端口的报文。
    /// 报文是手机对时间的询问时，给出应答。
    pub(super) fn timed(
        &mut self,
        now: Instant,
        from: SocketAddr,
        payload: &[u8],
    ) -> Option<datagram::Request> {
        let named = self.probing.as_ref().map(|probing| probing.peer.port());
        if from.ip() != self.phone.ip() || named.is_some_and(|port| port != from.port()) {
            return None;
        }
        let answer = self.clock.receive(now, payload)?;
        Some(datagram::Request::Send {
            port: TIMING,
            to: from,
            payload: Bytes::copy_from_slice(&answer),
        })
    }

    /// 最迟需要被再次唤醒的时刻：需要再次请求关键帧，需要再次向手机询问时间，或画面流中的一条记录应当到齐。
    pub(super) fn next_wake(&self) -> Option<Instant> {
        let probing = self.probing.as_ref().map(|probing| probing.next);
        let record = self.viewing().and_then(Viewing::deadline);
        [self.chaser.next_wake(), probing, record]
            .into_iter()
            .flatten()
            .min()
    }

    /// 事件端口上建立了一条连接，给出被它取代的连接。昼夜模式与待发送的内容首先在该连接上发送。
    pub(super) fn attach_events(&mut self, conn: ConnId, greeting: Greeting) -> Option<ConnId> {
        let earlier = self.detach_events();
        let taken = greeting.main_audio_taken;
        let mut events = Events::new(self.shared.as_bytes(), greeting.night, taken);
        let untaken = self.took && !taken;
        let untaken = if untaken {
            events.main_audio(false)
        } else {
            Ok(())
        };
        self.took |= taken;
        let lifted = self.lifted.take();
        let lifted = lifted.map_or(Ok(()), |report| events.released(&report));
        let keyframe = mem::take(&mut self.keyframe_owed);
        let keyframe = if keyframe { events.keyframe() } else { Ok(()) };
        // 新建的通道可以容纳这几条命令。
        debug_assert!(untaken.and(lifted).and(keyframe).is_ok());
        self.events = Some(Channel {
            id: conn,
            events,
            outbox: Segments::new(),
        });
        earlier
    }

    /// 事件连接已断开，给出该连接。仍处于按下状态的手指作废，并记录下一条事件连接上需要发送其抬起的报告。
    pub(super) fn detach_events(&mut self) -> Option<ConnId> {
        let channel = self.events.take()?;
        self.lifted = self.contacts.cancel_all();
        Some(channel.id)
    }

    /// 画面端口上建立了一条连接，给出被它取代的连接；当前呼叫未打开画面流时给出该连接本身。
    pub(super) fn attach_viewing(&mut self, conn: ConnId, now: Instant) -> Option<ConnId> {
        let earlier = self.detach_viewing();
        let Some(picture) = &mut self.screen else {
            return Some(conn);
        };
        let viewing = Viewing::new(conn, &self.shared, picture.connection, picture.codec);
        picture.viewing = Some(viewing);
        self.chaser.video_started(now);
        earlier
    }

    /// 画面连接已断开，给出该连接。
    pub(super) fn detach_viewing(&mut self) -> Option<ConnId> {
        let viewing = self.screen.as_mut()?.viewing.take()?;
        self.chaser.video_stopped();
        Some(viewing.id)
    }

    /// 在事件连接上发送一项内容。没有事件连接时不发送。
    pub(super) fn say(
        &mut self,
        say: impl FnOnce(&mut Events) -> Result<(), events::Failure>,
    ) -> Result<(), events::Failure> {
        match &mut self.events {
            Some(channel) => say(&mut channel.events),
            None => Ok(()),
        }
    }

    /// 向手机请求一个关键帧。没有事件连接时记为待发送。
    fn ask_keyframe(&mut self) -> Result<(), events::Failure> {
        self.keyframe_owed = self.events.is_none();
        self.say(Events::keyframe)
    }

    /// 向手机发送接管或归还主声音的命令。没有事件连接时不发送：事件连接建立时会发送应发送的命令。
    pub(super) fn main_audio(&mut self, taken: bool) -> Result<(), events::Failure> {
        self.took |= taken && self.events.is_some();
        self.say(|events| events.main_audio(taken))
    }

    /// 到达唤醒时刻的处理：画面流中的一条记录逾期未到齐时报错；需要再次向手机请求关键帧时，发出请求。
    pub(super) fn advance(&mut self, now: Instant) -> Result<(), Broken> {
        let overdue = |viewing: &Viewing| viewing.deadline().is_some_and(|by| now >= by);
        if self.viewing().is_some_and(overdue) {
            return Err(Broken);
        }
        if self.chaser.tick(now) {
            self.ask_keyframe().map_err(|_| Broken)?;
        }
        Ok(())
    }

    /// 车机上一根手指的一次变化：位置按画面尺寸换算为像素，记入触点状态，并报告给手机。
    /// 没有事件连接时无法发送：该手指作废。
    fn touched(&mut self, touch: Touch, size: Size) -> Result<(), events::Failure> {
        let along = |ratio: Ratio, extent: u16| {
            u16::try_from(ratio.on(u32::from(extent))).unwrap_or(u16::MAX)
        };
        let (x, y) = (
            along(touch.point.x, size.width),
            along(touch.point.y, size.height),
        );
        let Some(channel) = &mut self.events else {
            self.contacts.apply(touch.pointer, x, y, touch.phase, false);
            self.contacts.cancel_all();
            return Ok(());
        };
        let replaceable = channel.events.last_is_a_move();
        let update = self
            .contacts
            .apply(touch.pointer, x, y, touch.phase, replaceable);
        update.map_or(Ok(()), |update| channel.events.touched(&update))
    }

    /// 把车机的一项回馈发送给手机。
    pub(super) fn feedback(
        &mut self,
        now: Instant,
        feedback: Feedback,
        size: Size,
    ) -> Result<(), events::Failure> {
        match feedback {
            Feedback::Input(Entered::Touch(touch)) => self.touched(touch, size),
            Feedback::Input(Entered::Key {
                key: Key::Voice,
                pressed,
            }) => self.say(|events| events.siri(pressed)),
            Feedback::Input(Entered::Key { key, pressed: true }) => {
                let click = hid::click(key);
                click.map_or(Ok(()), |click| self.say(|events| events.clicked(click)))
            }
            Feedback::Input(Entered::Rotary(turn)) => {
                self.say(|events| events.clicked(hid::turned(turn)))
            }
            Feedback::KeyframeNeeded if self.chaser.request(now) => self.ask_keyframe(),
            _ => Ok(()),
        }
    }

    /// 画面端口上已建立的连接。
    pub(super) fn viewing(&self) -> Option<&Viewing> {
        self.screen.as_ref()?.viewing.as_ref()
    }

    /// 事件端口、画面端口上已建立的连接。
    pub(super) fn streams(&self) -> impl Iterator<Item = ConnId> + '_ {
        let events = self.events.as_ref().map(|channel| channel.id);
        let viewing = self.viewing().map(|viewing| viewing.id);
        events.into_iter().chain(viewing)
    }

    /// 事件连接或画面连接上收到字节：画面解析为内容后逐项交给 `report`。返回这些字节是否符合协议。
    pub(super) fn received(
        &mut self,
        now: Instant,
        conn: ConnId,
        bytes: BytesMut,
        report: impl FnMut(Content),
    ) -> bool {
        if let Some(channel) = self.events.as_mut().filter(|channel| channel.id == conn) {
            return channel.events.receive(bytes).is_ok();
        }
        let viewing = self.screen.as_mut();
        let viewing = viewing.and_then(|picture| picture.viewing.as_mut());
        let Some(viewing) = viewing.filter(|viewing| viewing.id == conn) else {
            return true;
        };
        viewing.decoder.push(bytes);
        match viewing.drain(now, &mut self.chaser, report) {
            Ok(ask) => !ask || self.ask_keyframe().is_ok(),
            Err(Broken) => false,
        }
    }

    /// 关闭画面流，给出其已建立的连接。
    fn hide(&mut self) -> Option<ConnId> {
        let viewing = self.detach_viewing();
        self.screen = None;
        viewing
    }

    /// 手机请求建立会话或打开若干路流：予以记录，给出应答。
    pub(super) fn setup(
        &mut self,
        now: Instant,
        request: &Value,
        profile: &Profile,
        aftermath: &mut Aftermath,
    ) -> Value {
        match streams::read(request) {
            None => Value::dict([]),
            Some(Setup::Session {
                timing_port,
                proposed,
            }) => {
                self.probe_at(now, timing_port);
                let features =
                    streams::enabled_features(codec_of(profile), profile.size, proposed.as_deref());
                streams::session_reply(EVENTS, TIMING, &features)
            }
            Some(Setup::Streams(asked)) => {
                let mut replies = Vec::new();
                for stream in asked {
                    match stream {
                        Stream::Screen { connection } => {
                            aftermath.closing.extend(self.hide());
                            self.screen = Some(Picture {
                                connection,
                                codec: codec_of(profile),
                                viewing: None,
                            });
                            replies.push(streams::screen_reply(SCREEN));
                        }
                        Stream::Audio(asked) => {
                            replies.extend(self.open_sound(&asked, profile, aftermath));
                        }
                    }
                }
                streams::streams_reply(replies)
            }
        }
    }
}

/// 手机指定的格式是 Opus 时，向上层索取的麦克风声音的格式及其编码的一侧：计划中该路的格式是麦克风可用的
/// 格式之一时取该格式，否则取麦克风可用的各种格式中的第一种；声道数须与手机指定的相同，且须有接受它的编码器。
fn speaking(
    planned: Option<Format>,
    profile: &Profile,
    wire: audio::Format,
) -> Option<(Format, Option<Coding>)> {
    let preferred = planned.filter(|planned| profile.microphone.contains(planned));
    let offered = preferred
        .into_iter()
        .chain(profile.microphone.iter().copied());
    let mut fitting = offered.filter(|format| format.channels == wire.channels);
    fitting.find_map(|format| Some((format, Some(Coding::new(format, wire.sample_rate)?))))
}

/// 能力表中报告的屏幕所用的编码方式。
fn codec_of(profile: &Profile) -> Codec {
    if profile.hevc {
        Codec::H265
    } else {
        Codec::H264
    }
}
