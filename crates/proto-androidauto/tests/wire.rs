//! 帧：帧头逐字节对照，各帧不论字节如何到达均完整取出，各帧还原为消息。

use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::{Inbox, Pool};
use bytes::{Bytes, BytesMut};
use proto_androidauto::wire::{
    pieces, take, Assembler, Broken, Head, Message, CONTROL, FIRST, HEAD, LAST, LONG_HEAD,
    MOST_CHANNELS, MOST_MESSAGE, MOST_PAYLOAD, SEALED, SHARED,
};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

fn head(channel: u8, flags: u8, length: u16, total: Option<u32>) -> Head {
    Head {
        channel,
        flags,
        length,
        total,
    }
}

fn written(head: &Head) -> Vec<u8> {
    let mut out = BytesMut::new();
    head.write(&mut out);
    out.to_vec()
}

/// 一条消息：消息号在前。
fn message(id: u16, body: &[u8]) -> Vec<u8> {
    [&id.to_be_bytes()[..], body].concat()
}

/// 把一条消息拆为各帧：帧头与明文。
fn frames(channel: u8, extra: u8, whole: &[u8]) -> Vec<(Head, BytesMut)> {
    pieces(whole.len())
        .map(|(position, range)| {
            let plain = &whole[range];
            let total = (position == FIRST).then_some(whole.len() as u32);
            let head = head(channel, position | extra, plain.len() as u16, total);
            (head, BytesMut::from(plain))
        })
        .collect()
}

fn assembled(assembler: &mut Assembler, frames: Vec<(Head, BytesMut)>) -> Option<Message> {
    let mut last = None;
    for (head, plain) in frames {
        assert!(last.is_none(), "消息到齐之后不应当还有它的帧");
        last = assembler.accept(&head, plain).expect("各帧合乎规则");
    }
    last
}

#[test]
fn the_sizes_and_the_limits_are_the_stated_ones() {
    // 帧头 4 字节，第一帧另有 4 字节的总长；一帧的正文至多 16 KiB，一条消息至多 8 MiB，通道至多 16 条。
    assert_eq!((HEAD, LONG_HEAD), (4, 8));
    assert_eq!(MOST_PAYLOAD, 16 * 1024);
    assert_eq!(MOST_MESSAGE, 8 * 1024 * 1024);
    assert_eq!(MOST_CHANNELS, 16);
    assert_eq!((CONTROL, FIRST, LAST, SHARED, SEALED), (0, 1, 2, 4, 8));
}

#[test]
fn a_head_is_four_bytes_and_eight_on_a_first_frame_with_more_to_follow() {
    // 通道 3，整条消息在一帧之中，加密，正文 0x0102 字节。
    let whole = head(3, FIRST | LAST | SEALED, 0x0102, None);
    assert_eq!(written(&whole), [3, 0x0B, 0x01, 0x02]);
    assert_eq!(Head::parse(&[3, 0x0B, 0x01, 0x02]), Some(whole));
    assert!(whole.first() && whole.last() && whole.sealed() && !whole.shared());

    // 控制通道上另有后续的第一帧：其后 4 字节是整条消息的长度。
    let first = head(CONTROL, FIRST | SHARED, 0x4000, Some(0x0001_2345));
    assert_eq!(
        written(&first),
        [0, 0x05, 0x40, 0x00, 0x00, 0x01, 0x23, 0x45]
    );
    assert_eq!(Head::parse(&written(&first)), Some(first));
    assert!(first.first() && !first.last() && first.shared() && !first.sealed());

    // 中间的一帧与最后一帧没有总长，即使给出也不写出。
    for position in [0, LAST, FIRST | LAST] {
        let later = head(7, position, 9, Some(99));
        assert_eq!(written(&later), [7, position, 0, 9]);
        assert_eq!(Head::size(position), HEAD);
        assert_eq!(
            Head::parse(&written(&later)),
            Some(head(7, position, 9, None))
        );
    }
    assert_eq!(Head::size(FIRST), LONG_HEAD);
    assert_eq!(Head::size(FIRST | SEALED | SHARED), LONG_HEAD);

    // 另有后续的第一帧没有给出总长时写为零。
    assert_eq!(
        written(&head(1, FIRST, 2, None)),
        [1, FIRST, 0, 2, 0, 0, 0, 0]
    );
}

