//! 握手中双方互报的信息：车机在业务端口的第一条连接上发送 `0x10010` 并附带一份 JSON，手机用 `0x10011` 应答自身的信息。
//!
//! 同一种协议的各台车机能力不同，每台车机在这份 JSON 中报告它自身的情况。其中的各项分为两组：
//! 它是哪一台车机（[`Identity`]），以及它声明的能力（[`Declared`]）。扮演手机的一侧只依据后者行事，
//! 前者仅用于辨认与记录。
//!
//! 读取时从宽处理：一项缺失或类型不符时视为没有，不报错；只有内容不是 JSON 对象时才视为无法解析。
//! 此处未列出的键不丢弃，其名称保留在 [`CarInfo::unrecognised`] 中：其他版本的车机增加的项由此可见。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnClientInfo.swift`、`EasyConnPhoneInfo.swift`
//! 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::marker::PhantomData;

use bytes::Bytes;
use serde_json::{Map, Value};

/// 车机在握手中报告的内容（`0x10010` 的 JSON）。各项均可缺省。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarInfo {
    pub identity: Identity,
    pub declared: Declared,
    /// 报告中出现而此处未列出的键，按字典序排列。
    pub unrecognised: Vec<String>,
}

/// 车机的身份：它是哪一台、哪一款、运行哪个版本的投屏应用。这些内容不决定扮演手机一侧的任何行为。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    pub huid: Option<String>,
    pub hu_name: Option<String>,
    pub uuid: Option<String>,
    pub car_brand: Option<String>,
    pub car_model: Option<String>,
    pub car_config: Option<String>,
    pub bt_name: Option<String>,
    pub bt_address: Option<String>,
    pub bt_pin: Option<String>,
    pub sdk_version: Option<String>,
    pub pxc_version: Option<String>,
    /// 车机投屏应用的包名、版本名、版本号。版本号有时写成数字、有时写成文字，一律作为文字保留。
    pub app_package: Option<String>,
    pub app_version: Option<String>,
    pub app_build: Option<String>,
    pub channel: Option<String>,
    pub flavor: Option<String>,
    /// 车机的语音唤醒词。
    pub wakeup_word: Option<String>,
    /// 车机报告时它自身的时钟，自 1970 年起的毫秒数。
    pub clock: Option<i64>,
}

/// 车机声明的能力。一项为 `None` 表示车机没有声明，采用何种缺省由使用该项的一方决定。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declared {
    /// 车机认为本次连接所走的接入方式的编号。
    pub transport: Option<i64>,
    /// 车机开放的各种接入方式。
    pub connects: Option<Connects>,
    /// 车机判定手机掉线所用时限的基数，单位为秒：有线连接时的，以及无线连接时的。
    pub timeout: Option<i64>,
    pub timeout_wireless: Option<i64>,
    /// 画面的两条连接断开时，车机可以只重建画面。
    pub mirror_reconnect: Option<bool>,
    /// 车机需要手机为它校时。「声明不需要」与「未声明」是两种不同的情况。
    pub sync_correct_time: Option<bool>,
    pub sock_server_auth: Option<bool>,

    /// 屏幕的方向与形状的编号。
    pub screen_type: Option<i64>,
    pub dpi: Option<i64>,
    /// `dpi` 一项是否可用于计算界面的大小。
    pub enable_dpi: Option<bool>,
    pub landscape_adaptive: Option<bool>,
    pub mirror_mode: Option<i64>,
    pub screen_mirroring: Option<bool>,

    /// 车机的屏幕可以触控。车机的界面显示在仪表上时不可触控。
    pub screen_touch: Option<bool>,
    pub hid: Option<bool>,
    pub mirror_overlay_touch: Option<bool>,
    pub download_screen_events: Option<bool>,

    /// 车机提供麦克风。车厂把它配置为使用手机自身的麦克风时，声明为不提供。
    pub mic: Option<bool>,
    pub mic_features: Option<MicFeatures>,
    /// 车机要求手机不使用手机一侧的语音助手。
    pub disable_vr: Option<bool>,
    pub speech_engine: Option<i64>,
    pub bt_call: Option<bool>,
    pub bt_setting: Option<bool>,
    pub bluetooth_policy: Option<i64>,
    pub bt_call_records: Option<bool>,
    pub hide_call_info: Option<bool>,
    pub phone_signal: Option<bool>,

    /// 车机声明的各项附加功能。
    pub functions: Option<Functions>,
    pub product_type: Option<i64>,
    pub third_party_app: Option<bool>,
    pub ota_update: Option<bool>,
    pub ota_speed_up: Option<bool>,
    pub back_desktop: Option<bool>,
    pub back_desktop_new: Option<bool>,
    pub rv_for_adb: Option<bool>,
}

