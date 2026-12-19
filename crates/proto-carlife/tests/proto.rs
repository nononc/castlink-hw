//! 消息正文的编码：对照该编码的公开文档中的例子，以及任意的字节。

use box_sim::Rng;
use proto_carlife::proto::{Fields, Malformed, Value, Writer, MOST_FIELD};

fn parsed(body: &[u8]) -> Fields<'_> {
    Fields::parse(body).expect("正文合乎编码")
}

#[test]
fn the_documented_examples_are_written_and_read_back() {
    // 编号 1 的整数 150。
    let number = Writer::new().number(1, 150).finish();
    assert_eq!(&number[..], [0x08, 0x96, 0x01]);
    assert_eq!(parsed(&number).number(1), Some(150));

    // 编号 2 的文本 testing。
    let text = Writer::new().text(2, "testing").finish();
    assert_eq!(
        &text[..],
        [0x12, 0x07, b't', b'e', b's', b't', b'i', b'n', b'g']
    );
    assert_eq!(parsed(&text).text(2), Some("testing"));

    // 编号 3 的嵌套消息，其中是编号 1 的整数 150。
    let nested = Writer::new().bytes(3, &number).finish();
    assert_eq!(&nested[..], [0x1A, 0x03, 0x08, 0x96, 0x01]);
    let inner = parsed(&nested).bytes(3).expect("有嵌套的消息");
    assert_eq!(parsed(inner).number(1), Some(150));
}

#[test]
fn a_negative_number_takes_ten_bytes_and_reads_back_negative() {
    let body = Writer::new().int(1, -1).finish();
    let mut expected = vec![0x08];
    expected.extend([0xFF; 9]);
    expected.push(0x01);
    assert_eq!(&body[..], expected);

    let fields = parsed(&body);
    assert_eq!(fields.int(1), Some(-1));
    assert_eq!(fields.number(1), Some(u64::MAX));
    assert_eq!(fields.count(1), None, "负数不是不小于零的整数");

    for value in [i32::MIN, -7, 0, 7, i32::MAX] {
        let body = Writer::new().int(5, value).finish();
        assert_eq!(parsed(&body).int(5), Some(value));
    }
}

#[test]
fn a_count_is_a_number_that_fits_a_signed_thirty_two_bit_integer() {
    let of = |value: u64| {
        let body = Writer::new().number(1, value).finish();
        parsed(&body).count(1)
    };
    assert_eq!(of(0), Some(0));
    assert_eq!(of(0x7FFF_FFFF), Some(0x7FFF_FFFF));
    assert_eq!(of(0x8000_0000), None);
    assert_eq!(of(u64::from(u32::MAX) + 1), None);
}

#[test]
fn a_flag_is_any_number_other_than_zero() {
    for (value, flag) in [(0, false), (1, true), (2, true)] {
        let body = Writer::new().number(1, value).finish();
        assert_eq!(parsed(&body).flag(1), Some(flag));
    }
    assert_eq!(&Writer::new().flag(1, true).finish()[..], [0x08, 0x01]);
    assert_eq!(&Writer::new().flag(1, false).finish()[..], [0x08, 0x00]);
    assert_eq!(parsed(&[]).flag(1), None);
}

