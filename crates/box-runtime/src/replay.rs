//! 回放内容源：按帧率循环送出一段事先编码的 H.264 码流，不需要手机。
//!
//! 下方不需要任何边界，上方是内容源的边界。构造之后报告能力：只有画面，大小与帧率即码流的大小与帧率。
//! 会话下达计划（画面须为该码流的编码方式与大小，否则以协商失败结束）之后，先报告参数集，再自第一帧起按帧率
//! 逐帧报告，放完之后从头循环；车机请求关键帧时，立即从第一帧（关键帧）重新开始。会话要求停止时停止报告，
//! 并再次报告能力。其他回馈不作处理。
//!
//! 帧与帧的间隔按状态机收到的时刻计算；某一帧送出得晚于它应当送出的时刻不止一个间隔时，此后的各帧顺延，不补发。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use box_model::audio::PerLane;
use box_model::capability::{
    MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered, VideoPlan,
};
use box_model::endpoint::{Content, Feedback, SourceEnd, SourceNotice, SourceRequest};
use box_model::input::InputKinds;
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::{Input, InputOf, Instant, Machine, Nothing, Output, OutputOf};
use bytes::{BufMut, Bytes, BytesMut};
use video_framing::{annex_b, h264};

/// 非关键帧的切片单元的类型。
const SLICE: u8 = 1;

/// 码流无法用于回放的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// 帧率为零。
    NoFrameRate,
    /// 码流的结构不符合 Annex-B。
    Malformed,
    /// 第一帧画面之前没有序列参数集与图像参数集。
    NoParameterSets,
    /// 没有画面。
    NoPictures,
    /// 第一帧画面不是关键帧。
    NoLeadingKeyframe,
}

/// 一段可供回放的码流。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    size: Size,
    frame_rate: u8,
    /// 第一帧画面之前的参数集，Annex-B。
    sets: Bytes,
    /// 各帧画面（Annex-B，各含一个切片单元）及其是否为关键帧。
    frames: Vec<(bool, Bytes)>,
}

impl Clip {
    /// 读取一段 Annex-B 的 H.264 码流。画面的大小 `size` 与每秒的帧数 `frame_rate` 由调用方给出，不从码流中读取。
    ///
    /// 码流须满足：每幅画面只有一个切片单元，第一幅画面是关键帧，其前有序列参数集与图像参数集。
    /// 第一幅画面之后的参数集，以及切片与参数集之外的各种单元（访问单元分隔符、补充信息等）被略去。
    pub fn new(size: Size, frame_rate: u8, stream: &[u8]) -> Result<Clip, Unusable> {
        if frame_rate == 0 {
            return Err(Unusable::NoFrameRate);
        }
        let framed = |unit: &[u8]| {
            let mut framed = BytesMut::with_capacity(annex_b::START_CODE.len() + unit.len());
            framed.put_slice(&annex_b::START_CODE);
            framed.put_slice(unit);
            framed
        };
        let (mut sets, mut frames) = (BytesMut::new(), Vec::new());
        let (mut sequence, mut picture) = (false, false);
        for unit in annex_b::units(stream) {
            let unit = unit.map_err(|_| Unusable::Malformed)?;
            let unit = stream.get(unit).ok_or(Unusable::Malformed)?;
            let kind = h264::unit_type(*unit.first().ok_or(Unusable::Malformed)?);
            match kind {
                h264::SEQUENCE_SET | h264::PICTURE_SET if frames.is_empty() => {
                    sequence |= kind == h264::SEQUENCE_SET;
                    picture |= kind == h264::PICTURE_SET;
                    sets.unsplit(framed(unit));
                }
                h264::IDR | SLICE => frames.push((kind == h264::IDR, framed(unit).freeze())),
                _ => {}
            }
        }
        match frames.first() {
            None => Err(Unusable::NoPictures),
            Some(_) if !(sequence && picture) => Err(Unusable::NoParameterSets),
            Some((false, _)) => Err(Unusable::NoLeadingKeyframe),
            Some((true, _)) => Ok(Clip {
                size,
                frame_rate,
                sets: sets.freeze(),
                frames,
            }),
        }
    }

    /// 画面的大小。
    pub fn size(&self) -> Size {
        self.size
    }

    /// 画面的帧数，至少为一。
    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    /// 第一帧画面之前的参数集，Annex-B。
    pub(crate) fn sets(&self) -> &Bytes {
        &self.sets
    }

    /// 相邻两帧的间隔。
    fn interval(&self) -> Duration {
        Duration::from_secs(1) / u32::from(self.frame_rate)
    }

