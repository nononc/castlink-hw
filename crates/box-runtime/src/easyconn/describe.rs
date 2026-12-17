//! 以文字说明车机报告的内容，以及由此得出的结论。

use proto_easyconn::car::Car;
use proto_easyconn::client_info::{Bits, CarInfo, Flag};
use proto_easyconn::sink::Settings;

/// 以文字逐行说明车机报告的内容，以及由此得出的结论。结论按 `settings` 得出：它是对车机扮演手机时
/// 实际所用的设定，其中有连接所经的介质与转接盒自身的帧率上限。
///
/// 车机的标识（编号、蓝牙地址、配对码）只说明是否报告，不写出取值。
pub fn describe(reported: Option<&CarInfo>, known: &Car, settings: &Settings) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(info) = reported {
        lines.extend(identity(info));
        lines.extend(declared(info));
    }
    if let Some(routing) = known.routing() {
        let place = |over_link: Option<bool>| match over_link {
            Some(true) => "经本连接",
            Some(false) => "经蓝牙",
            None => "未说明",
        };
        lines.push(format!(
            "车机对各条音轨的要求：播报{}，识别{}，对讲{}，音乐{}",
            place(routing.prompt),
            place(routing.recognition),
            place(routing.talkie),
            place(routing.music)
        ));
    }
    let Some(picture) = known.picture() else {
        lines.push("车机尚未给出视频配置".to_string());
        return lines;
    };
    let (width, height) = picture.requested;
    lines.push(format!("车机请求的屏区：{width}×{height}"));
    let have = |present: bool| if present { "有" } else { "无" };
    lines.push(format!(
        "结论：码流 {}×{}，每秒至多 {} 帧，触控{}，麦克风{}，{} 秒没有数据时判定掉线",
        picture.stream.width,
        picture.stream.height,
        known.frame_rate(settings.max_frame_rate),
        have(known.touch()),
        have(!known.microphone().is_empty()),
        known.quiet(settings.medium).as_secs()
    ));
    lines
}

/// 车机的身份：品牌、型号与版本写出；标识只说明是否报告。
fn identity(info: &CarInfo) -> Vec<String> {
    let identity = &info.identity;
    let text = |item: &Option<String>| item.clone().unwrap_or("未报告".to_string());
    let held = |item: &Option<String>| {
        if item.is_some() {
            "已报告"
        } else {
            "未报告"
        }
    };
    vec![
        format!(
            "车机：品牌 {}，型号 {}，配置 {}",
            text(&identity.car_brand),
            text(&identity.car_model),
            text(&identity.car_config)
        ),
        format!(
            "投屏应用：{}，版本 {}（{}），库 {}，渠道 {}，类别 {}",
            text(&identity.app_package),
            text(&identity.app_version),
            text(&identity.app_build),
            text(&identity.sdk_version),
            text(&identity.channel),
            text(&identity.flavor)
        ),
        format!(
            "标识（不写出取值）：编号{}，蓝牙地址{}，配对码{}",
            held(&identity.huid),
            held(&identity.bt_address),
            held(&identity.bt_pin)
        ),
    ]
}

/// 车机声明的能力中与投屏有关的各项，以及未被识别的键。
fn declared(info: &CarInfo) -> Vec<String> {
    let declared = &info.declared;
    fn stated<T: ToString>(item: Option<T>) -> String {
        item.map_or("未声明".to_string(), |value| value.to_string())
    }
    fn named<F: Flag + std::fmt::Debug>(set: Option<Bits<F>>) -> String {
        let Some(set) = set else {
            return "未声明".to_string();
        };
        let mut names: Vec<String> = set.named().map(|flag| format!("{flag:?}")).collect();
        if set.unnamed() != 0 {
            names.push(format!("没有名称的位 {:#x}", set.unnamed()));
        }
        if names.is_empty() {
            "无".to_string()
        } else {
            names.join("、")
        }
    }
    let mut lines = vec![
        format!(
            "接入方式：本次的编号 {}；开放的有 {}",
            stated(declared.transport),
            named(declared.connects)
        ),
        format!("附加功能：{}", named(declared.functions)),
        format!(
            "声明：可触控 {}，提供麦克风 {}（特性 {}），无线连接的时限 {}，有线连接的时限 {}",
            stated(declared.screen_touch),
            stated(declared.mic),
            named(declared.mic_features),
            stated(declared.timeout_wireless),
            stated(declared.timeout)
        ),
        format!(
            "屏幕：方向的编号 {}，密度 {}（可用于计算 {}），产品形态 {}",
            stated(declared.screen_type),
            stated(declared.dpi),
            stated(declared.enable_dpi),
            stated(declared.product_type)
        ),
    ];
    if !info.unrecognised.is_empty() {
        lines.push(format!("未被识别的键：{}", info.unrecognised.join("、")));
    }
    lines
}
