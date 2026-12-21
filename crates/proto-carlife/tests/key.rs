//! 密钥交换：base64 的读写，公钥在结构与数值上的限制，以及加密的结果。
//!
//! 所用的两把公钥为用例而生成。密文的对照值由另一份实现按同样的填充算出。

use box_entropy::{Entropy, Random};
use box_sim::Rng;
use proto_carlife::cipher::KEY;
use proto_carlife::key::{
    decode, encode, exchange, generate, Private, PublicKey, Unusable, LEAST_MODULUS, MODULUS_BITS,
    MOST_EXPONENT, MOST_MODULUS, MOST_TEXT,
};

const SPKI_1024: &str =
    "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDk2BR4C8403F4kBkgIEams4opai9euXQui+jPCKJ8M/OcXlXOt\
     wAbWVU7cI6R+4cEPVUXGZm5WE63j1dVTuW1IhDryi+x7XL/eRHCmSjLp3kNCom6lRrC8YVv7qPOvUsnBw263YleP\
     mTZZzJH1+dWt7uqhO1+GxHESo1HA+flENwIDAQAB";

const PKCS1_1024: &str =
    "MIGJAoGBAOTYFHgLzjTcXiQGSAgRqaziilqL165dC6L6M8Ionwz85xeVc63ABtZVTtwjpH7hwQ9VRcZmblYTrePV\
     1VO5bUiEOvKL7Htcv95EcKZKMuneQ0KibqVGsLxhW/uo869SycHDbrdiV4+ZNlnMkfX51a3u6qE7X4bEcRKjUcD5\
     +UQ3AgMBAAE=";

const C_1024: &str =
    "45e31ecdba0a10507d178cdb5eaf6c550d0a8f1973610d6c95dc5555c79511fd5ec6d9a95c07f229e5b494b8\
     5df6527dca84e6ae3619392156fa859593c8a631fafa44465f3cdda2e7756491da4537d7841ded8d7917200b\
     cc41be4005e94436286f5688bef7c248e722b568bfaf5fe27cf319fc925ad5115ef1cead09ea89d3";

const C_1024_EMPTY: &str =
    "c84be1ff42989fdd3f73df15c3c1eb7b35ef7edb2f523128a4971a267ee23c245d55574a38a128d4b0b84fcc\
     68f312fe919600a5d05f4a1cb513aefa7b9ccde5dfa6a927a9306b76a2749d13ea873e060522226001e25ba0\
     7e855f058272ebce692d013c62f5e4d82f9780cbeb02a73a8898c4094cb1e10268d83e09d5e3d26d";

const C_1024_LONGEST: &str =
    "82ff6bbb370b363bc30bb9924309b33eee472a4b6e8983576e91b274190e777fb2c9fba87b6cc7d84a951c99\
     1f67d38c6764efd20f88327a8f4e3742d1789b40bedd1869a78587ff35840652b06c55ddac9282f467644ba6\
     8061191d6baa6cbff517cde2d95e471c4cee67483261494b8c0c2b88ba4d7a9fd40c43bdb366521f";

const C_1024_SEVENS: &str =
    "a312b3a4cf6029d87fd73effee64ddfb8cc50356fa6ec7e45042784abb29df68098a77ed07946442313d0326\
     6456a0024023800f192ad36f6361f487148a245d165f22fab5f9747328c5685a389fd365fe9b9566ad9b608b\
     a204e3d13b86ce6a2c258862f9c95e3bbd111b4d72b51cbb97206caaf6544b5cd596abf3084b84e7";

const C_1024_FALLBACK: &str =
    "909fb00e612ccb685666eead1731072eecadf486f241a9e1621dbf31b0ad9b1152b6170f6ce5bb82b8aa9b45\
     b3ae591b8a950baa8d2e1e0fac9c02929d42ed5d6e644623f6b61a9c36f7d47298cad9b64b9d96abe91632ae\
     20bf16e727058633236597849a6ed5a0bc2e4fb83ce4ccdcea2d29b68cc7e82d6eb55358ad29f96a";

