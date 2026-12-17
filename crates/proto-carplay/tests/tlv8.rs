//! 配对正文的读写：一项的字节、拆分写入的长值、中途截断的正文。

use box_sim::Rng;
use proto_carplay::tlv8::{parse, serialize, Truncated};

type Value = (u8, Vec<u8>);

fn read(body: &[u8]) -> Result<Vec<Value>, Truncated> {
    parse(body).map(Iterator::collect)
}

fn write(values: &[Value]) -> Vec<u8> {
    let borrowed: Vec<(u8, &[u8])> = values
        .iter()
        .map(|(kind, value)| (*kind, value.as_slice()))
        .collect();
    serialize(&borrowed)
}

/// 从 0 开始逐一递增的字节，可据此辨认每个字节所在的位置。
fn counting(len: usize) -> Vec<u8> {
    (0..len).map(|at| (at % 251) as u8).collect()
}

#[test]
fn a_short_value_is_one_item() {
    let body = serialize(&[(0x06, &[0x01])]);

    assert_eq!(body, [0x06, 0x01, 0x01]);
    assert_eq!(read(&body), Ok(vec![(0x06, vec![0x01])]));
}

#[test]
fn values_of_different_kinds_come_back_in_order() {
    let values = vec![
        (0x06, vec![0x03]),
        (0x01, b"abc".to_vec()),
        (0x03, vec![0xDE, 0xAD, 0xBE, 0xEF]),
    ];
    let body = write(&values);

    assert_eq!(
        body,
        [0x06, 1, 0x03, 0x01, 3, b'a', b'b', b'c', 0x03, 4, 0xDE, 0xAD, 0xBE, 0xEF]
    );
    assert_eq!(read(&body), Ok(values));
}

#[test]
fn an_empty_value_takes_an_item_of_its_own() {
    let body = serialize(&[(0xFF, &[])]);

    assert_eq!(body, [0xFF, 0x00]);
    assert_eq!(read(&body), Ok(vec![(0xFF, vec![])]));
}

#[test]
fn an_empty_body_has_no_values() {
    assert_eq!(serialize(&[]), []);
    assert_eq!(read(&[]), Ok(vec![]));
}

#[test]
fn a_long_value_is_split_into_full_items_and_joined_again() {
    let value = counting(300);
    let body = write(&[(0x05, value.clone())]);

    let mut expected = vec![0x05, 255];
    expected.extend(&value[..255]);
    expected.extend([0x05, 45]);
    expected.extend(&value[255..]);
    assert_eq!(body, expected);
    assert_eq!(read(&body), Ok(vec![(0x05, value)]));
}

#[test]
fn a_value_that_exactly_fills_its_items_gets_no_empty_item_after_it() {
    for (len, items) in [(255, 1), (510, 2), (765, 3)] {
        let value = counting(len);
        let body = write(&[(0x09, value.clone())]);

        assert_eq!(body.len(), len + 2 * items);
        assert_eq!(read(&body), Ok(vec![(0x09, value)]));
    }
}

#[test]
fn a_full_item_followed_by_another_kind_ends_the_value() {
    let full = vec![0x11; 255];
    let values = vec![(0x05, full), (0xFF, vec![]), (0x05, vec![0x22])];

    assert_eq!(read(&write(&values)), Ok(values));
}

#[test]
fn a_full_item_followed_by_the_same_kind_continues_the_value() {
    let mut body = vec![0x05, 255];
    body.extend([0x11; 255]);
    let alone = body.clone();
    body.extend([0x05, 1, 0x22]);
    let mut joined = vec![0x11; 255];
    joined.push(0x22);

    assert_eq!(read(&body), Ok(vec![(0x05, joined)]));

    let mut ended_by_an_empty_item = alone;
    ended_by_an_empty_item.extend([0x05, 0]);
    assert_eq!(
        read(&ended_by_an_empty_item),
        Ok(vec![(0x05, vec![0x11; 255])])
    );
}

#[test]
fn a_value_is_continued_only_by_the_item_right_after_a_full_one() {
    let mut body = vec![0x05, 255];
    body.extend([0x11; 255]);
    body.extend([0x05, 1, 0x22]);
    body.extend([0x05, 1, 0x33]);
    let mut joined = vec![0x11; 255];
    joined.push(0x22);

    assert_eq!(read(&body), Ok(vec![(0x05, joined), (0x05, vec![0x33])]));
}

#[test]
fn items_of_the_same_kind_that_are_not_full_stay_apart() {
    let body = [0x01, 3, b'a', b'b', b'c', 0x01, 2, b'd', b'e', 0x01, 0];

    assert_eq!(
        read(&body),
        Ok(vec![
            (0x01, b"abc".to_vec()),
            (0x01, b"de".to_vec()),
            (0x01, vec![])
        ])
    );
}

