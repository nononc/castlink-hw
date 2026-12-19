//! Opus 的编码与解码：以标准实现（libopus）编码的包及其解码结果为参照。

mod support;

use audio_coding::{
    frames_per_packet, supports, Decoder, Encoder, Undecodable, BITRATES, MOST_PACKET, RATES,
};
use box_conformance::tone::{channel, measured, tone, AMPLITUDE};
use box_sim::Rng;
use support::reference::{Set, EVERY, PAUSING, SETS, SKIPPED};

/// 参照中的正弦波的振幅：满幅的八分之一。
const QUIET: f64 = AMPLITUDE / 4.0;

/// 一包（20 毫秒）的采样帧数。
fn frames(sample_rate: u32) -> usize {
    frames_per_packet(sample_rate) as usize
}

/// 按给定的采样率与声道数解码各个包，给出解出的声音。每包须解出 20 毫秒。
fn decoded<P: AsRef<[u8]>>(packets: &[P], sample_rate: u32, channels: u8) -> Vec<u8> {
    let mut decoder = Decoder::new(sample_rate, channels).expect("有解码器");
    let mut out = Vec::new();
    for packet in packets {
        let before = out.len();
        let got = decoder.decode(packet.as_ref(), &mut out);
        assert_eq!(got, Ok(frames(sample_rate)));
        assert_eq!(
            out.len() - before,
            frames(sample_rate) * usize::from(channels) * 2
        );
    }
    out
}

/// 用例中编码器的码率，以比特每秒计。
const BITRATE: u32 = 32_000;

/// 把一段正弦波逐包编码，给出各个包。
fn encoded(sample_rate: u32, channels: u8, packets: usize) -> Vec<Vec<u8>> {
    encoded_at(sample_rate, channels, BITRATE, packets)
}

/// 把一段正弦波按给定的码率逐包编码，给出各个包。
fn encoded_at(sample_rate: u32, channels: u8, bitrate: u32, packets: usize) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::new(sample_rate, channels, bitrate).expect("有编码器");
    let each = frames(sample_rate);
    assert_eq!(encoder.frame_bytes(), each * usize::from(channels) * 2);
    let packet = |index: usize| {
        let pcm = tone(sample_rate, channels, index * each, each);
        let mut packet = Vec::new();
        let len = encoder.encode(&pcm, &mut packet).expect("可以编码");
        assert_eq!(len, packet.len());
        assert!((2..=MOST_PACKET).contains(&len));
        packet
    };
    (0..packets).map(packet).collect()
}

/// 一段声音的中间一段里给定频率的正弦分量，逐个声道给出：它在能量中所占的比例，以及它的振幅与 `amplitude` 之比。
///
/// 开头是编解码器尚未稳定的部分，参照的结尾是正弦波结束之后的静音：二者均不计入。
fn heard(sound: &[u8], sample_rate: u32, channels: u8, amplitude: f64) -> Vec<(f64, f64)> {
    let one = |which: u8| {
        let samples = channel(sound, channels, which);
        let settled = &samples[samples.len() * 2 / 5..samples.len() * 17 / 20];
        let (measured, share) = measured(settled, sample_rate);
        (share, measured / amplitude)
    };
    (0..channels).map(one).collect()
}

/// 一段声音的中间一段是给定振幅的正弦波，每个声道均如此。
fn assert_tone(sound: &[u8], sample_rate: u32, channels: u8, amplitude: f64, context: &str) {
    for (share, ratio) in heard(sound, sample_rate, channels, amplitude) {
        assert!(share > 0.98, "{context}：正弦波只占 {share}");
        assert!(
            (0.97..1.03).contains(&ratio),
            "{context}：振幅是应有的 {ratio}"
        );
    }
}

/// 解码器的状态与各个包编码时的状态不一致（此前解码过其他内容）时，解出的仍然是其中的正弦波，振幅有出入。
fn assert_recognisable(sound: &[u8], sample_rate: u32, channels: u8, context: &str) {
    for (share, ratio) in heard(sound, sample_rate, channels, QUIET) {
        assert!(share > 0.9, "{context}：正弦波只占 {share}");
        assert!(
            (0.6..1.2).contains(&ratio),
            "{context}：振幅是应有的 {ratio}"
        );
    }
}