#[test]
fn a_head_cut_short_is_not_read() {
    let long = written(&head(1, FIRST, 5, Some(70_000)));
    for len in 0..long.len() {
        assert_eq!(Head::parse(&long[..len]), None, "{len}");
    }
    let short = written(&head(1, LAST, 5, None));
    for len in 0..short.len() {
        assert_eq!(Head::parse(&short[..len]), None, "{len}");
    }
    // 其后多出的字节不读。
    let mut padded = short.clone();
    padded.extend([9; 10]);
    assert_eq!(Head::parse(&padded), Head::parse(&short));
}

#[test]
fn frames_are_taken_whole_however_the_bytes_arrive() {
    let mut rng = Rng::new(5);
    for _ in 0..200 {
        // 若干帧首尾相接，再切成任意的几段送入。
        let mut wire = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..1 + rng.below(6) {
            let position = [0, FIRST, LAST, FIRST | LAST][rng.below(4) as usize];
            let len = rng.below(300) as usize;
            let payload = rng.bytes(len);
            let total = (position == FIRST).then_some(rng.next_u64() as u32);
            let head = head(rng.below(16) as u8, position, payload.len() as u16, total);
            wire.extend(written(&head));
            wire.extend(&payload);
            expected.push((head, payload));
        }
        let mut inbox = Inbox::new();
        let mut taken = Vec::new();
        let mut rest = &wire[..];
        while !rest.is_empty() {
            let len = 1 + rng.below(rest.len().min(400) as u64) as usize;
            inbox.push(BytesMut::from(&rest[..len]));
            rest = &rest[len..];
            while let Some((head, payload)) = take(&mut inbox) {
                taken.push((head, payload.to_vec()));
            }
        }
        assert_eq!(taken, expected);
        assert!(inbox.is_empty());
    }
}

#[test]
fn a_frame_is_not_taken_before_all_of_it_has_arrived() {
    let mut wire = written(&head(2, FIRST, 3, Some(10)));
    wire.extend([1, 2, 3]);
    for len in 0..wire.len() {
        let mut inbox = Inbox::new();
        inbox.push(BytesMut::from(&wire[..len]));
        assert!(take(&mut inbox).is_none(), "{len}");
        assert_eq!(inbox.len(), len, "尚未到齐时不取走任何字节");
    }
    let mut inbox = Inbox::new();
    inbox.push(BytesMut::from(&wire[..]));
    let (taken, payload) = take(&mut inbox).expect("已到齐");
    assert_eq!((taken.total, &payload[..]), (Some(10), &[1, 2, 3][..]));
}

#[test]
fn a_message_is_split_at_the_most_a_frame_carries() {
    let split = |len: usize| pieces(len).collect::<Vec<_>>();
    assert_eq!(split(0), [(FIRST | LAST, 0..0)]);
    assert_eq!(split(1), [(FIRST | LAST, 0..1)]);
    assert_eq!(split(MOST_PAYLOAD), [(FIRST | LAST, 0..MOST_PAYLOAD)]);
    assert_eq!(
        split(MOST_PAYLOAD + 1),
        [
            (FIRST, 0..MOST_PAYLOAD),
            (LAST, MOST_PAYLOAD..MOST_PAYLOAD + 1)
        ]
    );
    assert_eq!(
        split(3 * MOST_PAYLOAD),
        [
            (FIRST, 0..MOST_PAYLOAD),
            (0, MOST_PAYLOAD..2 * MOST_PAYLOAD),
            (LAST, 2 * MOST_PAYLOAD..3 * MOST_PAYLOAD)
        ]
    );
    // 各帧首尾相接，恰好覆盖整条消息。
    for len in [5 * MOST_PAYLOAD - 1, 5 * MOST_PAYLOAD, 5 * MOST_PAYLOAD + 7] {
        let ranges = split(len);
        assert_eq!(ranges.first().map(|(_, range)| range.start), Some(0));
        assert_eq!(ranges.last().map(|(_, range)| range.end), Some(len));
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1.end, pair[1].1.start);
            assert_eq!(pair[0].1.len(), MOST_PAYLOAD);
        }
    }
}

