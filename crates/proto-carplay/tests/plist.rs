//! 二进制属性列表的读写。对照的字节由另一个实现写出（Python 标准库的 `plistlib`），不是由此处的实现写出后再读回。

mod support;

use std::collections::BTreeMap;
use support::hex;

use box_sim::Rng;
use bytes::Bytes;
use proto_carplay::plist::{parse, serialize, Error, Value, MAX_BYTES, MAX_DEPTH, MAX_NODES};

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

fn dict<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Dict(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

/// 只有一个标量的文件：8 字节的标识，该对象，1 字节的偏移表，尾部。
fn single(object: &[u8]) -> Vec<u8> {
    let mut file = b"bplist00".to_vec();
    file.extend(object);
    let table = file.len() as u64;
    file.push(8);
    file.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    file.extend(1u64.to_be_bytes());
    file.extend(0u64.to_be_bytes());
    file.extend(table.to_be_bytes());
    file
}

/// 另一个实现写出的字节，及其表示的值。相同的标量在这些例子中都只出现一次，因此此处写出的字节也应逐字节相同。
fn reference() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        ("真", Value::Bool(true), "62706c697374303009080000000000000101000000000000000100000000000000000000000000000009"),
        ("假", Value::Bool(false), "62706c697374303008080000000000000101000000000000000100000000000000000000000000000009"),
        ("零", Value::Integer(0), "62706c6973743030100008000000000000010100000000000000010000000000000000000000000000000a"),
        ("一个字节的最大值", Value::Integer(255), "62706c697374303010ff08000000000000010100000000000000010000000000000000000000000000000a"),
        ("两个字节的最小值", Value::Integer(256), "62706c697374303011010008000000000000010100000000000000010000000000000000000000000000000b"),
        ("两个字节的最大值", Value::Integer(65535), "62706c697374303011ffff08000000000000010100000000000000010000000000000000000000000000000b"),
        ("四个字节的最小值", Value::Integer(65536), "62706c6973743030120001000008000000000000010100000000000000010000000000000000000000000000000d"),
        ("四个字节的最大值", Value::Integer(0xFFFF_FFFF), "62706c697374303012ffffffff08000000000000010100000000000000010000000000000000000000000000000d"),
        ("八个字节的最小值", Value::Integer(1 << 32), "62706c6973743030130000000100000000080000000000000101000000000000000100000000000000000000000000000011"),
        ("负数", Value::Integer(-1), "62706c697374303013ffffffffffffffff080000000000000101000000000000000100000000000000000000000000000011"),
        ("有符号的最大值", Value::Integer(i64::MAX), "62706c6973743030137fffffffffffffff080000000000000101000000000000000100000000000000000000000000000011"),
        ("有符号数无法表示的最小值", Value::Unsigned(1 << 63), "62706c69737430301400000000000000008000000000000000080000000000000101000000000000000100000000000000000000000000000019"),
        ("无符号的最大值", Value::Unsigned(u64::MAX), "62706c6973743030140000000000000000ffffffffffffffff080000000000000101000000000000000100000000000000000000000000000019"),
        ("实数", Value::Real(1.5), "62706c6973743030233ff8000000000000080000000000000101000000000000000100000000000000000000000000000011"),
        ("纯英文的字符串", text("CarPlay"), "62706c697374303057436172506c6179080000000000000101000000000000000100000000000000000000000000000010"),
        ("带汉字的字符串", text("你好"), "62706c6973743030624f60597d08000000000000010100000000000000010000000000000000000000000000000d"),
        ("空字符串", text(""), "62706c697374303050080000000000000101000000000000000100000000000000000000000000000009"),
        ("十五个字符", text("abcdefghijklmno"), "62706c69737430305f100f6162636465666768696a6b6c6d6e6f08000000000000010100000000000000010000000000000000000000000000001a"),
        ("数据", Value::Data(Bytes::from_static(&[0, 1, 2, 0xFF])), "62706c697374303044000102ff08000000000000010100000000000000010000000000000000000000000000000d"),
        ("日期", Value::Date(1.0), "62706c6973743030333ff0000000000000080000000000000101000000000000000100000000000000000000000000000011"),
        ("编号", Value::Uid(7), "62706c6973743030800708000000000000010100000000000000010000000000000000000000000000000a"),
        ("空数组", Value::Array(Vec::new()), "62706c6973743030a0080000000000000101000000000000000100000000000000000000000000000009"),
        ("空字典", Value::Dict(BTreeMap::new()), "62706c6973743030d0080000000000000101000000000000000100000000000000000000000000000009"),
        (
            "数组",
            Value::Array(vec![Value::Integer(1), text("two"), Value::Real(3.0), Value::Bool(false)]),
            "62706c6973743030a40102030410015374776f23400800000000000008080d0f131c000000000000010100000000000000050000000000000000000000000000001d",
        ),
        (
            "嵌套数组与字典的字典",
            dict([
                ("type", Value::Integer(110)),
                (
                    "streams",
                    Value::Array(vec![dict([
                        ("streamConnectionID", Value::Unsigned((1 << 63) + 5)),
                        ("latencyMs", Value::Integer(75)),
                    ])]),
                ),
                ("name", text("box")),
            ]),
            "62706c6973743030d301020304050b546e616d655773747265616d73547479706553626f78a106d20708090a596c6174656e63794d735f101273747265616d436f6e6e656374696f6e4944104b1400000000000000008000000000000005106e080f141c2125272c364b4d5e0000000000000101000000000000000c00000000000000000000000000000060",
        ),
        (
            "二十项的数组",
            Value::Array((300..320).map(Value::Integer).collect()),
            "62706c6973743030af10140102030405060708090a0b0c0d0e0f101112131411012c11012d11012e11012f11013011013111013211013311013411013511013611013711013811013911013a11013b11013c11013d11013e11013f081f2225282b2e3134373a3d404346494c4f525558000000000000010100000000000000150000000000000000000000000000005b",
        ),
    ]
}

