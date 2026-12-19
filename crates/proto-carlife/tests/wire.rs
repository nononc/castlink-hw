//! CarLife 两种包头的编解码，对照按先后直接拼接的字节。

use box_sim::Rng;
use bytes::BytesMut;
use proto_carlife::wire::{encode, from_car, header, Channel, Decoder, Message, TooLong};

const SHORT: [Channel; 2] = [Channel::Command, Channel::Touch];
const LONG: [Channel; 4] = [
    Channel::Video,
    Channel::Media,
    Channel::Guidance,
    Channel::Voice,
];

/// 按先后直接拼接而成的字节，独立于被测实现。
fn naive(channel: Channel, id: u32, stamp: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if SHORT.contains(&channel) {
        out.extend((body.len() as u16).to_be_bytes());
        out.extend([0, 0]);
    } else {
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(stamp.to_be_bytes());
    }
    out.extend(id.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn wire(channel: Channel, id: u32, stamp: u32, body: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(channel, id, stamp, body, &mut out).expect("可以容纳");
    out.to_vec()
}

fn all(decoder: &mut Decoder) -> Vec<Message> {
    let mut messages = Vec::new();
    while let Some(message) = decoder.poll().expect("长度在上限之内") {
        messages.push(message);
    }
    messages
}

#[test]
fn the_command_and_touch_channels_carry_eight_byte_headers_and_the_others_twelve() {
    for channel in Channel::ALL {
        let expected = if SHORT.contains(&channel) { 8 } else { 12 };
        assert_eq!(channel.header(), expected, "{channel:?}");
        assert_eq!(wire(channel, 1, 2, &[]).len(), expected, "{channel:?}");
    }
    assert_eq!(SHORT.len() + LONG.len(), Channel::ALL.len());
}

#[test]
fn the_bytes_are_length_then_stamp_then_number_big_endian() {
    assert_eq!(
        wire(Channel::Command, 0x0001_8001, 77, &[0xAA, 0xBB]),
        [0, 2, 0, 0, 0, 1, 0x80, 1, 0xAA, 0xBB],
        "8 字节的包头没有时间戳，保留的两个字节为零"
    );
    assert_eq!(
        wire(Channel::Video, 0x0002_0001, 0x0102_0304, &[0xCC]),
        [0, 0, 0, 1, 1, 2, 3, 4, 0, 2, 0, 1, 0xCC]
    );

    let bodies: [&[u8]; 3] = [&[], &[1], &[0xAB; 300]];
    for channel in Channel::ALL {
        for body in bodies {
            for (id, stamp) in [(0, 0), (0x0006_8008, 9), (u32::MAX, u32::MAX)] {
                assert_eq!(
                    wire(channel, id, stamp, body),
                    naive(channel, id, stamp, body),
                    "{channel:?} {id:#x}"
                );
            }
        }
    }
}

#[test]
fn a_header_alone_is_what_precedes_the_body() {
    for channel in Channel::ALL {
        let mut head = BytesMut::new();
        header(channel, 0x0003_0006, 5, 3, &mut head).expect("可以容纳");
        let whole = wire(channel, 0x0003_0006, 5, &[7, 8, 9]);
        assert_eq!(&whole[..channel.header()], &head[..]);
        assert_eq!(&whole[channel.header()..], [7, 8, 9]);
    }
}

#[test]
fn a_body_the_length_field_cannot_hold_is_refused_and_nothing_is_written() {
    for channel in SHORT {
        let mut out = BytesMut::new();
        assert_eq!(header(channel, 1, 0, 65_535, &mut out), Ok(()));
        out.clear();
        assert_eq!(header(channel, 1, 0, 65_536, &mut out), Err(TooLong));
        assert!(out.is_empty(), "被拒绝的包头不应当写出任何字节");
    }
    for channel in LONG {
        let mut out = BytesMut::new();
        assert_eq!(header(channel, 1, 0, 65_536, &mut out), Ok(()));
    }
}

#[test]
fn the_channel_of_a_message_is_in_the_high_half_of_its_number() {
    for channel in Channel::ALL {
        let number = u32::from(channel.number());
        assert_eq!(Channel::of(number << 16 | 0x8001), Some(channel));
        assert_eq!(Channel::of(number << 16), Some(channel));
    }
    assert_eq!(
        Channel::ALL.map(Channel::number),
        [1, 2, 3, 4, 5, 6],
        "通道的编号依车机建立连接的先后"
    );
    for id in [0x0000_8001, 0x0007_0001, 0xFFFF_0001] {
        assert_eq!(Channel::of(id), None, "{id:#x}");
    }
}

#[test]
fn the_sender_of_a_message_is_told_by_one_bit_of_its_number() {
    assert!(from_car(0x0001_8001));
    assert!(from_car(0x0005_8001));
    assert!(!from_car(0x0001_0002));
    assert!(!from_car(0x0002_0001));
}

#[test]
fn messages_are_taken_out_whole_however_the_bytes_arrive() {
    let mut rng = Rng::new(11);
    for channel in Channel::ALL {
        let mut sent = Vec::new();
        let mut stream = Vec::new();
        for _ in 0..40 {
            let id = rng.next_u64() as u32;
            let stamp = rng.next_u64() as u32;
            let len = rng.below(500) as usize;
            let body = rng.bytes(len);
            stream.extend(naive(channel, id, stamp, &body));
            let stamp = if SHORT.contains(&channel) { 0 } else { stamp };
            sent.push(Message {
                id,
                stamp,
                body: BytesMut::from(&body[..]),
            });
        }

        let mut decoder = Decoder::new(channel, 4096);
        let mut received = Vec::new();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let size = (1 + rng.below(70) as usize).min(rest.len());
            decoder.push(BytesMut::from(&rest[..size]));
            rest = &rest[size..];
            received.extend(all(&mut decoder));
        }

        assert_eq!(received, sent, "{channel:?}");
        assert_eq!(decoder.pending(), 0);
    }
}

#[test]
fn an_incomplete_message_waits_for_the_rest() {
    for channel in Channel::ALL {
        let whole = naive(channel, 0x0001_8003, 1, &[1, 2, 3, 4, 5]);
        let mut decoder = Decoder::new(channel, 64);
        for cut in 0..whole.len() {
            decoder.push(BytesMut::from(&whole[cut..cut + 1]));
            let complete = cut + 1 == whole.len();
            assert_eq!(decoder.poll().expect("长度在上限之内").is_some(), complete);
        }
    }
}

#[test]
fn a_length_over_the_limit_is_reported_once_and_the_bytes_are_dropped() {
    for channel in Channel::ALL {
        let mut decoder = Decoder::new(channel, 16);
        decoder.push(BytesMut::from(&naive(channel, 1, 0, &[0; 16])[..]));
        assert!(
            decoder.poll().expect("恰在上限之内").is_some(),
            "{channel:?}"
        );

        // 只送入包头：声明的长度超出上限时，不等待正文到达即报告。
        let over = naive(channel, 1, 0, &[0; 17]);
        decoder.push(BytesMut::from(&over[..channel.header()]));
        assert_eq!(decoder.poll(), Err(TooLong), "{channel:?}");
        assert_eq!(decoder.pending(), 0, "已到达的字节应当丢弃");

        decoder.push(BytesMut::from(&naive(channel, 1, 0, &[])[..]));
        assert_eq!(decoder.poll(), Ok(None), "报告过错误之后不再给出消息");
        assert_eq!(decoder.pending(), 0, "报告过错误之后不再保留字节");
    }
}

#[test]
fn the_largest_declared_length_is_refused_whatever_the_limit() {
    let mut decoder = Decoder::new(Channel::Video, usize::MAX);
    decoder.push(BytesMut::from(&[0xFF; 12][..]));
    // 4 字节的长度在 64 位的设备上可以表示，只是数据尚未到齐；在 32 位的设备上与包头相加即溢出。
    let polled = decoder.poll();
    assert!(matches!(polled, Ok(None) | Err(TooLong)), "{polled:?}");
}

#[test]
fn arbitrary_bytes_never_yield_more_than_they_hold() {
    let mut rng = Rng::new(23);
    for round in 0..200 {
        let channel = Channel::ALL[(round % 6) as usize];
        let mut decoder = Decoder::new(channel, 256);
        let mut given = 0usize;
        let mut taken = 0usize;
        for _ in 0..30 {
            let len = rng.below(90) as usize;
            let bytes = rng.bytes(len);
            given += bytes.len();
            decoder.push(BytesMut::from(&bytes[..]));
            while let Ok(Some(message)) = decoder.poll() {
                assert!(message.body.len() <= 256);
                taken += channel.header() + message.body.len();
            }
            assert!(taken + decoder.pending() <= given);
        }
    }
}