#[test]
fn a_message_in_one_frame_is_the_frame_itself() {
    let mut assembler = Assembler::new();
    let whole = message(0x8001, b"hello");
    let plain = BytesMut::from(&whole[..]);
    let at = plain.as_ptr();
    let got = assembler
        .accept(&head(4, FIRST | LAST | SEALED, 7, None), plain)
        .expect("合乎规则")
        .expect("一帧即是整条消息");
    assert_eq!(
        got,
        Message {
            channel: 4,
            shared: false,
            sealed: true,
            id: 0x8001,
            body: Bytes::from_static(b"hello"),
        }
    );
    // 正文就在送入的那块内存之中，没有复制。
    assert_eq!(got.body.as_ptr(), at.wrapping_add(2));
    assert_eq!(assembler.pending(), 0);

    // 属于各通道共有的一类的消息如实标明；只有消息号的消息正文为空。
    let shared = assembler
        .accept(
            &head(4, FIRST | LAST | SHARED, 2, None),
            BytesMut::from(&message(7, b"")[..]),
        )
        .expect("合乎规则")
        .expect("一帧即是整条消息");
    assert_eq!((shared.shared, shared.id, shared.body.len()), (true, 7, 0));
    assert!(!shared.sealed);
}

#[test]
fn a_message_in_several_frames_is_joined_and_channels_may_interleave() {
    let mut rng = Rng::new(11);
    let video = message(0, &rng.bytes(2 * MOST_PAYLOAD + 123));
    let sound = message(0, &rng.bytes(MOST_PAYLOAD + 5));
    let mut video_frames = frames(3, SEALED, &video).into_iter();
    let mut sound_frames = frames(5, SEALED | SHARED, &sound).into_iter();
    let mut assembler = Assembler::new();
    let mut got = Vec::new();
    // 两条通道的帧交替到达。
    loop {
        let next = [video_frames.next(), sound_frames.next()];
        if next.iter().all(Option::is_none) {
            break;
        }
        for (head, plain) in next.into_iter().flatten() {
            got.extend(assembler.accept(&head, plain).expect("合乎规则"));
        }
    }
    let expect = |channel, shared, whole: &[u8]| Message {
        channel,
        shared,
        sealed: true,
        id: 0,
        body: Bytes::copy_from_slice(&whole[2..]),
    };
    assert_eq!(got, [expect(5, true, &sound), expect(3, false, &video)]);
    assert_eq!(assembler.pending(), 0);
}

#[test]
fn what_is_pending_is_counted_and_can_be_dropped() {
    let mut assembler = Assembler::new();
    let whole = message(1, &[7; 3 * MOST_PAYLOAD]);
    let mut parts = frames(2, 0, &whole);
    let last = parts.pop().expect("有最后一帧");
    for (head, plain) in parts {
        assert_eq!(assembler.accept(&head, plain), Ok(None));
    }
    assert_eq!(assembler.pending(), 3 * MOST_PAYLOAD);

    assembler.clear();
    assert_eq!(assembler.pending(), 0);
    // 被放弃的消息的最后一帧此时无所归属。
    assert_eq!(assembler.accept(&last.0, last.1), Err(Broken::Orphan));
    // 此后该通道上的消息仍然得以还原，不带有被放弃的字节。
    let next = message(9, &[1; MOST_PAYLOAD + 1]);
    let got = assembled(&mut assembler, frames(2, 0, &next)).expect("到齐");
    assert_eq!((got.id, &got.body[..]), (9, &next[2..]));
}

#[test]
fn a_new_message_on_a_channel_replaces_the_one_still_arriving() {
    let stale = message(1, &[7; 2 * MOST_PAYLOAD]);
    let fresh = message(2, &[8; MOST_PAYLOAD + 9]);
    let single = message(3, b"x");

    // 另一条拆为若干帧的消息的第一帧到达：先前的消息被放弃。
    let mut assembler = Assembler::new();
    let (head, plain) = frames(6, 0, &stale).remove(0);
    assert_eq!(assembler.accept(&head, plain), Ok(None));
    let got = assembled(&mut assembler, frames(6, 0, &fresh)).expect("到齐");
    assert_eq!((got.id, &got.body[..]), (2, &fresh[2..]));

    // 一条在一帧之中的消息到达：同样如此，此后先前的消息的后续各帧无所归属。
    let mut assembler = Assembler::new();
    let mut parts = frames(6, 0, &stale);
    let (head, plain) = parts.remove(0);
    assert_eq!(assembler.accept(&head, plain), Ok(None));
    let got = assembled(&mut assembler, frames(6, 0, &single)).expect("到齐");
    assert_eq!((got.id, &got.body[..]), (3, &b"x"[..]));
    assert_eq!(assembler.pending(), 0);
    let (head, plain) = parts.remove(0);
    assert_eq!(assembler.accept(&head, plain), Err(Broken::Orphan));
}

