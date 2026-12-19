//! 声音流：手机发来的包与发送给手机的包，线上的字节与另一个实现的计算结果逐字节对照；以及乱序、重复、被改坏的包。
//!
//! 对照值不是由此处的实现生成的，与 CastLink 的用例出自同一批：按公开的算法另行计算的整包字节。

mod support;

use proto_carplay::audio::{
    opus_bitrate, swap_byte_order, Codec, Error, Format, Packet, Receiver, Sender, LARGEST,
    MOST_PAYLOAD, SMALLEST,
};
use support::hex;

fn secret() -> Vec<u8> {
    hex("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20")
}

fn packet(timestamp: u32, payload: &str) -> Result<Packet, Error> {
    Ok(Packet {
        timestamp,
        payload: hex(payload),
    })
}

#[test]
fn the_limits_are_fixed() {
    assert_eq!(SMALLEST, 36);
    assert_eq!(LARGEST, 65507);
    assert_eq!(MOST_PAYLOAD, 64000);
}

#[test]
fn opus_is_coded_at_a_higher_rate_only_from_forty_eight_kilohertz_up() {
    let rates = [8_000, 16_000, 24_000, 47_999, 48_000, 96_000];

    assert_eq!(
        rates.map(opus_bitrate),
        [32_000, 32_000, 32_000, 32_000, 64_000, 64_000]
    );
}

#[test]
fn packets_computed_elsewhere_are_opened() {
    // 立体声的采样，连接编号 1234，计数 2。
    let mut stereo = Receiver::new(&secret(), 1234);
    let wire = hex(
        "806000010000040011223344374b146082b98f2a2e80f6affd8dfb0c496dbe01b52c2edb0200000000000000",
    );
    assert_eq!(stereo.open(&wire), packet(1024, "1234ffff80007fff"));
    assert_eq!(stereo.open(&wire), Err(Error::Stale));

    // 连接编号与计数的最高位均为一，载荷的长度是奇数。
    let mut high = Receiver::new(&secret(), 0x8000_0000_0000_0001);
    let wire = hex(
        "8060abcddeadbeefcafebabef65896f26988acbb021ed62be57a119976d68680d637c1f6e40807060504030201",
    );
    assert_eq!(high.open(&wire), packet(0xDEAD_BEEF, "210a00112233445566"));

    // 最短的一包：没有载荷。
    let mut empty = Receiver::new(&secret(), 42);
    let wire = hex("8060000000000000000000006e9faa3ba7b60c667983a406d91da7850000000000000000");
    assert_eq!(wire.len(), SMALLEST);
    assert_eq!(empty.open(&wire), packet(0, ""));
}

#[test]
fn a_packet_for_another_stream_or_another_secret_is_not_opened() {
    let wire = hex(
        "806000010000040011223344374b146082b98f2a2e80f6affd8dfb0c496dbe01b52c2edb0200000000000000",
    );

    assert_eq!(
        Receiver::new(&secret(), 1235).open(&wire),
        Err(Error::Authentication)
    );
    assert_eq!(
        Receiver::new(b"another secret", 1234).open(&wire),
        Err(Error::Authentication)
    );
}

#[test]
fn a_packet_altered_anywhere_but_its_first_four_bytes_is_refused_and_does_not_count_as_seen() {
    let wire = hex(
        "8060abcddeadbeefcafebabef65896f26988acbb021ed62be57a119976d68680d637c1f6e40807060504030201",
    );
    let mut receiver = Receiver::new(&secret(), 0x8000_0000_0000_0001);

    // 时间戳、流标识、密文、校验值、计数。
    for at in [4, 7, 8, 11, 12, 20, 21, 36, wire.len() - 8, wire.len() - 1] {
        let mut altered = wire.clone();
        altered[at] ^= 0x01;
        assert_eq!(
            receiver.open(&altered),
            Err(Error::Authentication),
            "第 {at} 个字节"
        );
    }
    // 载荷类型与序号不在校验的范围之内。
    for at in [1, 2, 3] {
        let mut altered = wire.clone();
        altered[at] ^= 0x01;
        let mut fresh = Receiver::new(&secret(), 0x8000_0000_0000_0001);
        assert!(fresh.open(&altered).is_ok(), "第 {at} 个字节");
    }

    assert_eq!(
        receiver.open(&wire),
        packet(0xDEAD_BEEF, "210a00112233445566")
    );
}