/// 其中具有该名称的一份的字节。
fn vector(name: &str) -> Vec<u8> {
    let (_, _, bytes) = reference()
        .into_iter()
        .find(|(known, _, _)| *known == name)
        .expect("存在该名称的一份");
    hex(bytes)
}

#[test]
fn what_another_implementation_wrote_is_read_as_the_values_it_wrote() {
    for (name, value, bytes) in reference() {
        assert_eq!(parse(&hex(bytes)), Ok(value), "{name}");
    }
}

#[test]
fn values_are_written_byte_for_byte_as_another_implementation_writes_them() {
    for (name, value, bytes) in reference() {
        assert_eq!(serialize(&value).as_deref(), Ok(&hex(bytes)[..]), "{name}");
    }
}

#[test]
fn an_object_referred_to_many_times_is_read_at_each_place() {
    // 另一个实现把相同的标量合并成一个对象：五项的数组只有三个对象。
    let shared = hex("62706c6973743030a501010102025473616d651001080e130000000000000101000000000000000300000000000000000000000000000015");

    assert_eq!(
        parse(&shared),
        Ok(Value::Array(vec![
            text("same"),
            text("same"),
            text("same"),
            Value::Integer(1),
            Value::Integer(1)
        ]))
    );
}

#[test]
fn a_sixteen_byte_integer_is_read_only_if_it_fits_in_sixty_four_bits() {
    let wide = |high: u64, low: u64| {
        let mut object = vec![0x14];
        object.extend(high.to_be_bytes());
        object.extend(low.to_be_bytes());
        parse(&single(&object))
    };

    // 高 8 字节全零：低 8 字节是无符号数。最高位为 1 时无法用有符号 64 位表示。
    assert_eq!(wide(0, 5), Ok(Value::Integer(5)));
    assert_eq!(wide(0, i64::MAX as u64), Ok(Value::Integer(i64::MAX)));
    assert_eq!(wide(0, 1 << 63), Ok(Value::Unsigned(1 << 63)));
    // 高 8 字节全一：表示负数，低 8 字节的最高位同样须为 1。
    assert_eq!(wide(u64::MAX, u64::MAX), Ok(Value::Integer(-1)));
    assert_eq!(wide(u64::MAX, 1 << 63), Ok(Value::Integer(i64::MIN)));
    assert_eq!(wide(u64::MAX, 5), Err(Error::Malformed));
    assert_eq!(wide(1, 0), Err(Error::Malformed));
    assert_eq!(wide(u64::MAX - 1, u64::MAX), Err(Error::Malformed));
}

