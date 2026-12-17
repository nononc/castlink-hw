//! 域名与报文的读写：线上的字节、名称的压缩、对端发来的任意字节。

use std::net::Ipv4Addr;

use box_sim::Rng;
use link_mdns::message::{kind, Data, Message, Question, Record, MOST_DATA, MOST_ENTRIES};
use link_mdns::name::{Name, MAX_LABEL, MAX_NAME};

fn name(text: &str) -> Name {
    Name::parse(text).expect("可以写成域名")
}

fn question(text: &str, kind: u16) -> Question {
    Question {
        name: name(text),
        kind,
        unicast: false,
    }
}

fn pointer(owner: &str, target: &str, ttl: u32) -> Record {
    Record {
        name: name(owner),
        flush: false,
        ttl,
        data: Data::Ptr(name(target)),
    }
}

fn address(owner: &str, address: [u8; 4], ttl: u32) -> Record {
    Record {
        name: name(owner),
        flush: true,
        ttl,
        data: Data::A(Ipv4Addr::from(address)),
    }
}

/// 一份应答：一条指向实例的 PTR，附带主机的地址。
fn answer() -> Message {
    Message {
        response: true,
        authoritative: true,
        answers: vec![pointer("_x._tcp.local", "A._x._tcp.local", 4500)],
        additionals: vec![address("h.local", [192, 0, 2, 1], 120)],
        ..Message::default()
    }
}

/// [`answer`] 在线上的字节：第二次出现的名称及其后缀以指针代替。
const ANSWER: &[u8] = &[
    0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 头部
    0x02, b'_', b'x', 0x04, b'_', b't', b'c', b'p', 0x05, b'l', b'o', b'c', b'a', b'l', 0x00, 0x00,
    0x0C, 0x00, 0x01, 0x00, 0x00, 0x11, 0x94, 0x00,
    0x04, // PTR，因特网，4500 秒，4 字节
    0x01, b'A', 0xC0, 0x0C, // 「A」之后指向位置 12 的 `_x._tcp.local`
    0x01, b'h', 0xC0, 0x14, // 「h」之后指向位置 20 的 `local`
    0x00, 0x01, 0x80, 0x01, 0x00, 0x00, 0x00, 0x78, 0x00,
    0x04, // A，带丢弃缓存的标志，120 秒
    192, 0, 2, 1,
];

#[test]
fn a_question_is_written_as_the_header_the_name_the_kind_and_the_class() {
    let asked = Message {
        id: 0x1234,
        questions: vec![
            question("_airplay._tcp.local", kind::PTR),
            Question {
                unicast: true,
                ..question("local", kind::ANY)
            },
        ],
        ..Message::default()
    };

    let wire = [
        &[
            0x12, 0x34, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ][..],
        b"\x08_airplay\x04_tcp\x05local\x00",
        &[0x00, 0x0C, 0x00, 0x01],
        // 第二个问题的名称是第一个的后缀，位于位置 26；类别的最高位表示希望以单播应答。
        &[0xC0, 0x1A, 0x00, 0xFF, 0x80, 0x01],
    ]
    .concat();
    assert_eq!(asked.encode(), wire);
    assert_eq!(Message::parse(&wire), Some(asked));
}

#[test]
fn a_name_seen_before_is_written_as_a_pointer_and_read_back_through_it() {
    assert_eq!(answer().encode(), ANSWER);
    assert_eq!(Message::parse(ANSWER), Some(answer()));
}

