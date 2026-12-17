//! 配对之后加密的通道：帧的字节与另一个实现逐字节对照，分段到达、改坏的帧、乱序的帧。
//!
//! 对照值不是由此处的实现生成的，与 CastLink 的用例出自同一批：按手机一侧的方式另行计算的帧，以及另行计算的密钥。

mod support;

use box_sim::Rng;
use bytes::BytesMut;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use proto_carplay::secure::{accessory, phone, Channel, Error, Opener, Sealer, CHUNK};
use support::hex;

const SHARED: &str = "f14f39609e38389ffdbbd30e7f789ef10ba2d111f891063485de45fcb2700f58";

fn sealed(sealer: &mut Sealer, plain: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::new();
    sealer.seal(plain, &mut out).expect("计数尚未耗尽");
    out.to_vec()
}

/// 送入一段字节，反复取出直到没有内容，各帧的字节依次相接。
fn opened(opener: &mut Opener, wire: &[u8]) -> Result<Vec<u8>, Error> {
    opener.push(BytesMut::from(wire));
    let mut plain = Vec::new();
    while let Some(frame) = opener.poll()? {
        plain.extend(frame);
    }
    Ok(plain)
}

#[test]
fn control_frames_match_another_implementation_byte_for_byte_in_both_directions() {
    let (mut sealer, mut opener) = accessory(&hex(SHARED), Channel::Control);
    let request = hex("4f5054494f4e53202a20525453502f312e300d0a435365713a20370d0a0d0a");
    let reply = hex("525453502f312e3020323030204f4b0d0a435365713a20370d0a0d0a");

    assert_eq!(
        sealed(&mut sealer, &reply),
        hex(
            "1c002b01e7c76f2e4b77068d7b13e8867458196b233a9dc432296413495a7112a216e0bcce949c3b147410b2\
             1111"
        )
    );
    assert_eq!(
        sealed(&mut sealer, &reply),
        hex(
            "1c00888a8556ea6867ac630b82d97f0793d761177404ce9a3ad56fe15d5c6be9c5834ecd7de9360c32c42649\
             30a2"
        )
    );

    let two_requests = hex(
        "1f003351f6959b8e2fee7f7ca3396e1d49d4f86ce48a55d1a2b07bbb9b20516296e5bb3bece181cb6dd4a16c\
         a996b55c15\
         1f0058576dccf3d24c9ead288aec7540e16b7615f4a3fef86630dc79c68927142c36cc16116ba91b0ef238ea\
         a6a7e4c962",
    );
    assert_eq!(
        opened(&mut opener, &two_requests),
        Ok([request.as_slice(), &request].concat())
    );
}

#[test]
fn a_full_frame_matches_another_implementation_in_both_directions() {
    let (mut accessory_sealer, mut accessory_opener) = accessory(&hex(SHARED), Channel::Control);
    let (mut phone_sealer, _) = phone(&hex(SHARED), Channel::Control);
    let full: Vec<u8> = (0..CHUNK).map(|at| at as u8).collect();
    // 对照值中的满帧是各方向的第三帧。
    for _ in 0..2 {
        sealed(&mut accessory_sealer, b"x");
        let frame = sealed(&mut phone_sealer, b"x");
        assert_eq!(opened(&mut accessory_opener, &frame), Ok(b"x".to_vec()));
    }

    let reply = sealed(&mut accessory_sealer, &full);
    assert_eq!(reply.len(), 2 + CHUNK + 16);
    assert_eq!(reply[..18], hex("0040bb28f277ca8c9009396686d1ae5ad412"));
    assert_eq!(
        reply[reply.len() - 32..],
        hex("a02f986f1f38167b2050e269be91018e49c4d1aadd90397c6b6509817823b290")
    );

    let request = sealed(&mut phone_sealer, &full);
    assert_eq!(request[..18], hex("0040fe29c2a33826aa22bd46adaa703e5d4c"));
    assert_eq!(
        request[request.len() - 32..],
        hex("4be93263a100f0c47806f6ffc397e1e65c30383b2553247505b8596c8a758d9b")
    );
    assert_eq!(opened(&mut accessory_opener, &request), Ok(full));
}

/// 第 `counter` 帧，用给定的密钥按格式另行加密。
fn frame_under(key: &[u8], counter: u64, plain: &[u8]) -> Vec<u8> {
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("32 字节的密钥");
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    let length = (plain.len() as u16).to_le_bytes();
    let mut body = plain.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&nonce.into(), &length, body.as_mut_slice().into())
        .expect("加密");
    [length.as_slice(), &body, &tag].concat()
}

