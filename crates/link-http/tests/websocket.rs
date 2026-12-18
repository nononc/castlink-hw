//! WebSocket 的握手与帧：握手的密钥与规范中的例子相符；合格的升级请求被认出，缺少任何一项的不被认出；
//! 规范中的各个例帧被读出；分片、夹在其间的控制帧、逐字节到达的帧被读出；不符合协议、超出上限的帧不予读取，
//! 此后不再读取；写出的帧读回后不变。

use box_sim::{sweep, Rng};
use bytes::Bytes;
use link_http::request::{Decoder as Reader, Request};
use link_http::websocket::{
    accept, header, masked, switching, upgrade, Decoder, Message, Opcode, Role, Violation,
};

/// 规范第 1.3 节的例子中的密钥。
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn request(text: &str) -> Request {
    let read = Reader::new().push(text.as_bytes());
    read.expect("请求合格").expect("请求到齐")
}

/// 一个合格的升级请求，其中的各行可以替换。
fn asking(replace: &[(&str, &str)]) -> Request {
    let mut text = format!(
        "GET /stream HTTP/1.1\r\nHost: 192.168.1.1\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    for (from, to) in replace {
        assert!(text.contains(from), "{from}");
        text = text.replace(from, to);
    }
    request(&text)
}

#[test]
fn the_accept_value_is_the_one_in_the_specification() {
    assert_eq!(accept(KEY), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    // 另一个密钥得出另一个取值；长度不是三的倍数的摘要以等号补齐。
    assert_eq!(
        accept("AAAAAAAAAAAAAAAAAAAAAA=="),
        "ICX+Yqv66kxgM0FcWaLWlFLwTAI="
    );
}

#[test]
fn a_well_formed_upgrade_request_is_recognised() {
    assert_eq!(upgrade(&asking(&[])), Some(KEY));
    // 头的取值不区分大小写；`Connection` 可以列出几项。
    let relaxed = asking(&[
        ("Upgrade: websocket", "Upgrade: WebSocket"),
        ("Connection: Upgrade", "Connection: keep-alive, upgrade"),
    ]);
    assert_eq!(upgrade(&relaxed), Some(KEY));
}

#[test]
fn a_request_missing_any_part_of_the_upgrade_is_not_recognised() {
    let lacking = [
        ("GET /stream", "POST /stream"),
        ("Upgrade: websocket\r\n", ""),
        ("Upgrade: websocket", "Upgrade: h2c"),
        ("Connection: Upgrade\r\n", ""),
        ("Connection: Upgrade", "Connection: keep-alive"),
        ("Sec-WebSocket-Version: 13\r\n", ""),
        ("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 8"),
        ("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n", ""),
        // 密钥的长度不符、末尾没有补齐、其中有字母表之外的字符。
        ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZQ"),
        ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZQAA"),
        ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25j*Q=="),
        ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZQ==AAAA"),
        ("dGhlIHNhbXBsZSBub25jZQ==", "dGhlIHNhbXBsZSBub25jZQAAAA=="),
    ];
    for (from, to) in lacking {
        assert_eq!(upgrade(&asking(&[(from, to)])), None, "{from} -> {to}");
    }
}

#[test]
fn the_answer_to_an_upgrade_carries_the_accept_value() {
    let expected = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                    Connection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
    assert_eq!(switching(KEY), expected.as_bytes());
}

/// 以 `role` 读出 `wire` 中的全部消息；出错时在其后给出原因。
fn read(role: Role, limit: usize, wire: &[u8]) -> (Vec<Message>, Option<Violation>) {
    let mut decoder = Decoder::new(role, limit);
    decoder.push(wire);
    let mut messages = Vec::new();
    loop {
        match decoder.take() {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => return (messages, None),
            Err(violation) => {
                assert_eq!(decoder.take(), Ok(None), "出错之后不再读取");
                assert_eq!(decoder.pending(), 0);
                return (messages, Some(violation));
            }
        }
    }
}

fn text(text: &str) -> Message {
    Message::Text(text.to_string())
}

#[test]
fn the_example_frames_of_the_specification_are_read() {
    // 规范第 5.7 节：不带掩码的文本、带掩码的文本、分为两片的文本、探询及其应答、256 字节的二进制。
    let plain = [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
    assert_eq!(read(Role::Client, 100, &plain), (vec![text("Hello")], None));

    let hidden = [
        0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58,
    ];
    assert_eq!(
        read(Role::Server, 100, &hidden),
        (vec![text("Hello")], None)
    );

    let pieces = [0x01, 0x03, 0x48, 0x65, 0x6c, 0x80, 0x02, 0x6c, 0x6f];
    assert_eq!(
        read(Role::Client, 100, &pieces),
        (vec![text("Hello")], None)
    );

    let ping = [0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
    let hello = Bytes::from_static(b"Hello");
    assert_eq!(
        read(Role::Client, 100, &ping),
        (vec![Message::Ping(hello.clone())], None)
    );
    let pong = [0x8a, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
    assert_eq!(
        read(Role::Client, 100, &pong),
        (vec![Message::Pong(hello)], None)
    );

    let mut medium = vec![0x82, 0x7E, 0x01, 0x00];
    medium.extend([7; 256]);
    assert_eq!(
        read(Role::Client, 256, &medium),
        (vec![Message::Binary(Bytes::from(vec![7; 256]))], None)
    );
    let mut large = vec![0x82, 0x7F, 0, 0, 0, 0, 0, 1, 0, 0];
    large.extend(vec![9; 65_536]);
    assert_eq!(
        read(Role::Client, 65_536, &large),
        (vec![Message::Binary(Bytes::from(vec![9; 65_536]))], None)
    );
}

#[test]
fn control_frames_between_the_pieces_of_a_message_are_read_at_once() {
    // 第一片、探询、后续的一片、对探询的应答、最后一片。
    let wire = [
        0x02, 0x01, 0xA1, 0x89, 0x01, 0x55, 0x00, 0x01, 0xA2, 0x8A, 0x01, 0x66, 0x80, 0x01, 0xA3,
    ];

    let (messages, violation) = read(Role::Client, 3, &wire);

    assert_eq!(violation, None);
    assert_eq!(
        messages,
        [
            Message::Ping(Bytes::from_static(&[0x55])),
            Message::Pong(Bytes::from_static(&[0x66])),
            Message::Binary(Bytes::from_static(&[0xA1, 0xA2, 0xA3])),
        ]
    );
}

#[test]
fn frames_arriving_a_byte_at_a_time_are_read_once_whole() {
    let wire = [
        masked(Opcode::Text, "你好".as_bytes(), [1, 2, 3, 4]),
        masked(Opcode::Binary, &[0; 300], [9, 8, 7, 6]),
        masked(Opcode::Ping, b"", [0; 4]),
    ]
    .concat();
    let mut decoder = Decoder::new(Role::Server, 300);
    let mut messages = Vec::new();

    for (index, byte) in wire.iter().enumerate() {
        decoder.push(&[*byte]);
        while let Some(message) = decoder.take().expect("帧合格") {
            messages.push((index, message));
        }
    }

    let ends = [11, 11 + 308, wire.len() - 1];
    assert_eq!(
        messages,
        [
            (ends[0], text("你好")),
            (ends[1], Message::Binary(Bytes::from(vec![0; 300]))),
            (ends[2], Message::Ping(Bytes::new())),
        ]
    );
    assert_eq!(decoder.pending(), 0);
}

#[test]
fn bytes_held_for_an_unfinished_message_are_counted() {
    let mut decoder = Decoder::new(Role::Client, 100);
    // 一条分片消息的第一片，以及下一帧的头两个字节。
    decoder.push(&[0x01, 0x03, 0x48, 0x65, 0x6c, 0x80, 0x02]);

    assert_eq!(decoder.take(), Ok(None));
    assert_eq!(decoder.pending(), 3 + 2);
}

#[test]
fn a_request_to_close_ends_the_reading() {
    let mut wire = vec![0x88, 0x02, 0x03, 0xE8];
    wire.extend([0x81, 0x01, 0x41]);
    let mut decoder = Decoder::new(Role::Client, 100);
    decoder.push(&wire);

    assert_eq!(decoder.take(), Ok(Some(Message::Close)));
    assert_eq!(decoder.take(), Ok(None), "其后的帧不再读取");
    decoder.push(&[0x81, 0x01, 0x41]);
    assert_eq!(decoder.take(), Ok(None));
    assert_eq!(decoder.pending(), 0);
}

#[test]
fn frames_that_break_the_protocol_are_refused() {
    let broken: [(&str, Role, &[u8]); 15] = [
        ("保留位不为零", Role::Client, &[0xC1, 0x00]),
        ("客户端的帧没有掩码", Role::Server, &[0x81, 0x00]),
        (
            "服务一侧的帧带有掩码",
            Role::Client,
            &[0x81, 0x80, 0, 0, 0, 0],
        ),
        ("控制帧分片", Role::Client, &[0x09, 0x00]),
        ("控制帧的正文过长", Role::Client, &[0x89, 0x7E, 0x00, 0x7E]),
        ("关闭的要求分片", Role::Client, &[0x08, 0x00]),
        ("关闭的要求过长", Role::Client, &[0x88, 0x7E, 0x00, 0x7E]),
        ("未知的种类", Role::Client, &[0x83, 0x00]),
        ("未知的控制帧", Role::Client, &[0x8B, 0x00]),
        ("没有分片在进行时的后续一片", Role::Client, &[0x80, 0x00]),
        (
            "分片尚未结束时的另一条消息",
            Role::Client,
            &[0x01, 0x00, 0x81, 0x00],
        ),
        (
            "两个字节的长度可以更短",
            Role::Client,
            &[0x82, 0x7E, 0x00, 0x7D],
        ),
        (
            "八个字节的长度可以更短",
            Role::Client,
            &[0x82, 0x7F, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF],
        ),
        (
            "八个字节的长度的最高位不为零",
            Role::Client,
            &[0x82, 0x7F, 0x80, 0, 0, 0, 0, 0, 0, 0],
        ),
        ("文本不是 UTF-8", Role::Client, &[0x81, 0x01, 0xFF]),
    ];
    for (what, role, wire) in broken {
        let expected = if what == "文本不是 UTF-8" {
            Violation::NotText
        } else {
            Violation::Protocol
        };
        assert_eq!(
            read(role, 1 << 20, wire),
            (vec![], Some(expected)),
            "{what}"
        );
    }
}

#[test]
fn lengths_right_at_the_boundaries_are_read() {
    // 控制帧的正文至多 125 字节：恰为 125 字节的被读出。
    let mut ping = vec![0x89, 0x7D];
    ping.extend([5; 125]);
    assert_eq!(
        read(Role::Client, 0, &ping),
        (vec![Message::Ping(Bytes::from(vec![5; 125]))], None)
    );

    // 126 字节是须以两个字节写出长度的最短的正文。
    let mut medium = vec![0x82, 0x7E, 0x00, 0x7E];
    medium.extend([6; 126]);
    assert_eq!(
        read(Role::Client, 126, &medium),
        (vec![Message::Binary(Bytes::from(vec![6; 126]))], None)
    );
}

#[test]
fn a_message_longer_than_the_limit_is_refused_before_it_arrives() {
    // 恰为上限的消息被读出。
    let fits = masked(Opcode::Binary, &[1; 10], [0; 4]);
    assert_eq!(read(Role::Server, 10, &fits).1, None);

    // 只有头到达即已拒绝：正文不必到达。
    let head = &masked(Opcode::Binary, &[1; 11], [0; 4])[..6];
    assert_eq!(
        read(Role::Server, 10, head),
        (vec![], Some(Violation::TooLarge))
    );

    // 各片合计超出上限。
    let pieces = [0x02, 0x06, 1, 2, 3, 4, 5, 6, 0x80, 0x05];
    assert_eq!(
        read(Role::Client, 10, &pieces),
        (vec![], Some(Violation::TooLarge))
    );

    // 四十位的长度：在地址为三十二位的设备上无法表示，在其他设备上超出上限。
    let huge = [0x82, 0x7F, 0, 0, 0x01, 0, 0, 0, 0, 0];
    assert_eq!(
        read(Role::Client, 1 << 20, &huge),
        (vec![], Some(Violation::TooLarge))
    );

    // 控制帧不计入消息的上限。
    let ping = [0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
    assert_eq!(read(Role::Client, 0, &ping).1, None);
}

#[test]
fn the_header_gives_the_length_in_the_shortest_form() {
    assert_eq!(header(Opcode::Text, 0), [0x81, 0x00].as_slice());
    assert_eq!(header(Opcode::Binary, 125), [0x82, 0x7D].as_slice());
    assert_eq!(
        header(Opcode::Binary, 126),
        [0x82, 0x7E, 0x00, 0x7E].as_slice()
    );
    assert_eq!(
        header(Opcode::Binary, 65_535),
        [0x82, 0x7E, 0xFF, 0xFF].as_slice()
    );
    assert_eq!(
        header(Opcode::Binary, 65_536),
        [0x82, 0x7F, 0, 0, 0, 0, 0, 1, 0, 0].as_slice()
    );
    assert_eq!(header(Opcode::Close, 0), [0x88, 0x00].as_slice());
    assert_eq!(header(Opcode::Ping, 0), [0x89, 0x00].as_slice());
    assert_eq!(header(Opcode::Pong, 3), [0x8A, 0x03].as_slice());
}

#[test]
fn whatever_is_written_reads_back_the_same_on_the_other_side() {
    sweep(100..120, |seed| {
        let mut rng = Rng::new(seed);
        let len = match seed % 4 {
            0 => rng.below(126) as usize,
            1 => 126 + rng.below(1000) as usize,
            2 => 65_536 + rng.below(100) as usize,
            _ => 0,
        };
        let payload: Vec<u8> = (0..len).map(|_| rng.below(256) as u8).collect();
        let key = [0; 4].map(|_: u8| rng.below(256) as u8);

        // 客户端写出、服务一侧读取。
        let wire = masked(Opcode::Binary, &payload, key);
        let expected = Message::Binary(Bytes::from(payload.clone()));
        assert_eq!(
            read(Role::Server, len, &wire),
            (vec![expected.clone()], None)
        );

        // 服务一侧写出、客户端读取：头与正文分别给出。
        let wire = [header(Opcode::Binary, len), Bytes::from(payload)].concat();
        assert_eq!(read(Role::Client, len, &wire), (vec![expected], None));
    });
}

#[test]
fn garbage_never_panics_and_ends_in_silence() {
    sweep(200..260, |seed| {
        let mut rng = Rng::new(seed);
        let len = rng.below(64) as usize;
        let wire: Vec<u8> = (0..len).map(|_| rng.below(256) as u8).collect();
        let role = if seed % 2 == 0 {
            Role::Server
        } else {
            Role::Client
        };

        let (_, violation) = read(role, 32, &wire);

        // 读取或者在某一处停下等待更多的字节，或者拒绝；两者均不 panic。
        let _ = violation;
    });
}
