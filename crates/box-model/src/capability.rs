//! 能力与协商：接收端报告它可接收的内容，内容源报告它可输出的内容，由此确定一份双方共同遵循的计划。
//!
//! 每一项能力是一组可选项，按优先顺序排列。计划以接收端的优先顺序为准：在它的各个可选项中，取内容源同样支持的第一个。
//!
//! 麦克风的格式不止一种时，计划中列出双方均可使用的各种格式，内容源每次使用麦克风时指明其中一种。
//! 有的协议中，麦克风的声音与语音助手或通话的声音同属一路双向的流，二者只能采用同一种格式
//! （见 [`MicrophoneAccepted::SameAsSpeech`]）：计划为这两路选取格式时，优先选取车机的麦克风同样可提供的格式。

use alloc::vec::Vec;

use crate::audio::{Format, Lane, PerLane};
use crate::input::InputKinds;
use crate::video::{Codec, Size};

/// 接收端（朝车机的一面）可接收的内容。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SinkOffer {
    /// 没有屏幕的接收端为 `None`。
    pub video: Option<VideoWanted>,
    /// 每一路可播放的格式，按优先顺序排列。为空表示该路不出声。
    pub audio: PerLane<Vec<Format>>,
    /// 车机的麦克风可提供的格式，按优先顺序排列。为空表示没有麦克风。
    pub microphone: Vec<Format>,
    /// 车机会发送的输入。
    pub inputs: InputKinds,
}

/// 接收端对画面的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoWanted {
    /// 可解码的编码方式，按优先顺序排列。
    pub codecs: Vec<Codec>,
    /// 画面必须恰为其中一种大小，按优先顺序排列。
    pub sizes: Vec<Size>,
    /// 每秒的帧数上限。
    pub max_frame_rate: u8,
}

/// 内容源（朝手机的一面）可输出的内容。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceOffer {
    /// 不输出画面的内容源为 `None`。
    pub video: Option<VideoOffered>,
    /// 每一路可提供的格式。为空表示不提供该路。
    pub audio: PerLane<Vec<Format>>,
    /// 手机可接受的麦克风格式。
    pub microphone: MicrophoneAccepted,
    /// 手机可接受的输入。
    pub inputs: InputKinds,
}

/// 内容源可接受的麦克风格式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicrophoneAccepted {
    /// 其中任何一种，与各路声音的格式无关。为空表示不使用车机的麦克风。
    Listed(Vec<Format>),
    /// 麦克风的声音与语音助手、通话两路的声音各属同一路双向的流：手机在其中一路上使用麦克风时，
    /// 麦克风的格式即为该路的格式。
    SameAsSpeech,
}

impl Default for MicrophoneAccepted {
    fn default() -> Self {
        MicrophoneAccepted::Listed(Vec::new())
    }
}

/// 内容源可输出的画面。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoOffered {
    pub codecs: Vec<Codec>,
    pub sizes: Sizes,
    /// 每秒的帧数上限。
    pub max_frame_rate: u8,
}

/// 内容源可输出的画面大小。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sizes {
    /// 范围内的任意大小。
    Within(Bounds),
    /// 只有这几种。
    Listed(Vec<Size>),
}

impl Sizes {
    fn includes(&self, size: Size) -> bool {
        match self {
            Sizes::Within(bounds) => bounds.includes(size),
            Sizes::Listed(sizes) => sizes.contains(&size),
        }
    }
}

/// 画面大小的范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// 宽与高各不小于它的宽与高。
    pub smallest: Size,
    /// 宽与高各不超过它的宽与高。
    pub largest: Size,
    /// 宽与高的乘积不超过该值。
    pub most_pixels: u32,
    /// 宽与高均须为偶数。
    pub even: bool,
}

impl Bounds {
    /// 宽与高各不超过 `largest` 的任意大小，此外没有限制。
    pub const fn up_to(largest: Size) -> Bounds {
        Bounds {
            smallest: Size {
                width: 0,
                height: 0,
            },
            largest,
            most_pixels: u32::MAX,
            even: false,
        }
    }

    /// 该大小是否在范围之内。
    pub fn includes(&self, size: Size) -> bool {
        let side = |pixels: u16, least: u16, most: u16| {
            (least..=most).contains(&pixels) && !(self.even && pixels % 2 == 1)
        };
        side(size.width, self.smallest.width, self.largest.width)
            && side(size.height, self.smallest.height, self.largest.height)
            && u32::from(size.width) * u32::from(size.height) <= self.most_pixels
    }
}

/// 一次投屏的计划：双方均按它执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub video: Option<VideoPlan>,
    /// 每一路所用的格式。`None` 表示计划中没有该路。
    pub audio: PerLane<Option<Format>>,
    /// 麦克风可用的各种格式，按接收端的优先顺序排列；内容源每次使用麦克风时指明其中一种。为空表示不使用麦克风。
    pub microphone: Vec<Format>,
    pub inputs: InputKinds,
}