#[test]
fn what_is_not_a_sound_packet_is_refused() {
    let wire = hex(
        "806000010000040011223344374b146082b98f2a2e80f6affd8dfb0c496dbe01b52c2edb0200000000000000",
    );
    let mut receiver = Receiver::new(&secret(), 1234);
    let mut other_first_byte = wire.clone();
    other_first_byte[0] = 0x81;

    assert_eq!(receiver.open(&other_first_byte), Err(Error::Malformed));
    assert_eq!(receiver.open(&wire[..SMALLEST - 1]), Err(Error::Malformed));
    assert_eq!(receiver.open(&[]), Err(Error::Malformed));
    assert_eq!(receiver.open(&[0x80; LARGEST + 1]), Err(Error::Malformed));
    assert_eq!(receiver.open(&[0x80; LARGEST]), Err(Error::Authentication));
    assert_eq!(receiver.open(&[0x80; SMALLEST]), Err(Error::Authentication));

    assert_eq!(receiver.open(&wire), packet(1024, "1234ffff80007fff"));
}

/// 手机一侧按格式封装的一包：此处用麦克风一侧的方式封装，并换用手机发来方向的密钥。
fn sent(counter: u64, payload: &[u8]) -> Vec<u8> {
    use chacha20poly1305::aead::{AeadInOut, KeyInit};
    use chacha20poly1305::ChaCha20Poly1305;
    // 连接编号 1234、手机发来的方向，另行计算的密钥。
    let key = hex("8ebf73abc7255b4a47cf8d6332c5ae9ff872b076d8067f43a366ca39c2e79899");
    let cipher = ChaCha20Poly1305::new_from_slice(&key).expect("32 字节的密钥");
    let header = [0x80, 0x60, 0, 0, 0, 0, 0, counter as u8, 1, 2, 3, 4];
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    let mut body = payload.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&nonce.into(), &header[4..], body.as_mut_slice().into())
        .expect("加密");
    [&header[..], &body, &tag, &counter.to_le_bytes()].concat()
}

#[test]
fn the_key_for_packets_from_the_phone_is_the_one_computed_elsewhere() {
    let mut receiver = Receiver::new(&secret(), 1234);

    assert_eq!(
        receiver.open(&sent(7, b"sound")),
        Ok(Packet {
            timestamp: 7,
            payload: b"sound".to_vec()
        })
    );
}

#[test]
fn packets_out_of_order_are_taken_once_each_within_the_last_sixty_four() {
    let mut receiver = Receiver::new(&secret(), 1234);
    let taken =
        |receiver: &mut Receiver, counter: u64| receiver.open(&sent(counter, b"x")).map(drop);

    for counter in [10, 12, 11, 9] {
        assert_eq!(taken(&mut receiver, counter), Ok(()), "计数 {counter}");
    }
    for counter in [10, 12, 11, 9] {
        assert_eq!(
            taken(&mut receiver, counter),
            Err(Error::Stale),
            "计数 {counter}"
        );
    }

    // 向前跳过了 63：仍可接收的最早一包的计数比它小 63。
    assert_eq!(taken(&mut receiver, 75), Ok(()));
    assert_eq!(taken(&mut receiver, 13), Ok(()));
    assert_eq!(taken(&mut receiver, 12), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 11), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 8), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 13), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 14), Ok(()));
    assert_eq!(taken(&mut receiver, 74), Ok(()));
    assert_eq!(taken(&mut receiver, 75), Err(Error::Stale));
}