#[test]
fn the_same_sixty_four_bits_come_out_of_either_way_of_writing_a_number() {
    let negative = parse(&single(&[0x13, 0x80, 0, 0, 0, 0, 0, 0, 5])).expect("8 字节的写法");
    let unsigned = parse(&vector("有符号数无法表示的最小值")).expect("16 字节的写法");

    assert_eq!(negative, Value::Integer(i64::MIN + 5));
    assert_eq!(negative.bits64(), Some((1 << 63) + 5));
    assert_eq!(unsigned.bits64(), Some(1 << 63));
    assert_eq!(text("5").bits64(), None);
    assert_eq!(Value::Real(5.0).bits64(), None);
}

#[test]
fn an_unsigned_number_is_packed_as_the_kind_that_reads_back_equal() {
    for value in [0, 1, i64::MAX as u64, 1 << 63, u64::MAX] {
        let packed = Value::uint64(value);

        assert_eq!(packed.bits64(), Some(value));
        let written = serialize(&packed).expect("可以序列化");
        assert_eq!(parse(&written), Ok(packed), "{value}");
    }
    assert_eq!(Value::uint64(7), Value::Integer(7));
    assert_eq!(Value::uint64(1 << 63), Value::Unsigned(1 << 63));
    // 置于无符号变体中的较小的数，写出的结果与整数相同。
    assert_eq!(
        serialize(&Value::Unsigned(300)),
        serialize(&Value::Integer(300))
    );
}

#[test]
fn a_four_byte_real_a_set_and_a_null_are_read_though_never_written() {
    assert_eq!(
        parse(&single(&[0x22, 0x3F, 0xC0, 0, 0])),
        Ok(Value::Real(1.5))
    );
    assert_eq!(parse(&single(&[0x00])), Ok(Value::Null));
    assert_eq!(parse(&single(&[0xC0])), Ok(Value::Array(Vec::new())));
    assert_eq!(serialize(&Value::Null).as_deref(), Ok(&single(&[0x00])[..]));
}

#[test]
fn a_number_of_references_is_written_as_wide_as_the_count_of_objects_needs() {
    // 数组本身加上各项：255 个对象时编号用一个字节，256 个时须用两个字节；偏移的宽度按偏移表的起点选取。
    for (items, ref_size) in [(254usize, 1u8), (255, 2), (65_534, 2), (65_535, 4)] {
        let value = Value::Array(vec![Value::Bool(true); items]);

        let written = serialize(&value).expect("可以序列化");

        let trailer = written.last_chunk::<32>().expect("有尾部");
        assert_eq!(trailer[7], ref_size, "{items} 项");
        assert_eq!(
            u64::from_be_bytes(trailer[8..16].try_into().unwrap()),
            items as u64 + 1
        );
        assert_eq!(parse(&written), Ok(value), "{items} 项");
    }
}

#[test]
fn an_offset_is_written_as_wide_as_the_start_of_the_offset_table_needs() {
    // 一个对象，其内容的长度使偏移表的起点超过 255：偏移用两个字节。
    for (len, offset_size) in [(244usize, 1u8), (245, 2)] {
        let value = Value::Data(Bytes::from(vec![7; len]));

        let written = serialize(&value).expect("可以序列化");

        let trailer = written.last_chunk::<32>().expect("有尾部");
        assert_eq!(trailer[6], offset_size, "{len} 字节的数据");
        assert_eq!(parse(&written), Ok(value));
    }
}

#[test]
fn an_offset_or_a_reference_nine_bytes_wide_is_refused_though_it_would_read() {
    // 偏移表的一项为九个字节：最高的一个字节移出之后恰为对象的起点。
    let mut file = b"bplist00".to_vec();
    file.push(0x09);
    file.extend([0, 0, 0, 0, 0, 0, 0, 0, 8]);
    file.extend([0, 0, 0, 0, 0, 0, 9, 1]);
    file.extend(1u64.to_be_bytes());
    file.extend(0u64.to_be_bytes());
    file.extend(9u64.to_be_bytes());

    assert_eq!(parse(&file), Err(Error::Malformed));
}

#[test]
fn what_is_written_reads_back_the_same_whatever_the_shape() {
    let mut rng = Rng::new(41);
    for _ in 0..300 {
        let value = arbitrary(&mut rng, 0);

        let written = serialize(&value).expect("可以序列化");

        assert_eq!(parse(&written), Ok(value));
    }
}