#[test]
fn frames_that_break_the_rules_are_refused() {
    let mut assembler = Assembler::new();
    let plain = || BytesMut::from(&message(1, b"body")[..]);

    // 通道号超出范围。
    for position in [0, FIRST, LAST, FIRST | LAST] {
        let beyond = head(MOST_CHANNELS, position, 6, None);
        assert_eq!(assembler.accept(&beyond, plain()), Err(Broken::Channel));
    }
    let edge = head(MOST_CHANNELS - 1, FIRST | LAST, 6, None);
    assert!(assembler.accept(&edge, plain()).is_ok());

    // 后续的一帧之前没有第一帧：该通道从未有过消息，或上一条消息已经到齐。
    for position in [0, LAST] {
        assert_eq!(
            assembler.accept(&head(1, position, 6, None), plain()),
            Err(Broken::Orphan)
        );
    }
    let whole = message(1, &[0; MOST_PAYLOAD + 1]);
    assert!(assembled(&mut assembler, frames(1, 0, &whole)).is_some());
    for position in [0, LAST] {
        assert_eq!(
            assembler.accept(&head(1, position, 6, None), plain()),
            Err(Broken::Orphan)
        );
    }

    // 不足以容纳消息号。
    for len in 0..2 {
        let short = BytesMut::from(&[9_u8; 2][..len]);
        assert_eq!(
            assembler.accept(&head(1, FIRST | LAST, len as u16, None), short),
            Err(Broken::Short)
        );
    }
    let mut assembler = Assembler::new();
    let first = head(1, FIRST, 1, Some(1));
    assert_eq!(
        assembler.accept(&first, BytesMut::from(&[9_u8][..])),
        Ok(None)
    );
    assert_eq!(
        assembler.accept(&head(1, LAST, 0, None), BytesMut::new()),
        Err(Broken::Short)
    );
}

#[test]
fn a_message_longer_than_the_limit_is_refused_whatever_total_it_declared() {
    let chunk = vec![3_u8; MOST_PAYLOAD];
    for declared in [0, 5, MOST_MESSAGE as u32, u32::MAX] {
        let mut assembler = Assembler::new();
        let first = head(2, FIRST, MOST_PAYLOAD as u16, Some(declared));
        assert_eq!(
            assembler.accept(&first, BytesMut::from(&chunk[..])),
            Ok(None)
        );
        let middle = head(2, 0, MOST_PAYLOAD as u16, None);
        let full = MOST_MESSAGE / MOST_PAYLOAD;
        for _ in 1..full {
            assert_eq!(
                assembler.accept(&middle, BytesMut::from(&chunk[..])),
                Ok(None)
            );
        }
        assert_eq!(assembler.pending(), MOST_MESSAGE);
        // 恰为上限的消息被接受；再多一个字节即被拒绝，此前拼接的字节随之放弃。
        let mut exact = Assembler::new();
        assert_eq!(exact.accept(&first, BytesMut::from(&chunk[..])), Ok(None));
        for _ in 1..full {
            assert_eq!(exact.accept(&middle, BytesMut::from(&chunk[..])), Ok(None));
        }
        let got = exact.accept(&head(2, LAST, 0, None), BytesMut::new());
        assert_eq!(
            got.map(|message| message.map(|message| message.body.len())),
            Ok(Some(MOST_MESSAGE - 2))
        );

        let over = head(2, LAST, 1, None);
        assert_eq!(
            assembler.accept(&over, BytesMut::from(&[1_u8][..])),
            Err(Broken::TooLong)
        );
        assert_eq!(assembler.pending(), 0);
        assert_eq!(
            assembler.accept(&head(2, LAST, 0, None), BytesMut::new()),
            Err(Broken::Orphan)
        );
    }
}

