//! 对当前所连接的车机的了解，以及由此得出的结论。
//!
//! 同一种协议的各台车机能力不同：屏幕的尺寸、要求的帧率、能否触控、是否提供麦克风、判定掉线的时限，
//! 均由车机在握手与协商中报告。扮演手机的一侧只有一套做法，各台车机之间的差别全部来自这些报告：
//!
//! 1. 车机的每一种报告各有一个类型（[`Declared`]、[`Config`]、[`Routing`]），其中的各项从宽读取。
//! 2. [`Car`] 把已收到的报告累积起来。尚未收到的报告、报告中没有声明的项，记为没有。
//! 3. 各项结论由 [`Car`] 的方法给出：依据车机的报告；车机没有声明时采用缺省，缺省及其依据写在给出
//!    该结论的方法上。
//!
//! [`Car`] 中没有车机的身份（品牌、型号、编号）：任何一项结论都不取决于它是哪一款车机。

use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use box_model::audio::{Format, PerLane};
use box_model::capability::{SinkOffer, VideoWanted};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};

use crate::audio::{self, Routing};
use crate::capture::{Config, MAX_STREAM_DIMENSION};
use crate::client_info::Declared;
use crate::microphone;

/// 车机没有声明判定掉线的时限时采用的时限：无线连接时的，以及有线连接时的。
/// 两者均为本协议的手机一侧通行的取值；前者即车机一侧该时限的缺省值。
pub const QUIET_WIRELESS: Duration = Duration::from_secs(9);
pub const QUIET_WIRED: Duration = Duration::from_secs(6);
/// 车机声明的时限短于该值时按该值计：车机在业务端口上发送心跳的间隔不在报告之中，时限至少容纳两次心跳。
pub const QUIET_SHORTEST: Duration = Duration::from_secs(6);
/// 车机声明的时限长于该值时按该值计：过大的值不应使掉线无法被发现。
pub const QUIET_LONGEST: Duration = Duration::from_secs(60);
/// 画面不在显示时放宽的时长。此时只有业务端口上的往来，间隔较长；车机在它自身的时限（比声明的基数多一秒）
/// 之后拆除连接，再多等待两秒即可得知。
pub const AWAY_MARGIN: Duration = Duration::from_secs(3);

/// 转接盒与车机之间的连接是无线的还是有线的。车机对两者各声明一个时限。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Medium {
    #[default]
    Wireless,
    Wired,
}

/// 车机要求的画面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    /// 车机请求的尺寸，即它用于显示画面的屏区。
    pub requested: (u32, u32),
    /// 手机应答并据以输出画面的码流尺寸，见 [`Config::stream_size`]。
    pub stream: Size,
}

/// 向会话报告的能力所依据的各项：各项不变时，能力不变。
///
/// 据此可以判断已报告的能力是否仍与对车机的了解相符，而不必重新写出能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Basis {
    /// 应答给车机的码流尺寸。
    pub stream: Size,
    /// 每秒的帧数上限。
    pub frame_rate: u8,
    /// 屏幕可以触控。
    pub touch: bool,
    /// 车机提供麦克风。
    pub microphone: bool,
}

impl Basis {
    /// 由这些项写出的能力。
    ///
    /// - 画面：只有 H.264 一种编码（其他编码的视频配置不被接受，见 [`Config::parse`]）；尺寸只有一种，
    ///   即应答给车机的码流尺寸。
    /// - 声音：车机不报告它可播放的格式，四路均按 [`audio::formats`] 报告。车机要求某条音轨的声音改由
    ///   蓝牙传输时（[`Routing`]）仍经本连接发送：转接盒与车机之间没有其他声音通路。
    /// - 输入：按键与旋钮总在其内：车机的系统按键经控制端口到达，方向盘与面板上的键、
    ///   旋钮经请求通道到达（见 [`crate::button`]），车机不声明它具有其中哪些。
    pub fn offer(self) -> SinkOffer {
        let microphone = match self.microphone {
            true => microphone::formats(),
            false => Vec::new(),
        };
        SinkOffer {
            video: Some(VideoWanted {
                codecs: vec![Codec::H264],
                sizes: vec![self.stream],
                max_frame_rate: self.frame_rate,
            }),
            audio: PerLane {
                media: audio::formats(),
                guidance: audio::formats(),
                voice: audio::formats(),
                call: audio::formats(),
            },
            microphone,
            inputs: InputKinds {
                touch: self.touch,
                keys: true,
                rotary: true,
            },
        }
    }
}