/// 任意的一个值。不生成非数的实数（它与自身不相等）。
fn arbitrary(rng: &mut Rng, depth: usize) -> Value {
    let leaf = depth >= 4;
    match rng.below(if leaf { 9 } else { 11 }) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => Value::Integer(rng.next_u64() as i64 >> rng.below(64)),
        3 => Value::uint64(rng.next_u64()),
        4 => Value::Real(f64::from(rng.below(1 << 20) as u32) / 7.0),
        5 => {
            let len = rng.below(40) as usize;
            // 其中一个字符位于基本平面之外，占两个 UTF-16 单元。
            let pool = ['a', 'Z', '0', ' ', '路', '\u{20000}', 'é'];
            text(
                &(0..len)
                    .map(|_| pool[rng.below(7) as usize])
                    .collect::<String>(),
            )
        }
        6 => {
            let len = rng.below(300) as usize;
            Value::Data(Bytes::from(rng.bytes(len)))
        }
        7 => Value::Date(f64::from(rng.below(1 << 30) as u32)),
        8 => Value::Uid(rng.next_u64() >> rng.below(64)),
        9 => Value::Array(
            (0..rng.below(6))
                .map(|_| arbitrary(rng, depth + 1))
                .collect(),
        ),
        _ => Value::Dict(
            (0..rng.below(6))
                .map(|n| (format!("key{n}"), arbitrary(rng, depth + 1)))
                .collect(),
        ),
    }
}

/// 逐层嵌套的数组，共 `depth` 层。
fn nested(depth: usize) -> Value {
    (1..depth).fold(Value::Array(Vec::new()), |inner, _| {
        Value::Array(vec![inner])
    })
}

#[test]
fn the_limits_are_fixed() {
    assert_eq!(MAX_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_DEPTH, 64);
    assert_eq!(MAX_NODES, 65_536);
}

#[test]
fn dictionaries_count_toward_the_depth_like_arrays() {
    let nested = |depth: usize| (1..depth).fold(dict([]), |inner, _| dict([("k", inner)]));
    let deepest = nested(MAX_DEPTH);
    let written = serialize(&deepest).expect("未超过上限时可以写出");
    assert_eq!(parse(&written), Ok(deepest));
    assert_eq!(serialize(&nested(MAX_DEPTH + 1)), Err(Error::TooDeep));

    // 值为其自身的字典：键是 "k"，值的编号是该字典自身的编号。
    let mut looped = b"bplist00".to_vec();
    looped.extend([0xD1, 0x01, 0x00, 0x51, b'k']);
    looped.extend([8, 11]);
    looped.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    looped.extend(2u64.to_be_bytes());
    looped.extend(0u64.to_be_bytes());
    looped.extend(13u64.to_be_bytes());
    assert_eq!(parse(&looped), Err(Error::TooDeep));
}

#[test]
fn nesting_up_to_the_limit_is_read_and_written_and_one_level_more_is_not() {
    let deepest = nested(MAX_DEPTH);
    let written = serialize(&deepest).expect("未超过上限时可以写出");
    assert_eq!(parse(&written), Ok(deepest));

    assert_eq!(serialize(&nested(MAX_DEPTH + 1)), Err(Error::TooDeep));

    // 引用自身的数组：展开没有终止。
    let mut looped = single(&[0xA1, 0x00]);
    assert_eq!(parse(&looped), Err(Error::TooDeep));
    // 由其他实现写出、比上限多一层的文件：同样不接受。
    looped.clear();
    looped.extend(b"bplist00");
    for level in 0..MAX_DEPTH as u8 {
        looped.extend([0xA1, level + 1]);
    }
    looped.push(0xA0);
    let table = looped.len() as u64;
    looped.extend((0..=MAX_DEPTH as u8).map(|level| 8 + 2 * level));
    looped.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    looped.extend((MAX_DEPTH as u64 + 1).to_be_bytes());
    looped.extend(0u64.to_be_bytes());
    looped.extend(table.to_be_bytes());
    assert_eq!(parse(&looped), Err(Error::TooDeep));
}

