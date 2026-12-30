//! 一条连接上两个方向的消息：发出的消息对方原样收到，握手完成之后逐帧加密；不合规则的帧被指出。

mod support;

use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::{Pool, Segments};
use bytes::BytesMut;
use proto_androidauto::secure::record::{MOST_OVERHEAD, TAG};
use proto_androidauto::secure::Suite;
use proto_androidauto::tunnel::{Fault, Tunnel, MOST_UNSECURED};
use proto_androidauto::wire::{
    Broken, Head, Message, FIRST, HEAD, LAST, LONG_HEAD, MOST_CHANNELS, MOST_PAYLOAD, SEALED,
    SHARED,
};
use support::keys;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 取走一方待发送的全部字节。
fn sent(tunnel: &mut Tunnel) -> Vec<u8> {
    let mut out = Segments::new();
    tunnel.transmit(usize::MAX, &mut out);
    assert_eq!(tunnel.unsent(), 0);
    out.parts().concat()
}

/// 把字节交给一方，取出到齐的各条消息。
fn received(tunnel: &mut Tunnel, bytes: &[u8]) -> Result<Vec<Message>, Fault> {
    tunnel.push(BytesMut::from(bytes));
    let mut messages = Vec::new();
    while let Some(message) = tunnel.receive()? {
        messages.push(message);
    }
    Ok(messages)
}

/// 握手已经完成的两方：车机与手机。
fn secured(suite: Suite) -> (Tunnel, Tunnel) {
    let (car_keys, phone_keys) = keys(&[suite], &[]);
    let (mut car, mut phone) = (Tunnel::new(), Tunnel::new());
    assert!(!car.secured());
    car.secure(*car_keys);
    phone.secure(*phone_keys);
    assert!(car.secured() && phone.secured());
    (car, phone)
}

/// 线上各帧的帧头与正文的长度。
fn heads(mut wire: &[u8]) -> Vec<Head> {
    let mut heads = Vec::new();
    while !wire.is_empty() {
        let head = Head::parse(wire).expect("帧头完整");
        let size = Head::size(head.flags);
        assert_eq!(
            size,
            if head.total.is_some() {
                LONG_HEAD
            } else {
                HEAD
            }
        );
        wire = &wire[size + usize::from(head.length)..];
        heads.push(head);
    }
    heads
}

#[test]
fn before_the_handshake_messages_go_in_the_clear() {
    let (mut car, mut phone) = (Tunnel::new(), Tunnel::new());
    car.send(0, false, 1, &[&[0, 1], &[0, 6]]);
    car.send(3, true, 7, &[]);
    let wire = sent(&mut car);
    // 通道、标志、长度，其后是消息号与正文。
    assert_eq!(
        wire,
        [
            0,
            FIRST | LAST,
            0,
            6,
            0,
            1,
            0,
            1,
            0,
            6,
            3,
            FIRST | LAST | SHARED,
            0,
            2,
            0,
            7
        ]
    );
    let got = received(&mut phone, &wire).expect("合乎规则");
    let bodies: Vec<_> = got
        .iter()
        .map(|message| {
            (
                message.channel,
                message.shared,
                message.sealed,
                message.id,
                message.body.to_vec(),
            )
        })
        .collect();
    assert_eq!(
        bodies,
        [
            (0, false, false, 1, vec![0, 1, 0, 6]),
            (3, true, false, 7, vec![])
        ]
    );
    assert_eq!(phone.pending(), 0);
}

#[test]
fn after_the_handshake_each_frame_is_a_record() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = secured(suite);
        let explicit = if suite == Suite::ChaCha20Poly1305 {
            0
        } else {
            8
        };
        car.send(2, false, 0x8001, &[b"body"]);
        let wire = sent(&mut car);
        let head = heads(&wire);
        assert_eq!(head.len(), 1);
        assert_eq!(head[0].flags, FIRST | LAST | SEALED);
        assert_eq!(usize::from(head[0].length), 5 + explicit + 6 + TAG);
        // 正文是一条记录：不是明文。
        assert!(!wire.windows(4).any(|window| window == b"body"));
        let got = received(&mut phone, &wire).expect("合乎规则");
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].channel, got[0].id, &got[0].body[..]),
            (2, 0x8001, &b"body"[..])
        );
        assert!(got[0].sealed && !got[0].shared);

        // 明确要求不加密的消息仍然不加密，对方同样收到。
        phone.send_plain(0, 11, &[b"ping"]);
        let wire = sent(&mut phone);
        assert_eq!(heads(&wire)[0].flags, FIRST | LAST);
        let got = received(&mut car, &wire).expect("合乎规则");
        assert_eq!(
            (got[0].sealed, got[0].id, &got[0].body[..]),
            (false, 11, &b"ping"[..])
        );
    }
}