#[test]
fn the_event_channel_uses_the_keys_computed_elsewhere() {
    let secret = hex("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20");
    let accessory_writes = hex("22ebc7f794a7fff086757835319106947fffa3cc743bf34c01cf1e680a5c4316");
    let accessory_reads = hex("1e8ec830f09fcbfc8823709d3878d34a22a743fdf459580f4ba2062e9cdb634b");
    let (mut sealer, mut opener) = accessory(&secret, Channel::Events);

    assert_eq!(
        sealed(&mut sealer, b"command"),
        frame_under(&accessory_writes, 0, b"command")
    );
    assert_eq!(
        sealed(&mut sealer, b"another"),
        frame_under(&accessory_writes, 1, b"another")
    );
    assert_eq!(
        opened(&mut opener, &frame_under(&accessory_reads, 0, b"reply")),
        Ok(b"reply".to_vec())
    );
}

#[test]
fn the_two_ends_of_a_channel_open_each_other_and_no_other_channel() {
    for channel in [Channel::Control, Channel::Events] {
        let (mut accessory_sealer, mut accessory_opener) = accessory(b"shared", channel);
        let (mut phone_sealer, mut phone_opener) = phone(b"shared", channel);

        let to_accessory = sealed(&mut phone_sealer, b"to the accessory");
        let to_phone = sealed(&mut accessory_sealer, b"to the phone");
        assert_eq!(
            opened(&mut accessory_opener, &to_accessory),
            Ok(b"to the accessory".to_vec())
        );
        assert_eq!(
            opened(&mut phone_opener, &to_phone),
            Ok(b"to the phone".to_vec())
        );
    }

    let (mut control, _) = phone(b"shared", Channel::Control);
    let (_, mut events) = accessory(b"shared", Channel::Events);
    assert_eq!(
        opened(&mut events, &sealed(&mut control, b"control")),
        Err(Error::Authentication)
    );

    let (mut one, _) = phone(b"shared", Channel::Control);
    let (_, mut other) = accessory(b"another", Channel::Control);
    assert_eq!(
        opened(&mut other, &sealed(&mut one, b"control")),
        Err(Error::Authentication)
    );

    let (mut own, mut echo) = accessory(b"shared", Channel::Control);
    assert_eq!(
        opened(&mut echo, &sealed(&mut own, b"its own frame")),
        Err(Error::Authentication)
    );
}

/// 一段密文中各帧的明文长度。
fn frame_lengths(mut wire: &[u8]) -> Vec<usize> {
    let mut lengths = Vec::new();
    while !wire.is_empty() {
        let length = usize::from(u16::from_le_bytes([wire[0], wire[1]]));
        lengths.push(length);
        wire = &wire[2 + length + 16..];
    }
    lengths
}

#[test]
fn a_long_message_is_cut_into_full_frames_and_comes_out_whole() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let (_, mut opener) = accessory(b"shared", Channel::Control);
    let message: Vec<u8> = (0..2 * CHUNK + 5).map(|at| (at % 251) as u8).collect();

    let wire = sealed(&mut sealer, &message);

    assert_eq!(frame_lengths(&wire), [CHUNK, CHUNK, 5]);
    assert_eq!(opened(&mut opener, &wire), Ok(message));

    let exact = sealed(&mut sealer, &vec![7; CHUNK]);
    assert_eq!(frame_lengths(&exact), [CHUNK]);
    assert_eq!(opened(&mut opener, &exact), Ok(vec![7; CHUNK]));
}

#[test]
fn sealing_nothing_writes_nothing_and_uses_no_count() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let (_, mut opener) = accessory(b"shared", Channel::Control);

    assert_eq!(sealed(&mut sealer, b""), []);
    assert_eq!(
        opened(&mut opener, &sealed(&mut sealer, b"first")),
        Ok(b"first".to_vec())
    );
}

#[test]
fn frames_are_appended_after_what_the_output_already_holds() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let (_, mut opener) = accessory(b"shared", Channel::Control);
    let mut out = BytesMut::from(&b"earlier"[..]);

    sealer.seal(b"one", &mut out).expect("计数尚未耗尽");
    sealer.seal(b"two", &mut out).expect("计数尚未耗尽");

    assert_eq!(&out[..7], b"earlier");
    assert_eq!(opened(&mut opener, &out[7..]), Ok(b"onetwo".to_vec()));
}

#[test]
fn an_empty_frame_from_the_peer_carries_nothing_and_still_counts() {
    let secret = hex("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20");
    let accessory_reads = hex("1e8ec830f09fcbfc8823709d3878d34a22a743fdf459580f4ba2062e9cdb634b");
    let (_, mut opener) = accessory(&secret, Channel::Events);
    let wire = [
        frame_under(&accessory_reads, 0, b""),
        frame_under(&accessory_reads, 1, b"after"),
    ]
    .concat();

    assert_eq!(opened(&mut opener, &wire), Ok(b"after".to_vec()));
}

