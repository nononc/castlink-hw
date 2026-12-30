//! 亿连的声音，由手机发送给车机播放：下行通道上的开始、数据、停止三种业务包。
//!
//! 车机按声音的种类分为若干条音轨（[`Track`]），每条音轨有独立的队列与播放器：
//!
//! - 开始（[`crate::command::p2c::AUDIO_START`]）：正文是 JSON，声明该音轨的采样率、声道数与编码
//!   （[`Start`]）。车机按声明创建播放器。
//! - 数据：每条音轨一个命令号（[`data_command`]），正文是裸的声音字节。车机不回复。
//! - 停止（[`crate::command::p2c::AUDIO_STOP`]）：正文是 JSON，指明停止哪一条音轨（[`stop_body`]）。
//!
//! 中间模型中声音按用途分为四路，车机一侧可出声的是音乐与播报两条音轨（[`track_for`]）；一条音轨同一时刻
//! 只播放一路，后开始的一路取代先前的一路。待发送的包按先后顺序排在 [`Outgoing`] 中。
//!
//! 车机的播放器收到数据即播放，按实时速度播放，自身缓存很少；手机的声音成批到达，下一批稍有延迟就出现中断。
//! 因此一条音轨起播之前先垫入一小段静音（[`Cushion`]）：它始终留在车机的队列中作为余量，代价是该音轨的声音
//! 整体延迟相应的时长。是否垫入，按已发出的数据估算车机剩余的缓存量来决定（见 [`Outgoing::release`]）。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnAudio.swift` 与
//! `Sources/Sinks/EasyConnSink/AudioSender.swift` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane};
use box_types::{Instant, Pool, Segments};
use bytes::Bytes;
use serde_json::Value;

use crate::business::{self, Kind, Packet};
use crate::command::p2c;

/// 16 位有符号、小端的 PCM 在 [`Start::format`] 中的取值。该项是编码的编号，不是位深：
/// 写成 16 时车机认为格式不符，不创建播放器。
pub const FORMAT_S16LE: i64 = 3;

/// 车机接受并据以创建播放器的采样率。
pub const SAMPLE_RATES: core::ops::RangeInclusive<u32> = 8000..=192_000;
/// 车机接受并据以创建播放器的声道数。
pub const CHANNELS: core::ops::RangeInclusive<u8> = 1..=8;

/// 数据包的命令号由此开始，相邻音轨相隔 `0x10`。
const DATA_BASE: u32 = 0x6000_0000;

/// 车机的音轨。数值是其线上的编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Track {
    /// 导航播报。
    Prompt = 1,
    /// 语音识别。
    Recognition = 2,
    /// 对讲。
    Talkie = 3,
    /// 音乐。
    Music = 4,
}

impl Track {
    pub const ALL: [Track; 4] = [
        Track::Prompt,
        Track::Recognition,
        Track::Talkie,
        Track::Music,
    ];

    /// 线上的编号对应的音轨。
    pub fn from_number(number: i64) -> Option<Track> {
        Track::ALL
            .into_iter()
            .find(|track| i64::from(track.number()) == number)
    }

    /// 线上的编号。
    pub fn number(self) -> u8 {
        self as u8
    }
}

/// 该音轨的数据包所用的命令号。
pub fn data_command(track: Track) -> u32 {
    DATA_BASE + (u32::from(track.number() - 1) << 4)
}

/// 数据包的命令号对应的音轨。不是数据包的命令号时为 `None`。
pub fn track_of(command: u32) -> Option<Track> {
    let offset = command.checked_sub(DATA_BASE)?;
    if offset & 0xF != 0 {
        return None;
    }
    Track::from_number(i64::from(offset >> 4) + 1)
}

/// 无法解析的正文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// 开始一条音轨时声明的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub track: Track,
    pub sample_rate: u32,
    pub channels: u8,
    /// 编码的编号，见 [`FORMAT_S16LE`]。
    pub format: i64,
}

impl Start {
    /// 正文的字节。各项的顺序固定。
    pub fn encode(&self) -> Bytes {
        Bytes::from(format!(
            r#"{{"type":{},"sampleRate":{},"channel":{},"format":{}}}"#,
            self.track.number(),
            self.sample_rate,
            self.channels,
            self.format
        ))
    }

