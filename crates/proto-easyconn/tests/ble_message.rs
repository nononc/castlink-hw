//! 经低功耗蓝牙协商热点时往来的报文：手机发送的报文的写出，车机发送的报文的读取。
//!
//! 其中的字节对照取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnBluetoothNetTests.swift`
//! 与 `Tests/CastLinkCoreTests/EasyConnBluetoothProbeTests.swift`。

use std::net::Ipv4Addr;

use box_sim::Rng;
use bytes::{Bytes, BytesMut};
use proto_easyconn::ble::message::{
    status, AccessPoint, Answer, BuildNet, CarAddress, CarInfo, CarNetwork, FromCar, FromPhone,
    Password, Unreadable, ACCESS_POINT, ACKNOWLEDGED, BUILD_NET, CAR_ADDRESSES, CLIENT_INFO,
    MODE_DIRECT,
};
use proto_easyconn::ble::wire::{encode, Coding, Event, Frame, Reassembler};

fn frame(command: u8, json: &str) -> Frame {
    Frame {
        command,
        payload: Bytes::copy_from_slice(json.as_bytes()),
    }
}

fn from_car(command: u8, json: &str) -> Result<FromCar, Unreadable> {
    FromCar::read(frame(command, json), Coding::Plain)
}

fn written(message: &FromPhone) -> (u8, String) {
    let frame = message.frame();
    (
        frame.command,
        String::from_utf8(frame.payload.to_vec()).expect("内容是文字"),
    )
}

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

fn secret(value: &str) -> Password {
    Password(value.to_string())
}

fn car_info(json: &str) -> CarInfo {
    match from_car(CLIENT_INFO, json) {
        Ok(FromCar::CarInfo(info)) => info,
        other => panic!("应当读为车机的编号与能力：{other:?}"),
    }
}

fn build_net(json: &str) -> BuildNet {
    match from_car(BUILD_NET, json) {
        Ok(FromCar::BuildNet(reply)) => reply,
        other => panic!("应当读为建网请求的应答：{other:?}"),
    }
}

fn addresses(json: &str) -> Vec<CarAddress> {
    match from_car(CAR_ADDRESSES, json) {
        Ok(FromCar::Addresses(addresses)) => addresses,
        other => panic!("应当读为车机的地址：{other:?}"),
    }
}

fn hex(text: &str) -> Vec<u8> {
    text.split(' ')
        .map(|byte| u8::from_str_radix(byte, 16).expect("十六进制"))
        .collect()
}

#[test]
fn the_phone_introduces_itself_with_its_type_and_an_identifier() {
    let hello = FromPhone::ClientInfo {
        phone_type: 0,
        phone_id: "2F1C9A6E-0000-4000-8000-1234567890AB".to_string(),
    };

    assert_eq!(
        written(&hello),
        (
            0x30,
            r#"{"phoneID":"2F1C9A6E-0000-4000-8000-1234567890AB","phoneType":0}"#.to_string()
        )
    );
}

#[test]
fn the_request_to_build_the_network_has_no_content() {
    assert_eq!(written(&FromPhone::BuildNet), (0x50, String::new()));
}

#[test]
fn the_phone_hands_over_its_access_point_with_the_optional_fields_only_when_given() {
    let full = FromPhone::AccessPoint(AccessPoint {
        ssid: "My \"iPhone\"/2".to_string(),
        password: secret("p@ss/word"),
        auth: "WPA2".to_string(),
        mac: text("02:00:00:00:00:01"),
        ip: text("172.20.10.1"),
    });
    let bare = FromPhone::AccessPoint(AccessPoint {
        ssid: "热点".to_string(),
        password: secret("12345678"),
        auth: "WPA2".to_string(),
        mac: None,
        ip: None,
    });

    assert_eq!(
        written(&full),
        (
            0x52,
            r#"{"auth":"WPA2","ip":"172.20.10.1","mac":"02:00:00:00:00:01","pwd":"p@ss/word","ssid":"My \"iPhone\"/2"}"#
                .to_string()
        )
    );
    assert_eq!(
        written(&bare),
        (
            0x52,
            r#"{"auth":"WPA2","pwd":"12345678","ssid":"热点"}"#.to_string()
        )
    );
}

