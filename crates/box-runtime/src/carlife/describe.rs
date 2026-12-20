//! 以文字说明 CarLife 的车机报告的内容，以及由此得出的结论。

use proto_carlife::car::{Car, Profile};
use proto_carlife::sink::Settings;

/// 以文字逐行说明车机报告的内容，以及由此得出的结论。结论按 `settings` 得出：它是对车机扮演手机时
/// 实际所用的设定，其中有转接盒自身的帧率上限。
pub fn describe(known: &Car, settings: &Settings) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(version) = known.version {
        let (major, minor) = (version.major, version.minor);
        lines.push(format!("车机：协议的版本 {major}.{minor}"));
    }
    if let Some(device) = &known.device {
        let text = |item: &str| match item {
            "" => "未报告".to_string(),
            item => item.to_string(),
        };
        lines.push(format!(
            "车机的设备信息：系统 {} {}，品牌 {}，制造商 {}，型号 {}",
            text(&device.os),
            text(&device.release),
            text(&device.brand),
            text(&device.manufacturer),
            text(&device.model)
        ));
    }
    let features = known.features;
    if features.listed {
        let stated =
            |item: Option<i32>| item.map_or("未给出".to_string(), |value| value.to_string());
        lines.push(format!(
            "车机的功能表：麦克风 {}，声音的传送方式 {}，媒体声音的采样率 {}，内容加密 {}",
            stated(features.microphone),
            stated(features.sound_path),
            stated(features.media_rate),
            if features.encryption {
                "要求"
            } else {
                "不要求"
            }
        ));
    }
    let Some(basis) = known.basis() else {
        lines.push("车机尚未报告显示区域".to_string());
        return lines;
    };
    let wished = match basis.frame_rate {
        0 => "没有要求帧率".to_string(),
        rate => format!("要求每秒 {rate} 帧"),
    };
    let (width, height) = (basis.screen.width, basis.screen.height);
    lines.push(format!("车机的显示区域：{width}×{height}，{wished}"));
    let offer = basis.offer(settings.max_frame_rate);
    let sizes = offer.video.iter().flat_map(|video| &video.sizes);
    let sizes: Vec<String> = sizes
        .map(|size| format!("{}×{}", size.width, size.height))
        .collect();
    let most = offer.video.as_ref().map_or(0, |video| video.max_frame_rate);
    let sets = match known.profile() {
        Some(Profile::Kept) => "参数集只随第一个关键帧给出",
        Some(Profile::Repeated) => "每个关键帧带有参数集",
        None => "协议的版本不受支持",
    };
    let have = |present: bool| if present { "有" } else { "无" };
    lines.push(format!(
        "结论：画面可选 {}，每秒至多 {} 帧，{sets}，声音{}，麦克风{}，内容{}",
        sizes.join("、"),
        most,
        if basis.sound {
            "经本连接播放"
        } else {
            "不经本连接播放"
        },
        have(basis.microphone),
        if features.encryption {
            "加密"
        } else {
            "不加密"
        }
    ));
    lines
}