#[test]
fn every_kind_of_record_reads_back_as_it_was_written() {
    let service = name("_airplay._tcp.local");
    let instance = service
        .under("Front Screen. 前排".as_bytes())
        .expect("可以写成域名");
    let records = [
        pointer("_services._dns-sd._udp.local", "_airplay._tcp.local", 4500),
        Record {
            name: service.clone(),
            flush: false,
            ttl: 4500,
            data: Data::Ptr(instance.clone()),
        },
        Record {
            name: instance.clone(),
            flush: true,
            ttl: 120,
            data: Data::Srv {
                priority: 1,
                weight: 2,
                port: 7000,
                target: name("box.local"),
            },
        },
        Record {
            name: instance.clone(),
            flush: true,
            ttl: 4500,
            data: Data::Txt(vec![
                b"deviceid=02:00:5E:10:00:01".to_vec(),
                b"flags=0x4".to_vec(),
            ]),
        },
        address("box.local", [192, 0, 2, 7], 120),
        Record {
            name: name("box.local"),
            flush: false,
            ttl: 7,
            data: Data::Other {
                kind: 47,
                bytes: vec![0xC0, 0x0C, 0x00, 0x01, 0x40],
            },
        },
    ];
    let message = Message {
        id: 9,
        response: true,
        authoritative: true,
        truncated: true,
        questions: vec![question("_airplay._tcp.local", kind::PTR)],
        answers: records[..2].to_vec(),
        authorities: records[2..3].to_vec(),
        additionals: records[3..].to_vec(),
    };

    let wire = message.encode();

    assert_eq!(Message::parse(&wire), Some(message));
    // 名称反复出现，压缩之后的报文短于各条记录各自写出全名时的长度。
    assert!(wire.len() < 330, "{} 字节", wire.len());
}

#[test]
fn text_with_no_strings_is_written_as_one_empty_string() {
    let empty = |strings| Message {
        response: true,
        answers: vec![Record {
            name: name("a.local"),
            flush: false,
            ttl: 1,
            data: Data::Txt(strings),
        }],
        ..Message::default()
    };

    let wire = empty(Vec::new()).encode();

    assert_eq!(wire[wire.len() - 3..], [0x00, 0x01, 0x00]);
    assert_eq!(Message::parse(&wire), Some(empty(vec![Vec::new()])));
    assert_eq!(empty(vec![Vec::new()]).encode(), wire);

    // 数据长度为零的文字记录读出时同样按只有空的一段计。
    let mut bare = wire[..wire.len() - 1].to_vec();
    let end = bare.len();
    bare[end - 2..].copy_from_slice(&[0x00, 0x00]);
    assert_eq!(Message::parse(&bare), Some(empty(vec![Vec::new()])));
}

#[test]
fn what_does_not_fit_is_left_out_when_writing() {
    let holding = |data: Data| Message {
        response: true,
        answers: vec![Record {
            name: name("a.local"),
            flush: false,
            ttl: 1,
            data,
        }],
        ..Message::default()
    };
    let written = |data: Data| Message::parse(&holding(data).encode()).expect("可以读取");

    // 一段文字至多 255 字节。
    let long = Data::Txt(vec![vec![b'x'; 300], b"y".to_vec()]);
    let cut = Data::Txt(vec![vec![b'x'; 255], b"y".to_vec()]);
    assert_eq!(written(long), holding(cut));
    // 一条记录的数据至多 65535 字节：255 段各 255 字节的文字连同长度共 65280 字节，再多一段即无法容纳。
    let many = |count: usize| Data::Txt(vec![vec![b'x'; 255]; count]);
    assert_eq!(written(many(255)), holding(many(255)));
    assert_eq!(written(many(258)), holding(many(255)));
    let other = |length: usize| Data::Other {
        kind: 99,
        bytes: vec![7; length],
    };
    assert_eq!(written(other(MOST_DATA)), holding(other(MOST_DATA)));
    let cut = holding(other(MOST_DATA)).encode();
    assert_eq!(holding(other(MOST_DATA + 5)).encode(), cut);

    // 各部分至多 65535 条：第一个问题 13 个字节，其后各个问题的名称以指针代替，各 6 个字节。
    let asking = |count: usize| Message {
        questions: vec![question("a.local", kind::A); count],
        ..Message::default()
    };
    let wire = asking(65_540).encode();
    assert_eq!(wire[4..6], [0xFF, 0xFF]);
    assert_eq!(wire.len(), 12 + 13 + 65_534 * 6);
    assert_eq!(wire, asking(65_535).encode());
    let answering = |count: usize| Message {
        additionals: vec![address("a.local", [192, 0, 2, 1], 120); count],
        ..Message::default()
    };
    let wire = answering(65_540).encode();
    assert_eq!(wire[10..12], [0xFF, 0xFF]);
    assert_eq!(wire, answering(65_535).encode());
}