#[test]
fn a_few_bytes_that_unfold_into_a_flood_of_nodes_are_refused() {
    // 六层，每一层的数组把下一层引用十四次：十四的六次方个节点，文件不到两百字节。
    let mut file = b"bplist00".to_vec();
    let levels = 6u8;
    for level in 0..levels {
        file.push(0xAE);
        file.extend([level + 1; 14]);
    }
    file.push(0x09);
    let table = file.len() as u64;
    file.extend((0..=levels).map(|level| 8 + 15 * level));
    file.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    file.extend(u64::from(levels + 1).to_be_bytes());
    file.extend(0u64.to_be_bytes());
    file.extend(table.to_be_bytes());
    assert!(file.len() < 200);
    assert!(14usize.pow(6) > MAX_NODES);

    assert_eq!(parse(&file), Err(Error::TooLarge));
}

#[test]
fn as_many_nodes_as_the_limit_are_read_and_one_more_is_not() {
    let at_the_limit = Value::Array(vec![Value::Bool(true); MAX_NODES - 1]);
    let written = serialize(&at_the_limit).expect("可以序列化");
    assert_eq!(parse(&written), Ok(at_the_limit));

    let one_more = Value::Array(vec![Value::Bool(true); MAX_NODES]);
    let written = serialize(&one_more).expect("可以序列化");
    assert_eq!(parse(&written), Err(Error::TooLarge));
}

/// 一个数组把同一个对象引用 `times` 次的文件。`object` 是该对象的字节。
fn repeated(object: &[u8], times: u16) -> Vec<u8> {
    let mut file = b"bplist00".to_vec();
    file.extend([0xAF, 0x11]);
    file.extend(times.to_be_bytes());
    file.extend(std::iter::repeat_n(1u8, usize::from(times)));
    let shared = file.len() as u32;
    file.extend(object);
    let table = file.len() as u64;
    file.extend(8u32.to_be_bytes());
    file.extend(shared.to_be_bytes());
    file.extend([0, 0, 0, 0, 0, 0, 4, 1]);
    file.extend(2u64.to_be_bytes());
    file.extend(0u64.to_be_bytes());
    file.extend(table.to_be_bytes());
    file
}

/// 一个带个数的对象：标记字节、写成两字节整数的个数、内容。
fn counted(kind: u8, count: u16, content: &[u8]) -> Vec<u8> {
    let mut object = vec![kind | 0x0F, 0x11];
    object.extend(count.to_be_bytes());
    object.extend(content);
    object
}

#[test]
fn a_small_file_that_unfolds_into_a_flood_of_bytes_is_refused() {
    // 一段 64 KiB 的数据被引用六万次：文件不到 128 KiB，展开之后接近 4 GiB。
    let chunk = u16::MAX;
    let file = repeated(
        &counted(0x40, chunk, &vec![0x5A; usize::from(chunk)]),
        60_000,
    );
    assert!(file.len() < 128 * 1024);

    assert_eq!(parse(&file), Err(Error::TooLarge));
}

#[test]
fn as_many_bytes_as_the_limit_are_read_and_one_more_is_not() {
    let at_the_limit = Value::Data(Bytes::from(vec![7; MAX_BYTES]));
    let written = serialize(&at_the_limit).expect("可以序列化");
    assert_eq!(parse(&written), Ok(at_the_limit));

    let one_more = Value::Data(Bytes::from(vec![7; MAX_BYTES + 1]));
    let written = serialize(&one_more).expect("可以序列化");
    assert_eq!(parse(&written), Err(Error::TooLarge));
}

#[test]
fn text_and_data_referred_to_many_times_count_at_each_place() {
    // 每种对象在文件中占 32 KiB：恰好用尽上限的次数可以读出，多引用一次则不可。
    let size = 32 * 1024;
    let times = u16::try_from(MAX_BYTES / size).expect("次数可以容纳于两个字节");
    let objects = [
        counted(0x40, size as u16, &vec![1; size]),
        counted(0x50, size as u16, &vec![b'a'; size]),
        counted(0x60, (size / 2) as u16, &[0x4F, 0x60].repeat(size / 2)),
    ];
    for object in objects {
        let read = parse(&repeated(&object, times)).expect("可以读出");
        assert_eq!(
            read.as_array().map(<[Value]>::len),
            Some(usize::from(times))
        );
        assert_eq!(
            parse(&repeated(&object, times + 1)),
            Err(Error::TooLarge),
            "{:02x}",
            object[0]
        );
    }
}

