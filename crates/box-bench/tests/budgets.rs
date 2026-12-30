//! 画面通路的预算：稳定之后不分配内存；只有跨读缓冲块的记录被复制；车机收到的帧逐字节一致。

use box_bench::{Path, Shape, Stats, Stream, Tuning};
use box_budget::{measure, MeteredAllocator};
use box_types::Segments;
use bytes::BytesMut;
use link_usbmux::packet::{Header, Protocol, Tcp, Version, ACK, MAX_PACKET};
use proto_carplay::screen::Key;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 每秒 30 帧、2 兆比特，一秒一个关键帧：普通帧约 6.8 千字节，关键帧约 54 千字节。
const SHAPE: Shape = Shape {
    frames_per_second: 30,
    bits_per_second: 2_000_000,
    keyframe_interval: 30,
};

const TUNING: Tuning = Tuning {
    read: 1_460,
    block: 256 * 1024,
    payload: 4_000,
};

fn key() -> Key {
    Key::derive(b"budgets", 9)
}

/// 合成的画面流：开头的配置记录，各帧的记录，以及车机应当从各帧中收到的 NAL 单元。
struct Recorded {
    opening: BytesMut,
    records: Vec<BytesMut>,
    expected: Vec<Vec<Vec<u8>>>,
}

fn recorded(frames: usize) -> Recorded {
    let mut stream = Stream::new(SHAPE, &key());
    let mut opening = BytesMut::new();
    stream.configuration(&mut opening);
    let mut records = Vec::new();
    let mut expected = Vec::new();
    for _ in 0..frames {
        let mut record = BytesMut::new();
        expected.push(stream.frame(&mut record));
        records.push(record);
    }
    Recorded {
        opening,
        records,
        expected,
    }
}

fn discard(_: &Segments) {}

/// 把全部记录送入一条新的通路，返回该通路与发出的各个包的内容。
fn run(recorded: &Recorded) -> (Stats, Vec<Vec<u8>>) {
    let mut path = Path::new(&key(), TUNING);
    let mut packets = Vec::new();
    let mut keep = |packet: &Segments| {
        packets.push(
            packet
                .parts()
                .iter()
                .flat_map(|part| part.iter().copied())
                .collect::<Vec<u8>>(),
        );
    };
    path.feed(&recorded.opening, &mut keep)
        .expect("合成的流合乎格式");
    for record in &recorded.records {
        path.feed(record, &mut keep).expect("合成的流合乎格式");
    }
    (path.stats(), packets)
}

#[test]
fn every_frame_reaches_the_car_byte_for_byte() {
    let recorded = recorded(75);

    let (stats, packets) = run(&recorded);

    // 各个包的载荷依次相接，即为画面连接上的字节流：逐帧排列，各以 4 字节小端长度开头。
    let mut stream = Vec::new();
    for packet in &packets {
        let (header, body) = Header::parse(packet, Version::Two).expect("包头合乎格式");
        assert_eq!(header.protocol, Protocol::Tcp);
        let (_, payload) = Tcp::parse(&packet[body.clone()]).expect("TCP 头合乎格式");
        stream.extend_from_slice(&packet[body][payload..]);
    }
    let mut rest = &stream[..];
    for (index, units) in recorded.expected.iter().enumerate() {
        let (length, after) = rest.split_first_chunk::<4>().expect("仍有一帧");
        let length = u32::from_le_bytes(*length) as usize;
        let mut wanted = Vec::new();
        for unit in units {
            wanted.extend_from_slice(&[0, 0, 0, 1]);
            wanted.extend_from_slice(unit);
        }
        assert_eq!(length, wanted.len(), "第 {index} 帧的长度");
        assert!(after[..length] == wanted[..], "第 {index} 帧的内容");
        rest = &after[length..];
    }
    assert!(rest.is_empty());
    assert_eq!(stats.frames, 75);
    assert_eq!(stats.parameter_sets, 1);
}

