use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::Pool;
use bytes::BytesMut;
use link_usbmux::packet::{
    tcp_headers, total_length, Error, Header, Protocol, Sequence, Tcp, Version, VersionBody, ACK,
    MAX_PACKET, RST, SYN, TCP_HEADER,
};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    digits
        .chunks(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("十六进制"), 16).expect("十六进制")
        })
        .collect()
}

/// 主机发来的第一个包：版本请求，第 1 版的包头，主版本号 2。
const VERSION_REQUEST: &str = "00000000 00000014  00000002 00000000 00000000";
/// 主机在商定第 2 版之后发来的设置包：序号自 0 起，对方的序号填写 FFFF，正文为一个字节 07。
const SETUP: &str = "00000002 00000011 feedface 0000 ffff  07";
/// 主机发起连接：从端口 1 到 10922，窗口 131072 字节。
const CONNECT: &str =
    "00000006 00000024 feedface 0001 0000  0001 2aaa 00000000 00000000 50 02 0200 0000 0000";

fn connect() -> Tcp {
    Tcp {
        source: 1,
        destination: 10922,
        sequence: 0,
        acknowledgement: 0,
        flags: SYN,
        window: 131_072,
    }
}

#[test]
fn the_version_request_is_read_and_written_as_the_host_sends_it() {
    let wire = hex(VERSION_REQUEST);

    let (header, body) = Header::parse(&wire, Version::One).expect("合乎格式");
    assert_eq!(
        header,
        Header {
            protocol: Protocol::Version,
            sequence: None
        }
    );
    assert_eq!(body, 8..20);
    assert_eq!(
        VersionBody::parse(&wire[body]),
        Ok(VersionBody { major: 2, minor: 0 })
    );

    let mut written = BytesMut::new();
    header
        .put(VersionBody::LENGTH, &mut written)
        .expect("不超过上限");
    VersionBody { major: 2, minor: 0 }.put(&mut written);
    assert_eq!(written[..], wire[..]);
}

#[test]
fn a_second_version_packet_carries_the_marker_and_both_sequence_numbers() {
    let wire = hex(SETUP);

    let (header, body) = Header::parse(&wire, Version::Two).expect("合乎格式");
    assert_eq!(
        header,
        Header {
            protocol: Protocol::Setup,
            sequence: Some(Sequence {
                sent: 0,
                received: 0xFFFF
            })
        }
    );
    assert_eq!(&wire[body], [0x07]);

    let mut written = BytesMut::new();
    header.put(1, &mut written).expect("不超过上限");
    written.extend_from_slice(&[0x07]);
    assert_eq!(written[..], wire[..]);
}

#[test]
fn a_tcp_packet_is_read_and_written_as_the_host_sends_it() {
    let wire = hex(CONNECT);

    let (header, body) = Header::parse(&wire, Version::Two).expect("合乎格式");
    assert_eq!(header.protocol, Protocol::Tcp);
    assert_eq!(
        header.sequence,
        Some(Sequence {
            sent: 1,
            received: 0
        })
    );
    assert_eq!(Tcp::parse(&wire[body]), Ok((connect(), TCP_HEADER)));

    let mut pool = Pool::new(4096);
    let written = tcp_headers(header.sequence, &connect(), 0, &mut pool).expect("不超过上限");
    assert_eq!(written[..], wire[..]);
}

#[test]
fn the_length_in_the_header_counts_the_payload_that_follows() {
    let mut pool = Pool::new(4096);

    let second =
        tcp_headers(Some(Sequence::default()), &connect(), 1_000, &mut pool).expect("不超过上限");
    let first = tcp_headers(None, &connect(), 1_000, &mut pool).expect("不超过上限");

    assert_eq!(second.len(), 16 + TCP_HEADER);
    assert_eq!(second[4..8], (16 + TCP_HEADER as u32 + 1_000).to_be_bytes());
    assert_eq!(first.len(), 8 + TCP_HEADER);
    assert_eq!(first[4..8], (8 + TCP_HEADER as u32 + 1_000).to_be_bytes());
}