#[test]
fn a_long_message_is_split_and_arrives_whole_however_the_bytes_are_cut() {
    let mut rng = Rng::new(3);
    for suite in Suite::ALL {
        let (mut car, mut phone) = secured(suite);
        for len in [MOST_PAYLOAD - 2, MOST_PAYLOAD - 1, 3 * MOST_PAYLOAD + 77] {
            let body = rng.bytes(len);
            let (first, rest) = body.split_at(len / 3);
            phone.send(1, false, 0, &[first, &[], rest]);
            let wire = sent(&mut phone);
            let head = heads(&wire);
            let whole = len + 2;
            assert_eq!(head.len(), whole.div_ceil(MOST_PAYLOAD));
            if head.len() > 1 {
                // 第一帧带有整条消息的长度，其余各帧没有；除最后一帧以外各承载上限那么多的明文。
                assert_eq!(head[0].total, Some(whole as u32));
                assert_eq!(head[0].flags, FIRST | SEALED);
                assert_eq!(head.last().map(|head| head.flags), Some(LAST | SEALED));
                for head in &head[..head.len() - 1] {
                    assert!(usize::from(head.length) <= MOST_PAYLOAD + MOST_OVERHEAD);
                    assert!(usize::from(head.length) > MOST_PAYLOAD);
                }
            }
            // 字节被切成任意的几段到达。
            let mut got = Vec::new();
            let mut rest = &wire[..];
            while !rest.is_empty() {
                let cut = 1 + rng.below(rest.len().min(9000) as u64) as usize;
                got.extend(received(&mut car, &rest[..cut]).expect("合乎规则"));
                rest = &rest[cut..];
            }
            assert_eq!(got.len(), 1);
            assert_eq!((got[0].id, &got[0].body[..]), (0, &body[..]));
            assert_eq!(car.pending(), 0);
        }
    }
}

#[test]
fn what_has_arrived_but_is_not_yet_a_message_is_counted() {
    let (mut car, mut phone) = (Tunnel::new(), Tunnel::new());
    let body = vec![7; 2 * MOST_PAYLOAD];
    car.send(1, false, 0, &[&body]);
    let wire = sent(&mut car);
    // 不加密的消息同样拆为各帧：第一帧、中间的一帧与最后一帧，均没有加密的标志。
    let flags: Vec<u8> = heads(&wire).iter().map(|head| head.flags).collect();
    assert_eq!(flags, [FIRST, 0, LAST]);
    // 第一帧到齐，第二帧只到了一半。
    let first = LONG_HEAD + MOST_PAYLOAD;
    assert_eq!(
        received(&mut phone, &wire[..first + 100]).map(|got| got.len()),
        Ok(0)
    );
    assert_eq!(phone.pending(), MOST_PAYLOAD + 100);
    let got = received(&mut phone, &wire[first + 100..]).expect("合乎规则");
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].id, &got[0].body[..]), (0, &body[..]));
    assert!(!got[0].sealed);
    assert_eq!(phone.pending(), 0);
}

