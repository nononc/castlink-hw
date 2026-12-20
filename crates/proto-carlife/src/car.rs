//! 对当前所连接的车机的了解，以及由此得出的车机可接收的内容。
//!
//! 车机在握手中先后报告协议的版本、设备信息、显示区域的大小与它的各项功能。扮演手机的状态机把这些报告
//! 累积于此，向上层报告的能力与自身的各项做法均由它得出。
//!
//! 画面的大小由手机决定：车机只报告显示区域的大小，手机报告实际输出的画面，车机按后者解码并换算触控的坐标。
//! 向上层报告的因此是一组可选的大小，依次是：显示区域本身；它不是偶数时各边减一；按显示区域的宽高比缩小到
//! 几种常见的范围之内；最后是几种常见的固定大小，供只能输出固定大小的内容源选用。
//!
//! 功能表中各项的取值与保存参数集的车机参照 Apollo-DuerOS 中车机一侧的实现写成，其余版本的车机对参数集的
//! 处理参照 CastLink 的 `Sources/Protocols/CarLifeProtocol/CarLifeSession.swift`。见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use box_model::audio::{Format, PerLane};
use box_model::capability::{SinkOffer, VideoWanted};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};

use crate::message::{Device, Encoder, Feature, Version};

/// 车机显示区域各边的像素数下限。
pub const LEAST_SIDE: u32 = 16;
/// 车机显示区域各边的像素数上限。
pub const MOST_SIDE: u32 = 16_384;

/// 几种常见的画面大小，自大至小。
const COMMON: [Size; 3] = [
    Size {
        width: 1920,
        height: 1080,
    },
    Size {
        width: 1280,
        height: 720,
    },
    Size {
        width: 800,
        height: 480,
    },
];

/// 车机可播放的采样率，按优先顺序。
const RATES: [u32; 6] = [48_000, 44_100, 32_000, 24_000, 16_000, 8_000];

/// 车机要求媒体的声音采用固定的采样率时，它所接受的采样率。
const FIXED: [u32; 1] = [48_000];

/// 车机的麦克风所提供的格式。
pub const MICROPHONE: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

/// 车机处理画面的两种做法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// 参数集只在一次连接的第一个关键帧中给出，由车机保存；此后的关键帧须以不依赖此前各帧的片开头。
    Kept,
    /// 每个关键帧均带有参数集。
    Repeated,
}

impl Profile {
    /// 协议的主版本对应的做法。不支持的版本没有。
    pub const fn of(major: u32) -> Option<Profile> {
        match major {
            1 => Some(Profile::Kept),
            3 | 4 => Some(Profile::Repeated),
            _ => None,
        }
    }
}

/// 车机在功能表中给出的各项。车机没有给出的项为 `None`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// 车机已给出功能表。
    pub listed: bool,
    /// 麦克风：0 表示可以使用车机的麦克风。
    pub microphone: Option<i32>,
    /// 声音的传送方式：0 表示经本协议的声音通道。
    pub sound_path: Option<i32>,
    /// 媒体声音的采样率：1 表示固定为 48000 Hz。
    pub media_rate: Option<i32>,
    /// 车机要求内容加密。
    pub encryption: bool,
}

impl Features {
    /// 记下功能表中的一项。未知的项被略过。
    pub fn note(&mut self, feature: Feature<'_>) {
        match feature.name {
            Feature::MICROPHONE => self.microphone = Some(feature.value),
            Feature::SOUND_PATH => self.sound_path = Some(feature.value),
            Feature::MEDIA_RATE => self.media_rate = Some(feature.value),
            Feature::ENCRYPTION => self.encryption = feature.value == 1,
            _ => {}
        }
    }
}

/// 向上层报告的能力所依据的各项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Basis {
    /// 车机显示区域的大小。
    pub screen: Size,
    /// 车机要求的每秒帧数上限。零表示没有要求。
    pub frame_rate: u32,
    /// 车机的麦克风可以使用。
    pub microphone: bool,
    /// 声音经本协议的声音通道播放。
    pub sound: bool,
    /// 媒体的声音只接受 48000 Hz。
    pub media_fixed: bool,
}

/// 对当前所连接的车机的了解。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Car {
    /// 协议的版本。
    pub version: Option<Version>,
    /// 车机的设备信息。
    pub device: Option<Device>,
    /// 车机显示区域的大小与它要求的每秒帧数。
    pub screen: Option<Encoder>,
    pub features: Features,
}