#[test]
fn packets_stay_within_the_payload_limit_and_their_numbers_run_on() {
    let recorded = recorded(45);

    let (stats, packets) = run(&recorded);

    let mut sequence = 0u32;
    for (index, packet) in packets.iter().enumerate() {
        let (header, body) = Header::parse(packet, Version::Two).expect("包头合乎格式");
        let (tcp, payload) = Tcp::parse(&packet[body.clone()]).expect("TCP 头合乎格式");
        let payload = body.len() - payload;

        assert!(packet.len() <= MAX_PACKET);
        assert!((1..=TUNING.payload).contains(&payload));
        assert_eq!(
            header.sequence.map(|numbers| numbers.sent),
            Some(index as u16)
        );
        assert_eq!((tcp.sequence, tcp.flags), (sequence, ACK));
        sequence += payload as u32;
    }
    assert_eq!(stats.packets, packets.len() as u64);
    assert_eq!(
        stats.bytes_out,
        packets
            .iter()
            .map(|packet| packet.len() as u64)
            .sum::<u64>()
    );
    // 一帧只有最后一个包可以不满。
    let short = packets
        .iter()
        .filter(|packet| packet.len() < 36 + TUNING.payload)
        .count();
    assert!(short <= 45);
}

#[test]
fn the_path_takes_no_allocations_once_under_way() {
    // 预热到读缓冲已更换过几轮块、跨块的记录已出现过几次为止：此后所用的内存均已分配完毕。
    let recorded = recorded(360);
    let mut path = Path::new(&key(), TUNING);
    path.feed(&recorded.opening, &mut discard)
        .expect("合乎格式");
    let (warm_up, measured) = recorded.records.split_at(180);
    for record in warm_up {
        path.feed(record, &mut discard).expect("合乎格式");
    }
    let before = path.stats();
    assert!(before.bytes_in > 4 * TUNING.block as u64);
    assert!(before.copied > 0);

    let (outcome, usage) = measure(|| {
        measured
            .iter()
            .try_for_each(|record| path.feed(record, &mut discard))
    });

    assert_eq!(outcome, Ok(()));
    assert_eq!(path.stats().frames, 360);
    assert!(path.stats().copied > before.copied);
    assert_eq!(usage.allocations, 0);
}

#[test]
fn only_a_record_cut_across_two_read_blocks_is_copied() {
    let recorded = recorded(150);
    let largest = recorded
        .records
        .iter()
        .map(BytesMut::len)
        .max()
        .unwrap_or(0) as u64;

    let (stats, _) = run(&recorded);

    let rotations = stats.bytes_in / TUNING.block as u64 + 1;
    assert!(stats.copied > 0);
    assert!(
        stats.copied <= rotations * largest,
        "{} 字节被复制，读缓冲更换了约 {rotations} 次块，最大的记录 {largest} 字节",
        stats.copied
    );
    assert!(stats.blocks <= 3, "读缓冲占用了 {} 块", stats.blocks);
}

#[test]
fn the_default_tuning_is_that_of_the_ports_on_the_device() {
    // 读入与读缓冲的块是字节流的端口一次读取的字节数；一个满的包恰为 USB 上的一次传输。
    assert_eq!(Tuning::DEFAULT.read, box_types::stream::MAX_READ);
    assert_eq!(Tuning::DEFAULT.block, box_types::stream::MAX_READ);
    assert_eq!(Tuning::DEFAULT.payload + 36, box_types::usb::MAX_TRANSFER);
    assert_eq!(box_types::stream::MAX_READ, 64 * 1024);
    assert_eq!(box_types::usb::MAX_TRANSFER, 16 * 1024);
}

#[test]
fn the_budgets_hold_under_the_default_tuning() {
    let recorded = recorded(360);
    let mut path = Path::new(&key(), Tuning::DEFAULT);
    path.feed(&recorded.opening, &mut discard)
        .expect("合乎格式");
    let (warm_up, measured) = recorded.records.split_at(180);
    for record in warm_up {
        path.feed(record, &mut discard).expect("合乎格式");
    }
    let before = path.stats();
    assert!(before.bytes_in > 4 * Tuning::DEFAULT.block as u64);

    let (outcome, usage) = measure(|| {
        measured
            .iter()
            .try_for_each(|record| path.feed(record, &mut discard))
    });

    let stats = path.stats();
    assert_eq!(outcome, Ok(()));
    assert_eq!(stats.frames, 360);
    assert_eq!(usage.allocations, 0);
    // 每条记录短于一次读取的字节数，读入时整条位于一个块之中：没有记录被复制。
    assert_eq!(stats.copied, 0);
    assert!(stats.blocks <= 3, "读缓冲占用了 {} 块", stats.blocks);
}