/// 内容不是一个 JSON 对象。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// 以位表示的一种选项：每一项占一位。
pub trait Flag: Copy + 'static {
    /// 全部有名称的项，按位从低到高排列。
    const ALL: &'static [Self];

    /// 该项所占的位。
    fn bit(self) -> u64;
}

/// 一组以位表示的选项。车机报告的数原样保留，其中没有名称的位不丢弃。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bits<F> {
    pub raw: u64,
    of: PhantomData<F>,
}

impl<F: Flag> Bits<F> {
    pub const fn new(raw: u64) -> Self {
        Bits {
            raw,
            of: PhantomData,
        }
    }

    /// 是否含有该项。
    pub fn has(self, flag: F) -> bool {
        self.raw & flag.bit() != 0
    }

    /// 其中有名称的各项，按位从低到高排列。
    pub fn named(self) -> impl Iterator<Item = F> {
        F::ALL.iter().copied().filter(move |flag| self.has(*flag))
    }

    /// 其中没有名称的各位。
    pub fn unnamed(self) -> u64 {
        F::ALL
            .iter()
            .fold(self.raw, |rest, flag| rest & !flag.bit())
    }
}

/// 车机声明的各项附加功能（`supportFunction`）。
pub type Functions = Bits<Function>;
/// 车机开放的各种接入方式（`supportConnect`）。
pub type Connects = Bits<Connect>;
/// 车机麦克风的各项特性（`carMicSupportFeature`）。
pub type MicFeatures = Bits<MicFeature>;

/// 车机的一项附加功能。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    /// 手机上的输入框可以使用车机的键盘。
    Input = 0x1,
    SpeechWake = 0x2,
    /// 语音对话的文字可以显示在车机上。
    VrText = 0x4,
    BtMusic = 0x8,
    BtAutoPair = 0x10,
    /// 车机可以自行开启热点。
    HuHotspot = 0x20,
    Gps = 0x40,
    WifiQrConnect = 0x80,
    BtCallByHu = 0x100,
    Dlna = 0x200,
    PhoneControlCar = 0x400,
    /// 声音可以经投屏的连接送到车机播放。
    MediaTransportViaEc = 0x800,
    AndroidParallelWorld = 0x1000,
    /// 可以经低功耗蓝牙商定如何联网。
    BleConnect = 0x2000,
    BleHid = 0x4000,
    MirrorOverlay = 0x8000,
    VirtualInstrument = 0x1_0000,
    MultStreams = 0x2_0000,
    WebCarDvr = 0x4_0000,
}

impl Flag for Function {
    const ALL: &'static [Function] = &[
        Function::Input,
        Function::SpeechWake,
        Function::VrText,
        Function::BtMusic,
        Function::BtAutoPair,
        Function::HuHotspot,
        Function::Gps,
        Function::WifiQrConnect,
        Function::BtCallByHu,
        Function::Dlna,
        Function::PhoneControlCar,
        Function::MediaTransportViaEc,
        Function::AndroidParallelWorld,
        Function::BleConnect,
        Function::BleHid,
        Function::MirrorOverlay,
        Function::VirtualInstrument,
        Function::MultStreams,
        Function::WebCarDvr,
    ];

    fn bit(self) -> u64 {
        self as u64
    }
}

/// 车机的一种接入方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connect {
    Adb = 0x1,
    /// 安卓手机经 USB 以附件方式接入。
    Aoa = 0x2,
    Wifi = 0x4,
    WifiDirect = 0x8,
    Airplay = 0x10,
    Eap = 0x20,
    /// iPhone 经 USB 的复用通道接入。
    Mux = 0x40,
    Lightning = 0x80,
    IphoneWifi = 0x100,
    AndroidWifi = 0x200,
    UsbAirplay = 0x400,
    WifiAirplay = 0x800,
}