/// 按 48 kHz 解码一组参照的各个包，与标准实现的解码结果相比：相差最多的一个采样相差多少。
fn apart_from_the_reference(set: &Set) -> i32 {
    let ours = decoded(set.packets, 48_000, 1);
    let ours = channel(&ours, 1, 0);
    let kept = ours[SKIPPED..].iter().step_by(EVERY);
    assert!(set.decoded.len() >= 200);
    let apart = |(ours, theirs): (&i16, &i16)| (i32::from(*ours) - i32::from(*theirs)).abs();
    kept.zip(set.decoded).map(apart).max().expect("有采样")
}

#[test]
fn packets_of_the_reference_encoder_are_decoded_as_the_reference_decoder_decodes_them() {
    for set in &SETS {
        let worst = apart_from_the_reference(set);

        assert!(worst <= 1, "{}：相差 {worst}", set.name);
    }
}

#[test]
fn pauses_between_packets_are_filled_as_the_reference_decoder_fills_them() {
    let worst = apart_from_the_reference(&PAUSING);

    // 停顿结束、声音恢复之处的衔接与标准实现略有出入，其余各处相同。
    assert!(worst <= 32, "相差 {worst}");
}

#[test]
fn a_packet_is_decoded_at_the_rate_and_in_the_channels_asked_for_whatever_it_was_coded_at() {
    for set in &SETS {
        for rate in RATES {
            for channels in [1, 2] {
                let sound = decoded(set.packets, rate, channels);

                let context = format!("{} 解为 {rate} Hz、{channels} 个声道", set.name);
                assert_tone(&sound, rate, channels, QUIET, &context);
                // 各个包是单声道的：解出的各声道相同。
                assert_eq!(
                    channel(&sound, channels, 0),
                    channel(&sound, channels, channels - 1)
                );
            }
        }
    }
}

#[test]
fn what_the_encoder_makes_is_decoded_as_the_tone_that_went_in() {
    for rate in RATES {
        for channels in [1, 2] {
            let packets = encoded(rate, channels, 25);

            for (listening, heard) in [(rate, channels), (48_000, 2), (16_000, 1)] {
                let sound = decoded(&packets, listening, heard);
                let context = format!(
                    "{rate} Hz、{channels} 个声道编码，解为 {listening} Hz、{heard} 个声道"
                );
                assert_tone(&sound, listening, heard, AMPLITUDE, &context);
            }
        }
    }
}

#[test]
fn speech_is_coded_at_about_the_rate_asked_for() {
    for (rate, asked) in [
        (16_000, 16_000),
        (16_000, 32_000),
        (24_000, 32_000),
        (48_000, 32_000),
        (48_000, 64_000),
    ] {
        let packets = encoded_at(rate, 1, asked, 50);

        let bits = 8 * packets.iter().map(Vec::len).sum::<usize>();
        let asked = usize::try_from(asked).expect("在范围之内");
        assert!(
            (asked * 3 / 4..asked * 5 / 4).contains(&bits),
            "{rate} {asked}：{bits}"
        );
    }
}

#[test]
fn the_encoder_codes_as_for_speech() {
    // 包的第一个字节的高五位指明编码的方式：不超过 11 的是面向语音的一种（SILK）。在这两种采样率与该码率之下，
    // 面向音乐的编码器采用的是另一种方式。
    for rate in [8_000, 12_000] {
        let packets = encoded_at(rate, 1, 32_000, 25);

        assert!(packets.iter().all(|packet| packet[0] >> 3 <= 11), "{rate}");
    }
}

#[test]
fn the_encoder_takes_exactly_one_packet_of_samples() {
    let mut encoder = Encoder::new(16_000, 1, BITRATE).expect("有编码器");
    assert_eq!(encoder.frame_bytes(), 640);
    let mut out = vec![7, 7];

    for len in [0, 1, 2, 638, 639, 641, 642, 1280] {
        assert_eq!(encoder.encode(&vec![0; len], &mut out), None, "{len}");
        assert_eq!(out, [7, 7]);
    }
    let len = encoder.encode(&tone(16_000, 1, 0, 320), &mut out);

    let len = len.expect("可以编码");
    assert_eq!(out.len(), 2 + len);
    assert_eq!(out[..2], [7, 7]);
    let stereo = Encoder::new(48_000, 2, BITRATE).expect("有编码器");
    assert_eq!(stereo.frame_bytes(), 3840);
}

