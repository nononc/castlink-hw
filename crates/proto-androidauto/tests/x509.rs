//! 证书中的公钥：第 1 版与第 3 版的证书均找得到，不合层次的证书、任意的字节不越界。

mod support;

use box_sim::Rng;
use proto_androidauto::secure::x509::subject_public_key;
use support::car_forged;

/// DER 的一个元素。
fn element(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        len @ 0..=0x7F => out.push(len as u8),
        len @ 0x80..=0xFF => out.extend([0x81, len as u8]),
        len => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    out.extend(content);
    out
}

/// 一张只有骨架的证书：各项内容任意，公钥的内容是 `key`。`version` 为真时以版本开头。
fn certificate(version: bool, key: &[u8]) -> Vec<u8> {
    element(0x30, &contents(version, key))
}

/// 一张只有骨架的证书中外层序列的内容。
fn contents(version: bool, key: &[u8]) -> Vec<u8> {
    let bits = [&[0][..], key].concat();
    let public = element(
        0x30,
        &[element(0x30, b"algorithm"), element(0x03, &bits)].concat(),
    );
    let mut fields = Vec::new();
    if version {
        fields.extend(element(0xA0, &element(0x02, &[2])));
    }
    fields.extend(element(0x02, &[27]));
    fields.extend(element(0x30, b"signature algorithm"));
    fields.extend(element(0x30, b"issuer"));
    fields.extend(element(0x30, b"validity"));
    fields.extend(element(0x30, b"subject"));
    fields.extend(public);
    fields.extend(element(0xA3, b"extensions"));
    let body = element(0x30, &fields);
    [
        body,
        element(0x30, b"algorithm"),
        element(0x03, b"\0signature"),
    ]
    .concat()
}

/// 外层的序列：长度以 `digits` 个字节写出，不论是否是最短的写法。
fn outer(digits: usize, contents: &[u8]) -> Vec<u8> {
    let length = (contents.len() as u64).to_be_bytes();
    let mut out = vec![0x30, 0x80 | digits as u8];
    out.extend(&length[8 - digits..]);
    out.extend(contents);
    out
}

/// 读出 DER 的一个元素：标签、内容与其后的字节。用例自行读取，不借用被核对的一方。
fn read(input: &[u8]) -> (u8, &[u8], &[u8]) {
    let (tag, first) = (input[0], input[1]);
    let (length, rest) = match first {
        0..=0x7F => (usize::from(first), &input[2..]),
        _ => {
            let count = usize::from(first - 0x80);
            let digits = &input[2..2 + count];
            let length = digits
                .iter()
                .fold(0, |length, digit| length << 8 | usize::from(*digit));
            (length, &input[2 + count..])
        }
    };
    (tag, &rest[..length], &rest[length..])
}

#[test]
fn the_key_is_found_in_certificates_of_either_version() {
    for version in [false, true] {
        // 其中 126 与 127 使比特串的长度恰在一个字节所能写出的上限两侧。
        for len in [0, 1, 100, 126, 127, 128, 255, 256, 300] {
            let key: Vec<u8> = (0..len).map(|index| index as u8).collect();
            assert_eq!(
                subject_public_key(&certificate(version, &key)),
                Some(&key[..]),
                "{version} {len}"
            );
        }
    }
    // 现生成的证书是第 1 版的：其中的公钥是一段 DER，开头是序列的标签。
    let forged = &car_forged().certificate;
    let key = subject_public_key(forged).expect("找得到公钥");
    assert_eq!(key[0], 0x30);
    assert!(key.len() > 256, "2048 位的模数与指数：{}", key.len());
    assert_ne!(forged[4..6], [0xA0, 0x03], "第 1 版的证书不以版本开头");
}

#[test]
fn a_certificate_cut_short_or_out_of_shape_has_no_key() {
    let whole = certificate(true, b"public key");
    for len in 0..whole.len() {
        assert_eq!(subject_public_key(&whole[..len]), None, "{len}");
    }
    // 其后多出的字节不读。
    let mut longer = whole.clone();
    longer.extend([1, 2, 3]);
    assert_eq!(subject_public_key(&longer), Some(&b"public key"[..]));
    // 比特串末尾有空余的位；不是比特串；比特串为空。
    let key = whole
        .windows(10)
        .position(|window| window == b"public key")
        .expect("有公钥");
    assert_eq!(whole[key - 3..key], [0x03, 11, 0]);
    let mut torn = whole.clone();
    torn[key - 1] = 1;
    assert_eq!(subject_public_key(&torn), None);
    let mut torn = whole.clone();
    torn[key - 3] = 0x04;
    assert_eq!(subject_public_key(&torn), None);
    let mut torn = whole.clone();
    torn[key - 2] = 0;
    assert_eq!(subject_public_key(&torn), None);
    // 公钥一项不是序列。
    let public = key - 3 - (2 + b"algorithm".len()) - 2;
    assert_eq!(whole[public], 0x30);
    let mut torn = whole.clone();
    torn[public] = 0x31;
    assert_eq!(subject_public_key(&torn), None);
    // 长度采用不定长的写法，或超出四个字节。
    for first in [0x80, 0x85, 0xFF] {
        let mut torn = whole.clone();
        torn[1] = first;
        assert_eq!(subject_public_key(&torn), None, "{first:#x}");
    }
    // 长度可以写成一至四个字节，不论是否是最短的写法；写成五个字节的不读，即使其余各处合乎层次。
    let inner = contents(true, b"public key");
    for digits in 1..=4 {
        let found = subject_public_key(&outer(digits, &inner)).map(<[u8]>::to_vec);
        assert_eq!(found.as_deref(), Some(&b"public key"[..]), "{digits}");
    }
    assert_eq!(subject_public_key(&outer(5, &inner)), None);
    // 不定长的写法不读：其后恰有 128 个字节、当作长度读出时合乎层次的同样如此。
    let key = (0..200).map(|len| vec![7; len]);
    let key = key
        .into_iter()
        .find(|key| contents(false, key).len() == 128);
    let key = key.expect("有一种长度使内容恰为 128 个字节");
    let inner = contents(false, &key);
    assert_eq!(subject_public_key(&element(0x30, &inner)), Some(&key[..]));
    let indefinite = [&[0x30, 0x80][..], &inner].concat();
    assert_eq!(subject_public_key(&indefinite), None);
    // 外层不是序列。
    let mut torn = whole.clone();
    torn[0] = 0x31;
    assert_eq!(subject_public_key(&torn), None);
}

