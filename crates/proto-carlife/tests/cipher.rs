//! 内容加密：对照 AES 标准中的例子与另一份实现算出的密文。

use box_sim::Rng;
use bytes::BytesMut;
use proto_carlife::cipher::{Cipher, Corrupt, BLOCK, KEY};

/// AES 标准的例子所用的密钥。
const STANDARD: [u8; KEY] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
];

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|index| u8::from_str_radix(&hex[2 * index..2 * index + 2], 16).expect("十六进制"))
        .collect()
}

fn sealed(cipher: &Cipher, plain: &[u8]) -> Vec<u8> {
    let mut out = BytesMut::new();
    cipher.seal(plain, &mut out);
    out.to_vec()
}

fn opened(cipher: &Cipher, sealed: &[u8]) -> Result<Vec<u8>, Corrupt> {
    let mut body = BytesMut::from(sealed);
    cipher.open(&mut body)?;
    Ok(body.to_vec())
}

#[test]
fn the_example_of_the_standard_is_the_first_block_of_the_sealed_body() {
    let cipher = Cipher::new(&STANDARD);
    let plain = bytes("00112233445566778899aabbccddeeff");
    let whole = sealed(&cipher, &plain);

    assert_eq!(&whole[..BLOCK], bytes("69c4e0d86a7b0430d8cdb78070b4c55a"));
    // 明文恰为整块时，其后另有一块填充。
    assert_eq!(&whole[BLOCK..], bytes("954f64f2e4e86e9eee82d20216684899"));
    assert_eq!(opened(&cipher, &whole), Ok(plain));
}

#[test]
fn bodies_of_every_length_seal_to_what_another_implementation_gives() {
    let cipher = Cipher::new(&STANDARD);
    let cases = [
        ("", "954f64f2e4e86e9eee82d20216684899"),
        ("61", "fe123486508b0eb503a8468388ef5812"),
        (
            "000102030405060708090a0b0c0d0e",
            "b61e6af8da7260d2214369b951bf8963",
        ),
        (
            "00112233445566778899aabbccddeeff00",
            "69c4e0d86a7b0430d8cdb78070b4c55a4c4d10e1f5542fef3e2da31ff4b4471a",
        ),
    ];
    for (plain, expected) in cases {
        let (plain, expected) = (bytes(plain), bytes(expected));
        assert_eq!(sealed(&cipher, &plain), expected);
        assert_eq!(opened(&cipher, &expected), Ok(plain));
    }

    // 由字符组成的密钥，即车机一侧保存密钥的方式。
    let cipher = Cipher::new(b"1234567890123456");
    let expected = bytes("1ef14313aadbad73987de214b5ab98ab050187a0cde5a9872cbab091ab73e553");
    assert_eq!(sealed(&cipher, b"CarLife protocol"), expected);
}

#[test]
fn the_sealed_length_is_the_next_whole_block_and_one_more_when_already_whole() {
    let cipher = Cipher::new(&STANDARD);
    for length in 0..=3 * BLOCK {
        let expected = (length / BLOCK + 1) * BLOCK;
        assert_eq!(Cipher::sealed_len(length), expected, "{length}");
        assert_eq!(
            sealed(&cipher, &vec![7; length]).len(),
            expected,
            "{length}"
        );
    }
}

#[test]
fn sealing_appends_and_leaves_what_was_there() {
    let cipher = Cipher::new(&STANDARD);
    let mut out = BytesMut::from(&b"head"[..]);
    cipher.seal(b"a", &mut out);
    assert_eq!(&out[..4], b"head");
    assert_eq!(&out[4..], bytes("fe123486508b0eb503a8468388ef5812"));
}

