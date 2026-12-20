//! 消息正文的编码：对照该编码的公开文档中的例子，以及任意的字节。

use box_sim::Rng;
use bytes::BytesMut;
use message_coding::{Fields, Malformed, Value, Writer, MOST_FIELD};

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
fn a_zigzag_number_alternates_between_the_signs() {
    // 公开文档中的对照：0、-1、1、-2、最大与最小的 32 位整数。
    let cases: [(i32, u64); 6] = [
        (0, 0),
        (-1, 1),
        (1, 2),
        (-2, 3),
        (i32::MAX, 4_294_967_294),
        (i32::MIN, 4_294_967_295),
    ];
    for (value, written) in cases {
        let body = Writer::new().sint(1, value).finish();
        assert_eq!(body, Writer::new().number(1, written).finish(), "{value}");
        assert_eq!(parsed(&body).sint(1), Some(value));
    }
    // 绝对值较小的负数只占一个字节，按补码写出时占十个字节。
    assert_eq!(&Writer::new().sint(1, -1).finish()[..], [0x08, 0x01]);
    // 只取低 32 位：高位上的内容不改变读出的取值。
    let wide = Writer::new().number(1, (7 << 32) | 3).finish();
    assert_eq!(parsed(&wide).sint(1), Some(-2));
    assert_eq!(parsed(&[]).sint(1), None);
}

#[test]
fn repeated_numbers_are_read_whether_written_one_by_one_or_packed() {
    // 公开文档中的例子：编号 4，成组写出的 3、270、86942。
    let packed = Writer::new().packed(4, [3, 270, 86_942]).finish();
    assert_eq!(
        &packed[..],
        [0x22, 0x06, 0x03, 0x8E, 0x02, 0x9E, 0xA7, 0x05]
    );
    let numbers = |body: &[u8]| parsed(body).numbers(4).collect::<Vec<_>>();
    assert_eq!(numbers(&packed), [3, 270, 86_942]);

    let single = Writer::new()
        .number(4, 3)
        .number(5, 9)
        .number(4, 270)
        .finish();
    assert_eq!(numbers(&single), [3, 270]);

    // 两种写法混用时，依出现的先后。
    let mixed = Writer::new()
        .number(4, 1)
        .packed(4, [2, 3])
        .number(4, 4)
        .packed(4, [])
        .packed(4, [5])
        .finish();
    assert_eq!(numbers(&mixed), [1, 2, 3, 4, 5]);

    // 成组的一段中不完整的整数及其后的字节不予读取；其后的字段仍然读取。
    let torn = Writer::new()
        .bytes(4, &[0x07, 0x80])
        .number(4, 8)
        .bytes(4, &[0x80])
        .bytes(4, &[0x80, 0x09])
        .finish();
    assert_eq!(numbers(&torn), [7, 8, 9 << 7]);

    assert_eq!(numbers(&[]), [] as [u64; 0]);
    assert_eq!(parsed(&packed).numbers(5).count(), 0);
}

#[test]
fn a_nested_message_is_written_as_its_bytes() {
    let inner = || Writer::new().number(1, 150).text(2, "x");
    let nested = Writer::new().message(3, inner()).finish();
    assert_eq!(nested, Writer::new().bytes(3, &inner().finish()).finish());
    let read = parsed(parsed(&nested).bytes(3).expect("有嵌套的消息"));
    assert_eq!((read.number(1), read.text(2)), (Some(150), Some("x")));

    // 编号不在允许的范围之内时，嵌套的消息与成组的整数均不写出。
    let refused = Writer::new()
        .message(0, inner())
        .packed(MOST_FIELD + 1, [1])
        .sint(0, 1)
        .finish();
    assert!(refused.is_empty());
}

#[test]
fn a_body_can_be_written_after_what_a_buffer_already_holds() {
    let inner = || Writer::new().number(1, 150);
    let alone = Writer::new()
        .number(1, 150)
        .text(2, "x")
        .message(3, inner())
        .packed(4, [1, 300])
        .finish();
    let mut buffer = BytesMut::from(&b"head"[..]);
    Writer::onto(&mut buffer)
        .number(1, 150)
        .text(2, "x")
        .message(3, inner())
        .packed(4, [1, 300]);
    assert_eq!(&buffer[..4], b"head");
    assert_eq!(buffer[4..], alone[..]);

    // 清空之后再次写出时沿用原有的内存。
    let place = buffer.as_ptr();
    buffer.clear();
    Writer::onto(&mut buffer).sint(1, -1).flag(2, true);
    assert_eq!(&buffer[..], [0x08, 0x01, 0x10, 0x01]);
    assert_eq!(buffer.as_ptr(), place);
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
                fields.sint(number),
                fields.count(number),
                fields.text(number),
                fields.each(number).count(),
            );
            let numbers: u64 = fields.numbers(number).map(|_| 1).sum();
            assert!(numbers <= body.len() as u64);
        }
    }
    assert!(
        accepted > 100,
        "任意的字节中应当有一部分合乎编码：{accepted}"
    );
}