#[test]
fn the_first_value_of_a_kind_is_found_wherever_it_is() {
    let long = counting(384);
    let body = write(&[
        (0x06, vec![0x02]),
        (0x03, long.clone()),
        (0x02, b"salt".to_vec()),
        (0x03, vec![0xAA]),
    ]);
    let values = parse(&body).expect("完整的正文");

    assert_eq!(values.first(0x06), Some(vec![0x02]));
    assert_eq!(values.first(0x03), Some(long));
    assert_eq!(values.first(0x02), Some(b"salt".to_vec()));
    assert_eq!(values.first(0x99), None);
}

#[test]
fn a_body_cut_inside_an_item_is_refused() {
    assert_eq!(read(&[0x06]), Err(Truncated));
    assert_eq!(read(&[0x06, 0x04, 0x01, 0x02]), Err(Truncated));

    let body = write(&[
        (0x06, vec![0x03]),
        (0x03, vec![0xAA; 300]),
        (0xFF, vec![]),
        (0x04, b"proof".to_vec()),
    ]);
    let item_ends = [0, 3, 260, 307, 309, 316];
    assert_eq!(body.len(), 316);
    for cut in 0..=body.len() {
        assert_eq!(
            read(&body[..cut]).is_ok(),
            item_ends.contains(&cut),
            "在第 {cut} 字节处截断"
        );
    }
}

#[test]
fn thousands_of_full_items_join_into_one_value() {
    let mut body = Vec::new();
    for _ in 0..2000 {
        body.extend([0x03, 255]);
        body.extend([0x5A; 255]);
    }

    assert_eq!(read(&body), Ok(vec![(0x03, vec![0x5A; 2000 * 255])]));
}

fn below(rng: &mut Rng, bound: usize) -> usize {
    rng.below(bound as u64) as usize
}

/// 一段长度小于 `bound` 的随机字节。
fn noise(rng: &mut Rng, bound: usize) -> Vec<u8> {
    let len = below(rng, bound);
    rng.bytes(len)
}

/// 一批值，同类型的两个值之间若前一个恰好填满，则隔一项其他类型。
fn some_values(rng: &mut Rng) -> Vec<Value> {
    const LENGTHS: [usize; 9] = [0, 1, 3, 254, 255, 256, 510, 511, 765];
    let mut values: Vec<Value> = Vec::new();
    for _ in 0..below(rng, 8) {
        let kind = below(rng, 4) as u8;
        let len = LENGTHS[below(rng, LENGTHS.len())];
        let runs_on = values.last().is_some_and(|(last, value)| {
            *last == kind && !value.is_empty() && value.len().is_multiple_of(255)
        });
        if runs_on {
            values.push((0xFF, vec![]));
        }
        values.push((kind, rng.bytes(len)));
    }
    values
}

#[test]
fn whatever_is_written_is_read_back() {
    let mut rng = Rng::new(0x7176_0001);
    for _ in 0..2000 {
        let values = some_values(&mut rng);

        assert_eq!(read(&write(&values)), Ok(values));
    }
}

/// 按格式独立遍历一次：各项的终点恰好落在末尾才视为完整。
fn is_whole(body: &[u8]) -> bool {
    let mut at = 0;
    while at < body.len() {
        match body.get(at + 1) {
            Some(length) => at += 2 + usize::from(*length),
            None => return false,
        }
    }
    at == body.len()
}

#[test]
fn arbitrary_bytes_are_refused_or_read_and_what_is_read_writes_back_the_same() {
    let mut rng = Rng::new(0x7176_0002);
    let (mut whole, mut broken) = (0, 0);
    for _ in 0..4000 {
        let mut body = write(&some_values(&mut rng));
        match below(&mut rng, 4) {
            0 => body = noise(&mut rng, 64),
            1 => body.truncate(below(&mut rng, body.len() + 1)),
            2 if !body.is_empty() => {
                let at = below(&mut rng, body.len());
                body[at] = [0x00, 0xFF, below(&mut rng, 256) as u8][below(&mut rng, 3)];
            }
            _ => body.extend(noise(&mut rng, 8)),
        }

        match read(&body) {
            Ok(values) => {
                assert!(is_whole(&body));
                assert_eq!(read(&write(&values)), Ok(values));
                whole += 1;
            }
            Err(Truncated) => {
                assert!(!is_whole(&body));
                broken += 1;
            }
        }
    }
    assert!(whole > 400 && broken > 400, "完整 {whole}，截断 {broken}");
}