#[test]
fn there_is_a_codec_for_the_listed_rates_in_one_or_two_channels_only() {
    for rate in RATES {
        for channels in [1, 2] {
            assert!(supports(rate, channels));
            assert!(Decoder::new(rate, channels).is_some());
            assert!(Encoder::new(rate, channels, BITRATE).is_some());
        }
    }
    let others = [
        (44_100, 2),
        (32_000, 1),
        (0, 1),
        (96_000, 1),
        (u32::MAX, 1),
        (16_000, 0),
        (16_000, 3),
    ];
    for (rate, channels) in others {
        assert!(!supports(rate, channels), "{rate} {channels}");
        assert!(Decoder::new(rate, channels).is_none(), "{rate} {channels}");
        assert!(
            Encoder::new(rate, channels, BITRATE).is_none(),
            "{rate} {channels}"
        );
    }
    // 码率须在编码器接受的范围之内。
    for bitrate in [0, 5_999, 510_001, u32::MAX] {
        assert!(Encoder::new(16_000, 1, bitrate).is_none(), "{bitrate}");
    }
    for bitrate in [6_000, 510_000] {
        assert!(Encoder::new(16_000, 1, bitrate).is_some(), "{bitrate}");
    }
    assert_eq!(BITRATES, 6_000..=510_000);
}

#[test]
fn a_packet_that_cannot_be_decoded_is_refused_and_what_follows_is_decoded() {
    let wideband = &SETS[1];
    let mut decoder = Decoder::new(16_000, 1).expect("有解码器");
    let mut out = vec![9];
    // 空的包；帧数须由第二个字节给出而没有第二个字节的；帧数为零的；共 140 毫秒、超出一包的上限的；
    // 两帧等长而余下的字节数为奇数的；第一帧的长度超出余下的字节数的。
    let refused: [&[u8]; 6] = [
        &[],
        &[0x4b],
        &[0x4b, 0x00],
        &[0x4b, 0x07, 1, 2, 3, 4, 5, 6, 7],
        &[0x49, 1, 2, 3],
        &[0x4a, 200, 1, 2],
    ];

    for packet in refused {
        assert_eq!(
            decoder.decode(packet, &mut out),
            Err(Undecodable),
            "{packet:?}"
        );
        assert_eq!(out, [9]);
    }
    out.clear();
    for packet in wideband.packets {
        assert_eq!(decoder.decode(packet, &mut out), Ok(320));
    }

    // 被拒绝的包不改变解码器的状态。
    assert_eq!(out, decoded(wideband.packets, 16_000, 1));
}

/// 小于 `limit` 的一个数。
fn below(random: &mut Rng, limit: usize) -> usize {
    random.below(limit as u64) as usize
}

/// 一至 `most` 个任意的字节。
fn some_bytes(random: &mut Rng, most: usize) -> Vec<u8> {
    let len = 1 + below(random, most);
    random.bytes(len)
}

#[test]
fn arbitrary_bytes_do_not_break_the_decoder() {
    let mut random = Rng::new(2026);
    let reference: Vec<&[u8]> = SETS.iter().flat_map(|set| set.packets).copied().collect();
    for (rate, channels) in [(16_000, 1), (24_000, 1), (48_000, 2), (8_000, 2)] {
        let mut decoder = Decoder::new(rate, channels).expect("有解码器");
        let most = frames(rate) * 6;
        let mut out = Vec::new();

        for round in 0..400 {
            let known = reference[below(&mut random, reference.len())];
            let packet = match round % 4 {
                // 任意的字节。
                0 => some_bytes(&mut random, 96),
                // 参照的包中改动若干位。
                1 => {
                    let mut packet = known.to_vec();
                    for _ in 0..1 + below(&mut random, 4) {
                        let at = below(&mut random, packet.len());
                        packet[at] ^= 1 << below(&mut random, 8);
                    }
                    packet
                }
                // 参照的包截短。
                2 => known[..1 + below(&mut random, known.len())].to_vec(),
                // 参照的包之后接任意的字节。
                _ => [known, &some_bytes(&mut random, 1500)].concat(),
            };
            out.clear();
            match decoder.decode(&packet, &mut out) {
                Ok(frames) => {
                    assert!((1..=most).contains(&frames), "{packet:?}");
                    assert_eq!(out.len(), frames * usize::from(channels) * 2);
                }
                Err(Undecodable) => assert!(out.is_empty(), "{packet:?}"),
            }
        }
        for _ in 0..2 {
            out.clear();
            for packet in SETS[1].packets {
                assert_eq!(decoder.decode(packet, &mut out), Ok(frames(rate)));
            }
        }

        assert_recognisable(&out, rate, channels, "任意的字节之后");
    }
}