#[test]
fn a_name_written_beyond_the_reach_of_a_pointer_is_written_in_full_each_time() {
    // 指针中的位置只有 14 位：写在 0x4000 之后的名称无法被指向。
    let filler = Record {
        name: name("a.local"),
        flush: false,
        ttl: 1,
        data: Data::Other {
            kind: 99,
            bytes: vec![0; 0x4000],
        },
    };
    let far = address("far.example", [192, 0, 2, 1], 120);
    let message = Message {
        response: true,
        answers: vec![filler, far.clone(), far],
        ..Message::default()
    };

    let wire = message.encode();

    let full = b"\x03far\x07example\x00";
    let written = wire.windows(full.len()).filter(|window| window == full);
    assert_eq!(written.count(), 2);
    assert_eq!(Message::parse(&wire), Some(message));
}

#[test]
fn names_compare_without_regard_to_the_case_of_letters() {
    assert_eq!(name("_AirPlay._TCP.Local"), name("_airplay._tcp.local"));
    assert_ne!(name("_airplay._tcp.local"), name("_airplay._udp.local"));
    assert_ne!(name("a.local"), name("local"));
    // 一方是另一方开头的若干段。
    assert_ne!(name("a.b"), name("a.b.c"));
    assert_ne!(name("a.b.c"), name("a.b"));
    assert_eq!(name("Box.local").text(), "Box.local");
    let nested = name("a.b.local");
    let labels: Vec<&[u8]> = nested.labels().collect();
    assert_eq!(labels, [&b"a"[..], b"b", b"local"]);
}

#[test]
fn a_name_has_labels_of_one_to_sixty_three_bytes_and_at_most_255_bytes_in_all() {
    let label = |len: usize| "x".repeat(len);

    assert!(Name::parse(&label(MAX_LABEL)).is_some());
    assert!(Name::parse(&label(MAX_LABEL + 1)).is_none());
    assert!(Name::parse("a..local").is_none());
    assert!(Name::parse("").is_none());

    // 三段 63 字节加一段 61 字节：4 × 1 + 63 × 3 + 61 + 1 = 255。
    let longest = [label(63), label(63), label(63), label(61)].join(".");
    let longest = Name::parse(&longest).expect("恰好 255 字节");
    assert!(longest.under(b"y").is_none());
    let shorter = [label(63), label(63), label(63), label(59)].join(".");
    assert!(name(&shorter).under(b"y").is_some());
    assert_eq!(MAX_NAME, 255);
}

#[test]
fn a_message_cut_short_anywhere_is_not_read() {
    for wire in [ANSWER.to_vec(), answer_and_question()] {
        assert!(Message::parse(&wire).is_some());
        for length in 0..wire.len() {
            assert_eq!(
                Message::parse(&wire[..length]),
                None,
                "只有 {length} 个字节"
            );
        }
    }
}

/// 一个问题加两条应答。
fn answer_and_question() -> Vec<u8> {
    let message = Message {
        questions: vec![question("_x._tcp.local", kind::PTR)],
        answers: vec![
            pointer("_x._tcp.local", "A._x._tcp.local", 4500),
            address("h.local", [192, 0, 2, 1], 120),
        ],
        ..Message::default()
    };
    message.encode()
}