impl Car {
    /// 车机处理画面的做法。版本尚未得知或不受支持时没有。
    pub fn profile(&self) -> Option<Profile> {
        self.version.and_then(|version| Profile::of(version.major))
    }

    /// 车机的麦克风可否使用：车机声明使用手机的麦克风或不支持时不可使用。
    pub fn microphone(&self) -> bool {
        matches!(self.features.microphone, None | Some(0))
    }

    /// 向上层报告的能力所依据的各项。显示区域的大小尚未得知时没有。
    pub fn basis(&self) -> Option<Basis> {
        let screen = self.screen?;
        Some(Basis {
            screen: Size {
                width: u16::try_from(screen.width).ok()?,
                height: u16::try_from(screen.height).ok()?,
            },
            frame_rate: screen.frame_rate,
            microphone: self.microphone(),
            sound: matches!(self.features.sound_path, None | Some(0)),
            media_fixed: self.features.media_rate == Some(1),
        })
    }
}

/// 显示区域的大小是否在可以接受的范围之内。
pub fn sized(screen: &Encoder) -> bool {
    let side = |pixels| (LEAST_SIDE..=MOST_SIDE).contains(&pixels);
    side(screen.width) && side(screen.height)
}

/// 各边不超过 `within` 的相应一边、宽高比与 `screen` 相同的最大的大小，各边取偶数。
/// `screen` 本身已在其内时没有。
fn fitted(screen: Size, within: Size) -> Option<Size> {
    let (width, height) = (u32::from(screen.width), u32::from(screen.height));
    let (most_wide, most_high) = (u32::from(within.width), u32::from(within.height));
    if width <= most_wide && height <= most_high {
        return None;
    }
    // 宽受限时按宽缩小，否则按高缩小：比较 most_wide / width 与 most_high / height。
    let (wide, high) = if most_wide * height <= most_high * width {
        (most_wide, most_wide * height / width)
    } else {
        (most_high * width / height, most_high)
    };
    let even = |pixels: u32| u16::try_from(pixels & !1).ok();
    let size = Size {
        width: even(wide)?,
        height: even(high)?,
    };
    (u32::from(size.width) >= LEAST_SIDE && u32::from(size.height) >= LEAST_SIDE).then_some(size)
}

/// 车机可接收的画面大小，按优先顺序，各不相同。
pub fn sizes(screen: Size) -> Vec<Size> {
    let even = Size {
        width: screen.width & !1,
        height: screen.height & !1,
    };
    let fitted = COMMON.into_iter().filter_map(|within| fitted(even, within));
    let mut sizes = Vec::new();
    for size in [screen, even].into_iter().chain(fitted).chain(COMMON) {
        if !sizes.contains(&size) {
            sizes.push(size);
        }
    }
    sizes
}

/// 一路声音可采用的格式：各种采样率之下，先是 `first` 个声道，再是另一种声道数。
fn formats(rates: &[u32], first: u8) -> Vec<Format> {
    let other = if first == 1 { 2 } else { 1 };
    let each = |sample_rate| {
        [first, other].map(|channels| Format {
            sample_rate,
            channels,
        })
    };
    rates.iter().copied().flat_map(each).collect()
}

impl Basis {
    /// 车机可接收的内容。`max_frame_rate` 是转接盒一侧设定的每秒帧数上限。
    pub fn offer(&self, max_frame_rate: u8) -> SinkOffer {
        let wished = u8::try_from(self.frame_rate).unwrap_or(u8::MAX);
        let frame_rate = match wished {
            0 => max_frame_rate,
            wished => wished.min(max_frame_rate),
        };
        let speech = || formats(&RATES, 1);
        let audio = match (self.sound, self.media_fixed) {
            (false, _) => PerLane::default(),
            (true, fixed) => PerLane {
                media: formats(if fixed { &FIXED } else { &RATES }, 2),
                guidance: speech(),
                voice: speech(),
                call: speech(),
            },
        };
        SinkOffer {
            video: Some(VideoWanted {
                codecs: Vec::from([Codec::H264]),
                sizes: sizes(self.screen),
                max_frame_rate: frame_rate,
            }),
            audio,
            microphone: if self.microphone {
                Vec::from([MICROPHONE])
            } else {
                Vec::new()
            },
            inputs: InputKinds {
                touch: true,
                keys: true,
                rotary: true,
            },
        }
    }
}
