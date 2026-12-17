//! 链路包与控制消息的编解码：往返、各种不符合格式的输入、长度的上限、随机的输入。

use box_sim::Rng;
use bytes::{Bytes, BytesMut};
use link_iap2::accessory::{identification, Wifi, WifiError, START_CARPLAY_SESSION};
use link_iap2::control::{self, params, Message, Param};
use link_iap2::packet::{
    checksum, encode, Decoder, Error, Event, Header, ACK, HEADER, MAX_PAYLOAD, MAX_PENDING,
    PRESENCE, SYN,
};

fn header(sequence: u8) -> Header {
    Header {
        control: ACK,
        sequence,
        acknowledgement: 7,
        session: 2,
    }
}

fn encoded(header: Header, payload: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(header, payload, &mut out).expect("载荷不超长");
    out.to_vec()
}

/// 把 `chunks` 依次送入一个新的解码器，取尽解出的各项。
fn decode(chunks: &[&[u8]]) -> Result<Vec<Event>, Error> {
    let mut decoder = Decoder::new();
    let mut events = Vec::new();
    for chunk in chunks {
        decoder.push(BytesMut::from(*chunk))?;
        while let Some(event) = decoder.poll()? {
            events.push(event);
        }
    }
    Ok(events)
}

fn packet(header: Header, payload: &[u8]) -> Event {
    Event::Packet {
        header,
        payload: BytesMut::from(payload),
    }
}

#[test]
fn the_checksum_makes_the_covered_bytes_sum_to_zero() {
    let mut rng = Rng::new(1);
    for len in [0, 1, 2, 255, 256, 1000] {
        let bytes = rng.bytes(len);
        let total = bytes
            .iter()
            .fold(checksum(&bytes), |sum, byte| sum.wrapping_add(*byte));
        assert_eq!(total, 0);
    }
}

#[test]
fn packets_with_and_without_payload_decode_back_whole() {
    let mut stream = encoded(header(1), &[]);
    stream.extend(encoded(header(2), b"x"));
    stream.extend(PRESENCE);
    stream.extend(encoded(header(3), &[0xFF; 300]));

    assert_eq!(
        decode(&[&stream]),
        Ok(vec![
            packet(header(1), &[]),
            packet(header(2), b"x"),
            Event::Presence,
            packet(header(3), &[0xFF; 300]),
        ])
    );
}

#[test]
fn a_stream_cut_at_any_point_decodes_the_same() {
    let mut stream = PRESENCE.to_vec();
    stream.extend(encoded(header(1), b"hello"));
    stream.extend(encoded(header(2), &[]));
    let whole = decode(&[&stream]);

    for cut in 0..=stream.len() {
        let (first, second) = stream.split_at(cut);
        assert_eq!(decode(&[first, second]), whole, "在第 {cut} 个字节处切分");
    }
    assert_eq!(whole.map(|events| events.len()), Ok(3));
}

#[test]
fn nothing_is_decoded_until_a_whole_item_has_arrived() {
    let stream = encoded(header(1), b"hello");
    let mut decoder = Decoder::new();

    for byte in &stream[..stream.len() - 1] {
        decoder
            .push(BytesMut::from(&[*byte][..]))
            .expect("没有超出上限");
        assert_eq!(decoder.poll(), Ok(None));
    }
    decoder
        .push(BytesMut::from(&stream[stream.len() - 1..]))
        .expect("没有超出上限");

    assert_eq!(decoder.poll(), Ok(Some(packet(header(1), b"hello"))));
    assert_eq!(decoder.poll(), Ok(None));
}

#[test]
fn the_largest_payload_goes_through_and_one_byte_more_is_refused() {
    let largest = vec![0x5A; MAX_PAYLOAD];
    let stream = encoded(header(9), &largest);
    assert_eq!(stream.len(), 65_535);
    assert_eq!(decode(&[&stream]), Ok(vec![packet(header(9), &largest)]));

    let mut out = BytesMut::new();
    assert_eq!(
        encode(header(9), &vec![0; MAX_PAYLOAD + 1], &mut out),
        Err(Error::TooLarge)
    );
    assert!(out.is_empty());
}

#[test]
fn encoding_appends_after_what_is_already_in_the_buffer() {
    let mut out = BytesMut::from(&b"before"[..]);
    encode(header(1), b"x", &mut out).expect("载荷不超长");

    assert_eq!(&out[..6], b"before");
    assert_eq!(&out[6..], &encoded(header(1), b"x")[..]);
}

/// 把一个带载荷的包的第 `index` 个字节改成 `value`。
fn tampered(index: usize, value: u8) -> Vec<u8> {
    let mut stream = encoded(header(1), b"hello");
    stream[index] = value;
    stream
}