    /// 轮到送出下一帧时给出该帧（是否为关键帧，及其数据），并排定其后一帧。
    pub(crate) fn turn(&self, reel: &mut Reel, now: Instant) -> Option<(bool, Bytes)> {
        let index = reel.turn(now, self.frames.len(), self.interval())?;
        let (keyframe, data) = &self.frames[index];
        Some((*keyframe, data.clone()))
    }
}

/// 循环送出若干项的进度：下一项的序号，及其应当送出的时刻。
pub(crate) struct Reel {
    next: usize,
    due: Instant,
}

impl Reel {
    /// 自第一项起，第一项应当在 `now` 送出。
    pub(crate) fn starting(now: Instant) -> Reel {
        Reel { next: 0, due: now }
    }

    /// 下一项应当送出的时刻。
    pub(crate) fn due(&self) -> Instant {
        self.due
    }

    /// 下一项应当送出的时刻已到时给出它的序号，并排定其后一项：共 `count` 项，循环送出，相邻两项间隔
    /// `interval`。某一项送出得晚于它应当送出的时刻不止一个间隔时，此后的各项顺延，不补发。
    pub(crate) fn turn(&mut self, now: Instant, count: usize, interval: Duration) -> Option<usize> {
        if self.due > now {
            return None;
        }
        let index = self.next;
        self.next = (index + 1) % count;
        self.due = (self.due + interval).max(now);
        Some(index)
    }
}

/// 回放内容源的状态机。
pub struct Replay {
    clip: Clip,
    outputs: VecDeque<OutputOf<Replay>>,
    playing: Option<Reel>,
}

impl Replay {
    pub fn new(clip: Clip) -> Self {
        let mut replay = Replay {
            clip,
            outputs: VecDeque::new(),
            playing: None,
        };
        replay.offer();
        replay
    }

    fn report(&mut self, notice: SourceNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    /// 报告能力：只有画面，编码方式、大小与帧率即码流的编码方式、大小与帧率。
    fn offer(&mut self) {
        self.report(SourceNotice::Offer(SourceOffer {
            video: Some(VideoOffered {
                codecs: Vec::from([Codec::H264]),
                sizes: Sizes::Listed(Vec::from([self.clip.size])),
                max_frame_rate: self.clip.frame_rate,
            }),
            audio: PerLane::default(),
            microphone: MicrophoneAccepted::default(),
            inputs: InputKinds::default(),
        }));
    }

    /// 按计划开始回放：报告参数集，并送出第一帧。计划中的画面不是该码流的编码方式与大小时，以协商失败结束。
    fn start(&mut self, now: Instant, plan: &Plan) {
        let fits = |video: &VideoPlan| video.codec == Codec::H264 && video.size == self.clip.size;
        if !plan.video.as_ref().is_some_and(fits) {
            self.playing = None;
            return self.report(SourceNotice::Ended(EndReason::NegotiationFailed));
        }
        self.report(SourceNotice::Content(Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: self.clip.sets().clone(),
        })));
        self.playing = Some(Reel::starting(now));
        self.play(now);
    }

    /// 下一帧应当送出的时刻已到时送出该帧，并排定其后一帧。
    fn play(&mut self, now: Instant) {
        let turned = self
            .playing
            .as_mut()
            .and_then(|reel| self.clip.turn(reel, now));
        if let Some((keyframe, data)) = turned {
            self.report(SourceNotice::Content(Content::Video(VideoFrame {
                data,
                keyframe,
                received: now,
            })));
        }
    }
}

/// 回放内容源没有手机，也没有声音。
impl crate::facing::Hosting for Replay {
    type Host = crate::facing::Untold;

    fn host(&self) -> &crate::facing::Untold {
        &crate::facing::Untold
    }

    fn receiver(&self) -> Option<&proto_carplay::receiver::Receiver> {
        None
    }
}

impl Machine for Replay {
    type Down = Nothing;
    type Up = SourceEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(SourceRequest::Start(plan)) => self.start(now, &plan),
            Input::Above(SourceRequest::Stop(_)) => {
                self.playing = None;
                self.offer();
            }
            Input::Above(SourceRequest::Feedback(Feedback::KeyframeNeeded)) => {
                if let Some(reel) = &mut self.playing {
                    *reel = Reel::starting(now);
                }
                self.play(now);
            }
            Input::Above(SourceRequest::Feedback(_)) => {}
            Input::Tick => self.play(now),
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.playing.as_ref().map(Reel::due)
    }
}
