//! 须保留到下一次上电的两种内容的保存格式：已配对的手机，配件的长期身份；以及配件身份的生成。

use box_sim::Rng;
use proto_carplay::pairing::{Identity, Phones, KEY, MAX_PHONES};

/// 从 `from` 起逐一递增的 32 个字节。
fn counting(from: u8) -> [u8; KEY] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

/// 一份记录中的各部手机，最久未接入的在前。
fn listed(phones: &Phones) -> Vec<(Vec<u8>, [u8; KEY])> {
    phones.iter().map(|(id, key)| (id.to_vec(), *key)).collect()
}

/// 依次配对了给定各部手机的记录。
fn paired(each: &[(&[u8], [u8; KEY])]) -> Phones {
    let mut phones = Phones::new();
    for (id, key) in each {
        phones.remember(id, *key);
    }
    phones
}

/// 一项：类型、长度与值。
fn item(kind: u8, value: &[u8]) -> Vec<u8> {
    [&[kind, value.len() as u8], value].concat()
}

#[test]
fn phones_are_saved_as_an_identifier_and_a_key_each_the_longest_absent_first() {
    let phones = paired(&[(b"first", counting(0x10)), (b"second", counting(0x40))]);

    let expected = [
        item(0x01, b"first"),
        item(0x03, &counting(0x10)),
        item(0x01, b"second"),
        item(0x03, &counting(0x40)),
    ]
    .concat();
    assert_eq!(phones.encode(), expected);

    // 没有手机时内容为空。
    assert_eq!(Phones::new().encode(), []);
    assert_eq!(Phones::VERSION, 1);
}

#[test]
fn saved_phones_read_back_the_same_and_in_the_same_order() {
    let mut rng = Rng::new(7);
    for count in 0..=MAX_PHONES {
        let mut phones = Phones::new();
        for number in 0..count {
            // 标识的长度不限于一项所能容纳的 255 字节。
            let len = rng.below(600) as usize;
            let mut id = rng.bytes(len);
            id.push(number as u8);
            phones.remember(&id, counting(rng.below(256) as u8));
        }

        let read = Phones::decode(Phones::VERSION, &phones.encode()).expect("可以读回");

        assert_eq!(listed(&read), listed(&phones));
    }
}

#[test]
fn phones_read_back_are_forgotten_in_the_order_they_were_last_seen() {
    let mut phones = Phones::new();
    for number in 0..MAX_PHONES {
        phones.remember(&[number as u8], counting(number as u8));
    }
    // 最早配对的一部刚接入过，不再是最久未接入的。
    phones.seen(&[0]);

    let mut read = Phones::decode(Phones::VERSION, &phones.encode()).expect("可以读回");
    read.remember(b"one more", counting(0xF0));

    assert_eq!(read.key(&[0]), Some(counting(0)));
    assert_eq!(read.key(&[1]), None);
    assert_eq!(read.key(b"one more"), Some(counting(0xF0)));
}

#[test]
fn saved_phones_of_another_version_or_another_shape_are_not_read() {
    let key = counting(0x20);
    let one = [item(0x01, b"phone"), item(0x03, &key)].concat();
    assert!(Phones::decode(1, &one).is_some());

    assert_eq!(Phones::decode(0, &one), None, "版本无法识别");
    assert_eq!(Phones::decode(2, &one), None, "版本无法识别");
    let unread = [
        ("最后一项不完整", &one[..one.len() - 1]),
        ("只有标识，没有公钥", &one[..7]),
        (
            "公钥在标识之前",
            &[item(0x03, &key), item(0x01, b"phone")].concat(),
        ),
        (
            "标识一项是其他类型",
            &[item(0x06, b"phone"), item(0x03, &key)].concat(),
        ),
        (
            "公钥一项是其他类型",
            &[item(0x01, b"phone"), item(0x06, &key)].concat(),
        ),
        (
            "公钥少一个字节",
            &[item(0x01, b"phone"), item(0x03, &key[1..])].concat(),
        ),
        (
            "公钥多一个字节",
            &[item(0x01, b"phone"), item(0x03, &[&key[..], &[0]].concat())].concat(),
        ),
        ("夹有其他类型的项", &[&one[..], &item(0x06, &[1])].concat()),
        ("标识重复", &[&one[..], &one[..]].concat()),
    ];
    for (why, content) in unread {
        assert_eq!(Phones::decode(1, content), None, "{why}");
    }

    // 数量超出上限。
    let many = |count: usize| -> Vec<u8> {
        (0..count)
            .flat_map(|number| [item(0x01, &[number as u8]), item(0x03, &key)].concat())
            .collect()
    };
    assert!(Phones::decode(1, &many(MAX_PHONES)).is_some());
    assert_eq!(Phones::decode(1, &many(MAX_PHONES + 1)), None);
}

#[test]
fn an_identity_is_saved_as_its_secret_key_followed_by_its_identifier() {
    let identity = Identity::new(b"accessory", counting(0x30));

    assert_eq!(
        identity.encode(),
        [&counting(0x30)[..], b"accessory"].concat()
    );
    assert_eq!(Identity::VERSION, 1);
}

#[test]
fn a_saved_identity_reads_back_with_the_same_identifier_and_the_same_key() {
    for id in [&b"accessory"[..], b"", &[0xEE; 300]] {
        let identity = Identity::new(id, counting(0x30));

        let read = Identity::decode(Identity::VERSION, &identity.encode()).expect("可以读回");

        assert_eq!(read.id(), id);
        assert_eq!(read.public(), identity.public());
        assert_eq!(read.encode(), identity.encode());
    }
}

#[test]
fn a_saved_identity_of_another_version_or_too_short_for_a_key_is_not_read() {
    let saved = Identity::new(b"accessory", counting(0x30)).encode();
    assert!(Identity::decode(1, &saved).is_some());

    assert!(Identity::decode(0, &saved).is_none());
    assert!(Identity::decode(2, &saved).is_none());
    assert!(Identity::decode(1, &saved[..KEY - 1]).is_none());
    assert!(Identity::decode(1, &[]).is_none());
}

#[test]
fn a_new_identity_is_named_by_a_version_four_identifier_in_capitals() {
    let named = |id: [u8; 16]| {
        let identity = Identity::generate(id, counting(0x50));
        String::from_utf8(identity.id().to_vec()).expect("标识是文本")
    };

    // 版本所在的 4 位与变体所在的 2 位取固定的值，其余各位取自给定的字节。
    assert_eq!(
        named(core::array::from_fn(|at| at as u8)),
        "00010203-0405-4607-8809-0A0B0C0D0E0F"
    );
    assert_eq!(named([0xFF; 16]), "FFFFFFFF-FFFF-4FFF-BFFF-FFFFFFFFFFFF");
    assert_eq!(named([0x00; 16]), "00000000-0000-4000-8000-000000000000");
}

#[test]
fn a_new_identity_signs_with_the_secret_key_it_was_given() {
    let generated = Identity::generate([0x5A; 16], counting(0x50));

    assert_eq!(
        generated.public(),
        Identity::new(b"any", counting(0x50)).public()
    );
    assert_ne!(
        generated.public(),
        Identity::generate([0x5A; 16], counting(0x51)).public()
    );
}