impl Flag for Connect {
    const ALL: &'static [Connect] = &[
        Connect::Adb,
        Connect::Aoa,
        Connect::Wifi,
        Connect::WifiDirect,
        Connect::Airplay,
        Connect::Eap,
        Connect::Mux,
        Connect::Lightning,
        Connect::IphoneWifi,
        Connect::AndroidWifi,
        Connect::UsbAirplay,
        Connect::WifiAirplay,
    ];

    fn bit(self) -> u64 {
        self as u64
    }
}

/// 车机麦克风的一项特性。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicFeature {
    /// 车机自行消除回声。
    EchoCancellation = 0x1,
    /// 回声由手机消除。
    EchoCancellationViaPhone = 0x2,
    /// 只录制左声道。
    LeftChannelRecord = 0x4,
}

impl Flag for MicFeature {
    const ALL: &'static [MicFeature] = &[
        MicFeature::EchoCancellation,
        MicFeature::EchoCancellationViaPhone,
        MicFeature::LeftChannelRecord,
    ];

    fn bit(self) -> u64 {
        self as u64
    }
}

/// 一份 JSON 对象中尚未读取的各项：每读取一项即取走该项，最后剩余的是没有被读取的键。
struct Fields(Map<String, Value>);

impl Fields {
    /// 非空的字符串。
    fn text(&mut self, key: &str) -> Option<String> {
        match self.0.remove(key)? {
            Value::String(text) if !text.is_empty() => Some(text),
            _ => None,
        }
    }

    /// 字符串原样保留；数写成十进制。其他类型不接受。
    fn textual(&mut self, key: &str) -> Option<String> {
        match self.0.remove(key)? {
            Value::String(text) if !text.is_empty() => Some(text),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    /// 一个 JSON 数，取为整数。写成字符串的数不接受。
    fn number(&mut self, key: &str) -> Option<i64> {
        self.0.remove(key)?.as_i64()
    }

    /// 一个不为负的整数，各位各表示一个选项。
    fn bits(&mut self, key: &str) -> Option<u64> {
        self.0.remove(key)?.as_u64()
    }

    /// 一个 JSON 布尔值。数与字符串均不接受。
    fn flag(&mut self, key: &str) -> Option<bool> {
        self.0.remove(key)?.as_bool()
    }
}

impl CarInfo {
    /// 从宽读取车机的报告。内容不是对象时无法解析。
    pub fn parse(body: &[u8]) -> Result<CarInfo, Unreadable> {
        let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
            return Err(Unreadable);
        };
        let mut fields = Fields(fields);
        let identity = Identity {
            huid: fields.text("HUID"),
            hu_name: fields.text("HUName"),
            uuid: fields.text("uuid"),
            car_brand: fields.text("carBrand"),
            car_model: fields.text("carModel"),
            car_config: fields.text("carConfig"),
            bt_name: fields.text("btName"),
            bt_address: fields.text("btAddress"),
            bt_pin: fields.text("btPin"),
            sdk_version: fields.text("sdkVersion"),
            pxc_version: fields.textual("pxcVersion"),
            app_package: fields.text("package_name"),
            app_version: fields.textual("version_name"),
            app_build: fields.textual("version_code"),
            channel: fields.textual("channel"),
            flavor: fields.textual("flavor"),
            wakeup_word: fields.text("wakeupWord"),
            clock: fields.number("currentHUTime"),
        };
        let declared = Declared {
            transport: fields.number("transportType"),
            connects: fields.bits("supportConnect").map(Bits::new),
            timeout: fields.number("socketTimeoutPeriod"),
            timeout_wireless: fields.number("socketTimeoutPeriodWifi"),
            mirror_reconnect: fields.flag("supportMirrorReconnect"),
            sync_correct_time: fields.flag("supportSyncCorrectTime"),
            sock_server_auth: fields.flag("enableSockServerAuth"),
            screen_type: fields.number("screenType"),
            dpi: fields.number("dpi"),
            enable_dpi: fields.flag("enableDPI"),
            landscape_adaptive: fields.flag("supportLandscapeAdaptive"),
            mirror_mode: fields.number("mirrorMode"),
            screen_mirroring: fields.flag("supportScreenMirroring"),
            screen_touch: fields.flag("supportScreenTouch"),
            hid: fields.flag("supportHID"),
            mirror_overlay_touch: fields.flag("supportMirrorOverlayTouch"),
            download_screen_events: fields.flag("supportDownloadScreenEvt"),
            mic: fields.flag("supportMic"),
            mic_features: fields.bits("carMicSupportFeature").map(Bits::new),
            disable_vr: fields.flag("disableVR"),
            speech_engine: fields.number("supportSpeechEngine"),
            bt_call: fields.flag("supportBTCall"),
            bt_setting: fields.flag("supportBTSetting"),
            bluetooth_policy: fields.number("bluetoothPolicy"),
            bt_call_records: fields.flag("useBTCallRecords"),
            hide_call_info: fields.flag("disableShowCallInfo"),
            phone_signal: fields.flag("supportPhoneSignal"),
            functions: fields.bits("supportFunction").map(Bits::new),
            product_type: fields.number("productType"),
            third_party_app: fields.flag("supportThirdPartyApp"),
            ota_update: fields.flag("supportOTAUpdate"),
            // 车机一侧的键名即如此拼写。
            ota_speed_up: fields.flag("supportOTASpeenUp"),
            back_desktop: fields.flag("supportBackDesktop"),
            back_desktop_new: fields.flag("supportBackDesktopNew"),
            rv_for_adb: fields.flag("supportRVForAdb"),
        };
        Ok(CarInfo {
            identity,
            declared,
            unrecognised: fields.0.into_iter().map(|(key, _)| key).collect(),
        })
    }
}

/// 握手中手机向车机报告的自身信息（`0x10011` 的报文体）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneInfo {
    /// 安装时随机生成的标识（`phoneUUID`），不是硬件编号。为空时不报告。
    pub identifier: Option<String>,
    pub brand: String,
    pub model: String,
    pub system: String,
    pub system_version: Option<String>,
    /// 本应用的包名。为空时不报告。
    pub package: Option<String>,
    /// 本应用的构建号。始终报告。
    pub version_code: i64,
}