#[test]
fn a_dictionary_key_that_is_not_a_string_is_refused() {
    // 字典：一个键（整数 1）、一个值（真）。
    let mut file = b"bplist00".to_vec();
    file.extend([0xD1, 0x01, 0x02, 0x10, 0x01, 0x09]);
    file.extend([8, 11, 13]);
    file.extend([0, 0, 0, 0, 0, 0, 1, 1]);
    file.extend(3u64.to_be_bytes());
    file.extend(0u64.to_be_bytes());
    file.extend(14u64.to_be_bytes());

    assert_eq!(parse(&file), Err(Error::Malformed));
}

#[test]
fn text_that_is_not_what_its_marker_says_is_refused() {
    // 标为纯英文的字符串中有一个最高位为 1 的字节。
    assert_eq!(parse(&single(&[0x51, 0xC3])), Err(Error::Malformed));
    // 不成对的代理项。
    assert_eq!(parse(&single(&[0x61, 0xD8, 0x00])), Err(Error::Malformed));
}

#[test]
fn a_file_too_short_with_another_heading_or_with_impossible_widths_is_refused() {
    let good = vector("真");
    assert_eq!(parse(&good), Ok(Value::Bool(true)));

    assert_eq!(parse(b""), Err(Error::Malformed));
    assert_eq!(parse(&good[..good.len() - 1]), Err(Error::Malformed));
    assert_eq!(parse(&good[1..]), Err(Error::Malformed));
    let mut heading = good.clone();
    heading[7] = b'1';
    assert_eq!(parse(&heading), Err(Error::Malformed));

    let trailer = good.len() - 32;
    for (at, value) in [(6, 0), (6, 9), (7, 0), (7, 9)] {
        let mut widths = good.clone();
        widths[trailer + at] = value;
        assert_eq!(
            parse(&widths),
            Err(Error::Malformed),
            "尾部第 {at} 个字节为 {value}"
        );
    }
}

#[test]
fn counts_tables_and_references_that_point_outside_the_file_are_refused() {
    let good = vector("数组");
    let trailer = good.len() - 32;
    let with = |at: usize, value: u64| {
        let mut file = good.clone();
        file[trailer + at..trailer + at + 8].copy_from_slice(&value.to_be_bytes());
        parse(&file)
    };

    // 对象个数：零、多于整份文件的字节数。
    assert_eq!(with(8, 0), Err(Error::Malformed));
    assert_eq!(with(8, good.len() as u64 + 1), Err(Error::Malformed));
    // 顶层对象的编号不在对象之内。
    assert_eq!(with(16, 5), Err(Error::Malformed));
    // 偏移表：起点位于标识之内、表尾越过尾部、起点加表长溢出。
    assert_eq!(with(24, 7), Err(Error::Malformed));
    assert_eq!(with(24, trailer as u64 - 4), Err(Error::Malformed));
    assert_eq!(with(24, u64::MAX - 2), Err(Error::Malformed));

    // 数组中的一个编号超出对象个数。
    let mut reference = good.clone();
    reference[9] = 9;
    assert_eq!(parse(&reference), Err(Error::Malformed));
    // 偏移表中的一个偏移指向尾部之内、指向标识之内。
    for offset in [trailer as u8, 3] {
        let mut file = good.clone();
        file[trailer - 5] = offset;
        assert_eq!(parse(&file), Err(Error::Malformed), "偏移 {offset}");
    }
}