#[test]
fn whatever_is_sealed_opens_to_itself_and_not_under_another_key() {
    let mut rng = Rng::new(41);
    for _ in 0..200 {
        let key: [u8; KEY] = rng.bytes(KEY).try_into().expect("16 字节");
        let other: [u8; KEY] = rng.bytes(KEY).try_into().expect("16 字节");
        let length = rng.below(100) as usize;
        let plain = rng.bytes(length);

        let whole = sealed(&Cipher::new(&key), &plain);
        assert_eq!(opened(&Cipher::new(&key), &whole), Ok(plain.clone()));
        assert_ne!(opened(&Cipher::new(&other), &whole), Ok(plain));
    }
}

#[test]
fn a_body_that_is_not_whole_blocks_is_refused() {
    let cipher = Cipher::new(&STANDARD);
    for length in [0, 1, 15, 17, 31] {
        assert_eq!(opened(&cipher, &vec![0; length]), Err(Corrupt), "{length}");
    }

    // 整块之后多出的字节即使形同填充，也不被当作填充。
    let mut ragged = sealed(&cipher, b"a");
    ragged.push(1);
    assert_eq!(opened(&cipher, &ragged), Err(Corrupt));
}

#[test]
fn padding_that_breaks_the_rule_is_refused() {
    let cipher = Cipher::new(&STANDARD);
    // 直接加密给定的整块，不另加填充：取加密结果中最前面的各块。
    let raw = |blocks: &[u8]| sealed(&cipher, blocks)[..blocks.len()].to_vec();

    let mut zero = [5; BLOCK];
    zero[BLOCK - 1] = 0;
    assert_eq!(
        opened(&cipher, &raw(&zero)),
        Err(Corrupt),
        "填充的字节数为零"
    );

    let mut long = [5; BLOCK];
    long[BLOCK - 1] = 17;
    assert_eq!(opened(&cipher, &raw(&long)), Err(Corrupt), "填充长于一块");

    let mut uneven = [3; BLOCK];
    uneven[BLOCK - 2] = 2;
    assert_eq!(
        opened(&cipher, &raw(&uneven)),
        Err(Corrupt),
        "填充的各字节不一致"
    );

    let mut least = [9; BLOCK];
    least[BLOCK - 1] = 1;
    assert_eq!(opened(&cipher, &raw(&least)), Ok(vec![9; BLOCK - 1]));

    assert_eq!(opened(&cipher, &raw(&[16; BLOCK])), Ok(vec![]));
}

#[test]
fn sealing_in_place_leaves_what_precedes_and_gives_what_sealing_a_copy_gives() {
    let cipher = Cipher::new(&STANDARD);
    let mut rng = Rng::new(43);
    for length in 0..=20 * BLOCK {
        let plain = rng.bytes(length);
        let mut data = BytesMut::from(&b"head"[..]);
        data.extend_from_slice(&plain);
        cipher.seal_tail(&mut data, 4);
        assert_eq!(&data[..4], b"head", "{length}");
        assert_eq!(&data[4..], sealed(&cipher, &plain), "{length}");
    }
}

#[test]
fn each_block_of_a_long_body_is_sealed_on_its_own() {
    let cipher = Cipher::new(&STANDARD);
    let plain = Rng::new(47).bytes(40 * BLOCK + 5);
    let whole = sealed(&cipher, &plain);
    assert_eq!(whole.len(), 41 * BLOCK);
    for (index, block) in plain.as_chunks::<BLOCK>().0.iter().enumerate() {
        let alone = sealed(&cipher, block);
        assert_eq!(&whole[index * BLOCK..][..BLOCK], &alone[..BLOCK], "{index}");
    }
    assert_eq!(opened(&cipher, &whole), Ok(plain));
}

#[test]
fn a_start_beyond_the_end_seals_an_empty_body_after_what_is_there() {
    let cipher = Cipher::new(&STANDARD);
    let mut data = BytesMut::from(&b"head"[..]);
    cipher.seal_tail(&mut data, 9);
    assert_eq!(&data[..4], b"head");
    assert_eq!(&data[4..], bytes("954f64f2e4e86e9eee82d20216684899"));
}
