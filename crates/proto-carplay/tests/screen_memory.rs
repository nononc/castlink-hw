//! 画面通路的两条性能约束：访问单元不被复制；稳定之后解出一帧不分配内存。

mod support;

use box_budget::{measure, MeteredAllocator};
use box_types::Pool;
use bytes::{BufMut, BytesMut};
use proto_carplay::screen::{Item, Writer, HEADER};
use support::{key, length_prefixed, pair, SLICE};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 一条记录的全部字节：一个约 `size` 字节的访问单元。
fn record(writer: &mut Writer, size: usize) -> BytesMut {
    let payload = vec![0x5A; size];
    let mut wire = BytesMut::new();
    writer
        .frame(&length_prefixed(&[SLICE, &payload]), &mut wire)
        .expect("不超过上限");
    wire
}

#[test]
fn a_decoded_frame_lies_inside_the_bytes_that_were_pushed() {
    let (mut writer, mut decoder) = pair();
    let wire = record(&mut writer, 4_000);
    let pushed = wire.as_ptr() as usize..wire.as_ptr() as usize + wire.len();

    decoder.push(wire);
    let Ok(Some(Item::Frame(frame))) = decoder.poll() else {
        panic!("应当解出一帧");
    };

    assert_eq!(frame.as_ptr() as usize, pushed.start + HEADER);
    assert!(frame.as_ptr() as usize + frame.len() <= pushed.end);
}

#[test]
fn a_frame_cut_across_two_blocks_is_copied_once_and_the_next_one_is_not() {
    let (mut writer, mut decoder) = pair();
    let mut wire = record(&mut writer, 3_000);
    let second_at = wire.len();
    wire.unsplit(record(&mut writer, 3_000));
    // 两次读入各位于一块互不相连的内存中，第一条记录跨越二者。
    let first_read = BytesMut::from(&wire[..2_000]);
    let second_read = BytesMut::from(&wire[2_000..]);
    let second_start = second_read.as_ptr() as usize;

    decoder.push(first_read);
    decoder.push(second_read);
    let (Ok(Some(Item::Frame(first))), Ok(Some(Item::Frame(second)))) =
        (decoder.poll(), decoder.poll())
    else {
        panic!("应当解出两帧");
    };

    assert_eq!(first.len(), second.len());
    assert_eq!(
        second.as_ptr() as usize,
        second_start + (second_at - 2_000) + HEADER
    );
    assert_eq!(decoder.copied(), second_at as u64);
}

#[test]
fn a_frame_split_across_reads_from_one_pool_is_still_not_copied() {
    let (mut writer, mut decoder) = pair();
    let wire = record(&mut writer, 4_000);
    let mut pool = Pool::new(64 * 1024);
    let mut starts = Vec::new();

    for piece in wire.chunks(1_000) {
        let buffer = pool.reserve(piece.len());
        buffer.put_slice(piece);
        let chunk = buffer.split();
        starts.push(chunk.as_ptr() as usize);
        decoder.push(chunk);
    }
    let Ok(Some(Item::Frame(frame))) = decoder.poll() else {
        panic!("应当解出一帧");
    };

    assert_eq!(frame.as_ptr() as usize, starts[0] + HEADER);
}

#[test]
fn decoding_takes_no_allocations_once_the_stream_is_under_way() {
    let mut writer = Writer::new(&key());
    let (_, mut decoder) = pair();
    let mut pool = Pool::new(256 * 1024);
    let mut wires: Vec<BytesMut> = (0..260)
        .map(|index| record(&mut writer, if index % 30 == 0 { 40_000 } else { 6_000 }))
        .collect();
    wires.reverse();
    let mut decode = |count: usize| {
        let mut bytes = 0;
        for _ in 0..count {
            let wire = wires.pop().expect("记录数量足够");
            // 与读取套接字相同，分几次读入池中的缓冲区。
            for piece in wire.chunks(1_460) {
                let buffer = pool.reserve(piece.len());
                buffer.put_slice(piece);
                decoder.push(buffer.split());
            }
            let Ok(Some(Item::Frame(frame))) = decoder.poll() else {
                panic!("应当解出一帧");
            };
            bytes += frame.len();
        }
        bytes
    };
    decode(60);

    let (bytes, usage) = measure(|| decode(200));

    assert!(bytes > 200 * 6_000);
    assert_eq!(usage.allocations, 0);
}