#[test]
fn a_stream_that_starts_with_neither_marker_is_refused() {
    assert_eq!(decode(&[&tampered(0, 0xFE)]), Err(Error::Marker));
    assert_eq!(decode(&[&tampered(1, 0x5B)]), Err(Error::Marker));
}

#[test]
fn a_presence_marker_followed_by_anything_else_is_refused() {
    let mut wrong = PRESENCE;
    wrong[5] ^= 1;

    assert_eq!(decode(&[&wrong]), Err(Error::Presence));
    assert_eq!(decode(&[&PRESENCE[..5]]), Ok(vec![]));
}

#[test]
fn a_total_length_that_cannot_be_is_refused() {
    for total in [0u16, 8, 10] {
        let mut stream = encoded(header(1), &[]);
        stream[2..4].copy_from_slice(&total.to_be_bytes());
        stream[8] = checksum(&stream[..8]);

        assert_eq!(decode(&[&stream]), Err(Error::Length(total)));
    }
}

#[test]
fn a_damaged_header_or_payload_is_refused() {
    for index in 4..8 {
        assert_eq!(
            decode(&[&tampered(index, 0x99)]),
            Err(Error::HeaderChecksum)
        );
    }
    assert_eq!(decode(&[&tampered(8, 0x00)]), Err(Error::HeaderChecksum));
    assert_eq!(
        decode(&[&tampered(HEADER + 2, b'X')]),
        Err(Error::PayloadChecksum)
    );
    assert_eq!(
        decode(&[&tampered(HEADER + 5, 0x00)]),
        Err(Error::PayloadChecksum)
    );
}

#[test]
fn a_refusal_is_reported_once_and_nothing_more_is_decoded() {
    let good = encoded(header(1), b"x");
    let mut decoder = Decoder::new();
    decoder
        .push(BytesMut::from(&tampered(0, 0)[..]))
        .expect("没有超出上限");
    decoder
        .push(BytesMut::from(&good[..]))
        .expect("没有超出上限");

    assert_eq!(decoder.poll(), Err(Error::Marker));
    assert_eq!(decoder.poll(), Ok(None));

    assert_eq!(decoder.push(BytesMut::from(&good[..])), Err(Error::Marker));
    assert_eq!(decoder.poll(), Ok(None));
}

#[test]
fn bytes_piling_up_beyond_the_limit_are_refused() {
    let packet = encoded(header(1), &vec![0; MAX_PAYLOAD]);
    let mut decoder = Decoder::new();

    decoder
        .push(BytesMut::from(&packet[..]))
        .expect("可以容纳第一个包");
    decoder
        .push(BytesMut::from(&packet[..]))
        .expect("可以容纳第二个包");
    assert!(2 * packet.len() <= MAX_PENDING && 3 * packet.len() > MAX_PENDING);

    assert_eq!(
        decoder.push(BytesMut::from(&packet[..])),
        Err(Error::Overflow)
    );
    assert_eq!(decoder.poll(), Ok(None));
}

fn message_bytes(message: &Message) -> Bytes {
    let mut out = BytesMut::new();
    message.encode(&mut out).expect("消息不超长");
    out.freeze()
}

#[test]
fn a_message_with_plain_text_and_grouped_parameters_decodes_back_whole() {
    let group = Param::group(9, &[Param::new(0, &[1, 2]), Param::text(1, "inner")])
        .expect("一组参数不超长");
    let message = Message::new(
        START_CARPLAY_SESSION,
        vec![Param::new(0, &[]), Param::text(3, "outer"), group.clone()],
    );

    let decoded = Message::decode(message_bytes(&message)).expect("消息无误");

    assert_eq!(decoded, message);
    assert_eq!(
        group.children(),
        Ok(vec![Param::new(0, &[1, 2]), Param::text(1, "inner")])
    );
    assert_eq!(&Param::text(1, "ab").value[..], b"ab\0");
}

#[test]
fn a_message_without_parameters_is_six_bytes() {
    let bytes = message_bytes(&Message::new(0xAA00, Vec::new()));

    assert_eq!(&bytes[..], [0x40, 0x40, 0x00, 0x06, 0xAA, 0x00]);
    assert_eq!(Message::decode(bytes), Ok(Message::new(0xAA00, Vec::new())));
}

