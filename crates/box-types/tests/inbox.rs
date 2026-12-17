use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::{Inbox, Pool};
use bytes::{BufMut, BytesMut};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 与读取套接字相同，从池中读入一段，内容是自 `first` 起依次递增的字节。
fn read(pool: &mut Pool, len: usize, first: u8) -> BytesMut {
    let buffer = pool.reserve(len);
    for offset in 0..len {
        buffer.put_u8(first.wrapping_add(offset as u8));
    }
    buffer.split()
}

/// 与其他任何缓冲都不相连的一段。
fn lone(bytes: &[u8]) -> BytesMut {
    BytesMut::from(bytes)
}

#[test]
fn bytes_come_out_in_the_order_they_went_in() {
    let mut inbox = Inbox::new();
    inbox.push(lone(b"hello "));
    inbox.push(lone(b"world"));

    assert_eq!(inbox.len(), 11);
    assert_eq!(inbox.take(4).as_deref(), Some(&b"hell"[..]));
    assert_eq!(inbox.take(5).as_deref(), Some(&b"o wor"[..]));
    assert_eq!(inbox.take(2).as_deref(), Some(&b"ld"[..]));
    assert!(inbox.is_empty());
}

#[test]
fn asking_for_more_than_there_is_takes_nothing() {
    let mut inbox = Inbox::new();
    inbox.push(lone(b"abc"));

    assert_eq!(inbox.take(4), None);
    assert_eq!(inbox.len(), 3);
    assert_eq!(inbox.take(3).as_deref(), Some(&b"abc"[..]));
    assert_eq!(inbox.take(1), None);
    assert_eq!(inbox.take(0).as_deref(), Some(&b""[..]));
}

#[test]
fn the_front_can_be_read_without_taking_it_even_across_pieces() {
    let mut inbox = Inbox::new();
    inbox.push(lone(b"ab"));
    inbox.push(lone(b"cdef"));

    assert_eq!(inbox.peek::<3>(), Some(*b"abc"));
    assert_eq!(inbox.peek::<6>(), Some(*b"abcdef"));
    assert_eq!(inbox.peek::<7>(), None);
    assert_eq!(inbox.peek::<0>(), Some([]));
    assert_eq!(inbox.len(), 6);
}

#[test]
fn a_piece_taken_from_within_one_chunk_is_not_copied() {
    let mut inbox = Inbox::new();
    let chunk = lone(&[7; 100]);
    let start = chunk.as_ptr();
    inbox.push(chunk);

    let first = inbox.take(40).expect("字节数足够");
    let second = inbox.take(60).expect("字节数足够");

    assert_eq!(first.as_ptr(), start);
    assert_eq!(second.as_ptr(), start.wrapping_add(40));
    assert_eq!(inbox.joined(), 0);
}

#[test]
fn a_piece_spanning_reads_that_sit_next_to_each_other_is_not_copied() {
    let mut pool = Pool::new(4096);
    let mut inbox = Inbox::new();
    let first = read(&mut pool, 100, 0);
    let start = first.as_ptr();
    inbox.push(first);
    inbox.push(read(&mut pool, 100, 100));

    let ((piece, rest), usage) = measure(|| (inbox.take(150), inbox.take(50)));

    let piece = piece.expect("字节数足够");
    assert_eq!(piece.as_ptr(), start);
    assert_eq!((piece[99], piece[100], piece[149]), (99, 100, 149));
    assert_eq!(rest.expect("字节数足够").as_ptr(), start.wrapping_add(150));
    assert_eq!(inbox.joined(), 0);
    assert_eq!(usage.allocations, 0);
}

#[test]
fn a_piece_spanning_unconnected_chunks_is_joined_and_what_follows_is_not_copied() {
    let mut inbox = Inbox::new();
    inbox.push(lone(b"0123"));
    let second = lone(b"456789abcdef");
    let second_start = second.as_ptr();
    inbox.push(second);

    let joined = inbox.take(6).expect("字节数足够");
    let following = inbox.take(10).expect("字节数足够");

    assert_eq!(&joined[..], b"012345");
    assert_eq!(&following[..], b"6789abcdef");
    assert_eq!(following.as_ptr(), second_start.wrapping_add(2));
    assert_eq!(inbox.joined(), 6);
}