/// 计划中的画面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoPlan {
    pub codec: Codec,
    pub size: Size,
    pub frame_rate: u8,
}

/// 两侧无法协商一致的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    /// 接收端要求画面，而内容源不输出画面。
    NoPicture,
    /// 没有双方都支持的编码方式。
    NoCommonCodec,
    /// 接收端要求的大小，内容源均无法输出。
    NoCommonSize,
    /// 其中一侧的帧率上限为零。
    NoFrameRate,
}

/// `wanted` 中第一个同样在 `offered` 中的格式。
fn first_common(wanted: &[Format], offered: &[Format]) -> Option<Format> {
    wanted
        .iter()
        .copied()
        .find(|format| offered.contains(format))
}

/// 与麦克风同属一路双向的流的各路声音（见 [`MicrophoneAccepted::SameAsSpeech`]）。
const SPEECH: [Lane; 2] = [Lane::Voice, Lane::Call];

/// 由两侧的能力确定计划。
///
/// 画面无法协商一致时整个协商失败；声音的某一路、麦克风或某种输入无法协商一致时，计划中只是不含该项。
///
/// 内容源的麦克风与语音助手、通话两路共用格式时：这两路各取接收端的可选项中内容源同样支持、车机的麦克风
/// 同样可提供的第一个，没有这样的格式时仍取双方均支持的第一个；麦克风可用的格式即为这两路中车机的麦克风
/// 可提供的格式。
pub fn negotiate(sink: &SinkOffer, source: &SourceOffer) -> Result<Plan, Mismatch> {
    let (video, audio) = settle(sink, source)?;
    let microphone = usable(sink, source, &audio).collect();
    Ok(Plan {
        video,
        audio,
        microphone,
        inputs: sink.inputs.common(source.inputs),
    })
}

impl Plan {
    /// 该计划是否正是由这两份能力确定的计划（见 [`negotiate`]）。判断时不分配内存。
    pub fn follows(&self, sink: &SinkOffer, source: &SourceOffer) -> bool {
        let Ok((video, audio)) = settle(sink, source) else {
            return false;
        };
        let microphone = self.microphone.iter().copied();
        self.video == video
            && self.audio == audio
            && self.inputs == sink.inputs.common(source.inputs)
            && microphone.eq(usable(sink, source, &audio))
    }
}

/// 计划中的画面与各路声音的格式。
fn settle(
    sink: &SinkOffer,
    source: &SourceOffer,
) -> Result<(Option<VideoPlan>, PerLane<Option<Format>>), Mismatch> {
    let video = match &sink.video {
        None => None,
        Some(wanted) => {
            let offered = source.video.as_ref().ok_or(Mismatch::NoPicture)?;
            let codec = wanted
                .codecs
                .iter()
                .copied()
                .find(|codec| offered.codecs.contains(codec))
                .ok_or(Mismatch::NoCommonCodec)?;
            let size = wanted
                .sizes
                .iter()
                .copied()
                .find(|size| offered.sizes.includes(*size))
                .ok_or(Mismatch::NoCommonSize)?;
            let frame_rate = wanted.max_frame_rate.min(offered.max_frame_rate);
            if frame_rate == 0 {
                return Err(Mismatch::NoFrameRate);
            }
            Some(VideoPlan {
                codec,
                size,
                frame_rate,
            })
        }
    };
    let shared = source.microphone == MicrophoneAccepted::SameAsSpeech;
    let mut audio = PerLane::default();
    for lane in Lane::ALL {
        let (wanted, offered) = (sink.audio.get(lane), source.audio.get(lane));
        let spoken = wanted.iter().copied().find(|format| {
            shared
                && SPEECH.contains(&lane)
                && offered.contains(format)
                && sink.microphone.contains(format)
        });
        *audio.get_mut(lane) = spoken.or_else(|| first_common(wanted, offered));
    }
    Ok((video, audio))
}

/// 计划中麦克风可用的各种格式，按接收端的优先顺序：`audio` 是计划中各路声音的格式。
fn usable<'a>(
    sink: &'a SinkOffer,
    source: &'a SourceOffer,
    audio: &'a PerLane<Option<Format>>,
) -> impl Iterator<Item = Format> + 'a {
    let usable = move |format: &Format| match &source.microphone {
        MicrophoneAccepted::Listed(accepted) => accepted.contains(format),
        MicrophoneAccepted::SameAsSpeech => {
            SPEECH.iter().any(|lane| *audio.get(*lane) == Some(*format))
        }
    };
    sink.microphone.iter().copied().filter(usable)
}