const EXCHANGED_1024: &str =
    "nf3VvEvn8UppOumIXdT5bylcZO37WHQuC1BqwZ8LmiFBTAdK4qqDf27UrufDkp6MB5tI3hooW3vo/taiW8nLdYEj\
     fRvnLHdKdvNXXDfP2KgNNwKrXg7VGa8LSjUWjrd07GCzKb0kKl5N/Yrrt5ZeN7/vXzpY98BF7M6+S7BRtSg=";

const SPKI_2048: &str =
    "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA4z6njNM3NkIG+1bwBkLv1iBt7lWvQzrFYTG8nxME28NV\
     B71slv1yt8oA6HUJ2W+p2AxsVhF1FPzc41thbp9ouktfrGbIceHbTzJkMMN/wOc1maLgISL1EYQWYk+QYPthFH2T\
     8enDU3VT3T967cFxXLSHqFwLF4GSUOp7k7lQcRT2JFbdO+AllJ6vuqFlEmcUyd0LSiBEO3B9rYO3APRvUvYNQ6pE\
     LthFjArZD76/vnronLhCLc4soMGD4QnTSnEsQ08y+qHYdQpK8dTMwBq0mVrbUc60k8iQeV6WN0XrcVDfngiqu5Ol\
     Z1SmWs8MdIIoaUgTrP1xe5OXIKouvoHL7QIDAQAB";

const PKCS1_2048: &str =
    "MIIBCgKCAQEA4z6njNM3NkIG+1bwBkLv1iBt7lWvQzrFYTG8nxME28NVB71slv1yt8oA6HUJ2W+p2AxsVhF1FPzc\
     41thbp9ouktfrGbIceHbTzJkMMN/wOc1maLgISL1EYQWYk+QYPthFH2T8enDU3VT3T967cFxXLSHqFwLF4GSUOp7\
     k7lQcRT2JFbdO+AllJ6vuqFlEmcUyd0LSiBEO3B9rYO3APRvUvYNQ6pELthFjArZD76/vnronLhCLc4soMGD4QnT\
     SnEsQ08y+qHYdQpK8dTMwBq0mVrbUc60k8iQeV6WN0XrcVDfngiqu5OlZ1SmWs8MdIIoaUgTrP1xe5OXIKouvoHL\
     7QIDAQAB";

const C_2048: &str =
    "4342f0efdfa43fe0ddb57550864f5e0eda2dd40082908de326e1a10fe6b2fca6ee61701b0801854f215f6e29\
     d41f5b0361843df0cd3334a3d6cd89e6860bcc9c27567a866b73eb60083ddab020e47bf0bbc87fcd3241bb45\
     28ea80d77795e7eedba16d68613fcc4410c44a5600a232f91bf7261e4be9ab7e3f0b79abfd2e1f0272d1702d\
     4c31c4d114a59b95207c52aa6276638a769ea3a7641d3d48d2bdbfb8c9a94da034f082155148a151706936b2\
     4cff1b2c9ae06b593a04126a5cc33bd8ff691e528fdff4dd871ca174c92a8bdf02944e4ed83b5a4c25f18e78\
     97e1ff35f8d56f42fa94988318164577098be1133f263db8d382357a33a1da51e74819f0";

const C_2048_EMPTY: &str =
    "73db284836ca0beb39acaa299e755f935354a4ddb43c988254bd7199e0af7f5533f4f89b69d2a7b096c0a6ff\
     937ffdaa9e2b7c50f8d4af9af8e190e171140bafb92f920ed1519919343e3c6070c1d2ce2c9a13644b33cc13\
     c67cc60c25198bb2d4165dddbc73b55b82bf0909a7bb214eb5125fd21f97c148f8918d3c8584206d0aa7e69d\
     2b4bf09ed7be1e8a9315726b3e93008b06f36d26df3ce9c12afa208be0f16860285ee141727f8967ce741c40\
     4b4731d45da02bdc3219864b6a901e29c8bb698fb2e50e29c974d632a1cfbc1c8c902f21f0484fd433bda803\
     9cf91d519c508dd3c1880dd32cf5f636d533a235bf667b9ace13fb631ae0d3a41ed62759";

