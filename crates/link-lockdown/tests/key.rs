//! 设备的公钥：写成主机可以读出的 PEM 文本。

use box_sim::Rng;
use link_lockdown::key::{modulus, PublicKey, MODULUS};

/// 模数的第 i 个字节取 7i+3 时的 PEM 文本。文本由另一份程序按 PKCS#1 的 `RSAPublicKey` 生成，
/// OpenSSL 把它读作一把 2048 位的公钥。
const REFERENCE: &str = "-----BEGIN RSA PUBLIC KEY-----\n\
MIIBCgKCAQEAgwoRGB8mLTQ7QklQV15lbHN6gYiPlp2kq7K5wMfO1dzj6vH4/wYN\n\
FBsiKTA3PkVMU1phaG92fYSLkpmgp661vMPK0djf5u30+wIJEBceJSwzOkFIT1Zd\n\
ZGtyeYCHjpWco6qxuL/GzdTb4unw9/4FDBMaISgvNj1ES1JZYGdudXyDipGYn6at\n\
tLvCydDX3uXs8/oBCA8WHSQrMjlAR05VXGNqcXh/ho2Um6KpsLe+xczT2uHo7/b9\n\
BAsSGSAnLjU8Q0pRWF9mbXR7gomQl56lrLO6wcjP1t3k6/L5AAcOFRwjKjE4P0ZN\n\
VFtiaXB3foWMk5qhqK+2vcTL0tng5+71/QIDAQAB\n\
-----END RSA PUBLIC KEY-----\n";

fn material() -> [u8; MODULUS] {
    std::array::from_fn(|index| (index * 7 + 3) as u8)
}

#[test]
fn the_key_is_written_as_the_reference_text() {
    let key = PublicKey::from_bytes(material());

    assert_eq!(String::from_utf8_lossy(key.pem()), REFERENCE);
}

#[test]
fn the_modulus_is_the_given_bytes_with_the_top_and_the_bottom_bit_set() {
    let given = material();
    assert_eq!((given[0] & 0x80, given[MODULUS - 1] & 1), (0, 0));

    let read = modulus(PublicKey::from_bytes(given).pem()).expect("可以读出");

    let mut expected = given;
    expected[0] |= 0x80;
    expected[MODULUS - 1] |= 1;
    assert_eq!(read, expected);
    // 全零的字节同样得到一个 2048 位的奇数。
    let read = modulus(PublicKey::from_bytes([0; MODULUS]).pem()).expect("可以读出");
    assert_eq!(read.len(), MODULUS);
    assert_eq!((read[0], read[MODULUS - 1]), (0x80, 1));
}

#[test]
fn whatever_the_bytes_the_written_key_reads_back() {
    let mut rng = Rng::new(2_048);
    for _ in 0..200 {
        let mut given = [0; MODULUS];
        given.copy_from_slice(&rng.bytes(MODULUS));
        let key = PublicKey::from_bytes(given);

        let read = modulus(key.pem()).expect("可以读出");

        assert_eq!(read[1..MODULUS - 1], given[1..MODULUS - 1]);
        assert!(key
            .pem()
            .split(|&byte| byte == b'\n')
            .all(|line| line.len() <= 64));
    }
}

/// 以给定的 DER 为正文的 PEM 文本，采用公钥的标记。
fn armoured(der: &[u8]) -> Vec<u8> {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = b"-----BEGIN RSA PUBLIC KEY-----\n".to_vec();
    for chunk in der.chunks(3) {
        let group = chunk
            .iter()
            .fold(0_u32, |group, &byte| (group << 8) | u32::from(byte))
            << (8 * (3 - chunk.len()));
        for index in 0..4 {
            let letter = LETTERS[(group >> (18 - 6 * index)) as usize & 0x3F];
            text.push(if index <= chunk.len() { letter } else { b'=' });
        }
    }
    text.extend_from_slice(b"\n-----END RSA PUBLIC KEY-----\n");
    text
}