    /// 读取一份声明。四项缺一不可；音轨的编号、采样率（[`SAMPLE_RATES`]）、声道数（[`CHANNELS`]）越界时无法解析。
    pub fn parse(body: &[u8]) -> Result<Start, Unreadable> {
        let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
            return Err(Unreadable);
        };
        let number = |key: &str| fields.get(key).and_then(Value::as_i64).ok_or(Unreadable);
        let track = Track::from_number(number("type")?).ok_or(Unreadable)?;
        let sample_rate = u32::try_from(number("sampleRate")?)
            .ok()
            .filter(|rate| SAMPLE_RATES.contains(rate))
            .ok_or(Unreadable)?;
        let channels = u8::try_from(number("channel")?)
            .ok()
            .filter(|channels| CHANNELS.contains(channels))
            .ok_or(Unreadable)?;
        Ok(Start {
            track,
            sample_rate,
            channels,
            format: number("format")?,
        })
    }
}

/// 停止一条音轨的正文。
pub fn stop_body(track: Track) -> Bytes {
    Bytes::from(format!(r#"{{"type":{}}}"#, track.number()))
}

/// 停止的正文中指明的音轨。无法解析时为 `None`。
pub fn parse_stop(body: &[u8]) -> Option<Track> {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    Track::from_number(fields.get("type")?.as_i64()?)
}

/// 车机对各条音轨的要求（[`crate::command::c2p::AUDIO_CONFIG`] 的 JSON）：该音轨的声音是否经本连接发送给它。
/// 为否的音轨，车机要求手机改由蓝牙传输。各项均可缺省。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Routing {
    pub prompt: Option<bool>,
    pub recognition: Option<bool>,
    pub talkie: Option<bool>,
    pub music: Option<bool>,
    /// 手机的蓝牙与车机连接之后，声音自动改由蓝牙传输。
    pub to_bluetooth: Option<bool>,
}

impl Routing {
    /// 读取车机的要求。一项缺失或不是布尔值时视为没有；正文不是 JSON 对象时为 `None`。
    pub fn parse(body: &[u8]) -> Option<Routing> {
        let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
            return None;
        };
        let flag = |key: &str| fields.get(key).and_then(Value::as_bool);
        Some(Routing {
            prompt: flag("tts"),
            recognition: flag("vr"),
            talkie: flag("talkie"),
            music: flag("music"),
            to_bluetooth: flag("autoChangeToBT"),
        })
    }

    /// 正文的字节。键按字母顺序排列，没有的项不写出。
    pub fn encode(&self) -> Bytes {
        let items = [
            ("autoChangeToBT", self.to_bluetooth),
            ("music", self.music),
            ("talkie", self.talkie),
            ("tts", self.prompt),
            ("vr", self.recognition),
        ];
        let written: Vec<String> = items
            .into_iter()
            .filter_map(|(key, wanted)| Some(format!(r#""{key}":{}"#, wanted?)))
            .collect();
        Bytes::from(format!("{{{}}}", written.join(",")))
    }
}

/// 车机每条音轨都能播放的格式，按优先顺序排列：采样率从高到低，同一采样率下双声道在前。
pub fn formats() -> Vec<Format> {
    [48000, 44100, 32000, 24000, 16000, 8000]
        .into_iter()
        .flat_map(|sample_rate| {
            [2, 1].map(|channels| Format {
                sample_rate,
                channels,
            })
        })
        .collect()
}

/// 模型中的一路声音使用车机的哪条音轨。
///
/// 播报使用播报音轨，与音乐叠加播放。媒体、语音助手、通话均使用音乐音轨：它们在手机一侧原本就是
/// 同一路声音，轮流输出。
pub fn track_for(lane: Lane) -> Track {
    match lane {
        Lane::Guidance => Track::Prompt,
        Lane::Media | Lane::Voice | Lane::Call => Track::Music,
    }
}

/// 一条音轨起播之前垫入的静音时长。
///
/// 媒体的声音成批到达，垫入的静音较长。语音助手与通话是实时的对话，各段声音均匀到达，延迟须短：
/// 它们虽然使用音乐音轨（见 [`track_for`]），垫入的时长与其他音轨相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cushion {
    /// 媒体的声音持续到达、只是车机一侧缓存耗尽时垫入的时长。
    pub music: Duration,
    /// 媒体的声音刚开始播放时垫入的时长：第一批到达之后，第二批的间隔比此后各批都长。
    pub music_at_start: Duration,
    /// 其余各路声音垫入的时长：播报，以及语音助手与通话。
    pub prompts: Duration,
}

impl Cushion {
    pub const STANDARD: Cushion = Cushion {
        music: Duration::from_millis(250),
        music_at_start: Duration::from_millis(625),
        prompts: Duration::from_millis(80),
    };

    fn steady(&self, lane: Lane) -> Duration {
        match lane {
            Lane::Media => self.music,
            Lane::Guidance | Lane::Voice | Lane::Call => self.prompts,
        }
    }

    fn at_start(&self, lane: Lane) -> Duration {
        match lane {
            Lane::Media => self.music_at_start.max(self.music),
            Lane::Guidance | Lane::Voice | Lane::Call => self.prompts,
        }
    }
}

/// 一条音轨静默达到该时长之后再到达的声音，视为重新开始播放。
pub const FLOW_STARTS_AFTER_QUIET: Duration = Duration::from_secs(1);
/// 车机缓存耗尽过一次而未垫入静音，在该时长之内再次耗尽：余量没有自行恢复，垫入静音。
pub const GAPS_CLOSE_TOGETHER: Duration = Duration::from_secs(2);
/// 垫入的静音每包的字节数上限。
pub const LARGEST_SILENCE: usize = 8192;

static SILENCE: [u8; LARGEST_SILENCE] = [0; LARGEST_SILENCE];

/// 一段声音的时长。格式是已声明的（见 [`Outgoing::start`]），采样率与声道数均不为零。
fn length(bytes: usize, format: Format) -> Duration {
    let frame = 2 * u64::from(format.channels);
    let frames = u64::try_from(bytes).unwrap_or(u64::MAX) / frame;
    Duration::from_nanos(frames.saturating_mul(1_000_000_000) / u64::from(format.sample_rate))
}

/// 该时长的静音切分成的各包的字节数：每包与 `like` 字节的一段声音大小相同，但不少于 20 毫秒的数据量，
/// 也不超过 [`LARGEST_SILENCE`]；每包都是整数个采样。
fn silence(pad: Duration, like: usize, format: Format) -> impl Iterator<Item = usize> {
    let frame = 2 * usize::from(format.channels);
    let rate = u128::from(format.sample_rate);
    let frames = usize::try_from(rate * pad.as_nanos() / 1_000_000_000).unwrap_or(usize::MAX);
    let total = frames.saturating_mul(frame);
    let twenty_millis = usize::try_from(rate / 50)
        .unwrap_or(usize::MAX)
        .saturating_mul(frame);
    let like = (like / frame * frame).max(twenty_millis);
    let piece = like.min(LARGEST_SILENCE / frame * frame);
    (0..total)
        .step_by(piece)
        .map(move |sent| piece.min(total - sent))
}

/// 每条音轨各有一份的数据。
#[derive(Default)]
struct PerTrack<T> {
    prompt: T,
    recognition: T,
    talkie: T,
    music: T,
}

impl<T> PerTrack<T> {
    fn get_mut(&mut self, track: Track) -> &mut T {
        match track {
            Track::Prompt => &mut self.prompt,
            Track::Recognition => &mut self.recognition,
            Track::Talkie => &mut self.talkie,
            Track::Music => &mut self.music,
        }
    }
}

/// 估算的车机播放器缓存量：自 `since` 起共交出 `total` 时长的声音（含垫入的静音）。
/// 车机按实时速度播放，减去已经过的时间即为剩余的缓存量。
struct Fed {
    since: Instant,
    total: Duration,
}

/// 一条音轨在本端记录的状态。
#[derive(Default)]
struct Desk {
    /// 该音轨当前播放的是模型中的哪一路，以及声明的格式。
    playing: Option<(Lane, Format)>,
    /// 当前一段连续声音开始到达的时刻，以及最近一段到达的时刻。
    flow: Option<(Instant, Instant)>,
    fed: Option<Fed>,
    /// 车机上一次缓存耗尽而未垫入静音的时刻。
    last_gap: Option<Instant>,
    /// 最近一段声音交出之后，该音轨因队列已满丢弃过声音。
    lost: bool,
}

/// 排队中的一个包的种类。
enum What {
    Start,
    /// 数据包：声音单独成段。
    Sound {
        data: Bytes,
        /// 该段声音属于模型中的哪一路。
        lane: Lane,
        /// 该音轨声明的格式。
        format: Format,
        /// 该段到达时，当前一段连续声音开始到达的时刻。
        flow: Instant,
    },
    Stop,
}

/// 排队中的一个包：所属的音轨、种类，以及包头（开始与停止的整个包都在其中）。
struct Queued {
    track: Track,
    what: What,
    head: Bytes,
}

impl Queued {
    fn is_sound(&self) -> bool {
        matches!(self.what, What::Sound { .. })
    }
}

/// 排队等待在下行通道上发送的声音：开始、数据、停止按先后顺序排列，互不越过。
///
/// 排队的数据包至多 `limit` 个。链路无法及时发送时丢弃最早的数据包：短暂中断优于持续积压、声音越来越滞后。
/// 开始与停止不丢弃。
pub struct Outgoing {
    desks: PerTrack<Desk>,
    queue: VecDeque<Queued>,
    limit: usize,
    cushion: Option<Cushion>,
    /// 各个包的包头，以及开始与停止的整个包，取自其中。
    heads: Pool,
}

/// 存放包头的池中每个块的容量。
const HEADS: usize = 4096;

impl Outgoing {
    /// `cushion` 为 `None` 时不垫入静音。
    pub fn new(limit: usize, cushion: Option<Cushion>) -> Self {
        Outgoing {
            desks: PerTrack::default(),
            queue: VecDeque::new(),
            limit,
            cushion,
            heads: Pool::new(HEADS),
        }
    }

    fn mark(&mut self, track: Track, what: What, command: u32, body: Bytes) {
        let packet = Packet {
            command,
            body,
            extra: 0,
        };
        let wire = self.heads.reserve(business::HEADER + packet.body.len());
        if business::encode(Kind::Business, &packet, wire).is_ok() {
            let head = wire.split().freeze();
            self.queue.push_back(Queued { track, what, head });
        }
    }

    /// 该音轨上有一路正在播放时，要求车机停止。
    fn vacate(&mut self, track: Track) {
        if self.desks.get_mut(track).playing.take().is_some() {
            self.mark(track, What::Stop, p2c::AUDIO_STOP, stop_body(track));
        }
    }

    /// 该路开始出声。它的音轨上原先有其他一路（或它自身）在播放时，先停止，再按新的格式声明。
    ///
    /// 车机不接受的格式（[`SAMPLE_RATES`]、[`CHANNELS`] 之外）不声明：该路不视为开始，
    /// 它的声音不发送。
    pub fn start(&mut self, lane: Lane, format: Format) {
        let track = track_for(lane);
        self.vacate(track);
        if !SAMPLE_RATES.contains(&format.sample_rate) || !CHANNELS.contains(&format.channels) {
            return;
        }
        self.desks.get_mut(track).playing = Some((lane, format));
        let declared = Start {
            track,
            sample_rate: format.sample_rate,
            channels: format.channels,
            format: FORMAT_S16LE,
        };
        self.mark(track, What::Start, p2c::AUDIO_START, declared.encode());
    }

    /// 该路的一段声音。该路尚未开始，或它的音轨已被其他一路取代时丢弃；空的一段不发送。
    pub fn sound(&mut self, frame: AudioFrame) {
        let track = track_for(frame.lane);
        let desk = self.desks.get_mut(track);
        let started = match desk.flow {
            Some((started, last))
                if frame.received.saturating_duration_since(last) < FLOW_STARTS_AFTER_QUIET =>
            {
                started
            }
            _ => frame.received,
        };
        desk.flow = Some((started, frame.received));
        let Some((_, format)) = desk.playing.filter(|(lane, _)| *lane == frame.lane) else {
            return;
        };
        if frame.data.is_empty() {
            return;
        }
        let head = self.heads.reserve(business::HEADER);
        let command = data_command(track);
        if business::header(Kind::Business, command, frame.data.len(), 0, head).is_err() {
            return;
        }
        let head = head.split().freeze();
        self.queue.push_back(Queued {
            track,
            what: What::Sound {
                data: frame.data,
                lane: frame.lane,
                format,
                flow: started,
            },
            head,
        });
        if self.waiting() > self.limit {
            if let Some(oldest) = self.queue.iter().position(Queued::is_sound) {
                if let Some(dropped) = self.queue.remove(oldest) {
                    self.desks.get_mut(dropped.track).lost = true;
                }
            }
        }
    }

    /// 排队中的数据包数。
    pub fn waiting(&self) -> usize {
        self.queue.iter().filter(|queued| queued.is_sound()).count()
    }

    /// 该路停止出声。它的音轨已被其他一路取代时不起作用。
    pub fn stop(&mut self, lane: Lane) {
        let track = track_for(lane);
        if matches!(self.desks.get_mut(track).playing, Some((playing, _)) if playing == lane) {
            self.vacate(track);
        }
    }

    /// 全部停止：丢弃排队中的声音，要求车机停止正在播放的各条音轨。排队中的开始与停止仍然发送。
    pub fn hush(&mut self) {
        self.queue.retain(|queued| !queued.is_sound());
        for track in Track::ALL {
            self.vacate(track);
        }
    }

    /// 车机自行停止了该音轨：正在播放的一路不再视为播放中，排队中该音轨的开始与声音被丢弃。
    /// 不要求车机停止，因为它的播放器已经停止。返回原先播放的是哪一路。
    pub fn displace(&mut self, track: Track) -> Option<Lane> {
        let (lane, _) = self.desks.get_mut(track).playing.take()?;
        self.queue
            .retain(|queued| queued.track != track || matches!(queued.what, What::Stop));
        Some(lane)
    }

    /// 该音轨上要交出一段给定时长的声音：在它之前需要垫入的静音时长。`flow` 是当前一段连续声音开始到达的时刻。
    ///
    /// 按已交出的数据估算车机剩余的缓存量。仍有剩余时不垫入。缓存已耗尽时：
    ///
    /// - 由本端队列已满丢弃声音所致时，不垫入：排队中的数据随即到达，垫入只会增加延迟；
    /// - 耗尽的时长短于应垫入的时长、近期又未耗尽过时，不垫入，记录一次；[`GAPS_CLOSE_TOGETHER`] 之内再次耗尽时垫入；
    /// - 其余情况垫入。当前一段连续声音刚开始到达时（见 [`FLOW_STARTS_AFTER_QUIET`]），按起播的时长垫入。
    fn pad(
        &mut self,
        now: Instant,
        lane: Lane,
        length: Duration,
        flow: Instant,
    ) -> Option<Duration> {
        let cushion = self.cushion?;
        let desk = self.desks.get_mut(track_for(lane));
        let lost = core::mem::take(&mut desk.lost);
        if let Some(fed) = &mut desk.fed {
            let played = now.saturating_duration_since(fed.since);
            if played <= fed.total {
                fed.total += length;
                return None;
            }
            let again = desk
                .last_gap
                .is_some_and(|gap| now.saturating_duration_since(gap) < GAPS_CLOSE_TOGETHER);
            if lost || (played - fed.total < cushion.steady(lane) && !again) {
                desk.fed = Some(Fed {
                    since: now,
                    total: length,
                });
                desk.last_gap = Some(now);
                return None;
            }
        }
        desk.last_gap = None;
        let starting = now.saturating_duration_since(flow) < FLOW_STARTS_AFTER_QUIET;
        let pad = if starting {
            cushion.at_start(lane)
        } else {
            cushion.steady(lane)
        };
        desk.fed = Some(Fed {
            since: now,
            total: pad + length,
        });
        Some(pad)
    }

    /// 把排队中的包按先后顺序追加到 `out`，直到 `out` 中达到 `room` 字节为止。一个包不拆分；
    /// 一段声音之前需要垫入的静音与它一同交出。
    pub fn release(&mut self, now: Instant, room: usize, out: &mut Segments) {
        while out.bytes() < room {
            let Some(queued) = self.queue.pop_front() else {
                return;
            };
            match queued.what {
                What::Start => {
                    // 车机的播放器是新创建的，其中没有任何数据。
                    self.desks.get_mut(queued.track).fed = None;
                    out.push(queued.head);
                }
                What::Stop => out.push(queued.head),
                What::Sound {
                    data,
                    lane,
                    format,
                    flow,
                } => {
                    let length = length(data.len(), format);
                    if let Some(pad) = self.pad(now, lane, length, flow) {
                        let command = data_command(queued.track);
                        for bytes in silence(pad, data.len(), format) {
                            let head = self.heads.reserve(business::HEADER);
                            if business::header(Kind::Business, command, bytes, 0, head).is_ok() {
                                out.push(head.split().freeze());
                                out.push(Bytes::from_static(&SILENCE).slice(..bytes));
                            }
                        }
                    }
                    out.push(queued.head);
                    out.push(data);
                }
            }
        }
    }
}
