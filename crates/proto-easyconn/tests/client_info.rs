//! 握手中车机报告的能力的读取，以及手机报告的信息的写出。
//!
//! 字节对照取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnClientInfoTests.swift`
//! 与 `Sources/Protocols/EasyConnProtocol/EasyConnPhoneInfo.swift`。

use box_sim::Rng;
use proto_easyconn::client_info::{
    Bits, CarInfo, Connect, Declared, Function, Identity, MicFeature, PhoneInfo, Unreadable,
};

fn parse(json: &str) -> CarInfo {
    CarInfo::parse(json.as_bytes()).expect("是对象")
}

fn body(info: &PhoneInfo, mirror: bool) -> String {
    String::from_utf8(info.handshake_body(mirror).to_vec()).expect("是文字")
}

fn some(value: &str) -> Option<String> {
    Some(value.to_string())
}

/// 一台车机在握手中的报告：键与各值的类型与车机实际发送的内容相同，取值是虚构的。
const REPORT: &str = r#"{
   "HUID" : "HU-0001", "HUName" : "HeadUnit-0001", "bluetoothPolicy" : 0, "btAddress" : "",
   "btName" : "", "btPin" : "", "carBrand" : "demo-brand", "carConfig" : "demo-config",
   "carMicSupportFeature" : 0, "carModel" : "demo-model", "channel" : "70000",
   "currentHUTime" : 1700000000000, "disableShowCallInfo" : false, "disableVR" : true, "dpi" : 0,
   "enableDPI" : false, "enableSockServerAuth" : false, "flavor" : 1, "mirrorMode" : 0,
   "package_name" : "org.example.headunit", "productType" : 0, "pxcVersion" : "1.0.2",
   "screenType" : 1, "sdkVersion" : "1.2.3", "socketTimeoutPeriod" : null,
   "socketTimeoutPeriodWifi" : 9, "supportBTCall" : true, "supportBTSetting" : true,
   "supportBackDesktop" : false, "supportBackDesktopNew" : false, "supportConnect" : 768,
   "supportDownloadScreenEvt" : true, "supportFunction" : 8320, "supportHID" : true,
   "supportLandscapeAdaptive" : true, "supportMic" : false, "supportMirrorOverlayTouch" : true,
   "supportMirrorReconnect" : true, "supportOTASpeenUp" : true, "supportOTAUpdate" : true,
   "supportPhoneSignal" : false, "supportRVForAdb" : false, "supportScreenMirroring" : true,
   "supportScreenTouch" : true, "supportSpeechEngine" : 2, "supportSyncCorrectTime" : true,
   "supportThirdPartyApp" : false, "transportType" : 6, "useBTCallRecords" : false,
   "uuid" : "u-0001", "version_code" : "0", "version_name" : "9.9.9", "wakeupWord" : ""
}"#;

#[test]
fn every_key_a_car_reports_is_recognised() {
    let info = parse(REPORT);

    assert_eq!(info.unrecognised, Vec::<String>::new());
    assert_eq!(
        info.identity,
        Identity {
            huid: some("HU-0001"),
            hu_name: some("HeadUnit-0001"),
            uuid: some("u-0001"),
            car_brand: some("demo-brand"),
            car_model: some("demo-model"),
            car_config: some("demo-config"),
            bt_name: None,
            bt_address: None,
            bt_pin: None,
            sdk_version: some("1.2.3"),
            pxc_version: some("1.0.2"),
            app_package: some("org.example.headunit"),
            app_version: some("9.9.9"),
            app_build: some("0"),
            channel: some("70000"),
            flavor: some("1"),
            wakeup_word: None,
            clock: Some(1_700_000_000_000),
        }
    );
    assert_eq!(
        info.declared,
        Declared {
            transport: Some(6),
            connects: Some(Bits::new(768)),
            timeout: None,
            timeout_wireless: Some(9),
            mirror_reconnect: Some(true),
            sync_correct_time: Some(true),
            sock_server_auth: Some(false),
            screen_type: Some(1),
            dpi: Some(0),
            enable_dpi: Some(false),
            landscape_adaptive: Some(true),
            mirror_mode: Some(0),
            screen_mirroring: Some(true),
            screen_touch: Some(true),
            hid: Some(true),
            mirror_overlay_touch: Some(true),
            download_screen_events: Some(true),
            mic: Some(false),
            mic_features: Some(Bits::new(0)),
            disable_vr: Some(true),
            speech_engine: Some(2),
            bt_call: Some(true),
            bt_setting: Some(true),
            bluetooth_policy: Some(0),
            bt_call_records: Some(false),
            hide_call_info: Some(false),
            phone_signal: Some(false),
            functions: Some(Bits::new(8320)),
            product_type: Some(0),
            third_party_app: Some(false),
            ota_update: Some(true),
            ota_speed_up: Some(true),
            back_desktop: Some(false),
            back_desktop_new: Some(false),
            rv_for_adb: Some(false),
        }
    );
}