const C_2048_LONGEST: &str =
    "649b9ba4947f8e75e2dc935946ca90406545e9363228b58e8fb79a79cd2d4c5b7b802b674fdad2e7da096e4b\
     f0f747594f1dc56e3332f188cc328624f22d3eae0706c3a23fc752d372c3f0c0ad2008c2a3381d6fcb9e270a\
     355384e4b441f3c9722c6b9ea39b3a0f1be16f264b507a1386f0ffa82ac64b0203d16435a51de364a2e5b5a0\
     dfe66a4217adeb30dcdae61b0d3a29134a657430f24d0d04b58f4a0672f4135577887ef97312ea3717535d54\
     e4f52856c47c52ea58fbe7a03b326411306c9ece7681616b15eefd13db2488b0143827b7b78c64067bcfe76a\
     9616f010aadbb92c8c65fdfdd3ae882483a1c148f88babcc5a0ddd51a852bee403d853c2";

/// 加密的对照值所用的明文。
const PLAIN: &[u8] = b"0123456789abcdef";

/// RSA 加密的算法标识。
const RSA_ENCRYPTION: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|index| u8::from_str_radix(&hex[2 * index..2 * index + 2], 16).expect("十六进制"))
        .collect()
}

/// 由一个函数充当的随机字节的来源，并记下它被取用的次数。
struct Source<F> {
    fill: F,
    draws: u32,
}

impl<F: FnMut(&mut [u8])> Random for Source<F> {
    fn fill(&mut self, out: &mut [u8]) {
        self.draws += 1;
        (self.fill)(out);
    }
}

fn source<F: FnMut(&mut [u8])>(fill: F) -> Source<F> {
    Source { fill, draws: 0 }
}

/// 依次给出 `from`、`from + 1`、……、255、1、2、……的来源：其中没有零，填充因此可以预先算出。
fn counting(from: u8) -> impl Random {
    let mut next = from - 1;
    source(move |out: &mut [u8]| {
        for slot in out {
            next = next % 255 + 1;
            *slot = next;
        }
    })
}

/// 循环给出 `cycle` 中各个字节的来源。
fn cycling(cycle: &'static [u8]) -> impl Random {
    let mut at = 0;
    source(move |out: &mut [u8]| {
        for slot in out {
            *slot = cycle[at % cycle.len()];
            at += 1;
        }
    })
}

/// 由一把确定的测试随机数充当的随机字节的来源：相同的种子给出相同的字节串。
fn seeded(seed: u64) -> impl Random {
    let mut rng = Rng::new(seed);
    source(move |out: &mut [u8]| out.copy_from_slice(&rng.bytes(out.len())))
}