impl Default for PhoneInfo {
    fn default() -> Self {
        PhoneInfo {
            identifier: None,
            brand: String::from("Apple"),
            model: String::from("iPhone"),
            system: String::from("iOS"),
            system_version: None,
            package: None,
            version_code: 0,
        }
    }
}

impl PhoneInfo {
    /// `0x10011` 的报文体。键按字典序排列，相同的内容每次写出相同的字节。
    ///
    /// `token` 恒为零：非零的 token 会与视频帧头冲突，导致首帧无法解析。`requests_mirror_rebuild` 为真时声明
    /// `mirrorRequestReconnect`：画面端口的连接断开时，车机只重建画面，不拆除整个会话。
    pub fn handshake_body(&self, requests_mirror_rebuild: bool) -> Bytes {
        let mut object = Map::new();
        let put = |object: &mut Map<String, Value>, key: &str, value: Value| {
            object.insert(key.to_string(), value);
        };
        put(&mut object, "pxcVersion", Value::from("1.0.2"));
        put(&mut object, "phoneBrand", Value::from(self.brand.as_str()));
        put(&mut object, "phoneModel", Value::from(self.model.as_str()));
        put(&mut object, "phoneOs", Value::from(self.system.as_str()));
        put(&mut object, "versionCode", Value::from(self.version_code));
        put(&mut object, "supportH264IFrame", Value::from(true));
        put(&mut object, "supportFunction", Value::from(0));
        put(&mut object, "supportSyncCorrectTime", Value::from(false));
        put(&mut object, "token", Value::from(0));
        if let Some(identifier) = self.identifier.as_deref().filter(|id| !id.is_empty()) {
            put(&mut object, "phoneUUID", Value::from(identifier));
        }
        if let Some(version) = self.system_version.as_deref().filter(|v| !v.is_empty()) {
            put(&mut object, "phoneOsVersion", Value::from(version));
        }
        if let Some(package) = self.package.as_deref().filter(|p| !p.is_empty()) {
            put(&mut object, "package", Value::from(package));
        }
        if requests_mirror_rebuild {
            put(&mut object, "mirrorRequestReconnect", Value::from(true));
        }
        Bytes::from(Value::Object(object).to_string())
    }
}