#[test]
fn contents_that_run_past_the_end_and_markers_that_are_not_known_are_refused() {
    let refused: [&[u8]; 14] = [
        // 无法识别的简单值、无法识别的种类。
        &[0x01],
        &[0x0F],
        &[0x70],
        &[0xB0],
        &[0xE0],
        // 整数与实数的宽度。
        &[0x15, 0],
        &[0x21, 0, 0],
        &[0x24, 0],
        // 内容长于文件的剩余部分。
        &[0x13, 0, 0],
        &[0x45, 1, 2],
        &[0x53, b'a'],
        &[0x62, 0, b'a'],
        &[0x33, 0, 0],
        // 个数写在其后，而其后不是整数。
        &[0x5F, 0x50],
    ];

    for object in refused {
        assert_eq!(
            parse(&single(object)),
            Err(Error::Malformed),
            "{object:02x?}"
        );
    }
    // 个数写在其后，而其后不是整数，即使其后的字节可以构成一段文字。
    assert_eq!(
        parse(&single(&[0x5F, 0x50, 0x01, b'a'])),
        Err(Error::Malformed)
    );
    // 个数写成十六个字节的整数，即使其值可以表示。
    let mut wide_count = vec![0x4F, 0x14];
    wide_count.extend([0; 15]);
    wide_count.extend([0x01, 0xAA]);
    assert_eq!(parse(&single(&wide_count)), Err(Error::Malformed));
    // 两个字节的实数，即使其后足够八个字节。
    assert_eq!(
        parse(&single(&[0x21, 0, 0, 0, 0, 0, 0, 0, 0])),
        Err(Error::Malformed)
    );
    // 个数写在其后：宽度无法识别、个数超过整份文件所能容纳的数量、数组的编号超出范围。
    assert_eq!(parse(&single(&[0x4F, 0x14, 0])), Err(Error::Malformed));
    assert_eq!(
        parse(&single(&[0x4F, 0x11, 0xFF, 0xFF])),
        Err(Error::Malformed)
    );
    assert_eq!(parse(&single(&[0xA5, 0, 0])), Err(Error::Malformed));
    assert_eq!(parse(&single(&[0xD3, 0, 0, 0, 0])), Err(Error::Malformed));
    // 编号的宽度超过八个字节。
    assert_eq!(
        parse(&single(&[0x88, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
        Err(Error::Malformed)
    );
    assert_eq!(
        parse(&single(&[0x87, 0, 0, 0, 0, 0, 0, 0, 9])),
        Ok(Value::Uid(9))
    );
}

#[test]
fn no_bytes_bring_the_reader_down() {
    let mut rng = Rng::new(43);
    let seeds: Vec<Vec<u8>> = reference().iter().map(|(_, _, bytes)| hex(bytes)).collect();
    for round in 0..20_000 {
        let mut file = if round % 4 == 0 {
            let len = rng.below(120) as usize;
            rng.bytes(len)
        } else {
            seeds[rng.below(seeds.len() as u64) as usize].clone()
        };
        for _ in 0..rng.below(4) {
            if file.is_empty() {
                break;
            }
            let at = rng.below(file.len() as u64) as usize;
            file[at] = rng.below(256) as u8;
        }
        if let Ok(value) = parse(&file) {
            // 能够读出的值，写出后再读回仍是同一个值（非数的实数除外：它与自身不相等）。
            if let Ok(written) = serialize(&value) {
                let again = parse(&written).expect("此处写出的内容可以读回");
                assert!(again == value || value != value);
            }
        }
    }
}

#[test]
fn values_are_put_together_and_looked_into_without_matching_by_hand() {
    let value = Value::dict([
        ("name", Value::string("box")),
        ("count", Value::integer(7u8)),
        (
            "items",
            Value::Array(vec![Value::integer(-1), Value::Bool(true)]),
        ),
    ]);

    assert_eq!(
        value,
        Value::Dict(BTreeMap::from([
            ("name".to_string(), Value::String("box".to_string())),
            ("count".to_string(), Value::Integer(7)),
            (
                "items".to_string(),
                Value::Array(vec![Value::Integer(-1), Value::Bool(true)])
            ),
        ]))
    );
    assert_eq!(value.get("name").and_then(Value::as_str), Some("box"));
    assert_eq!(value.get("count").and_then(Value::as_i64), Some(7));
    assert_eq!(
        value.get("items").and_then(Value::as_array),
        Some([Value::Integer(-1), Value::Bool(true)].as_slice())
    );
    assert_eq!(value.get("missing"), None);
}

#[test]
fn looking_into_a_value_of_another_kind_gives_nothing() {
    let text = Value::string("text");
    let number = Value::integer(3);
    let list = Value::Array(vec![]);
    let table = Value::dict([]);

    assert_eq!(text.get("key"), None);
    assert_eq!(list.get("key"), None);
    assert_eq!(number.as_str(), None);
    assert_eq!(table.as_str(), None);
    assert_eq!(text.as_i64(), None);
    assert_eq!(Value::Unsigned(u64::MAX).as_i64(), None);
    assert_eq!(text.as_array(), None);
    assert_eq!(table.as_array(), None);
}