/// 一个 DER 元素。
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        length @ 0..=0x7F => out.push(length as u8),
        length @ 0x80..=0xFF => out.extend([0x81, length as u8]),
        length => out.extend([0x82, (length >> 8) as u8, length as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// 数值为 `magnitude` 的 DER 整数：最高位为一时在前面添一个零。
fn integer(magnitude: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    if magnitude.first().is_some_and(|first| *first >= 0x80) {
        content.push(0);
    }
    content.extend_from_slice(magnitude);
    der(0x02, &content)
}

/// RSA 公钥：模数与指数。
fn rsa(modulus: &[u8], exponent: &[u8]) -> Vec<u8> {
    der(0x30, &[integer(modulus), integer(exponent)].concat())
}

/// 把 RSA 公钥置于 X.509 的公钥结构之内。
fn enclosed(key: &[u8]) -> Vec<u8> {
    let algorithm = der(0x30, &[der(0x06, &RSA_ENCRYPTION), der(0x05, &[])].concat());
    let bits = der(0x03, &[&[0][..], key].concat());
    der(0x30, &[algorithm, bits].concat())
}

/// 字节数为 `size` 的一个奇数模数。
fn modulus(size: usize) -> Vec<u8> {
    let mut modulus = vec![0x5A; size];
    modulus[0] = 0xC3;
    modulus[size - 1] = 0x01;
    modulus
}

const F4: [u8; 3] = [1, 0, 1];

fn usable(der: &[u8]) -> bool {
    PublicKey::from_der(der).is_ok()
}

#[test]
fn the_documented_examples_of_base64_are_written_and_read_back() {
    let cases: [(&[u8], &str); 7] = [
        (b"", ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
    ];
    for (plain, text) in cases {
        assert_eq!(encode(plain), text);
        assert_eq!(decode(text, 100).as_deref(), Some(plain), "{text}");
    }

    let every: Vec<u8> = (0..=255).collect();
    let text = encode(&every);
    assert!(text.starts_with("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4v"));
    assert_eq!(decode(&text, 400), Some(every));
    assert_eq!(decode("+/+/", 4), Some(vec![0xFB, 0xFF, 0xBF]));
}

#[test]
fn blanks_in_the_text_are_passed_over() {
    assert_eq!(decode("Zm9v\r\nYmFy\n", 8).as_deref(), Some(&b"foobar"[..]));
    assert_eq!(decode(" Z m\t9 v ", 4).as_deref(), Some(&b"foo"[..]));
    assert_eq!(decode("\n\n", 0), Some(vec![]));
}

#[test]
fn text_that_is_not_base64_gives_nothing() {
    let cases = [
        ("长度不是 4 的倍数", "Zm9"),
        ("含有其他字符", "Zm9*"),
        ("含有其他字符", "Zm9v-m9v"),
        ("填充不在末尾", "Zg==Zm9v"),
        ("填充不在一组的末尾", "Z=g="),
        ("一组中有三个填充", "Z==="),
        ("整组都是填充", "===="),
        ("被填充占去的位不为零", "Zh=="),
        ("被填充占去的位不为零", "Zm9="),
    ];
    for (what, text) in cases {
        assert_eq!(decode(text, 100), None, "{what}：{text}");
    }
}

#[test]
fn text_longer_than_allowed_gives_nothing_and_blanks_do_not_count() {
    assert_eq!(decode("Zm9vYmFy", 8).as_deref(), Some(&b"foobar"[..]));
    assert_eq!(decode("Zm9vYmFy", 7), None);
    assert_eq!(decode("Zm9v  \n  YmFy", 8).as_deref(), Some(&b"foobar"[..]));
}

#[test]
fn whatever_is_written_as_base64_reads_back() {
    let mut rng = Rng::new(43);
    for _ in 0..300 {
        let length = rng.below(80) as usize;
        let plain = rng.bytes(length);
        let text = encode(&plain);
        assert_eq!(text.len(), length.div_ceil(3) * 4);
        assert_eq!(decode(&text, text.len()), Some(plain));
    }
}

#[test]
fn a_key_reads_the_same_enclosed_or_bare_and_however_the_text_is_folded() {
    for (enclosing, bare, size) in [(SPKI_1024, PKCS1_1024, 128), (SPKI_2048, PKCS1_2048, 256)] {
        let key = PublicKey::from_text(enclosing).expect("公钥可以使用");
        assert_eq!(key.size(), size);
        assert_eq!(key.room(), size - 11);
        assert_eq!(PublicKey::from_text(bare).as_ref(), Ok(&key));

        let folded: String = enclosing
            .as_bytes()
            .chunks(64)
            .map(|line| format!("{}\r\n", core::str::from_utf8(line).expect("文本")))
            .collect();
        assert_eq!(PublicKey::from_text(&folded).as_ref(), Ok(&key));
    }
}

#[test]
fn the_pieces_built_here_are_those_another_implementation_writes() {
    let written = decode(SPKI_1024, MOST_TEXT).expect("文本是 base64");
    let bare = decode(PKCS1_1024, MOST_TEXT).expect("文本是 base64");
    assert_eq!(enclosed(&bare), written);
}

#[test]
fn encrypting_gives_what_another_implementation_gives_for_the_same_padding() {
    let cases = [(SPKI_1024, C_1024), (SPKI_2048, C_2048)];
    for (text, expected) in cases {
        let key = PublicKey::from_text(text).expect("公钥可以使用");
        let sealed = key.encrypt(PLAIN, &mut counting(1));
        assert_eq!(sealed, Ok(bytes(expected)));
    }
}

#[test]
fn the_shortest_and_the_longest_plain_text_are_encrypted_and_a_longer_one_refused() {
    let cases = [
        (SPKI_1024, C_1024_EMPTY, C_1024_LONGEST),
        (SPKI_2048, C_2048_EMPTY, C_2048_LONGEST),
    ];
    for (text, empty, longest) in cases {
        let key = PublicKey::from_text(text).expect("公钥可以使用");
        assert_eq!(key.encrypt(&[], &mut counting(1)), Ok(bytes(empty)));

        // 对照值所用的最长明文：1024 位时是 1、2、……，2048 位时各字节在 1 与 251 之间循环。
        let room = key.room();
        let plain: Vec<u8> = match room < 256 {
            true => (1..=room as u8).collect(),
            false => (0..room).map(|index| (index % 251) as u8 + 1).collect(),
        };
        assert_eq!(key.encrypt(&plain, &mut counting(1)), Ok(bytes(longest)));

        let over = vec![1; room + 1];
        assert_eq!(key.encrypt(&over, &mut counting(1)), Err(Unusable));
    }
}

#[test]
fn a_zero_among_the_random_bytes_is_drawn_again() {
    let key = PublicKey::from_text(SPKI_1024).expect("公钥可以使用");
    // 来源交替给出 0 与 7：填充中的每个零重新抽取，直到抽得 7。
    let sealed = key.encrypt(PLAIN, &mut cycling(&[0, 7]));
    assert_eq!(sealed, Ok(bytes(C_1024_SEVENS)));
}

#[test]
fn a_source_that_only_gives_zeroes_does_not_hold_the_encryption_up() {
    let key = PublicKey::from_text(SPKI_1024).expect("公钥可以使用");
    let mut zeroes = source(|out: &mut [u8]| out.fill(0));
    let sealed = key.encrypt(PLAIN, &mut zeroes);
    assert_eq!(sealed, Ok(bytes(C_1024_FALLBACK)));
    // 填充 109 字节：一次填满，此后每个字节至多再抽取 64 次。
    assert_eq!(zeroes.draws, 1 + 109 * 64);
}

#[test]
fn a_generated_key_is_sixteen_letters_and_digits_each_as_likely_as_another() {
    assert_eq!(&generate(&mut counting(1)), b"BCDEFGHIJKLMNOPQ");
    // 不小于 248 的字节被略过：它们会使最前面的几个字符多出现一些。
    assert_eq!(
        &generate(&mut cycling(&[255, 248, 61, 250, 247, 0, 62])),
        b"99AA99AA99AA99AA"
    );
    assert_eq!(&generate(&mut cycling(&[0])), b"AAAAAAAAAAAAAAAA");

    let mut rng = Rng::new(47);
    let mut seen = [0u32; 128];
    for _ in 0..400 {
        let key = generate(&mut source(|out: &mut [u8]| {
            out.copy_from_slice(&rng.bytes(out.len()));
        }));
        assert_eq!(key.len(), KEY);
        for byte in key {
            assert!(byte.is_ascii_alphanumeric(), "{byte}");
            seen[usize::from(byte)] += 1;
        }
    }
    let used = seen.iter().filter(|count| **count > 0).count();
    assert_eq!(used, 62, "各个字母与数字均应当出现");
}

#[test]
fn a_source_that_never_gives_a_usable_byte_does_not_hold_the_key_up() {
    let mut useless = source(|out: &mut [u8]| out.fill(255));
    assert_eq!(&generate(&mut useless), b"AAAAAAAAAAAAAAAA");
    assert_eq!(useless.draws, 16 * 64);
}

#[test]
fn the_exchange_gives_the_key_and_the_text_for_the_car() {
    let (key, text) = exchange(SPKI_1024, &mut counting(1)).expect("公钥可以使用");
    assert_eq!(&key, b"BCDEFGHIJKLMNOPQ");
    // 生成密钥取走了来源中最前面的 16 个字节，填充自第 17 个起。
    assert_eq!(text, EXCHANGED_1024);

    let public = PublicKey::from_text(SPKI_1024).expect("公钥可以使用");
    let sealed = public.encrypt(&key, &mut counting(17)).expect("明文不过长");
    assert_eq!(decode(&text, MOST_TEXT), Some(sealed));

    assert_eq!(exchange("不是公钥", &mut counting(1)), Err(Unusable));
}

#[test]
fn a_generated_key_gives_a_public_key_the_phone_can_read_and_recovers_what_it_seals() {
    let car = Private::generate(&mut seeded(61)).expect("密钥可以生成");
    let text = car.public_text().expect("公钥可以写出");

    // 手机可以读取这把公钥，其模数恰为约定的位数。
    let public = PublicKey::from_text(&text).expect("公钥可以使用");
    assert_eq!(public.size(), MODULUS_BITS / 8);

    // 手机据此生成内容加密的密钥、封好交回；车机以私钥还原，得到同一把密钥。
    let (secret, sealed) = exchange(&text, &mut counting(1)).expect("公钥可以使用");
    assert_eq!(car.unseal(&sealed), Some(secret));
}

#[test]
fn the_same_seed_gives_the_same_key_and_another_seed_a_different_one() {
    let text = |seed| {
        Private::generate(&mut seeded(seed))
            .expect("密钥可以生成")
            .public_text()
            .expect("公钥可以写出")
    };
    assert_eq!(text(61), text(61));
    assert_ne!(text(61), text(62));
}

#[test]
fn only_a_sealed_text_that_recovers_to_a_key_of_the_right_length_is_accepted() {
    let car = Private::generate(&mut seeded(63)).expect("密钥可以生成");
    let text = car.public_text().expect("公钥可以写出");
    let public = PublicKey::from_text(&text).expect("公钥可以使用");
    let seal = |plain: &[u8]| encode(&public.encrypt(plain, &mut counting(1)).expect("明文不过长"));

    // 恰为 16 个字符的密钥：还原得到它本身。
    let secret = *b"0123456789abcdef";
    assert_eq!(car.unseal(&seal(&secret)), Some(secret));

    // 还原所得不是 16 个字符：空明文、15 个字符、17 个字符都不是密钥。
    assert_eq!(car.unseal(&seal(&[])), None);
    assert_eq!(car.unseal(&seal(b"0123456789abcde")), None);
    assert_eq!(car.unseal(&seal(b"0123456789abcdefg")), None);
    // 还原所得不是一段文本：含有不成字符的字节。
    assert_eq!(car.unseal(&seal(&[0xFF; KEY])), None);
    // 文本不是 base64，或密文与模数不等长：一概没有结果。
    assert_eq!(car.unseal("不是文本"), None);
    assert_eq!(car.unseal(&encode(&[0x11; 200])), None);
}

#[test]
fn a_structure_with_anything_left_over_is_refused() {
    let bare = rsa(&modulus(128), &F4);
    assert!(usable(&bare));
    assert!(usable(&enclosed(&bare)));

    let mut trailing = bare.clone();
    trailing.push(0);
    assert!(!usable(&trailing), "公钥之后有多余的字节");
    assert!(
        !usable(&enclosed(&trailing)),
        "位串之内、公钥之后有多余的字节"
    );

    let mut after = enclosed(&bare);
    after.push(0);
    assert!(!usable(&after), "公钥结构之后有多余的字节");

    let third = der(
        0x30,
        &[integer(&modulus(128)), integer(&F4), integer(&[1])].concat(),
    );
    assert!(!usable(&third), "指数之后另有一个整数");

    let algorithm = der(0x30, &[der(0x06, &RSA_ENCRYPTION), der(0x05, &[])].concat());
    let bits = der(0x03, &[&[0][..], &bare].concat());
    let extra = der(0x30, &[algorithm, bits, der(0x05, &[])].concat());
    assert!(!usable(&extra), "位串之后另有一个元素");
}

#[test]
fn a_structure_for_another_algorithm_or_with_other_parameters_is_refused() {
    let bare = rsa(&modulus(128), &F4);
    let bits = der(0x03, &[&[0][..], &bare].concat());
    let with = |algorithm: Vec<u8>| der(0x30, &[algorithm, bits.clone()].concat());

    let omitted = der(0x30, &der(0x06, &RSA_ENCRYPTION));
    assert!(usable(&with(omitted)), "算法的参数可以省略");

    // 椭圆曲线公钥的算法标识。
    let other = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    let elliptic = der(0x30, &[der(0x06, &other), der(0x05, &[])].concat());
    assert!(!usable(&with(elliptic)));

    let parameters = der(
        0x30,
        &[der(0x06, &RSA_ENCRYPTION), der(0x02, &[1])].concat(),
    );
    assert!(!usable(&with(parameters)), "算法的参数不是空值");

    let unused = der(0x03, &[&[1][..], &bare].concat());
    let algorithm = der(0x30, &[der(0x06, &RSA_ENCRYPTION), der(0x05, &[])].concat());
    assert!(
        !usable(&der(0x30, &[algorithm.clone(), unused].concat())),
        "位串末尾有未使用的位"
    );
    let empty = der(0x03, &[]);
    assert!(
        !usable(&der(0x30, &[algorithm, empty].concat())),
        "位串为空"
    );
}

#[test]
fn an_element_of_another_kind_in_the_place_of_the_expected_one_is_refused() {
    let (modulus, exponent) = (integer(&modulus(128)), integer(&F4));
    let bare = der(0x30, &[modulus.clone(), exponent.clone()].concat());
    assert!(usable(&bare));

    // 与整数内容相同的一个字节串。
    let other = |integer: &[u8]| [&[0x04][..], &integer[1..]].concat();
    assert!(!usable(&der(
        0x31,
        &[modulus.clone(), exponent.clone()].concat()
    )));
    assert!(!usable(&der(
        0x30,
        &[other(&modulus), exponent.clone()].concat()
    )));
    assert!(!usable(&der(0x30, &[modulus, other(&exponent)].concat())));

    let identifier = der(0x06, &RSA_ENCRYPTION);
    let algorithm = der(0x30, &[identifier.clone(), der(0x05, &[])].concat());
    let bits = der(0x03, &[&[0][..], &bare].concat());
    assert!(usable(&der(
        0x30,
        &[algorithm.clone(), bits.clone()].concat()
    )));

    assert!(!usable(&der(
        0x31,
        &[algorithm.clone(), bits.clone()].concat()
    )));
    let set = der(0x31, &[identifier, der(0x05, &[])].concat());
    assert!(!usable(&der(0x30, &[set, bits.clone()].concat())));
    let text = der(0x30, &[der(0x0C, &RSA_ENCRYPTION), der(0x05, &[])].concat());
    assert!(!usable(&der(0x30, &[text, bits].concat())));
    let octets = der(0x04, &[&[0][..], &bare].concat());
    assert!(!usable(&der(0x30, &[algorithm, octets].concat())));
}

#[test]
fn an_integer_that_is_negative_or_not_written_shortest_is_refused() {
    let exponent = integer(&F4);
    let key = |modulus: Vec<u8>| der(0x30, &[modulus, exponent.clone()].concat());

    let magnitude = modulus(128);
    assert!(usable(&key(integer(&magnitude))));
    assert!(
        !usable(&key(der(0x02, &magnitude))),
        "最高位为一而没有前导的零：负数"
    );

    let mut padded = vec![0];
    padded.extend(modulus(128).iter().map(|byte| byte & 0x7F));
    assert!(!usable(&key(der(0x02, &padded))), "多余的前导零");
    assert!(!usable(&key(der(0x02, &[]))), "空的整数");

    let zero = der(0x30, &[integer(&modulus(128)), der(0x02, &[0])].concat());
    assert!(!usable(&zero), "指数为零");
}

#[test]
fn a_length_that_is_not_written_shortest_or_reaches_past_the_end_is_refused() {
    let content = [integer(&modulus(128)), integer(&F4)].concat();
    assert!(usable(&der(0x30, &content)));
    let length = content.len();
    let with = |form: &[u8]| [&[0x30][..], form, &content].concat();

    assert!(
        usable(&with(&[0x81, length as u8])),
        "所用的长度写法本身是可以接受的"
    );
    assert!(!usable(&with(&[0x80])), "不定长的写法");
    assert!(!usable(&with(&[0x82, 0, length as u8])), "长度有前导的零");
    assert!(
        !usable(&with(&[0x83, 0, 0, length as u8])),
        "长度有前导的零"
    );
    assert!(
        !usable(&with(&[0x85, 0, 0, 0, 0, length as u8])),
        "长度超过 4 字节"
    );
    assert!(
        !usable(&with(&[0x85, 1, 0, 0, 0, length as u8])),
        "长度超过 4 字节"
    );
    assert!(
        !usable(&with(&[0x89, 1, 0, 0, 0, 0, 0, 0, 0, length as u8])),
        "长度超过 8 字节"
    );
    assert!(!usable(&with(&[0x81, length as u8 + 1])), "长度超出末尾");
    assert!(
        !usable(&with(&[0x84, 0xFF, 0xFF, 0xFF, 0xFF])),
        "长度超出末尾"
    );

    // 不足 128 的长度须只占一个字节。
    let short = [&[0x02, 0x81, 3][..], &F4].concat();
    let key = der(0x30, &[integer(&modulus(128)), short].concat());
    assert!(!usable(&key), "短的长度采用了长的写法");

    for cut in 0..der(0x30, &content).len() {
        assert!(
            !usable(&der(0x30, &content)[..cut]),
            "在第 {cut} 个字节处截断"
        );
    }
}

#[test]
fn a_modulus_outside_the_range_or_even_is_refused() {
    let key = |modulus: &[u8]| rsa(modulus, &F4);

    assert_eq!((LEAST_MODULUS, MOST_MODULUS), (64, 512));
    assert!(usable(&key(&modulus(64))));
    assert!(!usable(&key(&modulus(63))));
    assert!(usable(&key(&modulus(512))));
    assert!(!usable(&key(&modulus(513))));

    let mut even = modulus(128);
    even[127] = 0x02;
    assert!(!usable(&key(&even)));
}

#[test]
fn an_exponent_outside_the_range_or_even_is_refused() {
    let key = |exponent: &[u8]| rsa(&modulus(128), exponent);

    assert!(usable(&key(&[3])));
    assert!(usable(&key(&F4)));
    assert_eq!(MOST_EXPONENT, 8);
    assert!(usable(&key(&[0xFF; 8])));
    assert!(!usable(&key(&[1])));
    assert!(!usable(&key(&[2])));
    assert!(!usable(&key(&[1, 0, 0])), "偶数");
    // 低 64 位本身是一个可用的指数：超出的部分不被略去。
    assert!(!usable(&key(&[1, 0, 0, 0, 0, 0, 0, 0, 3])), "超过 64 位");
}

#[test]
fn a_key_at_the_limits_still_encrypts() {
    for size in [LEAST_MODULUS, MOST_MODULUS] {
        let key = PublicKey::from_der(&rsa(&modulus(size), &[0xFF; MOST_EXPONENT]))
            .expect("恰在范围之内");
        let sealed = key.encrypt(PLAIN, &mut counting(1)).expect("明文不过长");
        assert_eq!(sealed.len(), size);
    }
}

#[test]
fn text_of_a_key_longer_than_allowed_is_refused_before_it_is_read() {
    let long = "A".repeat(MOST_TEXT + 4);
    assert_eq!(PublicKey::from_text(&long), Err(Unusable));
    assert_eq!(PublicKey::from_text(""), Err(Unusable));
    assert_eq!(PublicKey::from_text("AAAA"), Err(Unusable));
}

#[test]
fn arbitrary_bytes_and_damaged_keys_are_refused_or_used_without_harm() {
    let mut rng = Rng::new(53);
    for _ in 0..2000 {
        let length = rng.below(64) as usize;
        let _ = PublicKey::from_der(&rng.bytes(length));
    }

    let whole = decode(SPKI_1024, MOST_TEXT).expect("文本是 base64");
    let mut accepted = 0;
    for _ in 0..600 {
        let mut damaged = whole.clone();
        let at = rng.below(damaged.len() as u64) as usize;
        damaged[at] ^= 1 << rng.below(8);
        if let Ok(key) = PublicKey::from_der(&damaged) {
            accepted += 1;
            let sealed = key.encrypt(PLAIN, &mut counting(1)).expect("明文不过长");
            assert_eq!(sealed.len(), key.size());
        }
    }
    assert!(accepted > 0, "只改动模数中间的一位时，公钥仍然可以使用");
}

#[test]
fn a_key_from_a_seed_is_the_one_generated_from_the_bytes_that_seed_gives() {
    let text = |key: Option<Private>| key.and_then(|key| key.public_text()).expect("密钥可用");
    let seeded = text(Private::from_seed([9; 32]));
    assert_eq!(seeded, text(Private::generate(&mut Entropy::new([9; 32]))));
    // 另一粒种子给出另一把私钥。
    assert_ne!(seeded, text(Private::from_seed([10; 32])));
}