#[test]
fn the_lower_layer_takes_what_is_to_be_sent_within_its_budget() {
    let mut car = Tunnel::new();
    car.send(0, false, 1, &[&[9; 100]]);
    car.send(0, false, 2, &[&[8; 50]]);
    let total = HEAD + 102 + HEAD + 52;
    assert_eq!(car.unsent(), total);
    let mut out = Segments::new();
    car.transmit(10, &mut out);
    assert_eq!((out.bytes(), car.unsent()), (10, total - 10));
    car.transmit(0, &mut out);
    assert_eq!(out.bytes(), 10);
    car.transmit(total, &mut out);
    assert_eq!((out.bytes(), car.unsent()), (total, 0));
    let mut phone = Tunnel::default();
    let got = received(&mut phone, &out.parts().concat()).expect("合乎规则");
    assert_eq!(
        got.iter().map(|message| message.id).collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn frames_that_break_the_rules_are_pointed_out() {
    // 握手完成之前收到加密的帧。
    let (mut car, _) = secured(Suite::Aes128Gcm);
    car.send(1, false, 5, &[b"x"]);
    let sealed = sent(&mut car);
    let mut plain = Tunnel::new();
    assert_eq!(received(&mut plain, &sealed), Err(Fault::Early));

    // 加密的帧无法解密：出自另一次握手，或其中一个字节被改动。
    let (_, mut phone) = secured(Suite::Aes128Gcm);
    let mut torn = sealed.clone();
    let last = torn.len() - 1;
    torn[last] ^= 1;
    assert_eq!(received(&mut phone, &torn), Err(Fault::Record));
    let (_, mut other) = secured(Suite::ChaCha20Poly1305);
    assert_eq!(received(&mut other, &sealed), Err(Fault::Record));
    // 帧头声明加密而正文不足一条记录。
    let (_, mut phone) = secured(Suite::Aes128Gcm);
    assert_eq!(
        received(&mut phone, &[1, FIRST | LAST | SEALED, 0, 3, 1, 2, 3]),
        Err(Fault::Record)
    );

    // 各帧无法还原为消息。
    let mut phone = Tunnel::new();
    assert_eq!(
        received(&mut phone, &[1, LAST, 0, 2, 0, 1]),
        Err(Fault::Frame(Broken::Orphan))
    );
    let mut phone = Tunnel::new();
    assert_eq!(
        received(&mut phone, &[1, FIRST | LAST, 0, 1, 9]),
        Err(Fault::Frame(Broken::Short))
    );
    let mut phone = Tunnel::new();
    assert_eq!(
        received(&mut phone, &[200, FIRST | LAST, 0, 2, 0, 1]),
        Err(Fault::Frame(Broken::Channel))
    );
}

#[test]
fn a_record_is_opened_where_it_arrived() {
    // 加密的帧在读入的缓冲区中原地解密：消息的正文就在送入的那块内存之中。
    let (mut car, mut phone) = secured(Suite::ChaCha20Poly1305);
    car.send(1, false, 0, &[&[5; 1000]]);
    let wire = BytesMut::from(&sent(&mut car)[..]);
    let range = wire.as_ptr_range();
    phone.push(wire);
    let message = phone.receive().expect("合乎规则").expect("到齐");
    assert_eq!(message.body.len(), 1000);
    assert!(range.contains(&message.body.as_ptr()));
}

#[test]
fn sending_and_receiving_allocate_nothing_once_under_way() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = secured(suite);
        let frame = vec![0x33; 40_000];
        let sound = vec![0x44; 1_920];
        // 各帧位于读入数据的缓冲区之中；下层取走的字节随即释放。
        let mut arrived = Pool::new(256 * 1024);
        let mut out = Segments::new();
        let mut round = |car: &mut Tunnel, phone: &mut Tunnel| {
            phone.send(1, false, 0, &[&[0; 8], &frame]);
            phone.send(2, false, 0, &[&[0; 8], &sound]);
            out.clear();
            phone.transmit(usize::MAX, &mut out);
            let mut length = 0;
            for part in out.parts() {
                let buffer = arrived.reserve(part.len());
                buffer.extend_from_slice(part);
                car.push(buffer.split());
                while let Some(message) = car.receive().expect("合乎规则") {
                    length += message.body.len();
                    // 每一段数据各确认一次。
                    car.send(message.channel, false, 0x8004, &[&[8, 1, 16, 1]]);
                }
            }
            out.clear();
            car.transmit(usize::MAX, &mut out);
            length
        };
        for _ in 0..8 {
            assert_eq!(round(&mut car, &mut phone), 40_008 + 1_928);
        }
        let (length, usage) =
            measure(|| (0..64).map(|_| round(&mut car, &mut phone)).sum::<usize>());
        assert_eq!(length, 64 * (40_008 + 1_928));
        assert_eq!(usage.allocations, 0, "{suite:?} {usage:?}");
    }
}

#[test]
fn before_the_handshake_a_message_longer_than_the_early_limit_is_refused() {
    let mut rng = Rng::new(29);
    let body = rng.bytes(MOST_UNSECURED + 1);

    // 握手完成之前：拆为若干帧的消息合计超出上限时被拒绝，恰在上限之内的被接受。
    let (mut phone, mut car) = (Tunnel::new(), Tunnel::new());
    phone.send_plain(0, 1, &[&body[..MOST_UNSECURED - 2]]);
    let wire = sent(&mut phone);
    let got = received(&mut car, &wire).expect("在上限之内");
    assert_eq!(got.len(), 1);
    phone.send_plain(0, 1, &[&body[..MOST_UNSECURED - 1]]);
    let wire = sent(&mut phone);
    assert_eq!(
        received(&mut car, &wire),
        Err(Fault::Frame(Broken::TooLong))
    );

    // 握手完成之后，同样长的消息被接受。
    let (mut car, mut phone) = secured(Suite::ALL[0]);
    phone.send(1, false, 1, &[&body]);
    let wire = sent(&mut phone);
    let got = received(&mut car, &wire).expect("合乎规则");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].body.len(), body.len());
}

#[test]
fn before_the_handshake_openings_on_every_channel_hold_a_block_apiece_whatever_they_declare() {
    let mut car = Tunnel::new();
    let mut wire = BytesMut::new();
    for channel in 0..MOST_CHANNELS {
        Head {
            channel,
            flags: FIRST,
            length: 8,
            total: Some(u32::MAX),
        }
        .write(&mut wire);
        wire.extend_from_slice(&[7_u8; 8]);
    }

    let (got, usage) = measure(|| received(&mut car, &wire));
    assert_eq!(got, Ok(Vec::new()));
    // 十六条通道各一个 256 KiB 的块；按声明的总长备齐时是十六条消息的上限。
    assert!(usage.peak_bytes <= 5 * 1024 * 1024, "{usage:?}");
}