#[test]
fn a_key_with_small_numbers_in_short_lengths_is_read() {
    // 序列：模数 0x00C1（前导的零使它不被读作负数），指数 3。
    let der = [0x30, 0x07, 0x02, 0x02, 0x00, 0xC1, 0x02, 0x01, 0x03];
    assert_eq!(modulus(&armoured(&der)), Some(vec![0xC1]));
    // 长度以一个字节的长格式写出时同样可以读出。
    let der = [0x30, 0x81, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03];
    assert_eq!(modulus(&armoured(&der)), Some(vec![0x45]));
}

#[test]
fn text_that_is_not_a_public_key_is_refused() {
    let sound = [0x30, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03];
    assert_eq!(modulus(&armoured(&sound)), Some(vec![0x45]));
    let unusable: [&[u8]; 14] = [
        // 不是序列。
        &[0x31, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03],
        // 序列之后另有字节。
        &[0x30, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03, 0x00],
        // 序列声明的长度超出实有的字节。
        &[0x30, 0x07, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03],
        // 只有一个整数。
        &[0x30, 0x03, 0x02, 0x01, 0x45],
        // 有三个整数。
        &[
            0x30, 0x09, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03, 0x02, 0x01, 0x03,
        ],
        // 模数是负数。
        &[0x30, 0x06, 0x02, 0x01, 0xC1, 0x02, 0x01, 0x03],
        // 模数是偶数。
        &[0x30, 0x06, 0x02, 0x01, 0x44, 0x02, 0x01, 0x03],
        // 指数是偶数。
        &[0x30, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x02],
        // 模数为零。
        &[0x30, 0x06, 0x02, 0x01, 0x00, 0x02, 0x01, 0x03],
        // 整数没有内容。
        &[0x30, 0x05, 0x02, 0x00, 0x02, 0x01, 0x03],
        // 第二个元素不是整数。
        &[0x30, 0x06, 0x02, 0x01, 0x45, 0x04, 0x01, 0x03],
        // 长度的写法不受支持。
        &[
            0x30, 0x83, 0x00, 0x00, 0x06, 0x02, 0x01, 0x45, 0x02, 0x01, 0x03,
        ],
        // 长度没有写完。
        &[0x30, 0x82, 0x00],
        &[],
    ];
    for der in unusable {
        assert_eq!(modulus(&armoured(der)), None, "{der:02X?}");
    }
    let text = armoured(&sound);
    assert_eq!(modulus(&text[1..]), None);
    assert_eq!(modulus(&text[..text.len() - 1]), None);
    assert_eq!(
        modulus(b"-----BEGIN RSA PUBLIC KEY-----\n***\n-----END RSA PUBLIC KEY-----\n"),
        None
    );
    let renamed = String::from_utf8_lossy(&text).replace("RSA PUBLIC", "PUBLIC");
    assert_eq!(modulus(renamed.as_bytes()), None);
}

#[test]
fn arbitrary_bytes_in_the_armour_are_either_read_or_refused() {
    let mut rng = Rng::new(13);
    let whole = PublicKey::from_bytes(material());
    let der_len = 270;
    for _ in 0..5_000 {
        let der = if rng.below(2) == 0 {
            {
                let len = rng.below(40) as usize;
                rng.bytes(len)
            }
        } else {
            // 一把完好的公钥改动一个字节，或截去末尾。
            let mut der = vec![0x30, 0x82, 0x01, 0x0A, 0x02, 0x82, 0x01, 0x01, 0x00];
            der.extend_from_slice(&material());
            der.extend_from_slice(&[0x02, 0x03, 0x01, 0x00, 0x01]);
            assert_eq!(der.len(), der_len);
            let at = rng.below(der_len as u64) as usize;
            der[at] = rng.below(256) as u8;
            der.truncate(der_len - rng.below(3) as usize);
            der
        };
        let _ = modulus(&armoured(&der));
    }
    assert!(modulus(whole.pem()).is_some());
}
