//! 配件的能力表：手机通过 `GET /info` 取得，据此决定画面的尺寸、输出哪些声音、识别哪些输入设备。
//!
//! 声音在表中按流的种类与用途逐项列出。每一项有一种未压缩的格式，即该用途的声音在中间模型中对应的一路
//! （见 [`streams::lane`]）的格式；若干项另有 Opus 的几种格式：手机采用其中一种时，
//! 转接盒把它解码为该路的格式。解码器无法给出该路的格式时，该项不列出 Opus；计划中没有该路时仍然列出，
//! 手机以它打开的一路只接收、不交付，与该项的未压缩格式相同。
//! 手机会请求车机麦克风的声音的各项另带输入格式：输入与输出同属一路流、格式相同，因此该项的未压缩格式是
//! 麦克风可用的格式之一时，输入的未压缩格式即为该格式，否则填写 [`SPEECH`]；该项列出的 Opus 的格式同样
//! 列为输入格式，手机采用时麦克风的声音由转接盒编码。
//! 先缓冲后播放的流（102）不列出。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayReceiverControl/CarPlayReceiverInfo.swift` 写成，其中各种用途的
//! 清单在 CastLink 中改写自 CarWithin。出处见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use box_model::audio::{Format, Lane, PerLane};
use box_model::capability::Bounds;
use box_model::video::Size;
use bytes::Bytes;

use crate::audio;
use crate::hid::Device;
use crate::modes;
use crate::pairing::Identity;
use crate::plist::Value;
use crate::streams::{self, Kind, Purpose};

/// 未另行给出时报告的屏幕物理宽度，单位为毫米。
pub const DEFAULT_WIDTH_MM: u16 = 200;
/// 手机可输出的画面尺寸：宽与高均在 320 与 3840 之间且为偶数，面积不超过 3840×2160。
pub const SIZES: Bounds = Bounds {
    smallest: Size {
        width: 320,
        height: 320,
    },
    largest: Size {
        width: 3840,
        height: 3840,
    },
    most_pixels: 3840 * 2160,
    even: true,
};
/// 手机每秒输出的帧数上限。
pub const FASTEST: u8 = 60;
/// 计划中没有的一路声音、麦克风无法采用所在一项的格式时的输入，在表中填写的格式。
pub const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
/// 表示 [`SPEECH`] 的标志位。
const SPEECH_BIT: u64 = 0x10;
/// 表示 Opus 的各种格式的标志位：16 kHz、24 kHz、48 kHz，均为单声道。
const OPUS_16: u64 = 0x1000_0000;
const OPUS_24: u64 = 0x2000_0000;
const OPUS_48: u64 = 0x4000_0000;

const DISPLAY_UUID: &str = "b7e6c5a0-1111-4000-8000-000000000001";
const SOURCE_VERSION: &str = "509.11";
const BRAND: &str = "CastLink";
const MODEL: &str = "CastLink1,1";

/// 决定报告给手机的能力表的各项参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// 在手机上显示的名称。
    pub name: String,
    /// 设备标识，格式同以冒号分隔的 MAC 地址。
    pub device_id: String,
    /// 画面的尺寸。手机可输出的尺寸见 [`SIZES`]。
    pub size: Size,
    /// 每秒的帧数上限。
    pub max_frame_rate: u8,
    /// 屏幕的物理宽度，单位为毫米。手机据此决定界面的点数与图像的倍数。
    pub width_mm: u16,
    /// 各路声音的格式。没有任何一路时不报告声音。
    pub audio: PerLane<Option<Format>>,
    /// 车机麦克风可用的各种格式。
    pub microphone: Vec<Format>,
    /// 是否接受 H.265 的画面。
    pub hevc: bool,
    /// 方向盘位于右侧。
    pub right_hand_drive: bool,
}

impl Profile {
    /// 是否有任何一路声音。
    pub fn sounds(&self) -> bool {
        Lane::ALL
            .into_iter()
            .any(|lane| self.audio.get(lane).is_some())
    }
}

/// 报告给手机的帧率上限：手机要求 30 到 60 之间、5 的倍数，取最接近的值。
pub fn frame_rate(max: u8) -> u8 {
    (max.clamp(30, FASTEST) + 2) / 5 * 5
}

/// 写入能力表的屏幕物理尺寸，整数毫米：宽在 2 与 500 之间时原样报告，否则按 [`DEFAULT_WIDTH_MM`] 报告；
/// 高按像素的宽高比由宽计算出，四舍五入。
///
/// 手机只接受整数毫米，超过 500 毫米时视为未报告。
pub fn physical(size: Size, width_mm: u16) -> (u16, u16) {
    let width_mm = if (2..=500).contains(&width_mm) {
        width_mm
    } else {
        DEFAULT_WIDTH_MM
    };
    let (width, height) = (u32::from(size.width.max(1)), u32::from(size.height));
    let height_mm = (u32::from(width_mm) * height + width / 2) / width;
    (
        width_mm,
        u16::try_from(height_mm.max(1)).unwrap_or(u16::MAX),
    )
}

