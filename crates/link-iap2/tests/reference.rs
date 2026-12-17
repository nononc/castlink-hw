//! 编码得到的字节与参照字节逐个相同。
//!
//! 参照字节取自 CastLink 的 `Tests/CarPlaySameDeviceTests/IAP2ReferenceBytesTests.swift`。
//! 它们在其中不是由被测的编码器生成的，而是按报文的布局另行计算的，因此编码器任何一个字节的偏差都会在此处显现。

use bytes::BytesMut;
use link_iap2::accessory::{
    self, identification, start_session, DeviceId, Wifi, CERTIFICATE, LINK_PARAMETERS,
};
use link_iap2::control::{Message, Param};
use link_iap2::packet::{encode, Decoder, Event, Header, ACK, PRESENCE, SYN};

const DEVICE: DeviceId = [0x02, 0x43, 0x4C, 0x53, 0x44, 0x01];

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .bytes()
        .map(|digit| (digit as char).to_digit(16).expect("十六进制数字") as u8)
        .collect();
    digits
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair[1])
        .collect()
}

fn packet(header: Header, payload: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(header, payload, &mut out).expect("载荷不超长");
    out.to_vec()
}

fn message(message: &Message) -> Vec<u8> {
    let mut out = BytesMut::new();
    message.encode(&mut out).expect("消息不超长");
    out.to_vec()
}

#[test]
fn the_presence_bytes_and_the_first_syn_are_the_reference_bytes() {
    assert_eq!(PRESENCE.to_vec(), hex("ff550200ee10"));

    // 控制位 SYN，序号自 0x10 起，确认号 0，会话 0，载荷是自报的 13 字节。
    let header = Header {
        control: SYN,
        sequence: 0x10,
        acknowledgement: 0,
        session: 0,
    };
    assert_eq!(
        packet(header, &LINK_PARAMETERS),
        hex("ff5a001780100000000105080007d000fa030301000119")
    );
}

#[test]
fn a_bare_acknowledgement_is_the_reference_bytes() {
    let header = Header {
        control: ACK,
        sequence: 0x10,
        acknowledgement: 0x2A,
        session: 0,
    };

    assert_eq!(packet(header, &[]), hex("ff5a000940102a0024"));
}

#[test]
fn a_packet_carrying_the_certificate_is_the_reference_bytes() {
    let certificate = Message::new(CERTIFICATE, vec![Param::new(0, &hex("deadbeef"))]);
    let header = Header {
        control: ACK,
        sequence: 0x11,
        acknowledgement: 0x2B,
        session: 4,
    };

    assert_eq!(
        packet(header, &message(&certificate)),
        hex("ff5a001840112b040f4040000eaa0100080000deadbeef87")
    );
}

#[test]
fn the_identification_is_the_reference_bytes() {
    let built = identification("CastLink", DEVICE).expect("识别报文不超长");

    assert_eq!(
        message(&built),
        hex(concat!(
            "404000de1d01000d0000436173744c696e6b000012000143502d52656365697665722d3100000800024f454d00000d00",
            "03534e30303030303100000a0004312e302e3000000a0005312e302e3000000600064301000600074300000500080000",
            "06000900000007000c656e000007000d656e0000230010000600000001000c0001555342486f73740000040002000500",
            "03010004000400260011000600000002000e0001426c7565746f6f74680000040002000a000302434c53440100220018",
            "0006000000030010000157694669436172506c6179000004000200040004",
        ))
    );
}

#[test]
fn the_request_to_start_a_session_is_the_reference_bytes_without_a_hotspot() {
    let built = start_session("192.168.1.23", 7000, DEVICE, None).expect("报文不超长");

    assert_eq!(
        message(&built),
        hex(concat!(
            "40400049430100150000001100003139322e3136382e312e3233000008000200001b580016000330323a34333a34433a",
            "35333a34343a3031000005000400000b00053530392e313100",
        ))
    );
}

#[test]
fn the_request_to_start_a_session_is_the_reference_bytes_with_a_secured_hotspot() {
    let hotspot = Wifi::new("CarAP", "password123", 36).expect("热点符合要求");
    let built = start_session("192.168.1.23", 7000, DEVICE, Some(&hotspot)).expect("报文不超长");

    assert_eq!(
        message(&built),
        hex(concat!(
            "40400082430100150000001100003139322e3136382e312e32330000390001000a000043617241500000100001706173",
            "73776f7264313233000005000224001100033139322e3136382e312e32330000050004020008000200001b5800160003",
            "30323a34333a34433a35333a34343a3031000005000400000b00053530392e313100",
        ))
    );
}

#[test]
fn the_request_to_start_a_session_is_the_reference_bytes_with_an_open_hotspot() {
    let hotspot = Wifi::new("Guest", "", 149).expect("热点符合要求");
    let built = start_session("172.20.10.1", 7000, DEVICE, Some(&hotspot)).expect("报文不超长");

    assert_eq!(
        message(&built),
        hex(concat!(
            "40400075430100140000001000003137322e32302e31302e3100002d0001000a00004775657374000005000100000500",
            "0295001000033137322e32302e31302e310000050004000008000200001b580016000330323a34333a34433a35333a34",
            "343a3031000005000400000b00053530392e313100",
        ))
    );
}

#[test]
fn the_reference_bytes_decode_back_into_what_was_encoded() {
    let mut decoder = Decoder::new();
    let mut stream = hex("ff550200ee10");
    stream.extend(hex("ff5a000940102a0024"));
    stream.extend(hex("ff5a001840112b040f4040000eaa0100080000deadbeef87"));
    decoder
        .push(BytesMut::from(&stream[..]))
        .expect("没有超出上限");

    let mut events = Vec::new();
    while let Some(event) = decoder.poll().expect("格式无误") {
        events.push(event);
    }

    let [Event::Presence, Event::Packet { header, payload }, Event::Packet {
        header: carrying,
        payload: carried,
    }] = events.as_slice()
    else {
        panic!("应当依次解出在线标记与两个包：{events:?}");
    };
    assert_eq!((header.control, header.acknowledgement), (ACK, 0x2A));
    assert!(payload.is_empty());
    assert_eq!((carrying.sequence, carrying.session), (0x11, 4));
    let decoded = Message::decode(carried.clone().freeze()).expect("消息无误");
    assert_eq!(decoded.id, accessory::CERTIFICATE);
    assert_eq!(decoded.params, [Param::new(0, &hex("deadbeef"))]);
}
