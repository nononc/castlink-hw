//! 消息在连接上的划分：长度加正文；声明的长度由对端决定，超出上限即被拒绝。

mod support;

use box_sim::Rng;
use bytes::BytesMut;
use link_lockdown::wire::{frame, Decoder, TooLong, HEADER, PORT};

/// 取尽此刻可以切出的各条消息的正文。
fn cut_all(decoder: &mut Decoder) -> Result<Vec<Vec<u8>>, TooLong> {
    let mut bodies = Vec::new();
    while let Some(body) = decoder.cut()? {
        bodies.push(body.to_vec());
    }
    Ok(bodies)
}

#[test]
fn the_service_is_on_the_port_hosts_look_for() {
    assert_eq!(PORT, 62078);
}

#[test]
fn a_message_is_its_length_in_four_bytes_then_its_body_in_one_piece() {
    assert_eq!(
        frame(b"abc").as_deref(),
        Some(&[0, 0, 0, 3, b'a', b'b', b'c'][..])
    );
    assert_eq!(frame(b"").as_deref(), Some(&[0, 0, 0, 0][..]));
    let long = vec![7; 0x1_02_03];
    let message = frame(&long).expect("可以表示");
    assert_eq!(message[..HEADER], [0, 1, 2, 3]);
    assert_eq!(message[HEADER..], long[..]);
}

#[test]
fn messages_are_cut_out_however_the_bytes_arrive() {
    let bodies: [&[u8]; 4] = [b"first", b"", b"the third one", b"4"];
    let stream: Vec<u8> = bodies
        .iter()
        .flat_map(|body| support::framed(body))
        .collect();
    let mut rng = Rng::new(3);
    for _ in 0..200 {
        let mut decoder = Decoder::new(64);
        let mut cut = Vec::new();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let take = 1 + rng.below(rest.len().min(9) as u64) as usize;
            decoder.push(BytesMut::from(&rest[..take]));
            rest = &rest[take..];
            cut.extend(cut_all(&mut decoder).expect("长度在上限之内"));
        }
        assert_eq!(cut, bodies);
        assert_eq!(decoder.pending(), 0);
    }
}

#[test]
fn a_message_not_yet_whole_is_kept_until_the_rest_arrives() {
    let mut decoder = Decoder::new(64);

    decoder.push(BytesMut::from(&[0, 0][..]));
    assert_eq!(decoder.cut(), Ok(None));
    decoder.push(BytesMut::from(&[0, 5, b'a'][..]));
    assert_eq!(decoder.cut(), Ok(None));
    assert_eq!(decoder.pending(), 5);
    decoder.push(BytesMut::from(&b"bcde"[..]));

    assert_eq!(decoder.cut(), Ok(Some(BytesMut::from(&b"abcde"[..]))));
    assert_eq!(decoder.cut(), Ok(None));
}

#[test]
fn a_body_may_be_as_long_as_the_limit_and_no_longer() {
    let mut decoder = Decoder::new(8);
    decoder.push(BytesMut::from(&support::framed(b"12345678")[..]));
    assert_eq!(decoder.cut(), Ok(Some(BytesMut::from(&b"12345678"[..]))));

    // 只凭长度即被拒绝，不等待正文到达；已到达的字节随之丢弃。
    decoder.push(BytesMut::from(&[0, 0, 0, 9, b'x'][..]));
    assert_eq!(decoder.cut(), Err(TooLong));
    assert_eq!(decoder.pending(), 0);
}

#[test]
fn after_a_refusal_nothing_more_is_kept_or_given() {
    let mut decoder = Decoder::new(8);
    decoder.push(BytesMut::from(&[0xFF, 0xFF, 0xFF, 0xFF][..]));
    assert_eq!(decoder.cut(), Err(TooLong));

    decoder.push(BytesMut::from(&support::framed(b"fine")[..]));

    assert_eq!(decoder.pending(), 0);
    assert_eq!(decoder.cut(), Ok(None));
}

#[test]
fn arbitrary_bytes_never_leave_more_than_one_message_waiting() {
    let mut rng = Rng::new(9);
    for _ in 0..2_000 {
        let limit = rng.below(64) as usize;
        let mut decoder = Decoder::new(limit);
        for _ in 0..20 {
            let len = rng.below(40) as usize;
            let mut chunk = rng.bytes(len);
            // 使长度的高位多为零，否则几乎每个长度都超出上限。
            for byte in chunk.iter_mut() {
                if rng.below(3) > 0 {
                    *byte = rng.below(70) as u8 * u8::from(rng.below(4) == 0);
                }
            }
            decoder.push(BytesMut::from(&chunk[..]));
            if let Ok(bodies) = cut_all(&mut decoder) {
                assert!(bodies.iter().all(|body| body.len() <= limit));
            }
            assert!(decoder.pending() < HEADER + limit.max(1));
        }
    }
}