#[test]
fn after_a_jump_of_sixty_four_or_more_nothing_earlier_is_remembered_as_seen() {
    let mut receiver = Receiver::new(&secret(), 1234);
    let taken =
        |receiver: &mut Receiver, counter: u64| receiver.open(&sent(counter, b"x")).map(drop);

    assert_eq!(taken(&mut receiver, 5), Ok(()));
    assert_eq!(taken(&mut receiver, 69), Ok(()));
    assert_eq!(taken(&mut receiver, 5), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 6), Ok(()));
    assert_eq!(taken(&mut receiver, 68), Ok(()));

    assert_eq!(taken(&mut receiver, 1069), Ok(()));
    for counter in [1006, 1007, 1068] {
        assert_eq!(taken(&mut receiver, counter), Ok(()), "计数 {counter}");
    }
    assert_eq!(taken(&mut receiver, 1005), Err(Error::Stale));
    assert_eq!(taken(&mut receiver, 69), Err(Error::Stale));
}

#[test]
fn the_first_packet_may_carry_any_count() {
    for counter in [0, 1, u64::MAX] {
        let mut receiver = Receiver::new(&secret(), 1234);
        assert!(
            receiver.open(&sent(counter, b"x")).is_ok(),
            "计数 {counter}"
        );
        assert_eq!(receiver.open(&sent(counter, b"x")), Err(Error::Stale));
    }
}

#[test]
fn microphone_packets_are_the_bytes_computed_elsewhere() {
    let mut microphone = Sender::microphone(&secret(), 42);
    let sound = hex("7fff80000001fffe");

    assert_eq!(
        microphone.seal(&sound, 960),
        Some(hex(
            "806400000000000000000000eb74b6e3a198c842f197b393768844eebde6d80054b4d2ad0000000000000000"
        ))
    );
    assert_eq!(
        microphone.seal(&sound, 960),
        Some(hex(
            "80640001000003c0000000004a8493db15af3eac5baf194e6c121a7b6d830e01a625ec1e0100000000000000"
        ))
    );
}

#[test]
fn a_microphone_packet_that_is_empty_too_long_or_takes_no_time_is_not_sealed_and_uses_no_count() {
    let mut microphone = Sender::microphone(&secret(), 42);
    let sound = hex("7fff80000001fffe");

    assert_eq!(microphone.seal(&[], 960), None);
    assert_eq!(microphone.seal(&sound, 0), None);
    assert_eq!(microphone.seal(&vec![0; MOST_PAYLOAD + 1], 960), None);
    assert!(microphone.seal(&vec![0; MOST_PAYLOAD], 960).is_some());

    // 第二包的序号是 1，时间戳递增 960，计数是 1。
    let second = microphone.seal(&sound, 960).expect("可以封装");
    assert_eq!(second[..12], hex("80640001000003c000000000"));
    assert_eq!(second[second.len() - 8..], hex("0100000000000000"));
}

#[test]
fn what_the_phone_s_side_seals_the_accessory_opens_and_the_other_way_round() {
    let mut phone = Sender::phone(&secret(), 42);
    let mut accessory = Receiver::new(&secret(), 42);
    let first = phone.seal(b"sound", 480).expect("可以封装");
    let second = phone.seal(b"more", 480).expect("可以封装");

    assert_eq!(first[..2], [0x80, 96], "手机发来的声音的载荷类型");
    assert_eq!(accessory.open(&first), packet(0, "736f756e64"));
    assert_eq!(accessory.open(&second), packet(480, "6d6f7265"));

    let mut microphone = Sender::microphone(&secret(), 42);
    let mut listening = Receiver::phone(&secret(), 42);
    let spoken = microphone.seal(b"voice", 320).expect("可以封装");
    assert_eq!(listening.open(&spoken), packet(0, "766f696365"));

    // 两个方向的密钥不同：各自的包无法由另一方向的一对解密。
    let again = Sender::phone(&secret(), 42)
        .seal(b"sound", 480)
        .expect("可以封装");
    assert_eq!(
        Receiver::phone(&secret(), 42).open(&again),
        Err(Error::Authentication)
    );
    assert_eq!(
        Receiver::new(&secret(), 42).open(&spoken),
        Err(Error::Authentication)
    );
}

