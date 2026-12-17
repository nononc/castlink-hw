//! 各种错误给出的说明。

use link_iap2::accessory::WifiError;
use link_iap2::{control, packet};

#[test]
fn each_error_of_a_packet_says_what_is_wrong_with_it() {
    use packet::Error;
    let said: Vec<String> = [
        Error::Marker,
        Error::Presence,
        Error::Length(7),
        Error::HeaderChecksum,
        Error::PayloadChecksum,
        Error::TooLarge,
        Error::Overflow,
    ]
    .iter()
    .map(Error::to_string)
    .collect();

    assert_eq!(
        said,
        [
            "开头不是包的标记",
            "在线标记之后的内容不符",
            "包头给出的总长 7 不成立",
            "包头的校验不符",
            "载荷的校验不符",
            "载荷超出一个包所能容纳的长度",
            "尚未成包的字节超出上限",
        ]
    );
}

#[test]
fn each_error_of_a_control_message_says_what_is_wrong_with_it() {
    use control::Error;
    let said: Vec<String> = [Error::Start, Error::Length, Error::Param, Error::TooLarge]
        .iter()
        .map(Error::to_string)
        .collect();

    assert_eq!(
        said,
        [
            "开头不是控制消息的标记",
            "消息头给出的总长与实际不符",
            "参数的长度不符",
            "消息或参数超出可表示的长度",
        ]
    );
}

#[test]
fn each_fault_of_the_hotspot_details_says_what_is_required() {
    let said: Vec<String> = [WifiError::Ssid, WifiError::Password, WifiError::Channel]
        .iter()
        .map(WifiError::to_string)
        .collect();

    assert_eq!(
        said,
        [
            "热点的名称须为 1 到 32 个字节且不含零",
            "热点的密码须为空，或为 8 到 63 个字节且不含零",
            "热点的信道不超过 196",
        ]
    );
}