#[test]
fn keys_that_are_not_listed_are_kept_by_name() {
    let info = parse(r#"{"supportMic":true,"zFuture":{"nested":1},"aFuture":7}"#);

    assert_eq!(info.declared.mic, Some(true));
    assert_eq!(info.unrecognised, ["aFuture", "zFuture"]);
}

#[test]
fn the_options_packed_into_a_number_are_told_apart_by_name() {
    let declared = parse(REPORT).declared;
    let functions = declared.functions.expect("声明了");
    let connects = declared.connects.expect("声明了");

    assert_eq!(
        functions.named().collect::<Vec<_>>(),
        [Function::WifiQrConnect, Function::BleConnect]
    );
    assert!(functions.has(Function::BleConnect));
    assert!(!functions.has(Function::MediaTransportViaEc));
    assert_eq!(
        connects.named().collect::<Vec<_>>(),
        [Connect::IphoneWifi, Connect::AndroidWifi]
    );
    assert_eq!(functions.unnamed(), 0);

    let microphone = parse(r#"{"carMicSupportFeature":13}"#)
        .declared
        .mic_features
        .expect("声明了");
    assert_eq!(
        microphone.named().collect::<Vec<_>>(),
        [MicFeature::EchoCancellation, MicFeature::LeftChannelRecord]
    );
    // 没有名称的位原样保留。
    assert_eq!(microphone.unnamed(), 8);
    assert_eq!(microphone.raw, 13);
}

#[test]
fn every_named_option_occupies_one_bit_of_its_own() {
    fn distinct<F: proto_easyconn::client_info::Flag>() {
        let bits: Vec<u64> = F::ALL.iter().map(|flag| flag.bit()).collect();
        assert!(bits.iter().all(|bit| bit.count_ones() == 1));
        assert!(bits.windows(2).all(|pair| pair[0] < pair[1]));
        let all = Bits::<F>::new(u64::MAX);
        assert_eq!(all.named().count(), F::ALL.len());
        assert_eq!(all.unnamed(), !bits.iter().fold(0, |sum, bit| sum | bit));
    }
    distinct::<Function>();
    distinct::<Connect>();
    distinct::<MicFeature>();
}

#[test]
fn the_cars_app_version_is_kept_as_text_however_it_is_written() {
    let numeric =
        parse(r#"{"package_name":"org.example.hu","version_name":"3.2","version_code":10203}"#)
            .identity;
    assert_eq!(numeric.app_package, some("org.example.hu"));
    assert_eq!(numeric.app_version, some("3.2"));
    assert_eq!(numeric.app_build, some("10203"));
    let written = parse(r#"{"channel":7,"flavor":"1","pxcVersion":2}"#).identity;
    assert_eq!(written.channel, some("7"));
    assert_eq!(written.flavor, some("1"));
    assert_eq!(written.pxc_version, some("2"));
}

#[test]
fn missing_and_wrongly_typed_fields_leave_the_default() {
    assert_eq!(
        CarInfo::parse(
            br#"{"HUID":7,"dpi":"high","supportMic":"yes","screenType":1.5,"supportFunction":-1,
                 "supportConnect":"768","currentHUTime":"now","version_code":true}"#
        ),
        Ok(CarInfo::default())
    );
    // 空字符串视为没有。
    assert_eq!(parse(r#"{"HUID":"","wakeupWord":""}"#), CarInfo::default());
    // 「声明不需要校时」与「未声明」是两种不同的情况。
    assert_eq!(
        parse(r#"{"supportSyncCorrectTime":false}"#)
            .declared
            .sync_correct_time,
        Some(false)
    );
}

#[test]
fn content_that_is_not_an_object_is_unreadable() {
    assert_eq!(CarInfo::parse(&[0xFF, 0x00]), Err(Unreadable));
    assert_eq!(CarInfo::parse(b"[1,2]"), Err(Unreadable));
    assert_eq!(CarInfo::parse(b"\"text\""), Err(Unreadable));
    assert_eq!(CarInfo::parse(b"12"), Err(Unreadable));
    assert_eq!(CarInfo::parse(b"{"), Err(Unreadable));
    // 空对象可以解析，各项均取缺省值。
    assert_eq!(CarInfo::parse(b"{}"), Ok(CarInfo::default()));
}

#[test]
fn no_bytes_bring_the_reader_down() {
    let mut rng = Rng::new(17);
    for _ in 0..3000 {
        let len = rng.below(65) as usize;
        let _ = CarInfo::parse(&rng.bytes(len));
    }
}

#[test]
fn the_phone_reports_itself_with_a_fixed_set_of_keys_in_order() {
    assert_eq!(
        body(&PhoneInfo::default(), false),
        r#"{"phoneBrand":"Apple","phoneModel":"iPhone","phoneOs":"iOS","pxcVersion":"1.0.2","supportFunction":0,"supportH264IFrame":true,"supportSyncCorrectTime":false,"token":0,"versionCode":0}"#
    );
}

#[test]
fn the_optional_fields_are_reported_only_when_given_and_mirror_rebuild_only_when_asked() {
    let info = PhoneInfo {
        identifier: some("box-2f1c"),
        system_version: some("17.0"),
        package: some("org.castlink.box"),
        version_code: 42,
        ..PhoneInfo::default()
    };

    assert_eq!(
        body(&info, true),
        r#"{"mirrorRequestReconnect":true,"package":"org.castlink.box","phoneBrand":"Apple","phoneModel":"iPhone","phoneOs":"iOS","phoneOsVersion":"17.0","phoneUUID":"box-2f1c","pxcVersion":"1.0.2","supportFunction":0,"supportH264IFrame":true,"supportSyncCorrectTime":false,"token":0,"versionCode":42}"#
    );
    // 为空字符串的各项不报告。
    let blank = PhoneInfo {
        identifier: some(""),
        package: some(""),
        system_version: some(""),
        ..PhoneInfo::default()
    };
    assert_eq!(body(&blank, false), body(&PhoneInfo::default(), false));
}

#[test]
fn the_token_is_always_zero() {
    for mirror in [false, true] {
        for info in [
            PhoneInfo::default(),
            PhoneInfo {
                identifier: some("x"),
                version_code: 9,
                ..PhoneInfo::default()
            },
        ] {
            assert!(body(&info, mirror).contains(r#""token":0"#));
        }
    }
}