#[test]
fn a_packet_may_be_sealed_at_a_time_stamp_of_the_caller_s_choosing() {
    let mut phone = Sender::phone(&secret(), 42);
    let mut accessory = Receiver::new(&secret(), 42);
    phone.seal(b"first", 480).expect("可以封装");

    let chosen = phone.seal_at(7, b"again").expect("可以封装");
    let empty = phone.seal_at(7, b"").expect("空包同样可以封装");
    let next = phone.seal(b"next", 480).expect("可以封装");

    assert_eq!(chosen[2..8], [0, 1, 0, 0, 0, 7], "序号仍然递增");
    assert_eq!(empty[2..8], [0, 2, 0, 0, 0, 7]);
    assert_eq!(accessory.open(&chosen), packet(7, "616761696e"));
    assert_eq!(accessory.open(&empty), packet(7, ""));
    assert_eq!(
        accessory.open(&next),
        packet(480, "6e657874"),
        "所维护的时间戳未被改动"
    );
    assert_eq!(phone.seal_at(0, &vec![0; MOST_PAYLOAD + 1]), None);
    assert!(phone.seal_at(0, &vec![0; MOST_PAYLOAD]).is_some());
}

#[test]
fn every_format_has_its_own_bit() {
    let table = [
        (0x4, Codec::Pcm, 8000, 1),
        (0x8, Codec::Pcm, 8000, 2),
        (0x10, Codec::Pcm, 16000, 1),
        (0x20, Codec::Pcm, 16000, 2),
        (0x40, Codec::Pcm, 24000, 1),
        (0x80, Codec::Pcm, 24000, 2),
        (0x100, Codec::Pcm, 32000, 1),
        (0x200, Codec::Pcm, 32000, 2),
        (0x400, Codec::Pcm, 44100, 1),
        (0x800, Codec::Pcm, 44100, 2),
        (0x4000, Codec::Pcm, 48000, 1),
        (0x8000, Codec::Pcm, 48000, 2),
        (0x40_0000, Codec::AacLc, 44100, 2),
        (0x80_0000, Codec::AacLc, 48000, 2),
        (0x1000_0000, Codec::Opus, 16000, 1),
        (0x2000_0000, Codec::Opus, 24000, 1),
        (0x4000_0000, Codec::Opus, 48000, 1),
    ];
    for (bit, codec, sample_rate, channels) in table {
        let format = Format {
            codec,
            sample_rate,
            channels,
        };
        assert_eq!(Format::of_bit(bit), Some(format), "{bit:#x}");
        assert_eq!(format.bit(), Some(bit), "{bit:#x}");
    }
}

#[test]
fn several_bits_at_once_no_bit_and_unknown_bits_are_no_format() {
    for mask in [
        0x8854,
        0x54,
        0x8800,
        0x3000_0050,
        0x4000_8800,
        0x7000_0150,
        0x2000_0040,
        0xC0_0000,
        0,
        0x1,
        0x2,
        0x1000,
        0x2000,
        0x1_0000,
        0x8000_0000,
        u64::MAX,
    ] {
        assert_eq!(Format::of_bit(mask), None, "{mask:#x}");
    }

    for (codec, sample_rate, channels) in [
        (Codec::Pcm, 96000, 2),
        (Codec::Pcm, 48000, 6),
        (Codec::AacLc, 44100, 1),
        (Codec::Opus, 48000, 2),
    ] {
        let format = Format {
            codec,
            sample_rate,
            channels,
        };
        assert_eq!(format.bit(), None, "{format:?}");
    }
}

#[test]
fn the_byte_order_of_whole_sample_frames_is_swapped_in_place() {
    let mut stereo = hex("1234ffff80007fff");
    assert!(swap_byte_order(&mut stereo, 2));
    assert_eq!(stereo, hex("3412ffff0080ff7f"));
    assert!(swap_byte_order(&mut stereo, 2));
    assert_eq!(stereo, hex("1234ffff80007fff"));

    let mut mono = hex("0102");
    assert!(swap_byte_order(&mut mono, 1));
    assert_eq!(mono, hex("0201"));

    let mut nothing = [];
    assert!(swap_byte_order(&mut nothing, 2));
}

#[test]
fn sound_that_is_not_whole_sample_frames_is_left_alone() {
    for (bytes, channels) in [("010203", 1), ("0102", 2), ("010203040506", 2), ("0102", 0)] {
        let mut sound = hex(bytes);
        assert!(
            !swap_byte_order(&mut sound, channels),
            "{bytes}，{channels} 声道"
        );
        assert_eq!(sound, hex(bytes));
    }
}