#[test]
fn the_cars_answer_to_the_introduction_carries_its_identifier_and_abilities() {
    let info = car_info(r#"{"uuid":"HU-77","supportFunction":3,"pwd":"1234","blesdk":2}"#);

    assert_eq!(
        info,
        CarInfo {
            identifier: text("HU-77"),
            support_function: Some(3),
            sdk: Some(2),
        }
    );
    assert!(info.supports_build_net());
}

#[test]
fn only_an_explicit_bit_counts_as_support_for_building_the_network() {
    let supports = |json| car_info(json).supports_build_net();

    assert!(supports(r#"{"supportFunction":2}"#));
    assert!(supports(r#"{"supportFunction":"2"}"#));
    assert!(supports(r#"{"supportFunction":2.0}"#));
    assert!(!supports(r#"{"supportFunction":1}"#));
    assert!(!supports(r#"{"supportFunction":0}"#));
    assert!(!supports(r#"{"uuid":"x"}"#));
    assert!(!supports(r#"{"supportFunction":true}"#));
    assert!(!supports(r#"{"supportFunction":"yes"}"#));
    assert!(!supports(r#"{"supportFunction":2.5}"#));
    assert!(!supports(r#"{"supportFunction":null}"#));
    assert!(!supports(r#"{"supportFunction":[2]}"#));
}

#[test]
fn a_whole_number_is_read_however_it_is_written_and_nothing_else_is() {
    let read = |json: &str| build_net(json).status;

    assert_eq!(read(r#"{"status":0}"#), Some(status::SUCCEEDED));
    assert_eq!(read(r#"{"status":1}"#), Some(status::NEEDS_PHONE_TO_JOIN));
    assert_eq!(
        read(r#"{"status":2}"#),
        Some(status::USES_PHONE_ACCESS_POINT)
    );
    assert_eq!(read(r#"{"status":-1}"#), Some(status::AUTH_PENDING));
    assert_eq!(read(r#"{"status":-2}"#), Some(status::AUTH_FAILED));
    assert_eq!(read(r#"{"status":"-2"}"#), Some(-2));
    assert_eq!(read(r#"{"status":" 1 "}"#), Some(1));
    assert_eq!(read(r#"{"status":"1.0"}"#), Some(1));
    assert_eq!(read(r#"{"status":1e2}"#), Some(100));
    assert_eq!(read(r#"{"status":-0.0}"#), Some(0));
    assert_eq!(read(r#"{"status":7}"#), Some(7));
    assert_eq!(read(r#"{"status":9223372036854775807}"#), Some(i64::MAX));
    assert_eq!(read(r#"{"phoneApFrequency":5745}"#), None);
    // 布尔值不视为数：`false` 若读为 0 即成为「网络已经连通」，`true` 若读为 1 即成为「要求手机连接」。
    assert_eq!(read(r#"{"status":false}"#), None);
    assert_eq!(read(r#"{"status":true}"#), None);
    assert_eq!(read(r#"{"status":0.5}"#), None);
    assert_eq!(read(r#"{"status":"0.5"}"#), None);
    assert_eq!(read(r#"{"status":9223372036854775808}"#), None);
    assert_eq!(read(r#"{"status":1e30}"#), None);
    assert_eq!(read(r#"{"status":"inf"}"#), None);
    assert_eq!(read(r#"{"status":"nan"}"#), None);
    assert_eq!(read(r#"{"status":""}"#), None);
}

#[test]
fn the_cars_hotspot_is_read_when_the_answer_carries_it() {
    let nested = build_net(
        r#"{"status":1,"carNetDeviceInfo":{"ssid":"Car-AP","pwd":"secret-99","auth":"WPA2","mac":"aa:bb","name":"HeadUnit","mode":1}}"#,
    );
    let as_string = build_net(
        r#"{"status":"1","carNetDeviceInfo":"{\"ssid\":\"Car-AP\",\"pwd\":\"secret-99\",\"mode\":\"2\"}"}"#,
    );
    let phone = build_net(r#"{"status":2,"phoneApFrequency":5745}"#);

    assert_eq!(
        nested,
        BuildNet {
            status: Some(1),
            phone_ap_frequency: None,
            network: Some(CarNetwork {
                ssid: text("Car-AP"),
                password: Some(secret("secret-99")),
                auth: text("WPA2"),
                mac: text("aa:bb"),
                name: text("HeadUnit"),
                mode: Some(1),
            }),
        }
    );
    assert_eq!(
        as_string.network,
        Some(CarNetwork {
            ssid: text("Car-AP"),
            password: Some(secret("secret-99")),
            mode: Some(2),
            ..CarNetwork::default()
        })
    );
    assert_eq!(
        phone,
        BuildNet {
            status: Some(2),
            phone_ap_frequency: Some(5745),
            network: None,
        }
    );
}

#[test]
fn a_password_made_of_digits_is_read_as_the_same_digits() {
    let reply = build_net(r#"{"status":1,"carNetDeviceInfo":{"ssid":2024,"pwd":12345678}}"#);
    let network = reply.network.expect("带有热点");

    assert_eq!(network.ssid, text("2024"));
    assert_eq!(network.password, Some(secret("12345678")));
}

#[test]
fn printing_a_message_never_shows_a_password() {
    let from_car = FromCar::BuildNet(BuildNet {
        status: Some(1),
        phone_ap_frequency: None,
        network: Some(CarNetwork {
            ssid: text("Car-AP"),
            password: Some(secret("secret-99")),
            ..CarNetwork::default()
        }),
    });
    let from_phone = FromPhone::AccessPoint(AccessPoint {
        ssid: "Box".to_string(),
        password: secret("secret-99"),
        auth: "WPA2".to_string(),
        mac: None,
        ip: None,
    });
    let answer = Answer::Join {
        ssid: "Car-AP".to_string(),
        password: secret("secret-99"),
    };

    for printed in [
        format!("{from_car:?}"),
        format!("{from_phone:?}"),
        format!("{answer:?}"),
    ] {
        assert!(!printed.contains("secret-99"), "{printed}");
        assert!(printed.contains("Password(9 bytes)"), "{printed}");
    }
}

#[test]
fn the_cars_addresses_are_read_and_the_dotted_ones_are_recognised() {
    let listed = addresses(
        r#"{"cnt":1,"data":[{"name":"wlan0","ip":"192.168.43.1","mask":"255.255.255.0"}]}"#,
    );
    let recognised = |json| {
        addresses(json)
            .iter()
            .map(CarAddress::ipv4)
            .collect::<Vec<_>>()
    };

    assert_eq!(
        listed,
        [CarAddress {
            name: text("wlan0"),
            ip: text("192.168.43.1"),
            mask: text("255.255.255.0"),
        }]
    );
    assert_eq!(
        recognised(r#"{"data":{"ip":"10.0.0.7"}}"#),
        [Some(Ipv4Addr::new(10, 0, 0, 7))]
    );
    assert_eq!(
        recognised(r#"{"data":"{\"ip\":\"10.0.0.7\"}"}"#),
        [Some(Ipv4Addr::new(10, 0, 0, 7))]
    );
    assert_eq!(
        recognised(r#"{"data":[{"ip":"10.0.0.7"},{"ip":"fe80::1"},{"name":"p2p0"},7]}"#),
        [Some(Ipv4Addr::new(10, 0, 0, 7)), None, None]
    );
    assert_eq!(
        recognised(r#"{"data":[{"ip":"300.1.1.1"},{"ip":"1.2.3"},{"ip":"1.2.3.4.5"},{"ip":""}]}"#),
        [None, None, None, None]
    );
    assert_eq!(recognised(r#"{"cnt":0}"#), []);
    assert_eq!(recognised(r#"{"data":"nope"}"#), []);
}

#[test]
fn content_that_is_not_an_object_is_unreadable_and_empty_content_is_not() {
    for json in ["[1,2]", "\"text\"", "12", "{", "not json", r#"{"a":}"#] {
        assert_eq!(from_car(BUILD_NET, json), Err(Unreadable), "{json}");
    }
    let binary = Frame {
        command: CLIENT_INFO,
        payload: Bytes::from_static(&[0xFF, 0xFE, 0x00, 0x24]),
    };
    assert_eq!(FromCar::read(binary, Coding::Plain), Err(Unreadable));

    assert_eq!(from_car(0x51, ""), Ok(FromCar::Other { command: 0x51 }));
    assert_eq!(
        from_car(BUILD_NET, ""),
        Ok(FromCar::Other { command: BUILD_NET })
    );
    assert_eq!(
        from_car(0x31, r#"{"carType":"x","deep":{"a":{"b":1}}}"#),
        Ok(FromCar::Other { command: 0x31 })
    );
}

#[test]
fn the_acknowledgement_is_recognised_by_its_command_alone() {
    for coding in [Coding::Plain, Coding::Transformed] {
        for content in ["", "{}", "not json", "!!!"] {
            assert_eq!(
                FromCar::read(frame(ACKNOWLEDGED, content), coding),
                Ok(FromCar::Acknowledged),
                "{content}"
            );
        }
    }
}

#[test]
fn extra_and_oddly_typed_fields_are_tolerated() {
    let info = car_info(
        r#"{"uuid":12345,"supportFunction":"3","blesdk":null,"future":{"x":[true,false]},"pwd":{"odd":1}}"#,
    );
    let reply = build_net(r#"{"status":1,"carNetDeviceInfo":["not","an","object"],"more":1}"#);

    assert_eq!(
        info,
        CarInfo {
            identifier: text("12345"),
            support_function: Some(3),
            sdk: None,
        }
    );
    assert_eq!(
        reply,
        BuildNet {
            status: Some(1),
            phone_ap_frequency: None,
            network: None,
        }
    );
    assert_eq!(car_info(r#"{"uuid":2.5}"#).identifier, text("2.5"));
    assert_eq!(car_info(r#"{"uuid":true}"#).identifier, None);
}

#[test]
fn the_documented_replies_off_the_wire_are_read_through_the_transform() {
    let pending = hex("24 50 18 75 4b 70 64 4a 59 30 34 4a 65 67 47 55 56 34 33 3d 45 57 57 22 0a");
    let mut network = hex("24 50 5c");
    network.extend_from_slice(
        b"uKpdJY04JegGU6JFa=Do0J+nJBanJ=nim4n8m=TGUuFG0UDcmGAsaJDo0VvLDGAFauLemGAsa6Jk5lwvZ6fOauvx",
    );
    network.extend(hex("71 0a"));
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    for chunk in pending.chunks(20).chain(network.chunks(20)) {
        reassembler.receive(chunk, &mut events);
    }
    let replies: Vec<_> = events
        .into_iter()
        .map(|event| match event {
            Event::Frame(frame) => match FromCar::read(frame, Coding::Transformed) {
                Ok(FromCar::BuildNet(reply)) => reply,
                other => panic!("应当读为建网请求的应答：{other:?}"),
            },
            Event::Rejected(rejection) => panic!("两帧均合乎格式：{rejection:?}"),
        })
        .collect();

    let [first, second] = replies.as_slice() else {
        panic!("应当读出两条：{replies:?}");
    };
    assert_eq!(first.answer(), Answer::Pending);
    assert_eq!(
        second.answer(),
        Answer::Join {
            ssid: "Car-AP".to_string(),
            password: secret("12345678"),
        }
    );
}

#[test]
fn transformed_content_that_cannot_be_turned_back_is_unreadable() {
    assert_eq!(
        FromCar::read(frame(BUILD_NET, r#"{"status":1}"#), Coding::Transformed),
        Err(Unreadable)
    );
    assert_eq!(
        FromPhone::read(frame(CLIENT_INFO, "{}"), Coding::Transformed),
        None
    );
}

#[test]
fn the_answer_to_the_request_comes_down_to_one_of_a_few_kinds() {
    let network = |ssid: Option<&str>, password: Option<&str>, mode| {
        Some(CarNetwork {
            ssid: ssid.map(str::to_string),
            password: password.map(secret),
            mode,
            ..CarNetwork::default()
        })
    };
    let answer = |status, network| {
        BuildNet {
            status,
            phone_ap_frequency: None,
            network,
        }
        .answer()
    };
    let join = |password: &str| Answer::Join {
        ssid: "Car-AP".to_string(),
        password: secret(password),
    };
    let hotspot = || network(Some("Car-AP"), Some("pw"), Some(1));

    assert_eq!(answer(Some(-1), hotspot()), Answer::Pending);
    assert_eq!(answer(Some(-2), hotspot()), Answer::Refused);
    assert_eq!(answer(Some(2), hotspot()), Answer::WantsAccessPoint);
    assert_eq!(answer(Some(1), hotspot()), join("pw"));
    assert_eq!(answer(Some(0), hotspot()), join("pw"));
    // 未知的状态、没有状态：给出了名称时即连接。
    assert_eq!(answer(Some(7), hotspot()), join("pw"));
    assert_eq!(answer(None, hotspot()), join("pw"));
    // 开放的热点：密码为空。
    assert_eq!(
        answer(Some(1), network(Some("Car-AP"), None, None)),
        join("")
    );
    assert_eq!(
        answer(
            Some(1),
            network(Some("Car-AP"), Some("pw"), Some(MODE_DIRECT))
        ),
        Answer::NotJoinable
    );
    assert_eq!(answer(Some(0), None), Answer::AlreadyUp);
    assert_eq!(
        answer(Some(0), network(Some(""), Some("pw"), None)),
        Answer::AlreadyUp
    );
    assert_eq!(answer(Some(1), None), Answer::Incomplete);
    assert_eq!(
        answer(Some(1), network(None, Some("pw"), None)),
        Answer::Incomplete
    );
    assert_eq!(answer(None, None), Answer::Incomplete);
    assert_eq!(answer(Some(7), None), Answer::Incomplete);
}

fn every_message_from_the_car() -> Vec<FromCar> {
    vec![
        FromCar::Acknowledged,
        FromCar::Other { command: 0x51 },
        FromCar::CarInfo(CarInfo::default()),
        FromCar::CarInfo(CarInfo {
            identifier: text("HU-0001"),
            support_function: Some(3),
            sdk: Some(2),
        }),
        FromCar::BuildNet(BuildNet::default()),
        FromCar::BuildNet(BuildNet {
            status: Some(status::USES_PHONE_ACCESS_POINT),
            phone_ap_frequency: Some(5745),
            network: None,
        }),
        FromCar::BuildNet(BuildNet {
            status: Some(status::NEEDS_PHONE_TO_JOIN),
            phone_ap_frequency: None,
            network: Some(CarNetwork {
                ssid: text("CarAP-1234"),
                password: Some(secret("car-secret-1")),
                auth: text("WPA2"),
                mac: text("02:00:00:00:12:34"),
                name: text("DemoHU"),
                mode: Some(1),
            }),
        }),
        FromCar::BuildNet(BuildNet {
            status: Some(status::AUTH_PENDING),
            phone_ap_frequency: None,
            network: Some(CarNetwork::default()),
        }),
        FromCar::Addresses(Vec::new()),
        FromCar::Addresses(vec![
            CarAddress {
                name: text("wlan0"),
                ip: text("192.168.43.1"),
                mask: text("255.255.255.0"),
            },
            CarAddress::default(),
        ]),
    ]
}

fn every_message_from_the_phone() -> Vec<FromPhone> {
    vec![
        FromPhone::BuildNet,
        FromPhone::ClientInfo {
            phone_type: 1,
            phone_id: "box-0001".to_string(),
        },
        FromPhone::AccessPoint(AccessPoint {
            ssid: "Box".to_string(),
            password: secret("0123456789abcdef$xyz"),
            auth: "WPA2".to_string(),
            mac: None,
            ip: None,
        }),
        FromPhone::AccessPoint(AccessPoint {
            ssid: "Box".to_string(),
            password: secret(""),
            auth: "OPEN".to_string(),
            mac: text("02:00:00:00:00:01"),
            ip: text("172.20.10.1"),
        }),
    ]
}

/// 一帧编为线上的字节、切分为块、再重组之后的结果。
fn over_the_wire(frame: &Frame, coding: Coding) -> Frame {
    let mut wire = BytesMut::new();
    encode(frame, coding, &mut wire).expect("一帧可以容纳");
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    for chunk in wire.chunks(20) {
        reassembler.receive(chunk, &mut events);
    }
    match events.as_slice() {
        [Event::Frame(frame)] => frame.clone(),
        other => panic!("应当重组出一帧：{other:?}"),
    }
}

#[test]
fn what_either_side_writes_is_read_back_as_the_same_message_over_either_coding() {
    for coding in [Coding::Plain, Coding::Transformed] {
        for message in every_message_from_the_car() {
            assert_eq!(
                FromCar::read(over_the_wire(&message.frame(), coding), coding),
                Ok(message.clone()),
                "{message:?}"
            );
        }
        for message in every_message_from_the_phone() {
            assert_eq!(
                FromPhone::read(over_the_wire(&message.frame(), coding), coding),
                Some(message.clone()),
                "{message:?}"
            );
        }
    }
}

#[test]
fn a_message_from_the_phone_is_read_only_when_it_is_exactly_what_a_phone_writes() {
    let refused = [
        (CLIENT_INFO, r#"{"phoneID":"x","phoneType":0,"more":1}"#),
        (CLIENT_INFO, r#"{"phoneID":"x","phoneType":"0"}"#),
        (CLIENT_INFO, r#"{"phoneID":"x","phoneType":0.5}"#),
        (CLIENT_INFO, r#"{"phoneID":7,"phoneType":0}"#),
        (CLIENT_INFO, r#"{"phoneID":"x"}"#),
        (CLIENT_INFO, r#"{"phoneType":0}"#),
        (CLIENT_INFO, ""),
        (CLIENT_INFO, "[]"),
        (BUILD_NET, "{}"),
        (
            ACCESS_POINT,
            r#"{"auth":"WPA2","pwd":"p","ssid":"s","more":1}"#,
        ),
        (ACCESS_POINT, r#"{"auth":"WPA2","pwd":"p"}"#),
        (ACCESS_POINT, r#"{"auth":"WPA2","ssid":"s"}"#),
        (ACCESS_POINT, r#"{"pwd":"p","ssid":"s"}"#),
        (ACCESS_POINT, r#"{"auth":"WPA2","pwd":12345678,"ssid":"s"}"#),
        (
            ACCESS_POINT,
            r#"{"auth":"WPA2","pwd":"p","ssid":"s","mac":1}"#,
        ),
        (
            ACCESS_POINT,
            r#"{"auth":"WPA2","pwd":"p","ssid":"s","ip":null}"#,
        ),
        (CAR_ADDRESSES, r#"{"data":[]}"#),
        (ACKNOWLEDGED, ""),
    ];

    for (command, json) in refused {
        assert_eq!(
            FromPhone::read(frame(command, json), Coding::Plain),
            None,
            "{command:#04x} {json}"
        );
    }
}

#[test]
fn no_content_of_any_kind_brings_the_reader_down() {
    let pieces = [
        "{",
        "}",
        "[",
        "]",
        "\"",
        ":",
        ",",
        "status",
        "carNetDeviceInfo",
        "data",
        "ip",
        "1",
        "-2",
        "1e99",
        "null",
        "true",
        "\\",
        "\0",
        "ssid",
        "pwd",
        " ",
        "supportFunction",
        "9999999999999999999999",
        "phoneType",
        "phoneID",
        "uuid",
    ];
    let mut rng = Rng::new(31);
    for _ in 0..3000 {
        let text: String = (0..rng.below(25))
            .map(|_| pieces[rng.below(pieces.len() as u64) as usize])
            .collect();
        for command in [0x30, 0x50, 0x52, 0x53, 0x99] {
            for coding in [Coding::Plain, Coding::Transformed] {
                let _ = FromCar::read(frame(command, &text), coding);
                let _ = FromPhone::read(frame(command, &text), coding);
            }
        }
    }
    for _ in 0..2000 {
        let len = rng.below(252) as usize;
        let noise = Frame {
            command: rng.below(256) as u8,
            payload: Bytes::from(rng.bytes(len)),
        };
        let _ = FromCar::read(noise.clone(), Coding::Plain);
        let _ = FromPhone::read(noise, Coding::Plain);
    }
    // 嵌套无论多深，结果都只是无法解析。
    let deep = "[".repeat(251);
    assert_eq!(from_car(BUILD_NET, &deep), Err(Unreadable));
    let nested = format!("{}1{}", r#"{"a":"#.repeat(40), "}".repeat(40));
    assert_eq!(
        from_car(0x31, &nested),
        Ok(FromCar::Other { command: 0x31 })
    );
}