#[test]
fn arbitrary_bytes_and_changed_certificates_do_not_reach_past_the_end() {
    let mut rng = Rng::new(31);
    let whole = car_forged().certificate.clone();
    let mut found = 0;
    for _ in 0..4_000 {
        let mut torn = whole.clone();
        for _ in 0..1 + rng.below(3) {
            let at = rng.below(torn.len() as u64) as usize;
            torn[at] = rng.below(256) as u8;
        }
        if let Some(key) = subject_public_key(&torn) {
            let range = torn.as_ptr_range();
            assert!(range.contains(&key.as_ptr()) && key.len() <= torn.len());
            found += 1;
        }
        let len = rng.below(64) as usize;
        let _ = subject_public_key(&rng.bytes(len));
    }
    assert!(found > 1_000, "改动多数落在公钥之外：{found}");
}

#[test]
fn a_forged_certificate_is_a_version_one_certificate_signed_with_its_own_key() {
    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::pkcs8::DecodePublicKey;
    use rsa::signature::Verifier;

    let forged = car_forged();
    // 证书：待签名的部分、签名的算法、签名。
    let (tag, certificate, rest) = read(&forged.certificate);
    assert_eq!((tag, rest.len()), (0x30, 0));
    let (tag, body, rest) = read(certificate);
    assert_eq!(tag, 0x30);
    let signed = &certificate[..certificate.len() - rest.len()];
    // 以 SHA-256 与 RSA 签名：算法的标识 1.2.840.113549.1.1.11 与它为空的参数。
    let algorithm = [
        0x30, 0x0D, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B, 0x05, 0x00,
    ];
    let (outside, rest) = rest.split_at(algorithm.len());
    assert_eq!(outside, algorithm);
    let (tag, signature, rest) = read(rest);
    assert_eq!((tag, rest.len()), (0x03, 0));
    // 比特串的末尾没有空余的位；2048 位的密钥签出 256 个字节。
    assert_eq!((signature[0], signature.len()), (0, 257));

    // 待签名的部分依次是：序列号、签名的算法、签发者、有效期、主体、公钥。没有版本，也没有扩展。
    let (serial, rest) = body.split_at(3);
    assert_eq!(serial, [0x02, 0x01, 0x1B]);
    let (inside, rest) = rest.split_at(algorithm.len());
    assert_eq!(inside, algorithm);
    // 名称只有「组织」一项（标识 2.5.4.10），其值是一段 UTF-8 的文本。
    let organization = element(0x0C, b"castlink car");
    let attribute = element(
        0x30,
        &[&[0x06, 0x03, 0x55, 0x04, 0x0A][..], &organization].concat(),
    );
    let name = element(0x30, &element(0x31, &attribute));
    let (issuer, rest) = rest.split_at(name.len());
    assert_eq!(issuer, name);
    // 有效期的起止各是一个以两位数写出年份的时刻。
    let times = [b"140704000000Z", b"450429000000Z"].map(|time| element(0x17, time));
    let validity = element(0x30, &times.concat());
    let (lasting, rest) = rest.split_at(validity.len());
    assert_eq!(lasting, validity);
    let (subject, public) = rest.split_at(name.len());
    assert_eq!(subject, name);
    let (tag, _, rest) = read(public);
    assert_eq!((tag, rest.len()), (0x30, 0));

    // 签名由证书中的公钥验得：它签的是待签名的部分，连同其标签与长度。
    let key = rsa::PublicKey::from_public_key_der(public).expect("是一把 RSA 公钥");
    let signature = Signature::try_from(&signature[1..]).expect("是一个签名");
    let verifying = VerifyingKey::<sha2::Sha256>::new(key);
    assert!(verifying.verify(signed, &signature).is_ok());
    let mut changed = signed.to_vec();
    changed[4] ^= 1;
    assert!(verifying.verify(&changed, &signature).is_err());
}