#[test]
fn a_packet_of_one_byte_stands_for_a_stretch_without_sound_to_send() {
    let wideband = &SETS[1];
    let mut decoder = Decoder::new(16_000, 1).expect("有解码器");
    let mut out = Vec::new();

    // 尚未收到任何声音时：相应时长的静音。
    assert_eq!(decoder.decode(&[0x48], &mut out), Ok(320));
    assert_eq!(out, [0; 640]);
    for packet in &wideband.packets[..6] {
        assert_eq!(decoder.decode(packet, &mut out), Ok(320));
    }
    // 该字节指明每帧的时长与帧数：一帧 20 毫秒，两帧各 20 毫秒，一帧 10 毫秒，一帧 60 毫秒，
    // 两帧各 60 毫秒（一包至多的时长）。
    for (packet, lasting) in [
        (0x48, 320),
        (0x49, 640),
        (0x40, 160),
        (0x58, 960),
        (0x59, 1920),
    ] {
        out.clear();
        assert_eq!(
            decoder.decode(&[packet], &mut out),
            Ok(lasting),
            "{packet:#x}"
        );
        assert_eq!(out.len(), lasting * 2);
    }
    out.clear();
    for packet in wideband.packets {
        assert_eq!(decoder.decode(packet, &mut out), Ok(320));
    }

    assert_recognisable(&out, 16_000, 1, "只有一个字节的包之后");
    // 双声道的解码器同样为一包至多的时长备有空间。
    let mut stereo = Decoder::new(16_000, 2).expect("有解码器");
    out.clear();
    assert_eq!(stereo.decode(&[0x59], &mut out), Ok(1920));
    assert_eq!(out.len(), 1920 * 2 * 2);
}

/// 一包极端的声音（16 位、低字节在前、各声道交错）：`kind` 选取其中一种。
fn extreme(kind: usize, samples: usize, random: &mut Rng) -> Vec<u8> {
    let sample = |at: usize, random: &mut Rng| -> i16 {
        match kind {
            // 满幅的噪声。
            0 => {
                let [low, high, ..] = random.next_u64().to_le_bytes();
                i16::from_le_bytes([low, high])
            }
            // 满幅的方波，每个采样翻转一次。
            1 if at.is_multiple_of(2) => i16::MAX,
            1 => i16::MIN,
            // 满幅的方波，周期较长。
            2 if (at / 37).is_multiple_of(2) => i16::MAX,
            2 => i16::MIN,
            // 恒定的最大值与最小值。
            3 => i16::MAX,
            4 => i16::MIN,
            // 静音之中偶尔有一个满幅的采样。
            5 if at.is_multiple_of(97) => i16::MIN,
            5 => 0,
            // 静音。
            _ => 0,
        }
    };
    let samples = (0..samples).map(|at| sample(at, random));
    samples.flat_map(i16::to_le_bytes).collect()
}

#[test]
fn the_loudest_and_the_oddest_sounds_are_coded_and_decoded() {
    let mut random = Rng::new(7);
    for rate in RATES {
        for channels in [1, 2] {
            let mut encoder = Encoder::new(rate, channels, BITRATE).expect("有编码器");
            let mut decoder = Decoder::new(rate, channels).expect("有解码器");
            let samples = encoder.frame_bytes() / 2;
            let (mut packet, mut sound) = (Vec::new(), Vec::new());
            // 各种声音各持续若干包，相继出现：其间的切换同样在内。
            for round in 0..70 {
                let pcm = extreme(round / 5 % 7, samples, &mut random);
                packet.clear();
                sound.clear();

                let len = encoder.encode(&pcm, &mut packet);

                let context = format!("{rate} Hz、{channels} 个声道，第 {round} 包");
                assert_eq!(len, Some(packet.len()), "{context}");
                assert_eq!(
                    decoder.decode(&packet, &mut sound),
                    Ok(frames(rate)),
                    "{context}"
                );
                assert_eq!(sound.len(), pcm.len(), "{context}");
            }
        }
    }
}
