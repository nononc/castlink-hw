//! 锁定亿连的命令号表。
//!
//! 期望的字节取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnCommandTableTests.swift`。

use proto_easyconn::command::{c2p, control, p2c, sys};

/// 手机发给车机的全部偶数请求号。
const EXPECTED_REQUESTS: [u32; 68] = [
    0x20010, 0x20020, 0x20030, 0x20040, 0x20050, 0x20060, 0x20070, 0x20080, 0x20090, 0x200A0,
    0x200D0, 0x200E0, 0x200F0, 0x20100, 0x20110, 0x20140, 0x20150, 0x20160, 0x20170, 0x20180,
    0x20190, 0x201A0, 0x201B0, 0x201C0, 0x201D0, 0x201E0, 0x201F0, 0x20200, 0x20210, 0x20230,
    0x20250, 0x20260, 0x20270, 0x20280, 0x20290, 0x202A0, 0x202B0, 0x202C0, 0x202D0, 0x202E0,
    0x202F0, 0x20300, 0x20310, 0x20320, 0x20330, 0x20340, 0x20350, 0x20360, 0x20370, 0x20380,
    0x20390, 0x203A0, 0x203B0, 0x203C0, 0x203D0, 0x203E0, 0x203F0, 0x20400, 0x20410, 0x20420,
    0x20430, 0x20440, 0x20450, 0x20460, 0x20470, 0x20490, 0x204B0, 0x204C0,
];

#[test]
fn every_phone_to_car_command_is_an_even_request_number_the_car_dispatches() {
    assert_eq!(p2c::REQUESTS.len(), 68);
    let mut requests = p2c::REQUESTS;
    requests.sort_unstable();
    let mut expected = EXPECTED_REQUESTS;
    expected.sort_unstable();

    assert_eq!(requests, expected);
    for command in p2c::REQUESTS {
        assert_eq!(command & 1, 0, "{command:#x} 是奇数号");
        assert!(p2c::is_request(command));
    }
    // 没有重复。
    let mut unique = requests.to_vec();
    unique.dedup();
    assert_eq!(unique.len(), 68);
}

#[test]
fn the_commands_the_phone_actually_sends_are_fixed() {
    assert_eq!(p2c::AUDIO_START, 0x20090);
    assert_eq!(p2c::AUDIO_STOP, 0x200D0);
    assert_eq!(p2c::MUSIC_INFO, 0x202B0);
    assert_eq!(p2c::NOTIFY_MUSIC_INFO_COVER, 0x20450);
    assert_eq!(p2c::APP_HUD, 0x20110);
    assert_eq!(p2c::CALL_OUT_BY_BLUETOOTH, 0x20080);
    assert_eq!(p2c::VR_TEXT, 0x202E0);
    assert_eq!(p2c::INPUT_START, 0x202C0);
    assert_eq!(p2c::INPUT_CANCEL, 0x202D0);
    assert_eq!(p2c::INPUT_TEXT, 0x20300);
    assert_eq!(p2c::APP_HUD_ROAD_JUNCTION_PICTURE, 0x203E0);
    assert_eq!(p2c::APP_HUD_LANE_GUIDANCE_PICTURE, 0x20440);
    assert_eq!(p2c::CAR_RECORD_START, 0x200F0);
    assert_eq!(p2c::CAR_RECORD_STOP, 0x20100);
    assert_eq!(p2c::WEATHER_RESULT, 0x20340);
    assert_eq!(p2c::VR_TIPS_RESULT, 0x20350);
}

#[test]
fn the_cars_one_way_commands_match_the_census() {
    let mut one_way = c2p::ONE_WAY;
    one_way.sort_unstable();
    assert_eq!(one_way, [0x102B0, 0x10310, 0x10320, 0x10330]);
    assert_eq!(c2p::CAR_RECORD_DATA, 0x10060);
    assert_eq!(c2p::AUDIO_DATA_REPLY, 0x10061);
    for command in c2p::ONE_WAY {
        assert!(c2p::is_one_way(command));
        assert!(!c2p::is_license_check(command));
    }
}

#[test]
fn the_special_reply_rules_name_the_right_commands() {
    assert_eq!(c2p::LICENSE_CHECKS, [0x103B0, 0x103E0]);
    assert!(c2p::is_license_check(c2p::CHECK_CAR_UUID));
    assert!(c2p::is_license_check(c2p::CHECK_SN));
    let mut acknowledged = c2p::ACKNOWLEDGED_UNREAD;
    acknowledged.sort_unstable();
    assert_eq!(acknowledged, [0x10480, 0x10600, 0x10690, 0x10780]);
    assert_eq!(
        c2p::answer(0x10430),
        Some(&br#"{"status":false,"longitude":0.0,"latitude":0.0}"#[..])
    );
    assert_eq!(c2p::answer(0x10750), Some(&br#"{"status":0}"#[..]));
    for command in [0x10431, 0x10751, 0x10450, 0x10600, 0] {
        assert_eq!(c2p::answer(command), None);
    }
    assert_eq!(c2p::AUDIO_CONFIG, 0x10020);
    for command in c2p::ACKNOWLEDGED_UNREAD {
        assert!(c2p::is_acknowledged_unread(command));
    }
}

#[test]
fn the_system_commands_are_fixed() {
    assert_eq!(sys::HEART_BEAT, 0x70000001);
    assert_eq!(sys::INVITE, 0x70000010);
    assert_eq!(sys::INVITE_ACK, 0x70000011);
    assert_eq!(sys::AUTH_REQ_CLIENT_INFO, 0x70000020);
    assert_eq!(sys::INPUT_SELECTION, 0x70000030);
    assert_eq!(sys::UNSUPPORT, 0x80000010);
    assert_eq!(sys::APP_TOUCH_EVENT_SDK, 0x60000050);
    assert_eq!(control::UNSUPPORTED, 0x7F02);
}