#[test]
fn a_packet_may_be_as_large_as_the_limit_and_no_larger() {
    let mut pool = Pool::new(4096);
    let largest = MAX_PACKET - 16 - TCP_HEADER;

    assert!(tcp_headers(Some(Sequence::default()), &connect(), largest, &mut pool).is_ok());
    assert_eq!(
        tcp_headers(
            Some(Sequence::default()),
            &connect(),
            largest + 1,
            &mut pool
        ),
        Err(Error::TooLarge)
    );
    assert_eq!(
        tcp_headers(None, &connect(), usize::MAX, &mut pool),
        Err(Error::TooLarge)
    );

    let mut oversized = vec![0; MAX_PACKET + 1];
    oversized[4..8].copy_from_slice(&(MAX_PACKET as u32 + 1).to_be_bytes());
    assert_eq!(
        Header::parse(&oversized, Version::One),
        Err(Error::TooLarge)
    );
}

#[test]
fn the_window_travels_in_units_of_256_bytes() {
    let window_on_the_wire = |window: u32| {
        let mut written = BytesMut::new();
        Tcp {
            window,
            ..connect()
        }
        .put(&mut written);
        (written[14], written[15])
    };

    assert_eq!(window_on_the_wire(131_072), (0x02, 0x00));
    assert_eq!(window_on_the_wire(255), (0, 0));
    assert_eq!(window_on_the_wire(256), (0, 1));
    assert_eq!(window_on_the_wire(0x00FF_FF00), (0xFF, 0xFF));
    assert_eq!(window_on_the_wire(0x0100_0000), (0xFF, 0xFF));
    assert_eq!(window_on_the_wire(u32::MAX), (0xFF, 0xFF));

    let mut wire = hex(CONNECT)[16..].to_vec();
    wire[14..16].copy_from_slice(&[0xFF, 0xFF]);
    assert_eq!(
        Tcp::parse(&wire).map(|(tcp, _)| tcp.window),
        Ok(0x00FF_FF00)
    );
}

#[test]
fn the_flags_are_carried_as_given() {
    for flags in [SYN, SYN | ACK, ACK, RST, RST | ACK] {
        let mut written = BytesMut::new();
        Tcp { flags, ..connect() }.put(&mut written);

        assert_eq!(Tcp::parse(&written).map(|(tcp, _)| tcp.flags), Ok(flags));
    }
    assert_eq!((SYN, RST, ACK), (0x02, 0x04, 0x10));
}

#[test]
fn a_packet_whose_length_disagrees_with_its_header_is_refused() {
    let wire = hex(CONNECT);

    assert_eq!(
        Header::parse(&wire[..wire.len() - 1], Version::Two),
        Err(Error::Length)
    );
    let mut longer = wire.clone();
    longer.push(0);
    assert_eq!(Header::parse(&longer, Version::Two), Err(Error::Length));
    for short in 0..8 {
        assert_eq!(
            Header::parse(&wire[..short], Version::One),
            Err(Error::Length)
        );
    }
}

#[test]
fn a_second_version_packet_too_short_for_its_header_or_with_another_marker_is_refused() {
    let mut short = hex("00000001 0000000c feedface");
    assert_eq!(Header::parse(&short, Version::Two), Err(Error::Length));
    short[3] = 1;
    assert!(Header::parse(&short, Version::One).is_ok());

    let mut wrong = hex(SETUP);
    wrong[11] ^= 1;
    assert_eq!(Header::parse(&wrong, Version::Two), Err(Error::Magic));
}

#[test]
fn an_unknown_protocol_is_refused_with_its_number() {
    let mut wire = hex(VERSION_REQUEST);
    for (number, expected) in [(3, Err(Error::Protocol(3))), (7, Err(Error::Protocol(7)))] {
        wire[..4].copy_from_slice(&u32::to_be_bytes(number));
        assert_eq!(
            Header::parse(&wire, Version::One).map(|(header, _)| header),
            expected
        );
    }
    for (number, protocol) in [
        (0, Protocol::Version),
        (1, Protocol::Control),
        (2, Protocol::Setup),
        (6, Protocol::Tcp),
    ] {
        wire[..4].copy_from_slice(&u32::to_be_bytes(number));
        assert_eq!(
            Header::parse(&wire, Version::One).map(|(header, _)| header.protocol),
            Ok(protocol)
        );
    }
}

#[test]
fn a_tcp_header_that_is_cut_short_or_carries_options_is_refused() {
    let wire = hex(CONNECT)[16..].to_vec();
    for short in 0..TCP_HEADER {
        assert_eq!(Tcp::parse(&wire[..short]), Err(Error::Length));
    }

    let mut with_options = wire;
    with_options[12] = 0x60;
    assert_eq!(Tcp::parse(&with_options), Err(Error::TcpOptions));
}

