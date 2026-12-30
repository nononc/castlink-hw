//! 亿连业务包与控制包的编解码，对照参照的字节。
//!
//! 字节对照取自 CastLink 的 `Tests/EasyConnProtocolTests/EasyConnFramingTests.swift`。

use box_sim::Rng;
use bytes::{Bytes, BytesMut};
use proto_easyconn::business::{
    encode, header, pull, Decoder, Error, Kind, Packet, TooLong, MAX_BODY,
};

fn wire(kind: Kind, packet: &Packet) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(kind, packet, &mut out).expect("可以容纳");
    out.to_vec()
}

/// 按先后顺序直接拼接而成的字节，独立于被测实现。
fn le(value: u32, count: usize) -> Vec<u8> {
    (0..count).map(|i| (value >> (i * 8)) as u8).collect()
}

fn naive_business(command: u32, body: &[u8], extra: u32) -> Vec<u8> {
    let size = body.len() as u32 + 16;
    let mut out = Vec::new();
    out.extend(le(command, 4));
    out.extend(le(size, 4));
    out.extend(le(command ^ size, 4));
    out.extend(le(extra, 4));
    out.extend_from_slice(body);
    out
}

fn naive_control(command: u32, body: &[u8], extra: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(le(command & 0xFFFF, 2));
    out.extend(le(body.len() as u32, 2));
    out.extend(le(extra, 4));
    out.extend_from_slice(body);
    out
}

fn business(command: u32, body: &[u8], extra: u32) -> Packet {
    Packet {
        command,
        body: Bytes::copy_from_slice(body),
        extra,
    }
}

#[test]
fn the_bytes_are_header_then_body_little_endian() {
    let bodies: [&[u8]; 3] = [&[], &[1], &[0xAB; 4096]];
    let commands = [0u32, 0x1_0350, 0x7000_0000, 0xFFFF_FFFF, 0x72];

    for body in bodies {
        for command in commands {
            for extra in [0u32, 7, 0xDEAD_BEEF] {
                assert_eq!(
                    wire(Kind::Business, &business(command, body, extra)),
                    naive_business(command, body, extra),
                    "{command:#x} extra={extra:#x} len={}",
                    body.len()
                );
            }
            assert_eq!(
                wire(Kind::Control, &business(command, body, 0)),
                naive_control(command, body, 0),
                "{command:#x} len={}",
                body.len()
            );
        }
    }
}

#[test]
fn a_header_written_alone_is_the_packet_without_its_body() {
    for kind in [Kind::Business, Kind::Control] {
        let packet = business(0x0350, b"body", 7);
        let whole = wire(kind, &packet);
        let mut alone = BytesMut::new();
        header(
            kind,
            packet.command,
            packet.body.len(),
            packet.extra,
            &mut alone,
        )
        .expect("可以容纳");

        assert_eq!(alone.len() + packet.body.len(), whole.len());
        assert_eq!(alone[..], whole[..alone.len()]);
    }
    let mut out = BytesMut::new();
    assert_eq!(
        header(Kind::Business, 1, MAX_BODY + 1, 0, &mut out),
        Err(TooLong)
    );
    assert_eq!(header(Kind::Control, 1, 65536, 0, &mut out), Err(TooLong));
    assert!(out.is_empty(), "无法容纳时不写入任何内容");
}

#[test]
fn a_business_packet_comes_back_from_its_bytes() {
    let packet = business(0x1_0350, &[1, 2, 3, 4, 5], 7);
    let mut decoder = Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&wire(Kind::Business, &packet)[..]));

    assert_eq!(decoder.poll(), Ok(Some(packet)));
    assert_eq!(decoder.pending(), 0);
    assert_eq!(decoder.poll(), Ok(None));
}

#[test]
fn a_control_packet_comes_back_from_its_bytes() {
    let packet = Packet::new(0x0010, Bytes::from_static(&[0xAA, 0xBB]));
    let mut decoder = Decoder::new(Kind::Control);
    decoder.push(BytesMut::from(&wire(Kind::Control, &packet)[..]));

    assert_eq!(decoder.poll(), Ok(Some(packet)));
}

#[test]
fn the_trailing_word_of_a_control_header_is_carried_not_rejected() {
    // 车机在 0x70、0x72 的控制包头的后四个字节中回写手机报告过的 token。
    let mut bytes = wire(Kind::Control, &Packet::command(0x0072));
    bytes[4..8].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
    let mut decoder = Decoder::new(Kind::Control);
    decoder.push(BytesMut::from(&bytes[..]));

    assert_eq!(
        decoder.poll(),
        Ok(Some(Packet {
            command: 0x0072,
            body: Bytes::new(),
            extra: 0x1234_5678,
        }))
    );
    assert_eq!(decoder.pending(), 0);
}

