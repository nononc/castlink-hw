//! 能力表：与按参考的能力表另行编写的内容逐项对照；帧率、物理尺寸与画面大小的界限；声音的格式。
//!
//! 对照的文本不是由此处的实现生成的，与 CastLink 的用例出自同一批：每个顶层键一行，整数、布尔值、文字、字节
//! 各有各的写法，类型不符时同样无法匹配。声音的两行（`audioFormats`、`audioLatencies`）除外：参考文本中各项的
//! 未压缩格式是固定的若干种，压缩格式另有 AAC；此处各项的未压缩格式随计划而定，压缩格式只有 Opus，
//! 这两行按此处的规则另行编写。

use box_model::audio::{Format, Lane, PerLane};
use box_model::video::Size;
use proto_carplay::info::{
    features, frame_rate, info, notes, physical, Profile, DEFAULT_WIDTH_MM, SERVICE, SIZES, SPEECH,
};
use proto_carplay::pairing::Identity;
use proto_carplay::plist::{parse, serialize, Value};

const STEREO: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
const WIDE: Format = Format {
    sample_rate: 24_000,
    channels: 1,
};

/// 媒体与播报是 48 kHz 双声道，语音助手 24 kHz 单声道，通话与麦克风 16 kHz 单声道。
fn sound() -> (PerLane<Option<Format>>, Vec<Format>) {
    let audio = PerLane {
        media: Some(STEREO),
        guidance: Some(STEREO),
        voice: Some(WIDE),
        call: Some(SPEECH),
    };
    (audio, vec![SPEECH])
}

fn profile(audio: bool, hevc: bool) -> Profile {
    let (audio, microphone) = if audio {
        sound()
    } else {
        (PerLane::default(), Vec::new())
    };
    Profile {
        name: "CastLink".to_string(),
        device_id: "02:43:4C:53:44:01".to_string(),
        size: Size {
            width: 1920,
            height: 1080,
        },
        max_frame_rate: 60,
        width_mm: DEFAULT_WIDTH_MM,
        audio,
        microphone,
        hevc,
        right_hand_drive: false,
    }
}