#[test]
fn a_version_body_that_is_cut_short_is_refused() {
    let body = hex("00000002 00000001 00000000");

    assert_eq!(
        VersionBody::parse(&body),
        Ok(VersionBody { major: 2, minor: 1 })
    );
    for short in 0..body.len() {
        assert_eq!(VersionBody::parse(&body[..short]), Err(Error::Length));
    }
}

#[test]
fn the_total_length_is_known_from_the_first_eight_bytes() {
    let front = |total: u32| {
        let mut front = [0; 8];
        front[4..].copy_from_slice(&total.to_be_bytes());
        front
    };

    assert_eq!(total_length(front(36)), Ok(36));
    assert_eq!(total_length(front(8)), Ok(8));
    assert_eq!(total_length(front(MAX_PACKET as u32)), Ok(MAX_PACKET));
    assert_eq!(total_length(front(7)), Err(Error::Length));
    assert_eq!(total_length(front(0)), Err(Error::Length));
    assert_eq!(
        total_length(front(MAX_PACKET as u32 + 1)),
        Err(Error::TooLarge)
    );
}

#[test]
fn whatever_is_written_reads_back_the_same() {
    let mut rng = Rng::new(20_261_215);
    let mut pool = Pool::new(4096);
    for _ in 0..2_000 {
        let tcp = Tcp {
            source: rng.next_u64() as u16,
            destination: rng.next_u64() as u16,
            sequence: rng.next_u64() as u32,
            acknowledgement: rng.next_u64() as u32,
            flags: rng.next_u64() as u8,
            window: (rng.below(1 << 16) as u32) << 8,
        };
        let sequence = (rng.below(2) == 0).then(|| Sequence {
            sent: rng.next_u64() as u16,
            received: rng.next_u64() as u16,
        });
        let len = rng.below(64) as usize;
        let payload = rng.bytes(len);
        let version = if sequence.is_some() {
            Version::Two
        } else {
            Version::One
        };

        let mut wire = tcp_headers(sequence, &tcp, payload.len(), &mut pool)
            .expect("不超过上限")
            .to_vec();
        wire.extend_from_slice(&payload);

        let (header, body) = Header::parse(&wire, version).expect("合乎格式");
        let (parsed, offset) = Tcp::parse(&wire[body.clone()]).expect("合乎格式");
        assert_eq!(header.sequence, sequence);
        assert_eq!(parsed, tcp);
        assert_eq!(wire[body][offset..], payload[..]);
        assert_eq!(
            total_length(wire[..8].try_into().expect("八个字节")),
            Ok(wire.len())
        );
    }
}

#[test]
fn arbitrary_bytes_are_either_read_or_refused() {
    let mut rng = Rng::new(5);
    for _ in 0..20_000 {
        let len = rng.below(60) as usize;
        let mut wire = rng.bytes(len);
        // 使总长字段多数情况下与实际长度相符，解析才能到达其后的字段。
        if wire.len() >= 8 && rng.below(2) == 0 {
            let total = wire.len() as u32;
            wire[4..8].copy_from_slice(&total.to_be_bytes());
            wire[..3].fill(0);
            wire[3] = rng.below(8) as u8;
        }
        for version in [Version::One, Version::Two] {
            if let Ok((_, body)) = Header::parse(&wire, version) {
                assert!(body.start <= body.end && body.end == wire.len());
                let _ = Tcp::parse(&wire[body.clone()]);
                let _ = VersionBody::parse(&wire[body]);
            }
        }
    }
}

#[test]
fn writing_packet_headers_takes_no_allocations_once_under_way() {
    let mut pool = Pool::new(4096);
    let mut pass = |count: u32| {
        let mut bytes = 0;
        for index in 0..count {
            let tcp = Tcp {
                sequence: index,
                ..connect()
            };
            let sequence = Some(Sequence {
                sent: index as u16,
                received: 0,
            });
            bytes += tcp_headers(sequence, &tcp, 1_000, &mut pool)
                .expect("不超过上限")
                .len();
        }
        bytes
    };
    pass(500);

    let (bytes, usage) = measure(|| pass(10_000));

    assert_eq!(bytes, 10_000 * 36);
    assert_eq!(usage.allocations, 0);
}