#[test]
fn a_business_header_whose_checksum_is_wrong_is_refused() {
    let mut bytes = wire(Kind::Business, &business(0x1_0350, &[9], 0));
    bytes[8] ^= 0xFF;
    let mut decoder = Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&bytes[..]));

    assert_eq!(decoder.poll(), Err(Error::Checksum));
}

#[test]
fn a_business_header_claiming_too_much_is_refused() {
    let command = 0x1_0350u32;
    let size = (MAX_BODY as u32 + 16) + 4;
    let mut header = Vec::new();
    header.extend(le(command, 4));
    header.extend(le(size, 4));
    header.extend(le(command ^ size, 4));
    header.extend(le(0, 4));
    let mut decoder = Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&header[..]));

    assert_eq!(decoder.poll(), Err(Error::TooLarge));
}

#[test]
fn a_business_header_claiming_less_than_the_header_is_refused() {
    let command = 0x1_0350u32;
    for size in [0u32, 8, 15] {
        let mut header = Vec::new();
        header.extend(le(command, 4));
        header.extend(le(size, 4));
        header.extend(le(command ^ size, 4));
        header.extend(le(0, 4));
        let mut decoder = Decoder::new(Kind::Business);
        decoder.push(BytesMut::from(&header[..]));

        assert_eq!(decoder.poll(), Err(Error::TooLarge), "总长 {size}");
    }
}

#[test]
fn a_refusal_takes_the_arrived_bytes_with_it_and_nothing_more_comes_out() {
    let good = wire(Kind::Business, &business(0x1_0350, &[9], 0));
    let mut damaged = good.clone();
    damaged[8] ^= 0xFF;
    let mut decoder = Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&damaged[..]));
    decoder.push(BytesMut::from(&good[..]));

    assert_eq!(decoder.poll(), Err(Error::Checksum));
    assert_eq!(decoder.pending(), 0);
    assert_eq!(decoder.poll(), Ok(None));
    // 此后到达的字节不再接收，即使其中是完好的包。
    decoder.push(BytesMut::from(&good[..]));
    assert_eq!(decoder.pending(), 0);
    assert_eq!(decoder.poll(), Ok(None));

    let mut frames = pull::Decoder::new();
    frames.push(BytesMut::from(&((MAX_BODY as u32 + 1).to_le_bytes())[..]));
    frames.push(BytesMut::from(&[0, 0, 0, 0][..]));

    assert_eq!(frames.poll(), Err(pull::TooLarge));
    assert_eq!(frames.pending(), 0);
    assert_eq!(frames.poll(), Ok(None));
    frames.push(BytesMut::from(&[1, 0, 0, 0, 7][..]));
    assert_eq!(frames.pending(), 0);
    assert_eq!(frames.poll(), Ok(None));
}

#[test]
fn a_partial_buffer_yields_nothing_and_keeps_its_bytes() {
    let full = wire(Kind::Business, &business(0x1_0350, &[1, 2, 3], 0));
    let mut decoder = Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&full[..full.len() - 2][..]));

    assert_eq!(decoder.poll(), Ok(None));
    assert_eq!(decoder.pending(), full.len() - 2);
    decoder.push(BytesMut::from(&full[full.len() - 2..][..]));
    assert_eq!(decoder.poll(), Ok(Some(business(0x1_0350, &[1, 2, 3], 0))));
}

#[test]
fn packets_come_back_however_the_bytes_are_cut() {
    let mut stream = Vec::new();
    let mut sent = Vec::new();
    let mut rng = Rng::new(5);
    for _ in 0..200 {
        let command = rng.next_u64() as u32;
        let len = rng.below(600) as usize;
        let extra = rng.next_u64() as u32;
        let packet = Packet {
            command,
            body: Bytes::from(rng.bytes(len)),
            extra,
        };
        stream.extend(wire(Kind::Business, &packet));
        sent.push(packet);
    }

    let mut decoder = Decoder::new(Kind::Business);
    let mut got = Vec::new();
    let mut rest = &stream[..];
    while !rest.is_empty() {
        let size = (1 + rng.below(50) as usize).min(rest.len());
        decoder.push(BytesMut::from(&rest[..size][..]));
        rest = &rest[size..];
        while let Some(packet) = decoder.poll().expect("各包均合乎格式") {
            got.push(packet);
        }
    }

    assert_eq!(got, sent);
}