#[test]
fn whatever_is_split_is_joined_back() {
    let mut rng = Rng::new(17);
    let mut assembler = Assembler::new();
    for round in 0..60 {
        let len = 2 + rng.below(4 * MOST_PAYLOAD as u64) as usize;
        let whole = rng.bytes(len);
        let channel = rng.below(u64::from(MOST_CHANNELS)) as u8;
        let extra = if round % 2 == 0 { SEALED } else { SHARED };
        let got = assembled(&mut assembler, frames(channel, extra, &whole)).expect("到齐");
        assert_eq!(
            got,
            Message {
                channel,
                shared: extra == SHARED,
                sealed: extra == SEALED,
                id: u16::from_be_bytes([whole[0], whole[1]]),
                body: Bytes::copy_from_slice(&whole[2..]),
            }
        );
    }
}

#[test]
fn arbitrary_frames_are_refused_or_joined_without_holding_more_than_the_limit() {
    let mut rng = Rng::new(23);
    let mut assembler = Assembler::new();
    let mut refused = 0;
    for _ in 0..20_000 {
        let position = [0, FIRST, LAST, FIRST | LAST][rng.below(4) as usize];
        let len = rng.below(40) as usize;
        let plain = rng.bytes(len);
        let total = (position == FIRST).then_some(rng.next_u64() as u32 >> rng.below(32));
        let head = head(
            rng.below(20) as u8,
            position | SEALED,
            plain.len() as u16,
            total,
        );
        match assembler.accept(&head, BytesMut::from(&plain[..])) {
            Ok(Some(message)) => assert!(message.body.len() <= MOST_MESSAGE),
            Ok(None) => {}
            Err(_) => refused += 1,
        }
        assert!(assembler.pending() <= usize::from(MOST_CHANNELS) * MOST_MESSAGE);
    }
    assert!(refused > 1_000, "任意的帧中应当有一部分不合规则：{refused}");
}

#[test]
fn joining_allocates_nothing_once_the_blocks_are_there() {
    let mut rng = Rng::new(29);
    let whole = message(0, &rng.bytes(5 * MOST_PAYLOAD + 11));
    let mut assembler = Assembler::new();
    // 各帧位于读入数据的缓冲区之中。
    let mut arrived = Pool::new(1024 * 1024);
    let mut round = |assembler: &mut Assembler| {
        let mut length = 0;
        for (position, range) in pieces(whole.len()) {
            let buffer = arrived.reserve(range.len());
            buffer.extend_from_slice(&whole[range.clone()]);
            let plain = buffer.split();
            let total = (position == FIRST).then_some(whole.len() as u32);
            let head = head(3, position, range.len() as u16, total);
            if let Some(message) = assembler.accept(&head, plain).expect("合乎规则") {
                length = message.body.len();
            }
        }
        length
    };
    for _ in 0..8 {
        assert_eq!(round(&mut assembler), whole.len() - 2);
    }
    let (length, usage) = measure(|| (0..64).map(|_| round(&mut assembler)).sum::<usize>());
    assert_eq!(length, 64 * (whole.len() - 2));
    assert_eq!(usage.allocations, 0, "{usage:?}");
}

#[test]
fn the_memory_for_a_long_message_is_made_ready_once_at_its_first_frame() {
    // 第一帧声明了总长：拼接所用的内存一次备齐，此后各帧到达时不必移动已拼接的部分。
    // 分配的次数因此不随消息的长短而变。
    let mut rng = Rng::new(37);
    let mut joined = |count: usize| {
        let whole = message(0, &rng.bytes(count * MOST_PAYLOAD));
        let frames = frames(5, 0, &whole);
        let mut assembler = Assembler::new();
        let (message, usage) = measure(|| assembled(&mut assembler, frames));
        assert_eq!(
            message.map(|message| message.body.len()),
            Some(whole.len() - 2)
        );
        usage.allocations
    };
    let (short, long) = (joined(2), joined(200));
    assert_eq!(short, long, "{short} 与 {long}");
    assert!(short > 0);
}