#[test]
fn a_field_given_twice_is_read_as_given_last_and_a_repeated_one_in_order() {
    let body = Writer::new()
        .number(1, 3)
        .bytes(2, b"a")
        .number(1, 4)
        .bytes(2, b"bc")
        .finish();
    let fields = parsed(&body);

    assert_eq!(fields.number(1), Some(4));
    assert_eq!(fields.bytes(2), Some(&b"bc"[..]));
    let each: Vec<&[u8]> = fields.each(2).collect();
    assert_eq!(each, [&b"a"[..], &b"bc"[..]]);
    let listed: Vec<(u32, Value<'_>)> = fields.iter().collect();
    assert_eq!(
        listed,
        [
            (1, Value::Number(3)),
            (2, Value::Bytes(b"a")),
            (1, Value::Number(4)),
            (2, Value::Bytes(b"bc")),
        ]
    );
}

#[test]
fn a_value_of_the_other_kind_under_the_same_number_is_not_mistaken() {
    let body = Writer::new().number(1, 9).bytes(2, b"x").finish();
    let fields = parsed(&body);
    assert_eq!(fields.bytes(1), None);
    assert_eq!(fields.text(1), None);
    assert_eq!(fields.number(2), None);
    assert_eq!(fields.number(3), None);
    assert_eq!(fields.each(3).count(), 0);
}

#[test]
fn text_that_is_not_utf8_is_absent_while_its_bytes_remain() {
    let body = Writer::new().bytes(1, &[0xFF, 0xFE]).finish();
    let fields = parsed(&body);
    assert_eq!(fields.text(1), None);
    assert_eq!(fields.bytes(1), Some(&[0xFF, 0xFE][..]));
}

#[test]
fn fixed_width_values_are_passed_over_and_what_follows_is_read() {
    // 编号 1 的 8 字节定长取值、编号 2 的 4 字节定长取值，然后是编号 3 的整数 5。
    let mut body = vec![0x09];
    body.extend([1, 2, 3, 4, 5, 6, 7, 8]);
    body.push(0x15);
    body.extend([9, 9, 9, 9]);
    body.extend([0x18, 0x05]);

    let fields = parsed(&body);
    assert_eq!(fields.number(3), Some(5));
    assert_eq!(fields.iter().count(), 1, "定长的取值不在被识别的字段之列");
}

#[test]
fn what_breaks_the_rules_of_the_encoding_is_refused() {
    let cases: [(&str, &[u8]); 11] = [
        ("编号为零", &[0x00, 0x01]),
        ("成组的字段的开头", &[0x0B]),
        ("成组的字段的结尾", &[0x0C]),
        ("未定义的种类 6", &[0x0E, 0x00]),
        ("未定义的种类 7", &[0x0F, 0x00]),
        ("整数在中途结束", &[0x08, 0x96]),
        ("长度超出正文的末尾", &[0x12, 0x03, b'a', b'b']),
        ("长度本身在中途结束", &[0x12, 0x80]),
        ("8 字节的定长取值不足", &[0x09, 1, 2, 3, 4, 5, 6, 7]),
        ("4 字节的定长取值不足", &[0x15, 1, 2, 3]),
        ("只有编号而没有取值", &[0x08]),
    ];
    for (what, body) in cases {
        assert_eq!(Fields::parse(body), Err(Malformed), "{what}");
    }
}

#[test]
fn a_varint_is_at_most_ten_bytes_and_its_tenth_holds_one_bit() {
    let mut longest = vec![0x08];
    longest.extend([0xFF; 9]);
    longest.push(0x01);
    assert_eq!(parsed(&longest).number(1), Some(u64::MAX));

    let mut overflowing = vec![0x08];
    overflowing.extend([0xFF; 9]);
    overflowing.push(0x02);
    assert_eq!(Fields::parse(&overflowing), Err(Malformed));

    let mut eleven = vec![0x08];
    eleven.extend([0x80; 10]);
    eleven.push(0x00);
    assert_eq!(Fields::parse(&eleven), Err(Malformed));
}

#[test]
fn a_field_number_beyond_the_range_is_neither_read_nor_written() {
    let largest = Writer::new().number(MOST_FIELD, 1).finish();
    assert_eq!(&largest[..], [0xF8, 0xFF, 0xFF, 0xFF, 0x0F, 0x01]);
    assert_eq!(parsed(&largest).number(MOST_FIELD), Some(1));

    // 编号 2^29：键的变长整数可以表示，但超出了编号的范围。
    assert_eq!(
        Fields::parse(&[0x80, 0x80, 0x80, 0x80, 0x10, 0x01]),
        Err(Malformed)
    );

    for number in [0, MOST_FIELD + 1, u32::MAX] {
        let written = Writer::new()
            .number(number, 1)
            .bytes(number, b"x")
            .text(number, "y")
            .finish();
        assert!(written.is_empty(), "{number}");
    }
}

#[test]
fn whatever_is_written_reads_back() {
    let mut rng = Rng::new(31);
    for _ in 0..300 {
        let mut writer = Writer::new();
        let mut expected = Vec::new();
        for _ in 0..rng.below(12) {
            let number = 1 + rng.below(u64::from(MOST_FIELD)) as u32;
            if rng.below(2) == 0 {
                let value = rng.next_u64() >> rng.below(64);
                writer = writer.number(number, value);
                expected.push((number, Ok(value)));
            } else {
                let len = rng.below(40) as usize;
                let value = rng.bytes(len);
                writer = writer.bytes(number, &value);
                expected.push((number, Err(value)));
            }
        }
        let body = writer.finish();
        let read: Vec<_> = parsed(&body)
            .iter()
            .map(|(number, value)| match value {
                Value::Number(value) => (number, Ok(value)),
                Value::Bytes(value) => (number, Err(value.to_vec())),
            })
            .collect();
        assert_eq!(read, expected);
    }
}

#[test]
fn arbitrary_bytes_are_refused_or_read_without_reaching_past_the_end() {
    let mut rng = Rng::new(37);
    let mut accepted = 0;
    for _ in 0..4000 {
        let len = rng.below(24) as usize;
        let body = rng.bytes(len);
        let Ok(fields) = Fields::parse(&body) else {
            continue;
        };
        accepted += 1;
        let mut held = 0;
        for (_, value) in fields.iter() {
            if let Value::Bytes(bytes) = value {
                held += bytes.len();
            }
        }
        assert!(held <= body.len());
        for number in 1..8 {
            let _ = (
                fields.number(number),
                fields.int(number),
                fields.count(number),
                fields.text(number),
                fields.each(number).count(),
            );
        }
    }
    assert!(
        accepted > 100,
        "任意的字节中应当有一部分合乎编码：{accepted}"
    );
}
