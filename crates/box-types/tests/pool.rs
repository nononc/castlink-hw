use std::collections::VecDeque;

use box_budget::{measure, MeteredAllocator};
use box_types::Pool;
use bytes::{BufMut, Bytes, BytesMut};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

const BLOCK: usize = 1024;

fn end_of(piece: &Bytes) -> *const u8 {
    piece.as_ptr().wrapping_add(piece.len())
}

/// 与读取套接字相同：留出空间，写入 `len` 字节，切走写入的部分。
fn read(pool: &mut Pool, len: usize, fill: u8) -> BytesMut {
    let buffer = pool.reserve(len);
    buffer.put_bytes(fill, len);
    buffer.split()
}

#[test]
fn nothing_is_allocated_until_the_pool_is_used() {
    let (pool, usage) = measure(|| Pool::new(BLOCK));

    assert_eq!(usage.allocations, 0);
    assert_eq!(pool.blocks(), 0);
}

#[test]
fn pieces_keep_their_contents_and_sit_next_to_each_other_in_one_block() {
    let mut pool = Pool::new(BLOCK);

    let first = pool.copy(b"header");
    let second = pool.copy(b"another header");

    assert_eq!(&first[..], b"header");
    assert_eq!(&second[..], b"another header");
    assert_eq!(second.as_ptr(), end_of(&first));
    assert_eq!(pool.blocks(), 1);
}

#[test]
fn consecutive_reads_join_into_one_piece_without_copying() {
    let mut pool = Pool::new(BLOCK);
    let mut whole = read(&mut pool, 100, 1);
    let start = whole.as_ptr();
    let second = read(&mut pool, 50, 2);

    let ((), usage) = measure(|| whole.unsplit(second));

    assert_eq!(usage.allocations, 0);
    assert_eq!(whole.as_ptr(), start);
    assert_eq!(whole.len(), 150);
    assert_eq!((whole[99], whole[100]), (1, 2));
}

#[test]
fn a_block_is_used_again_once_every_piece_cut_from_it_is_gone() {
    let mut pool = Pool::new(BLOCK);
    let start = pool.copy(&[0; 600]).as_ptr();

    let ((), usage) = measure(|| {
        for _ in 0..100 {
            let piece = pool.copy(&[0; 600]);
            assert_eq!(piece.as_ptr(), start);
        }
    });

    assert_eq!(usage.allocations, 0);
    assert_eq!(pool.blocks(), 1);
}

#[test]
fn a_block_still_in_use_is_set_aside_until_its_pieces_are_gone() {
    let mut pool = Pool::new(BLOCK);
    let held = pool.copy(&[7; 600]);

    let elsewhere = pool.copy(&[8; 600]);
    assert_eq!(pool.blocks(), 2);
    assert_ne!(elsewhere.as_ptr(), end_of(&held));
    assert_eq!(&held[..], [7; 600]);

    drop(held);
    drop(elsewhere);
    let ((), usage) = measure(|| {
        for _ in 0..100 {
            drop(pool.copy(&[9; 600]));
        }
    });
    assert_eq!(usage.allocations, 0);
    assert_eq!(pool.blocks(), 2);
}

#[test]
fn data_that_lingers_for_a_while_settles_into_a_fixed_number_of_blocks() {
    let mut pool = Pool::new(BLOCK);
    let mut in_flight = VecDeque::with_capacity(8);
    let step = |pool: &mut Pool, in_flight: &mut VecDeque<Bytes>| {
        in_flight.push_back(pool.copy(&[0; 300]));
        if in_flight.len() > 5 {
            in_flight.pop_front();
        }
    };
    for _ in 0..200 {
        step(&mut pool, &mut in_flight);
    }
    let settled = pool.blocks();

    let ((), usage) = measure(|| {
        for _ in 0..10_000 {
            step(&mut pool, &mut in_flight);
        }
    });

    assert_eq!(usage.allocations, 0);
    assert_eq!(pool.blocks(), settled);
    assert!(settled <= 4);
}

#[test]
fn a_request_larger_than_a_block_gets_a_block_of_its_own_size() {
    let mut pool = Pool::new(BLOCK);
    let small = pool.copy(&[1; 10]);

    let room = pool.reserve(5 * BLOCK);
    assert!(room.capacity() - room.len() >= 5 * BLOCK);
    let large = pool.copy(&[2; 5 * BLOCK]);

    assert_eq!(large.len(), 5 * BLOCK);
    assert_eq!(&small[..], [1; 10]);
    assert_eq!(pool.blocks(), 2);
}

#[test]
fn bytes_written_but_not_yet_cut_off_stay_in_front_of_what_is_written_next() {
    let mut pool = Pool::new(BLOCK);
    let held = pool.copy(&[0; 1000]);

    pool.reserve(10).put_slice(b"0123456789");
    let buffer = pool.reserve(100);
    buffer.put_bytes(b'x', 100);
    let joined = buffer.split();

    assert_eq!(joined.len(), 110);
    assert_eq!(&joined[..10], b"0123456789");
    assert_eq!(&held[..], [0; 1000]);
}