#[test]
fn a_pulled_frame_is_a_length_prefix_and_a_body() {
    let frames: [&[u8]; 3] = [&[], &[0xAB; 7], &[0x01; 300]];
    let mut stream = BytesMut::new();
    for frame in frames {
        pull::encode(frame, &mut stream);
    }
    // 空帧的字节即为四个零。
    assert_eq!(&stream[..4], &[0, 0, 0, 0]);

    let mut decoder = pull::Decoder::new();
    let mut got: Vec<Vec<u8>> = Vec::new();
    for byte in &stream {
        decoder.push(BytesMut::from(&[*byte][..]));
        while let Some(frame) = decoder.poll().expect("长度不超限") {
            got.push(frame.to_vec());
        }
    }

    assert_eq!(got, frames.map(<[u8]>::to_vec));
}

#[test]
fn a_pulled_frame_claiming_too_much_is_refused() {
    let mut decoder = pull::Decoder::new();
    decoder.push(BytesMut::from(&((MAX_BODY as u32 + 1).to_le_bytes())[..]));

    assert_eq!(decoder.poll(), Err(pull::TooLarge));
}

#[test]
fn whatever_the_bytes_taking_packets_until_none_is_left_comes_to_an_end() {
    let mut rng = Rng::new(9);
    for kind in [Kind::Business, Kind::Control] {
        for _ in 0..500 {
            let mut decoder = Decoder::new(kind);
            let mut arrived = 0;
            let mut taken = 0;
            for _ in 0..8 {
                let len = rng.below(40) as usize;
                decoder.push(BytesMut::from(&rng.bytes(len)[..]));
                arrived += len;
                while decoder.poll() != Ok(None) {
                    taken += 1;
                    assert!(
                        taken <= arrived,
                        "取了 {taken} 次，而到达的只有 {arrived} 字节"
                    );
                }
            }
        }
    }
}

#[test]
fn a_packet_s_body_lies_inside_the_bytes_that_were_pushed() {
    for (kind, header) in [(Kind::Business, 16), (Kind::Control, 8)] {
        let packet = Packet::new(0x0350, Bytes::from(vec![0x5A; 600]));
        let mut arrived = BytesMut::from(&wire(kind, &packet)[..]);
        arrived.extend_from_slice(&wire(kind, &packet));
        let lies = arrived.as_ptr() as usize;
        let mut decoder = Decoder::new(kind);

        decoder.push(arrived);
        let first = decoder.poll().expect("合乎格式").expect("已到齐");
        let second = decoder.poll().expect("合乎格式").expect("已到齐");

        assert_eq!((&first, &second), (&packet, &packet));
        assert_eq!(first.body.as_ptr() as usize, lies + header);
        assert_eq!(second.body.as_ptr() as usize, lies + 2 * header + 600);
        assert_eq!(decoder.copied(), 0);
    }
}

#[test]
fn a_packet_cut_across_two_blocks_is_copied_once_and_the_next_one_is_not() {
    let packet = business(0x1_0350, &[0x5A; 600], 0);
    let stream = [wire(Kind::Business, &packet), wire(Kind::Business, &packet)].concat();
    // 两次读入各位于一块互不相连的内存中，第一个包跨越二者。
    let second_read = BytesMut::from(&stream[400..]);
    let second_start = second_read.as_ptr() as usize;
    let mut decoder = Decoder::new(Kind::Business);

    decoder.push(BytesMut::from(&stream[..400]));
    decoder.push(second_read);
    let first = decoder.poll().expect("合乎格式").expect("已到齐");
    let second = decoder.poll().expect("合乎格式").expect("已到齐");

    assert_eq!((&first, &second), (&packet, &packet));
    assert_eq!(second.body.as_ptr() as usize, second_start + 616 - 400 + 16);
    assert_eq!(decoder.copied(), 616);
}

#[test]
fn a_pulled_frame_lies_inside_the_bytes_that_were_pushed() {
    let mut arrived = BytesMut::new();
    pull::encode(&[0xAB; 300], &mut arrived);
    let lies = arrived.as_ptr() as usize;
    let mut decoder = pull::Decoder::new();

    decoder.push(arrived);
    let frame = decoder.poll().expect("长度不超限").expect("已到齐");

    assert_eq!(frame[..], [0xAB; 300]);
    assert_eq!(frame.as_ptr() as usize, lies + 4);
}