#[test]
fn a_frame_larger_than_the_sender_s_chunk_is_still_opened() {
    let secret = hex("0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20");
    let accessory_reads = hex("1e8ec830f09fcbfc8823709d3878d34a22a743fdf459580f4ba2062e9cdb634b");
    let (_, mut opener) = accessory(&secret, Channel::Events);
    let largest = vec![0x5A; usize::from(u16::MAX)];

    assert_eq!(
        opened(&mut opener, &frame_under(&accessory_reads, 0, &largest)),
        Ok(largest)
    );
}

#[test]
fn frames_arriving_in_pieces_are_opened_once_they_are_whole() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let (_, mut opener) = accessory(b"shared", Channel::Control);
    let wire = [
        sealed(&mut sealer, b"first frame"),
        sealed(&mut sealer, b"second"),
    ]
    .concat();
    let first_ends = 2 + 11 + 16;

    let mut plain = Vec::new();
    for (at, byte) in wire.iter().enumerate() {
        let got = opened(&mut opener, &[*byte]).expect("未被改坏");
        let whole = at + 1 == first_ends || at + 1 == wire.len();
        assert_eq!(!got.is_empty(), whole, "第 {at} 个字节");
        plain.extend(got);
    }
    assert_eq!(plain, b"first framesecond");
}

#[test]
fn a_frame_altered_anywhere_fails_the_direction_for_good() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let good = sealed(&mut sealer, b"ten bytes!");
    let next = sealed(&mut sealer, b"next");

    // 改短的长度使校验值错位；正文与校验值各改动一位。
    let mut shorter = good.clone();
    shorter[0] -= 1;
    let mut altered = vec![shorter];
    for at in [2, 11, 12, good.len() - 1] {
        let mut other = good.clone();
        other[at] ^= 0x01;
        altered.push(other);
    }

    for bad in altered {
        let (_, mut opener) = accessory(b"shared", Channel::Control);
        assert_eq!(opened(&mut opener, &bad), Err(Error::Authentication));
        assert_eq!(opened(&mut opener, &good), Ok(vec![]));
        assert_eq!(opened(&mut opener, &next), Ok(vec![]));
    }
}

#[test]
fn what_arrived_before_a_bad_frame_is_opened_and_what_came_with_it_is_dropped() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let (_, mut opener) = accessory(b"shared", Channel::Control);
    let first = sealed(&mut sealer, b"first");
    let mut second = sealed(&mut sealer, b"second");
    second[5] ^= 0x10;
    let third = sealed(&mut sealer, b"third");

    opener.push(BytesMut::from([first, second, third].concat().as_slice()));

    assert_eq!(
        opener.poll().map(|frame| frame.map(|frame| frame.to_vec())),
        Ok(Some(b"first".to_vec()))
    );
    assert_eq!(opener.poll(), Err(Error::Authentication));
    assert_eq!(opener.poll(), Ok(None));
}

#[test]
fn a_frame_that_skips_ahead_or_comes_twice_is_refused() {
    let (mut sealer, _) = phone(b"shared", Channel::Control);
    let first = sealed(&mut sealer, b"first");
    let second = sealed(&mut sealer, b"second");

    let (_, mut skipped) = accessory(b"shared", Channel::Control);
    assert_eq!(opened(&mut skipped, &second), Err(Error::Authentication));

    let (_, mut repeated) = accessory(b"shared", Channel::Control);
    assert_eq!(opened(&mut repeated, &first), Ok(b"first".to_vec()));
    assert_eq!(opened(&mut repeated, &first), Err(Error::Authentication));
}

#[test]
fn whatever_is_sealed_comes_out_the_same_however_the_bytes_arrive() {
    let mut rng = Rng::new(0x5ec0);
    for _ in 0..200 {
        let (mut sealer, _) = phone(b"shared", Channel::Events);
        let (_, mut opener) = accessory(b"shared", Channel::Events);
        let mut message = Vec::new();
        let mut wire = Vec::new();
        for _ in 0..rng.below(6) {
            let length = [0, 1, 300, CHUNK - 1, CHUNK, CHUNK + 1][rng.below(6) as usize];
            let part = rng.bytes(length);
            wire.extend(sealed(&mut sealer, &part));
            message.extend(part);
        }

        let mut plain = Vec::new();
        let mut rest = wire.as_slice();
        while !rest.is_empty() {
            let take = (1 + rng.below(40_000) as usize).min(rest.len());
            let (piece, after) = rest.split_at(take);
            plain.extend(opened(&mut opener, piece).expect("未被改坏"));
            rest = after;
        }
        assert_eq!(plain, message);
    }
}