/// 能力的各个标志位。不需要声音时清除与声音有关的标志位。
pub fn features(audio: bool) -> u64 {
    const ALL: u64 = 0x61_5653_AEE2;
    const AUDIO: u64 = 0x100_0454_0A00;
    if audio {
        ALL
    } else {
        ALL & !AUDIO
    }
}

/// 手机在网络上查找配件时所用的服务类型。
pub const SERVICE: &str = "_airplay._tcp";

/// 在网络上公布 [`SERVICE`] 时的各项附加说明：设备标识、能力的各个标志位（低 32 位在前）、状态的标志位、型号、
/// 版本，以及配对所用的标识与长期公钥。
///
/// 公布时尚不知道车机能否播放声音，能力的标志位按有声音给出；实际的能力以 [`info`] 为准。
pub fn notes(device_id: &str, identity: &Identity) -> [(&'static str, String); 8] {
    let bits = features(true);
    let mut key = String::new();
    for byte in identity.public() {
        key.push_str(&format!("{byte:02x}"));
    }
    [
        ("deviceid", String::from(device_id)),
        (
            "features",
            format!("0x{:x},0x{:x}", bits & 0xFFFF_FFFF, bits >> 32),
        ),
        ("flags", String::from("0x4")),
        ("model", String::from(MODEL)),
        ("srcvers", String::from(SOURCE_VERSION)),
        ("protovers", String::from("1.1")),
        ("pi", String::from_utf8_lossy(identity.id()).into_owned()),
        ("pk", key),
    ]
}

/// `GET /info` 的应答正文。
pub fn info(profile: &Profile) -> Value {
    let devices = Device::ALL.map(|device| hid_device(device, profile.size));
    let mut info = BTreeMap::from([
        (String::from("sourceVersion"), Value::string(SOURCE_VERSION)),
        (
            String::from("features"),
            Value::uint64(features(profile.sounds())),
        ),
        (String::from("statusFlags"), Value::integer(4)),
        (String::from("model"), Value::string(MODEL)),
        (String::from("manufacturer"), Value::string(BRAND)),
        (String::from("deviceID"), Value::string(&profile.device_id)),
        (
            String::from("bluetoothIDs"),
            Value::Array([Value::string(&profile.device_id)].into()),
        ),
        (String::from("name"), Value::string(&profile.name)),
        (
            String::from("rightHandDrive"),
            Value::Bool(profile.right_hand_drive),
        ),
        (String::from("keepAliveLowPower"), Value::Bool(false)),
        (String::from("keepAliveSendStatsAsBody"), Value::Bool(false)),
        (String::from("modes"), modes::initial(profile.sounds())),
        (
            String::from("extendedFeatures"),
            Value::Array(
                [
                    Value::string("vocoderInfo"),
                    Value::string("enhancedRequestCarUI"),
                ]
                .into(),
            ),
        ),
        (
            String::from("displays"),
            Value::Array([display(profile)].into()),
        ),
        (String::from("hidDevices"), Value::Array(devices.into())),
    ]);
    if profile.hevc {
        info.insert(String::from("hevcInfo"), Value::dict([]));
    }
    if profile.sounds() {
        info.insert(String::from("audioFormats"), audio_formats(profile));
        info.insert(String::from("audioLatencies"), audio_latencies());
    }
    Value::Dict(info)
}

/// 屏幕：像素、物理尺寸、帧率，以及一个覆盖整块屏幕的显示区域。
fn display(profile: &Profile) -> Value {
    let Size { width, height } = profile.size;
    let (width_mm, height_mm) = physical(profile.size, profile.width_mm);
    let safe_area = Value::dict([
        ("widthPixels", Value::integer(width)),
        ("heightPixels", Value::integer(height)),
        ("originXPixels", Value::integer(0)),
        ("originYPixels", Value::integer(0)),
        ("drawUIOutsideSafeArea", Value::Bool(true)),
    ]);
    let view_area = Value::dict([
        ("widthPixels", Value::integer(width)),
        ("heightPixels", Value::integer(height)),
        ("originXPixels", Value::integer(0)),
        ("originYPixels", Value::integer(0)),
        ("safeArea", safe_area),
    ]);
    Value::dict([
        ("uuid", Value::string(DISPLAY_UUID)),
        ("type", Value::integer(110)),
        ("maxFPS", Value::integer(frame_rate(profile.max_frame_rate))),
        ("widthPixels", Value::integer(width)),
        ("heightPixels", Value::integer(height)),
        ("widthPhysical", Value::integer(width_mm)),
        ("heightPhysical", Value::integer(height_mm)),
        // 旋钮（0x02）与高保真触控（0x08）。
        ("features", Value::integer(0x0A)),
        ("primaryInputDevice", Value::integer(1)),
        ("uiAppearanceMode", Value::integer(0)),
        ("uiAppearanceSetting", Value::integer(0)),
        ("mapAppearanceMode", Value::integer(0)),
        ("mapAppearanceSetting", Value::integer(0)),
        ("viewAreas", Value::Array([view_area].into())),
        ("initialViewArea", Value::integer(0)),
    ])
}

fn hid_device(device: Device, size: Size) -> Value {
    let name = match device {
        Device::Touch => "触控屏",
        Device::Knob => "旋钮",
        Device::Media => "多媒体键",
        Device::Telephony => "电话键",
    };
    Value::dict([
        ("hidProductID", Value::integer(1)),
        ("hidVendorID", Value::integer(2)),
        ("hidCountryCode", Value::integer(0)),
        ("uuid", Value::string(device.uuid())),
        ("name", Value::String(format!("{BRAND} {name}"))),
        ("displayUUID", Value::string(DISPLAY_UUID)),
        (
            "hidDescriptor",
            Value::Data(Bytes::from(device.descriptor(size.width, size.height))),
        ),
    ])
}

/// 各种用途的声音：流的种类、用途、手机在该项上是否会请求车机麦克风的声音，以及该项在未压缩的格式之外
/// 列出的 Opus 的格式。
///
/// 通话与语音识别两种用途都必须列出，且都必须带有输入格式；缺少任何一个时，手机认为整张表无效，不打开任何一路声音。
/// 通话一项的格式全部未经压缩时同样如此。
const AUDIO_USES: [(Kind, &str, bool, u64); 8] = [
    (Kind::Main, "compatibility", true, 0),
    (Kind::Alternate, "compatibility", false, 0),
    (Kind::Main, "default", true, OPUS_16 | OPUS_24),
    (Kind::Main, "media", false, 0),
    (Kind::Main, "alert", false, OPUS_48),
    (Kind::Main, "telephony", true, OPUS_16 | OPUS_24 | OPUS_48),
    (Kind::Main, "speechRecognition", true, OPUS_24),
    (Kind::Alternate, "default", false, OPUS_48),
];

/// 表示该未压缩格式的标志位。没有该项，或协商中没有该格式时，取 [`SPEECH`] 的标志位。
fn bit(format: Option<Format>) -> u64 {
    let wire = |format: Format| audio::Format {
        codec: audio::Codec::Pcm,
        sample_rate: format.sample_rate,
        channels: format.channels,
    };
    let bit = format.and_then(|format| wire(format).bit());
    bit.unwrap_or(SPEECH_BIT)
}

fn audio_formats(profile: &Profile) -> Value {
    let entry = |(kind, purpose, input, opus): (Kind, &str, bool, u64)| {
        let lane = streams::lane(kind, Purpose::named(purpose));
        let planned = *profile.audio.get(lane);
        // 计划中有该路而解码器无法给出它的格式时，只列出未压缩的格式：手机采用它，该路仍可交付。
        let decodable =
            |format: Format| audio_coding::supports(format.sample_rate, format.channels);
        let opus = if planned.is_none_or(decodable) {
            opus
        } else {
            0
        };
        let output = bit(planned) | opus;
        let mut entry = BTreeMap::from([
            (String::from("type"), Value::integer(kind.number())),
            (String::from("audioType"), Value::string(purpose)),
            (String::from("audioOutputFormats"), Value::uint64(output)),
        ]);
        if input {
            let spoken = planned.filter(|format| profile.microphone.contains(format));
            let input = Value::uint64(bit(spoken) | opus);
            entry.insert(String::from("audioInputFormats"), input);
        }
        Value::Dict(entry)
    };
    Value::Array(AUDIO_USES.map(entry).into())
}

/// 各种流出声的时延，单位为微秒。先按种类与用途逐项列出，再按种类各列一项，供未指明用途的请求使用。
fn audio_latencies() -> Value {
    const OUTPUT: i64 = 50_000;
    let listed = AUDIO_USES.into_iter().map(|(kind, purpose, ..)| {
        Value::dict([
            ("type", Value::integer(kind.number())),
            ("audioType", Value::string(purpose)),
            ("inputLatencyMicros", Value::integer(0)),
            ("outputLatencyMicros", Value::integer(OUTPUT)),
        ])
    });
    let fallbacks = [Kind::Main, Kind::Alternate].map(|kind| {
        Value::dict([
            ("type", Value::integer(kind.number())),
            ("inputLatencyMicros", Value::integer(0)),
            ("outputLatencyMicros", Value::integer(OUTPUT)),
        ])
    });
    Value::Array(listed.chain(fallbacks).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bit_written_for_a_missing_format_is_the_one_of_the_speech_format() {
        let speech = audio::Format {
            codec: audio::Codec::Pcm,
            sample_rate: SPEECH.sample_rate,
            channels: SPEECH.channels,
        };

        assert_eq!(speech.bit(), Some(SPEECH_BIT));
        assert_eq!(bit(None), SPEECH_BIT);
        assert_eq!(bit(Some(SPEECH)), SPEECH_BIT);
    }

    #[test]
    fn the_bits_written_for_opus_are_those_of_its_three_formats() {
        for (bit, sample_rate) in [(OPUS_16, 16_000), (OPUS_24, 24_000), (OPUS_48, 48_000)] {
            let opus = audio::Format {
                codec: audio::Codec::Opus,
                sample_rate,
                channels: 1,
            };

            assert_eq!(opus.bit(), Some(bit));
        }
    }
}