#[test]
fn a_piece_may_span_many_chunks() {
    let mut inbox = Inbox::new();
    for piece in [&b"a"[..], b"bc", b"d", b"efg", b"h"] {
        inbox.push(lone(piece));
    }

    assert_eq!(inbox.take(7).as_deref(), Some(&b"abcdefg"[..]));
    assert_eq!(inbox.take(1).as_deref(), Some(&b"h"[..]));
    assert_eq!(inbox.joined(), 7);
}

#[test]
fn a_taken_piece_can_be_rewritten_without_touching_its_neighbours() {
    let mut inbox = Inbox::new();
    inbox.push(lone(b"aaaabbbbcccc"));

    let mut middle = {
        inbox.take(4);
        inbox.take(4).expect("字节数足够")
    };
    middle.fill(b'X');

    assert_eq!(inbox.take(4).as_deref(), Some(&b"cccc"[..]));
}

#[test]
fn empty_chunks_are_ignored_and_clearing_discards_everything() {
    let mut inbox = Inbox::new();
    inbox.push(BytesMut::new());
    assert!(inbox.is_empty());

    inbox.push(lone(b"abc"));
    inbox.clear();

    assert_eq!(inbox.len(), 0);
    assert_eq!(inbox.take(1), None);
}

#[test]
fn any_way_of_cutting_the_stream_gives_back_the_same_bytes() {
    let mut rng = Rng::new(20_261_215);
    for round in 0..300 {
        let total = 1 + rng.below(3_000) as usize;
        let stream = rng.bytes(total);
        let mut pool = Pool::new(512);
        let mut inbox = Inbox::new();
        let mut fed = 0;
        let mut out = Vec::new();
        while out.len() < stream.len() {
            if fed < stream.len() && (inbox.is_empty() || rng.below(2) == 0) {
                let len = (1 + rng.below(200) as usize).min(stream.len() - fed);
                let buffer = pool.reserve(len);
                buffer.put_slice(&stream[fed..fed + len]);
                inbox.push(buffer.split());
                fed += len;
            }
            let want = 1 + rng.below(300) as usize;
            if let Some(piece) = inbox.take(want.min(inbox.len())) {
                out.extend_from_slice(&piece);
            }
        }
        assert_eq!(out, stream, "第 {round} 组");
    }
}

#[test]
fn steady_traffic_with_records_cut_across_blocks_takes_no_allocations() {
    let mut pool = Pool::new(8 * 1024);
    let mut inbox = Inbox::new();
    let step = |pool: &mut Pool, inbox: &mut Inbox| {
        // 每次读入 1460 字节，每条记录 1000 字节：记录的边界与读入的边界、块的边界均不对齐。
        inbox.push(read(pool, 1_460, 0));
        let mut taken = 0;
        while let Some(record) = inbox.take(1_000) {
            taken += record.len();
        }
        taken
    };
    for _ in 0..200 {
        step(&mut pool, &mut inbox);
    }
    let joined_before = inbox.joined();

    let (taken, usage) = measure(|| {
        (0..5_000)
            .map(|_| step(&mut pool, &mut inbox))
            .sum::<usize>()
    });

    assert_eq!(usage.allocations, 0);
    assert!(taken >= 5_000 * 1_460 - 1_000);
    // 只有跨块的记录被拼接：一个 8 KiB 的块可容纳 5 次读入，每个块至多一条。
    let joined = inbox.joined() - joined_before;
    let blocks = taken as u64 / (5 * 1_460) + 1;
    assert!(joined > 0);
    assert!(
        joined <= blocks * 1_000,
        "{joined} 字节被拼接，共 {blocks} 个块"
    );
}
