//! 随机数的来源：由种子生成的字节与另一个实现（Python 标准库的 `hmac`）按相同做法计算的结果逐字节对照。

use box_entropy::{Entropy, Random};

fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("十六进制"))
        .collect()
}

fn counting() -> Entropy {
    Entropy::new(core::array::from_fn(|at| at as u8))
}

fn take(entropy: &mut Entropy, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    entropy.fill(&mut out);
    out
}

#[test]
fn the_bytes_drawn_from_a_seed_are_the_ones_computed_elsewhere() {
    let mut entropy = counting();

    assert_eq!(
        take(&mut entropy, 16),
        hex("e83612927db009547fe447aa92f584a0")
    );
    assert_eq!(
        take(&mut entropy, 48),
        hex(
            "e0a216a0e78c93c346c6f809ff58d8389a19ef5a4770ac51d92930fc2c74a6e4\
             6af1dd1cea86fd0b1cc1fdb095be7fa8"
        )
    );

    // 一次取用的字节多于 HKDF 单次可展开的数量：前 16320 字节出自一个状态，其余出自下一个状态。
    let long = take(&mut entropy, 20_000);
    assert_eq!(long[..8], hex("e637c36f61d9b91e"));
    assert_eq!(
        long[16_312..16_328],
        hex("00ab31385dc677624d772dafcb363517")
    );
    assert_eq!(long[19_992..], hex("8c1286fa1baf9c80"));
}

#[test]
fn another_seed_gives_other_bytes() {
    assert_eq!(take(&mut Entropy::new([7; 32]), 8), hex("00a465207ff773fb"));
}

#[test]
fn the_same_seed_gives_the_same_bytes_and_every_draw_differs_from_the_last() {
    let (mut one, mut other) = (counting(), counting());
    let mut seen = Vec::new();
    for _ in 0..50 {
        let drawn = take(&mut one, 32);
        assert_eq!(drawn, take(&mut other, 32));
        assert!(!seen.contains(&drawn));
        seen.push(drawn);
    }
}

#[test]
fn drawing_nothing_changes_nothing() {
    let mut entropy = counting();

    assert_eq!(take(&mut entropy, 0), []);

    assert_eq!(
        take(&mut entropy, 16),
        hex("e83612927db009547fe447aa92f584a0")
    );
}