/// 头部之后只有一个问题的报文，问题的名称由 `name` 给出。
fn asking(name: &[u8]) -> Vec<u8> {
    let header = [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    [&header[..], name, &[0x00, 0x0C, 0x00, 0x01]].concat()
}

#[test]
fn names_that_point_at_themselves_or_ahead_or_are_misshapen_are_not_read() {
    assert!(Message::parse(&asking(b"\x01a\x00")).is_some());

    // 长度字节的最高两位只有一位为 1：其后即使有足够的字节，也不是一段。
    let marked = |first: u8| [&[first][..], &vec![b'a'; usize::from(first)], &[0x00]].concat();
    let refused: [(&str, &[u8]); 6] = [
        ("指针指向自身", &[0xC0, 0x0C]),
        ("指针指向更靠后的位置", &[0xC0, 0x10, 0x01, b'a', 0x00]),
        ("一段之后的指针指回该段", &[0x01, b'a', 0xC0, 0x0C]),
        ("长度字节的最高两位是 01", &marked(0x40)),
        ("长度字节的最高两位是 10", &marked(0x80)),
        ("一段越出报文", &[0x3F, b'a']),
    ];
    for (why, name) in refused {
        assert_eq!(Message::parse(&asking(name)), None, "{why}");
    }

    // 各段相加超出 255 字节的名称。
    let long: Vec<u8> = (0..5)
        .flat_map(|_| [&[63][..], &[b'x'; 63]].concat())
        .chain([0])
        .collect();
    assert_eq!(Message::parse(&asking(&long)), None);
}

#[test]
fn counts_the_message_cannot_back_and_more_entries_than_the_limit_are_refused() {
    // 头部声称有 65535 个问题，其后没有任何内容。
    let claimed = [0, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0];
    assert_eq!(Message::parse(&claimed), None);

    let asking = |count: usize| Message {
        questions: (0..count).map(|_| question("a.local", kind::A)).collect(),
        ..Message::default()
    };
    assert!(Message::parse(&asking(MOST_ENTRIES).encode()).is_some());
    assert_eq!(Message::parse(&asking(MOST_ENTRIES + 1).encode()), None);
}

#[test]
fn entries_of_another_class_are_left_out_and_data_of_the_wrong_shape_is_refused() {
    let header = |questions: u8, answers: u8| [0, 0, 0x84, 0, 0, questions, 0, answers, 0, 0, 0, 0];
    let entry = |class: [u8; 2], data: &[u8]| {
        let length = [0, data.len() as u8];
        [
            b"\x01a\x00",
            &[0x00, 0x01][..],
            &class,
            &[0, 0, 0, 9],
            &length,
            data,
        ]
        .concat()
    };

    // 类别为 3 的记录与本机无关：略去，其后的记录仍被采用。
    let wire = [
        &header(0, 2)[..],
        &entry([0x00, 0x03], &[1, 2, 3, 4]),
        &entry([0x00, 0x01], &[5, 6, 7, 8]),
    ]
    .concat();
    let read = Message::parse(&wire).expect("可以读取");
    assert_eq!(read.answers.len(), 1);
    assert_eq!(read.answers[0].data, Data::A(Ipv4Addr::new(5, 6, 7, 8)));

    // 问题的类别可以是任意类别（255）；其他类别的问题略去。
    let asked = |class: [u8; 2]| [&header(1, 0)[..], b"\x01a\x00", &[0x00, 0x01], &class].concat();
    let read = |class| {
        Message::parse(&asked(class))
            .expect("可以读取")
            .questions
            .len()
    };
    assert_eq!(
        [read([0, 1]), read([0, 255]), read([0x80, 1]), read([0, 3])],
        [1, 1, 1, 0]
    );

    // 地址不是四个字节。
    let wire = [&header(0, 1)[..], &entry([0x00, 0x01], &[1, 2, 3])].concat();
    assert_eq!(Message::parse(&wire), None);
    // 文字中一段的长度越出数据。
    let text = [
        b"\x01a\x00",
        &[0x00, 0x10, 0x00, 0x01, 0, 0, 0, 9, 0, 2, 5, b'x'][..],
    ]
    .concat();
    assert_eq!(Message::parse(&[&header(0, 1)[..], &text].concat()), None);
    // 指向的名称之后还有多余的字节。
    let ptr = [
        b"\x01a\x00",
        &[0x00, 0x0C, 0x00, 0x01, 0, 0, 0, 9, 0, 4, 1, b'b', 0, 0][..],
    ]
    .concat();
    assert_eq!(Message::parse(&[&header(0, 1)[..], &ptr].concat()), None);
}

#[test]
fn whatever_bytes_arrive_reading_them_does_not_panic_and_what_is_read_can_be_written_again() {
    let mut rng = Rng::new(3);
    let valid = [ANSWER.to_vec(), answer_and_question()];
    let mut read = 0;
    for round in 0..40_000 {
        let bytes = if round % 2 == 0 {
            let len = rng.below(120) as usize;
            rng.bytes(len)
        } else {
            // 合格的报文改动若干字节。
            let mut bytes = valid[rng.below(2) as usize].clone();
            for _ in 0..=rng.below(3) {
                let at = rng.below(bytes.len() as u64) as usize;
                bytes[at] = rng.below(256) as u8;
            }
            bytes
        };
        if let Some(message) = Message::parse(&bytes) {
            read += 1;
            // 读出的报文写出之后读回，内容不变。
            assert_eq!(Message::parse(&message.encode()), Some(message));
        }
    }
    assert!(read > 1_000, "只读出 {read} 份");
}