/// 对当前所连接的车机的了解。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Car {
    declared: Option<Declared>,
    capture: Option<Config>,
    routing: Option<Routing>,
}

impl Car {
    /// 车机在握手中声明了它的能力。
    pub fn declare(&mut self, declared: Declared) {
        self.declared = Some(declared);
    }

    /// 车机在控制端口上给出了视频配置。
    pub fn configure(&mut self, config: Config) {
        self.capture = Some(config);
    }

    /// 车机对各条音轨的声音经何处传输提出了要求。
    pub fn route(&mut self, routing: Routing) {
        self.routing = Some(routing);
    }

    /// 车机对各条音轨提出的要求。车机没有提出时为 `None`。
    ///
    /// 该要求不改变本端的做法（见 [`Car::offer`]），保留下来供查看。
    pub fn routing(&self) -> Option<Routing> {
        self.routing
    }

    fn declared<T>(&self, item: impl FnOnce(&Declared) -> Option<T>) -> Option<T> {
        self.declared.as_ref().and_then(item)
    }

    /// 车机要求的画面。车机给出视频配置之前为 `None`。
    pub fn picture(&self) -> Option<Picture> {
        let config = self.capture.as_ref()?;
        let (width, height) = config.stream_size(MAX_STREAM_DIMENSION);
        // 码流的边长不超过 [`MAX_STREAM_DIMENSION`]。
        let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
        Some(Picture {
            requested: (config.width, config.height),
            stream: Size {
                width: side(width),
                height: side(height),
            },
        })
    }

    /// 每秒的帧数上限：车机在视频配置中要求的帧率与转接盒自身的上限 `most` 之中较小的一个。
    /// 车机要求的帧率为零表示不作限定。
    pub fn frame_rate(&self, most: u8) -> u8 {
        match self.capture.as_ref().map(|config| config.fps) {
            Some(wanted @ 1..) => u8::try_from(wanted).unwrap_or(u8::MAX).min(most),
            Some(0) | None => most,
        }
    }

    /// 车机的屏幕能否触控。车机没有声明时按可以触控对待：投屏应用的界面通常显示在可触控的中控屏上。
    pub fn touch(&self) -> bool {
        self.declared(|declared| declared.screen_touch)
            .unwrap_or(true)
    }

    /// 车机的麦克风可提供的格式。车机声明不提供麦克风时，没有任何格式；没有声明时按提供对待，
    /// 请求录音而车机无法录音时，车机只是不回传声音。
    pub fn microphone(&self) -> Vec<Format> {
        match self.records() {
            true => microphone::formats(),
            false => Vec::new(),
        }
    }

    /// 车机是否提供麦克风：它声明不提供时为否，没有声明时按提供对待。
    fn records(&self) -> bool {
        self.declared(|declared| declared.mic) != Some(false)
    }

    /// 画面在显示期间，车机在各条连接上达到该时长没有任何数据时，认定它已掉线。
    ///
    /// 取车机为该种连接声明的时限，限定在 [`QUIET_SHORTEST`] 与 [`QUIET_LONGEST`] 之间；
    /// 车机没有声明时取 [`QUIET_WIRELESS`] 或 [`QUIET_WIRED`]。
    pub fn quiet(&self, medium: Medium) -> Duration {
        let (stated, unstated) = match medium {
            Medium::Wireless => (
                self.declared(|declared| declared.timeout_wireless),
                QUIET_WIRELESS,
            ),
            Medium::Wired => (self.declared(|declared| declared.timeout), QUIET_WIRED),
        };
        match stated.map(u64::try_from) {
            Some(Ok(seconds)) => Duration::from_secs(seconds).clamp(QUIET_SHORTEST, QUIET_LONGEST),
            // 负数不是时限。
            Some(Err(_)) | None => unstated,
        }
    }

    /// 向会话报告的能力所依据的各项。车机给出视频配置之前无从报告，为 `None`。
    /// `most_frame_rate` 是转接盒自身的帧率上限。
    pub fn basis(&self, most_frame_rate: u8) -> Option<Basis> {
        let picture = self.picture()?;
        Some(Basis {
            stream: picture.stream,
            frame_rate: self.frame_rate(most_frame_rate),
            touch: self.touch(),
            microphone: self.records(),
        })
    }

    /// 向会话报告的能力（见 [`Basis::offer`]）。车机给出视频配置之前无从报告，为 `None`。
    pub fn offer(&self, most_frame_rate: u8) -> Option<SinkOffer> {
        self.basis(most_frame_rate).map(Basis::offer)
    }
}
