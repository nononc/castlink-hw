//! 编解码器的内存：稳定之后不再分配，构造时取得的空间有上限。

mod support;

use audio_coding::{frames_per_packet, Decoder, Encoder, MOST_PACKET};
use box_budget::{measure, MeteredAllocator};
use box_conformance::tone::tone;
use support::reference::SETS;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 一个编解码器构造时取得的空间的上限，以字节计。
const MOST_STATE: usize = 256 * 1024;

#[test]
fn once_settled_neither_coding_nor_decoding_allocates() {
    for (rate, channels) in [(16_000, 1), (24_000, 1), (48_000, 2)] {
        let mut encoder = Encoder::new(rate, channels, 32_000).expect("有编码器");
        let mut decoder = Decoder::new(rate, channels).expect("有解码器");
        let each = frames_per_packet(rate) as usize;
        let spoken: Vec<Vec<u8>> = (0..60)
            .map(|index| tone(rate, channels, index * each, each))
            .collect();
        let mut packet = Vec::with_capacity(MOST_PACKET);
        let mut sound = Vec::with_capacity(6 * encoder.frame_bytes());
        let mut round = |pcm: &[u8]| {
            packet.clear();
            sound.clear();
            let len = encoder.encode(pcm, &mut packet).expect("可以编码");
            assert_eq!(decoder.decode(&packet, &mut sound), Ok(each));
            len
        };
        spoken[..10].iter().for_each(|pcm| {
            round(pcm);
        });

        let (bytes, usage) = measure(|| spoken[10..].iter().map(|pcm| round(pcm)).sum::<usize>());

        assert!(bytes > 0);
        assert_eq!(usage.allocations, 0, "{rate} Hz、{channels} 个声道");
    }
}

#[test]
fn once_settled_decoding_what_the_reference_encoder_made_does_not_allocate() {
    for set in &SETS {
        let mut decoder = Decoder::new(24_000, 2).expect("有解码器");
        let mut sound = Vec::with_capacity(6 * 480 * 2 * 2);
        let mut pass = |decoder: &mut Decoder| {
            for packet in set.packets {
                sound.clear();
                assert_eq!(decoder.decode(packet, &mut sound), Ok(480));
            }
        };
        pass(&mut decoder);

        let ((), usage) = measure(|| pass(&mut decoder));

        assert_eq!(usage.allocations, 0, "{}", set.name);
    }
}

#[test]
fn the_space_a_codec_takes_when_made_is_bounded() {
    for (rate, channels) in [(8_000, 1), (16_000, 1), (48_000, 2)] {
        let (decoder, usage) = measure(|| Decoder::new(rate, channels));
        assert!(decoder.is_some());
        let taken = usize::try_from(usage.retained_bytes).expect("取得了空间");
        eprintln!(
            "解码器 {rate} Hz、{channels} 个声道：{taken} 字节，峰值 {}",
            usage.peak_bytes
        );
        assert!((1..=MOST_STATE).contains(&taken), "解码器：{taken}");
        assert!(
            usage.peak_bytes <= MOST_STATE,
            "解码器：{}",
            usage.peak_bytes
        );

        let (encoder, usage) = measure(|| Encoder::new(rate, channels, 32_000));
        assert!(encoder.is_some());
        let taken = usize::try_from(usage.retained_bytes).expect("取得了空间");
        eprintln!(
            "编码器 {rate} Hz、{channels} 个声道：{taken} 字节，峰值 {}",
            usage.peak_bytes
        );
        assert!((1..=2 * MOST_STATE).contains(&taken), "编码器：{taken}");
        assert!(
            usage.peak_bytes <= 2 * MOST_STATE,
            "编码器：{}",
            usage.peak_bytes
        );
    }
}