/// 整数写成十进制，布尔值写成 `true` / `false`，文字带引号，字节写成 `<十六进制>`，字典按键排序。
fn written(value: &Value) -> String {
    match value {
        Value::Bool(flag) => flag.to_string(),
        Value::Integer(number) => number.to_string(),
        Value::String(text) => format!("\"{text}\""),
        Value::Data(bytes) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("<{hex}>")
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(written).collect();
            format!("[{}]", items.join(","))
        }
        Value::Dict(fields) => {
            let fields: Vec<String> = fields
                .iter()
                .map(|(key, value)| format!("{key}:{}", written(value)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        other => panic!("能力表中不应有 {other:?}"),
    }
}

/// 每个顶层键一行，按键排序。先写成线上的字节再读回：比较的是线上的内容。
fn lines(value: &Value) -> Vec<String> {
    let wire = serialize(value).expect("可以序列化");
    let Ok(Value::Dict(fields)) = parse(&wire) else {
        panic!("顶层不是字典");
    };
    fields
        .iter()
        .map(|(key, value)| format!("{key} = {}", written(value)))
        .collect()
}

const WITH_SOUND_AND_H264: [&str; 17] = [
    r#"audioFormats = [{audioInputFormats:16,audioOutputFormats:32768,audioType:"compatibility",type:100},{audioOutputFormats:32768,audioType:"compatibility",type:101},{audioInputFormats:805306384,audioOutputFormats:805339136,audioType:"default",type:100},{audioOutputFormats:32768,audioType:"media",type:100},{audioOutputFormats:1073774592,audioType:"alert",type:100},{audioInputFormats:1879048208,audioOutputFormats:1879048208,audioType:"telephony",type:100},{audioInputFormats:536870928,audioOutputFormats:536870976,audioType:"speechRecognition",type:100},{audioOutputFormats:1073774592,audioType:"default",type:101}]"#,
    r#"audioLatencies = [{audioType:"compatibility",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"compatibility",inputLatencyMicros:0,outputLatencyMicros:50000,type:101},{audioType:"default",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"media",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"alert",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"telephony",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"speechRecognition",inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{audioType:"default",inputLatencyMicros:0,outputLatencyMicros:50000,type:101},{inputLatencyMicros:0,outputLatencyMicros:50000,type:100},{inputLatencyMicros:0,outputLatencyMicros:50000,type:101}]"#,
    r#"bluetoothIDs = ["02:43:4C:53:44:01"]"#,
    r#"deviceID = "02:43:4C:53:44:01""#,
    r#"displays = [{features:10,heightPhysical:113,heightPixels:1080,initialViewArea:0,mapAppearanceMode:0,mapAppearanceSetting:0,maxFPS:60,primaryInputDevice:1,type:110,uiAppearanceMode:0,uiAppearanceSetting:0,uuid:"b7e6c5a0-1111-4000-8000-000000000001",viewAreas:[{heightPixels:1080,originXPixels:0,originYPixels:0,safeArea:{drawUIOutsideSafeArea:true,heightPixels:1080,originXPixels:0,originYPixels:0,widthPixels:1920},widthPixels:1920}],widthPhysical:200,widthPixels:1920}]"#,
    r#"extendedFeatures = ["vocoderInfo","enhancedRequestCarUI"]"#,
    r#"features = 418060152546"#,
    r#"hidDevices = [{displayUUID:"b7e6c5a0-1111-4000-8000-000000000001",hidCountryCode:0,hidDescriptor:<050d0904a101050d0922a102093815002501750895018102150025010933750195018102950781030501268007093075109501810226380409318102c0050d0922a102093815002501750895018102150025010933750195018102950781030501268007093075109501810226380409318102c0c0>,hidProductID:1,hidVendorID:2,name:"CastLink 触控屏",uuid:"2a2a2a2a"},{displayUUID:"b7e6c5a0-1111-4000-8000-000000000001",hidCountryCode:0,hidDescriptor:<05010908a1010509090115002501750195018102050c0a23020a2402950281029505810105010901a100093009311581257f750895028102c009381581257f750895018106c0>,hidProductID:1,hidVendorID:2,name:"CastLink 旋钮",uuid:"2a2a2a2b"},{displayUUID:"b7e6c5a0-1111-4000-8000-000000000001",hidCountryCode:0,hidDescriptor:<050c0901a10115002506050c0a00000ab0000ab1000acd000ab5000ab6000a9e02750895018100c0>,hidProductID:1,hidVendorID:2,name:"CastLink 多媒体键",uuid:"2a2a2a2c"},{displayUUID:"b7e6c5a0-1111-4000-8000-000000000001",hidCountryCode:0,hidDescriptor:<050b0907a10115002511050b0900092009210926092f09b009b109b209b309b409b509b609b709b809b909ba09bb0507092a750895018100c0>,hidProductID:1,hidVendorID:2,name:"CastLink 电话键",uuid:"2a2a2a2d"}]"#,
    r#"keepAliveLowPower = false"#,
    r#"keepAliveSendStatsAsBody = false"#,
    r#"manufacturer = "CastLink""#,
    r#"model = "CastLink1,1""#,
    r#"modes = {appStates:[{appStateID:2,state:false},{appStateID:1,speechMode:-1},{appStateID:3,state:false}],resources:[{borrowConstraint:100,resourceID:1,takeConstraint:100,transferPriority:100,transferType:1,unborrowConstraint:100},{borrowConstraint:100,resourceID:2,takeConstraint:100,transferPriority:100,transferType:1,unborrowConstraint:100}]}"#,
    r#"name = "CastLink""#,
    r#"rightHandDrive = false"#,
    r#"sourceVersion = "509.11""#,
    r#"statusFlags = 4"#,
];

const WITHOUT_SOUND_AND_WITH_H265: [&str; 3] = [
    r#"features = 417987798242"#,
    r#"hevcInfo = {}"#,
    r#"modes = {appStates:[{appStateID:2,state:false},{appStateID:1,speechMode:-1},{appStateID:3,state:false}],resources:[{borrowConstraint:100,resourceID:1,takeConstraint:100,transferPriority:100,transferType:1,unborrowConstraint:100}]}"#,
];

#[test]
fn the_whole_list_matches_the_content_put_together_elsewhere() {
    assert_eq!(lines(&info(&profile(true, false))), WITH_SOUND_AND_H264);
}

#[test]
fn without_sound_and_with_h265_only_these_keys_differ() {
    let full = lines(&info(&profile(true, false)));
    let other = lines(&info(&profile(false, true)));
    let key = |line: &String| line.split(' ').next().expect("键").to_string();

    let mut differing: Vec<String> = other
        .iter()
        .filter(|line| !full.contains(line))
        .chain(full.iter().filter(|line| !other.contains(line)))
        .map(key)
        .collect();
    differing.sort();
    differing.dedup();
    assert_eq!(
        differing,
        [
            "audioFormats",
            "audioLatencies",
            "features",
            "hevcInfo",
            "modes"
        ]
    );
    for line in WITHOUT_SOUND_AND_WITH_H265 {
        assert!(other.iter().any(|written| written == line), "{line}");
    }
    assert!(!other.iter().any(|line| line.starts_with("audio")));
}

/// 表示 Opus 的三种格式（16 kHz、24 kHz、48 kHz，均为单声道）的标志位。
const OPUS_16: i64 = 0x1000_0000;
const OPUS_24: i64 = 0x2000_0000;
const OPUS_48: i64 = 0x4000_0000;
const OPUS: i64 = OPUS_16 | OPUS_24 | OPUS_48;

/// 能力表中声音的各项：流的种类、用途、输出格式的标志位、输入格式的标志位。
fn sound_entries(given: &Profile) -> Vec<(i64, String, i64, Option<i64>)> {
    let told = info(given);
    let entries = told.get("audioFormats").and_then(Value::as_array);
    let entry = |entry: &Value| {
        let number = |key: &str| entry.get(key).and_then(Value::as_i64);
        let purpose = entry.get("audioType").and_then(Value::as_str);
        (
            number("type").expect("种类"),
            purpose.expect("用途").to_string(),
            number("audioOutputFormats").expect("输出格式"),
            number("audioInputFormats"),
        )
    };
    entries.expect("有声音").iter().map(entry).collect()
}

#[test]
fn each_use_of_sound_is_told_in_the_format_of_the_lane_it_belongs_to() {
    let other = Format {
        sample_rate: 44_100,
        channels: 2,
    };
    // 各种用途依次对应哪一路；手机会请求麦克风的各项带有输入格式。
    let uses = [
        (100, "compatibility", Lane::Media, true),
        (101, "compatibility", Lane::Guidance, false),
        (100, "default", Lane::Media, true),
        (100, "media", Lane::Media, false),
        (100, "alert", Lane::Guidance, false),
        (100, "telephony", Lane::Call, true),
        (100, "speechRecognition", Lane::Voice, true),
        (101, "default", Lane::Guidance, false),
    ];
    for changed in Lane::ALL {
        let mut given = profile(true, false);
        let before = sound_entries(&given);
        *given.audio.get_mut(changed) = Some(other);
        let after = sound_entries(&given);

        assert_eq!(after.len(), uses.len());
        for ((kind, purpose, lane, input), (was, now)) in
            uses.into_iter().zip(before.iter().zip(&after))
        {
            assert_eq!((now.0, now.1.as_str()), (kind, purpose));
            assert_eq!(now.3.is_some(), input, "{kind} {purpose}");
            let expected = if lane == changed { 0x800 } else { was.2 };
            assert_eq!(now.2, expected, "{kind} {purpose}，更换的是 {changed:?}");
        }
    }
}

/// 各项在未压缩的格式之外列出的 Opus 的格式：输出格式中的，以及输入格式中的。
fn in_opus(given: &Profile) -> Vec<(i64, Option<i64>)> {
    let opus = |entry: (i64, String, i64, Option<i64>)| {
        (entry.2 & OPUS, entry.3.map(|input| input & OPUS))
    };
    sound_entries(given).into_iter().map(opus).collect()
}

/// 各项的未压缩格式：输出格式中的，以及输入格式中的。
fn uncompressed(given: &Profile) -> Vec<(i64, Option<i64>)> {
    let plain = |entry: (i64, String, i64, Option<i64>)| {
        (entry.2 & !OPUS, entry.3.map(|input| input & !OPUS))
    };
    sound_entries(given).into_iter().map(plain).collect()
}

/// 计划中各路的格式均可由解码器给出时，各项列出的 Opus 的格式。
const IN_OPUS: [(i64, Option<i64>); 8] = [
    (0, Some(0)),
    (0, None),
    (OPUS_16 | OPUS_24, Some(OPUS_16 | OPUS_24)),
    (0, None),
    (OPUS_48, None),
    (OPUS, Some(OPUS)),
    (OPUS_24, Some(OPUS_24)),
    (OPUS_48, None),
];

#[test]
fn some_uses_are_told_in_opus_as_well_for_the_input_as_for_the_output() {
    assert_eq!(in_opus(&profile(true, false)), IN_OPUS);

    // 麦克风可用的格式不影响列出的 Opus：没有麦克风时同样列出。
    let mut given = profile(true, false);
    given.microphone = Vec::new();
    assert_eq!(in_opus(&given), IN_OPUS);
}

#[test]
fn opus_is_left_out_of_the_uses_of_a_lane_whose_format_no_decoder_gives() {
    // 解码器给出 8、12、16、24、48 kHz 的单声道或双声道。
    let beyond = [(44_100, 2), (32_000, 1), (48_000, 3), (22_050, 2)];
    // 各路对应的各项。
    let uses: [(Lane, &[usize]); 4] = [
        (Lane::Media, &[0, 2, 3]),
        (Lane::Guidance, &[1, 4, 7]),
        (Lane::Call, &[5]),
        (Lane::Voice, &[6]),
    ];
    for (lane, entries) in uses {
        for (sample_rate, channels) in beyond {
            let mut given = profile(true, false);
            *given.audio.get_mut(lane) = Some(Format {
                sample_rate,
                channels,
            });

            let told = in_opus(&given);

            for (at, (told, usual)) in told.into_iter().zip(IN_OPUS).enumerate() {
                let expected = if entries.contains(&at) {
                    (0, usual.1.map(|_| 0))
                } else {
                    usual
                };
                assert_eq!(
                    told, expected,
                    "{lane:?} {sample_rate} {channels}，第 {at} 项"
                );
            }
        }
        // 解码器可以给出的其他格式、计划中没有该路时：仍然列出。
        for other in [Some((8_000, 1)), Some((12_000, 2)), Some((48_000, 1)), None] {
            let mut given = profile(true, false);
            *given.audio.get_mut(lane) = other.map(|(sample_rate, channels)| Format {
                sample_rate,
                channels,
            });

            assert_eq!(in_opus(&given), IN_OPUS, "{lane:?} {other:?}");
        }
    }
}

#[test]
fn the_input_of_a_use_is_its_own_format_when_the_microphone_can_use_that_format() {
    let inputs = |given: &Profile| -> Vec<Option<i64>> {
        let entries = uncompressed(given);
        entries.into_iter().map(|entry| entry.1).collect()
    };
    let (speech, wide) = (Some(0x10), Some(0x40));

    // 语音助手 24 kHz，通话 16 kHz，麦克风两种格式均可用：两项各以自身的格式为输入。
    // 媒体的格式不是麦克风可用的格式：归属媒体的两项填写 16 kHz 单声道。
    let mut given = profile(true, false);
    given.microphone = vec![SPEECH, WIDE];
    assert_eq!(
        inputs(&given),
        [speech, None, speech, None, None, speech, wide, None]
    );

    // 通话同为 24 kHz，麦克风只可用 24 kHz。
    given.audio.call = Some(WIDE);
    given.microphone = vec![WIDE];
    assert_eq!(
        inputs(&given),
        [speech, None, speech, None, None, wide, wide, None]
    );

    // 麦克风可用的格式不是任何一项的格式：各项均填写 16 kHz 单声道。
    given.microphone = vec![Format {
        sample_rate: 48_000,
        channels: 1,
    }];
    assert_eq!(
        inputs(&given),
        [speech, None, speech, None, None, speech, speech, None]
    );
}

#[test]
fn a_lane_or_a_microphone_that_is_missing_is_told_as_sixteen_kilohertz_mono() {
    let mut given = profile(true, false);
    given.audio.call = None;
    given.audio.guidance = None;
    given.microphone = Vec::new();
    // 协商中没有的格式同样如此。
    given.audio.voice = Some(Format {
        sample_rate: 22_050,
        channels: 2,
    });

    let told = uncompressed(&given);

    let speech = 0x10;
    let outputs: Vec<i64> = told.iter().map(|entry| entry.0).collect();
    assert_eq!(
        outputs,
        [0x8000, speech, 0x8000, 0x8000, speech, speech, speech, speech]
    );
    assert!(told
        .iter()
        .all(|entry| entry.1.is_none_or(|input| input == speech)));
    assert_eq!(
        SPEECH,
        Format {
            sample_rate: 16_000,
            channels: 1
        }
    );
}

#[test]
fn sound_is_told_as_long_as_one_lane_has_a_format() {
    for lane in Lane::ALL {
        let mut given = profile(false, false);
        assert!(!given.sounds());
        *given.audio.get_mut(lane) = Some(STEREO);

        assert!(given.sounds(), "{lane:?}");
        assert_eq!(sound_entries(&given).len(), 8);
        assert_eq!(
            info(&given).get("features"),
            info(&profile(true, false)).get("features")
        );
    }
    // 只有麦克风不视为有声音。
    let mut given = profile(false, false);
    given.microphone = vec![SPEECH];
    assert!(!given.sounds());
    assert_eq!(info(&given).get("audioFormats"), None);
}

#[test]
fn the_name_the_identifier_and_the_side_of_the_wheel_are_the_given_ones() {
    let mut given = profile(true, false);
    given.name = "另一个名字".to_string();
    given.device_id = "02:00:00:00:00:07".to_string();
    given.right_hand_drive = true;

    let lines = lines(&info(&given));

    for line in [
        r#"name = "另一个名字""#,
        r#"deviceID = "02:00:00:00:00:07""#,
        r#"bluetoothIDs = ["02:00:00:00:00:07"]"#,
        "rightHandDrive = true",
    ] {
        assert!(lines.iter().any(|written| written == line), "{line}");
    }
}

/// 能力表中屏幕的某一项。
fn of_display(given: &Profile, key: &str) -> Value {
    let Value::Dict(info) = info(given) else {
        panic!("顶层不是字典");
    };
    let Some(Value::Array(displays)) = info.get("displays") else {
        panic!("没有屏幕");
    };
    let [Value::Dict(display)] = displays.as_slice() else {
        panic!("不是恰好一块屏幕");
    };
    display.get(key).expect("存在该项").clone()
}

fn line_of(given: &Profile, key: &str) -> String {
    lines(&info(given))
        .into_iter()
        .find(|line| line.starts_with(key))
        .expect("有该键")
}

#[test]
fn the_picture_size_goes_into_the_display_the_view_area_and_the_touch_descriptor() {
    let mut given = profile(true, false);
    given.size = Size {
        width: 2016,
        height: 756,
    };

    assert_eq!(of_display(&given, "widthPixels"), Value::Integer(2016));
    assert_eq!(of_display(&given, "heightPixels"), Value::Integer(756));
    assert!(line_of(&given, "displays").contains(
        "viewAreas:[{heightPixels:756,originXPixels:0,originYPixels:0,safeArea:{drawUIOutsideSafeArea:true,\
         heightPixels:756,originXPixels:0,originYPixels:0,widthPixels:2016},widthPixels:2016}]"
    ));
    assert!(line_of(&given, "hidDevices").contains("050126e007093075109501810226f40209318102c0"));
}

#[test]
fn the_frame_rate_told_to_the_phone_is_a_multiple_of_five_between_thirty_and_sixty() {
    for (max, told) in [
        (0, 30),
        (24, 30),
        (30, 30),
        (32, 30),
        (33, 35),
        (37, 35),
        (38, 40),
        (50, 50),
        (57, 55),
        (58, 60),
        (60, 60),
        (120, 60),
        (255, 60),
    ] {
        assert_eq!(frame_rate(max), told, "上限 {max}");
    }

    let mut given = profile(true, false);
    given.max_frame_rate = 33;
    assert_eq!(of_display(&given, "maxFPS"), Value::Integer(35));
}

#[test]
fn the_physical_size_is_written_in_whole_millimetres_with_the_height_from_the_aspect_ratio() {
    let hd = Size {
        width: 1920,
        height: 1080,
    };
    assert_eq!(physical(hd, 200), (200, 113));
    assert_eq!(physical(hd, 362), (362, 204));
    assert_eq!(physical(hd, 241), (241, 136));
    assert_eq!(physical(hd, 2), (2, 1));
    assert_eq!(physical(hd, 500), (500, 281));
    let wide = Size {
        width: 1904,
        height: 672,
    };
    assert_eq!(physical(wide, 300), (300, 106));
    let tall = Size {
        width: 320,
        height: 3840,
    };
    assert_eq!(physical(tall, 500), (500, 6000));
    let flat = Size {
        width: 3840,
        height: 320,
    };
    assert_eq!(physical(flat, 2), (2, 1));

    let mut given = profile(true, false);
    given.width_mm = 362;
    assert_eq!(of_display(&given, "widthPhysical"), Value::Integer(362));
    assert_eq!(of_display(&given, "heightPhysical"), Value::Integer(204));
}

#[test]
fn a_width_the_phone_would_ignore_is_told_as_the_default_instead() {
    let hd = Size {
        width: 1920,
        height: 1080,
    };
    assert_eq!(DEFAULT_WIDTH_MM, 200);
    for ignored in [0, 1, 501, 999, u16::MAX] {
        assert_eq!(physical(hd, ignored), (200, 113), "{ignored} 毫米");
    }

    let mut given = profile(true, false);
    given.width_mm = 999;
    assert_eq!(of_display(&given, "widthPhysical"), Value::Integer(200));
    assert_eq!(of_display(&given, "heightPhysical"), Value::Integer(113));
}

#[test]
fn a_picture_the_phone_cannot_produce_is_told_apart() {
    let size = |width, height| Size { width, height };
    for (width, height) in [
        (1904, 672),
        (1920, 1080),
        (1280, 720),
        (1024, 484),
        (800, 480),
        (320, 320),
        (3840, 2160),
        (2160, 3840),
    ] {
        assert!(SIZES.includes(size(width, height)), "{width}×{height}");
    }
    for (width, height) in [
        (318, 480),
        (800, 318),
        (3842, 2000),
        (2000, 3842),
        (801, 480),
        (800, 481),
        (3840, 2162),
        (3000, 3000),
        (0, 0),
    ] {
        assert!(!SIZES.includes(size(width, height)), "{width}×{height}");
    }
}

#[test]
fn the_feature_bits_lose_the_ones_about_sound_when_there_is_none() {
    assert_eq!(features(true), 0x61_5653_AEE2);
    assert_eq!(features(false), 0x61_5653_AEE2 & !0x100_0454_0A00);
    assert_eq!(features(true), 418_060_152_546);
    assert_eq!(features(false), 417_987_798_242);
}

#[test]
fn the_notes_published_on_the_network_tell_who_the_accessory_is_and_carry_its_public_key() {
    // 私钥与公钥取自 RFC 8032 的第一组测试向量。
    let secret = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    let identity = Identity::new(b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33", secret);

    let told = notes("02:00:5E:10:00:01", &identity);

    let expected = [
        ("deviceid", "02:00:5E:10:00:01"),
        ("features", "0x5653aee2,0x61"),
        ("flags", "0x4"),
        ("model", "CastLink1,1"),
        ("srcvers", "509.11"),
        ("protovers", "1.1"),
        ("pi", "4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33"),
        (
            "pk",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        ),
    ];
    let told: Vec<(&str, &str)> = told.iter().map(|(key, value)| (*key, &**value)).collect();
    assert_eq!(told, expected);
    assert_eq!(SERVICE, "_airplay._tcp");
}