#[test]
fn bytes_that_are_not_a_message_are_refused() {
    let good = message_bytes(&Message::new(0x1D00, vec![Param::text(0, "x")]));
    let with = |index: usize, value: u8| {
        let mut bytes = good.to_vec();
        bytes[index] = value;
        Bytes::from(bytes)
    };

    assert_eq!(Message::decode(good.slice(..5)), Err(control::Error::Start));
    assert_eq!(Message::decode(with(0, 0x41)), Err(control::Error::Start));
    assert_eq!(Message::decode(with(1, 0x41)), Err(control::Error::Start));
    assert_eq!(Message::decode(with(3, 0xFF)), Err(control::Error::Length));
    assert_eq!(
        Message::decode(good.slice(..good.len() - 1)),
        Err(control::Error::Length)
    );
}

#[test]
fn a_parameter_whose_length_cannot_be_is_refused() {
    let list = |bytes: &[u8]| params(Bytes::copy_from_slice(bytes));

    assert_eq!(list(&[]), Ok(Vec::new()));
    assert_eq!(list(&[0, 4, 0, 7]), Ok(vec![Param::new(7, &[])]));
    assert_eq!(list(&[0, 4, 0]), Err(control::Error::Param));
    assert_eq!(list(&[0, 3, 0, 7]), Err(control::Error::Param));
    assert_eq!(list(&[0, 6, 0, 7, 1]), Err(control::Error::Param));
    assert_eq!(list(&[0, 4, 0, 7, 0, 5, 0, 8]), Err(control::Error::Param));
}

#[test]
fn a_parameter_or_message_too_long_for_its_length_field_is_refused() {
    let longest = Param::new(1, &vec![0; 65_531]);
    let too_long = Param::new(1, &vec![0; 65_532]);
    let mut out = BytesMut::new();

    assert!(Param::group(2, std::slice::from_ref(&longest)).is_ok());
    assert_eq!(
        Param::group(2, std::slice::from_ref(&too_long)),
        Err(control::Error::TooLarge)
    );
    assert_eq!(
        Message::new(1, vec![longest]).encode(&mut out),
        Err(control::Error::TooLarge)
    );
    assert_eq!(
        Message::new(1, vec![Param::new(1, &vec![0; 65_525])]).encode(&mut out),
        Ok(())
    );
    assert_eq!(out.len(), 65_535);
}

#[test]
fn a_hotspot_is_checked_before_it_is_offered_to_the_phone() {
    assert!(Wifi::new("a", "", 0).is_ok());
    assert!(Wifi::new(&"n".repeat(32), &"p".repeat(63), 196).is_ok());
    assert!(Wifi::new("name", "12345678", 36).is_ok());

    assert_eq!(Wifi::new("", "", 36), Err(WifiError::Ssid));
    assert_eq!(Wifi::new(&"n".repeat(33), "", 36), Err(WifiError::Ssid));
    assert_eq!(Wifi::new("na\0me", "", 36), Err(WifiError::Ssid));
    assert_eq!(Wifi::new("name", "1234567", 36), Err(WifiError::Password));
    assert_eq!(
        Wifi::new("name", &"p".repeat(64), 36),
        Err(WifiError::Password)
    );
    assert_eq!(
        Wifi::new("name", "1234\x005678", 36),
        Err(WifiError::Password)
    );
    assert_eq!(Wifi::new("name", "", 197), Err(WifiError::Channel));
}

#[test]
fn random_bytes_never_bring_the_decoders_down() {
    let mut rng = Rng::new(77);
    for _ in 0..2_000 {
        let len = rng.below(64) as usize;
        let mut bytes = rng.bytes(len);
        // 一半的输入以包的标记开头，使解码能够进行到其后的检查。
        if rng.below(2) == 0 && bytes.len() >= 2 {
            bytes[..2].copy_from_slice(&[0xFF, 0x5A]);
        }
        let _ = decode(&[&bytes]);
        let _ = Message::decode(Bytes::from(bytes.clone()));
        let _ = params(Bytes::from(bytes));
    }
}

#[test]
fn a_valid_stream_with_one_byte_changed_never_brings_the_decoders_down() {
    let mut stream = PRESENCE.to_vec();
    stream.extend(encoded(
        Header {
            control: SYN,
            ..header(1)
        },
        &[1, 5, 8, 0],
    ));
    let identification = identification("Box", [1, 2, 3, 4, 5, 6]).expect("识别报文不超长");
    stream.extend(encoded(header(2), &message_bytes(&identification)));

    for index in 0..stream.len() {
        for value in [0x00, 0x01, 0x7F, 0x80, 0xFF, stream[index] ^ 0x01] {
            let mut changed = stream.clone();
            changed[index] = value;
            if let Ok(events) = decode(&[&changed]) {
                for event in events {
                    if let Event::Packet { payload, .. } = event {
                        if let Ok(message) = Message::decode(payload.freeze()) {
                            for param in message.params {
                                let _ = param.children();
                            }
                        }
                    }
                }
            }
        }
    }
}
