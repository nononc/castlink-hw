//! 控制面报文的读写：请求与应答的字节、分段到达、各种格式不符的头部。

use box_sim::Rng;
use bytes::{Bytes, BytesMut};
use proto_carplay::rtsp::{
    encode_request, encode_response, Decoder, Error, Headers, Message, Request, Response, Version,
    MAX_BODY, MAX_HEAD,
};

fn headers<const N: usize>(pairs: [(&str, &str); N]) -> Headers {
    let mut headers = Headers::new();
    for (name, value) in pairs {
        headers.add(name, value);
    }
    headers
}

fn request(method: &str, uri: &str, headers: Headers, body: &'static [u8]) -> Request {
    Request {
        method: method.to_string(),
        uri: uri.to_string(),
        headers,
        body: Bytes::from_static(body),
        version: Version::Rtsp,
    }
}

fn response(status: u16, reason: &str, headers: Headers, body: &'static [u8]) -> Response {
    Response {
        status,
        reason: reason.to_string(),
        headers,
        body: Bytes::from_static(body),
        version: Version::Rtsp,
    }
}

fn written(response: &Response) -> String {
    let mut out = BytesMut::new();
    encode_response(response, &mut out);
    String::from_utf8(out.to_vec()).expect("这些应答均为文字")
}

fn asked(request: &Request) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode_request(request, &mut out);
    out.to_vec()
}

/// 把一段字节一次送入，读取一条请求。
fn read(bytes: &[u8]) -> Result<Option<Request>, Error> {
    let mut decoder = Decoder::new();
    decoder.push(bytes);
    decoder.poll_request()
}

fn read_response(bytes: &[u8]) -> Result<Option<Response>, Error> {
    let mut decoder = Decoder::new();
    decoder.push(bytes);
    decoder.poll_response()
}

#[test]
fn the_limits_are_fixed() {
    assert_eq!(MAX_HEAD, 64 * 1024);
    assert_eq!(MAX_BODY, 4 * 1024 * 1024);
}

#[test]
fn a_request_as_a_phone_sends_it_is_read() {
    let read = read(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n").expect("可以解析");

    assert_eq!(
        read,
        Some(request("OPTIONS", "*", headers([("CSeq", "1")]), b""))
    );
    assert_eq!(read.expect("有一条").headers.cseq(), Some(1));
}

#[test]
fn a_request_with_a_body_comes_back_from_its_bytes() {
    let setup = request(
        "SETUP",
        "rtsp://10.0.0.1/stream",
        headers([
            ("CSeq", "3"),
            ("Content-Type", "application/x-apple-binary-plist"),
        ]),
        &[1, 2, 3],
    );

    let bytes = asked(&setup);

    assert_eq!(
        bytes,
        b"SETUP rtsp://10.0.0.1/stream RTSP/1.0\r\nCSeq: 3\r\n\
          Content-Type: application/x-apple-binary-plist\r\nContent-Length: 3\r\n\r\n\x01\x02\x03"
    );
    let read = read(&bytes).expect("可以解析").expect("有一条");
    assert_eq!(
        read.headers.get("content-type"),
        Some("application/x-apple-binary-plist")
    );
    assert_eq!(read.headers.get("Content-Length"), Some("3"));
    assert_eq!(
        (read.method.as_str(), read.uri.as_str()),
        ("SETUP", "rtsp://10.0.0.1/stream")
    );
    assert_eq!(read.body, Bytes::from_static(&[1, 2, 3]));
}

#[test]
fn a_request_without_a_body_carries_no_length_header() {
    assert_eq!(
        asked(&request(
            "RECORD",
            "rtsp://x",
            headers([("CSeq", "1")]),
            b""
        )),
        b"RECORD rtsp://x RTSP/1.0\r\nCSeq: 1\r\n\r\n"
    );
}

#[test]
fn a_response_always_states_its_length_even_without_a_body() {
    assert_eq!(
        written(&response(200, "OK", headers([("CSeq", "5")]), b"")),
        "RTSP/1.0 200 OK\r\nCSeq: 5\r\nContent-Length: 0\r\n\r\n"
    );
    assert_eq!(
        written(&response(
            501,
            "Not Implemented",
            headers([("CSeq", "5")]),
            b""
        )),
        "RTSP/1.0 501 Not Implemented\r\nCSeq: 5\r\nContent-Length: 0\r\n\r\n"
    );
}

#[test]
fn a_length_header_given_keeps_its_place_is_written_once_and_says_the_true_length() {
    let given = headers([
        ("Server", "x"),
        ("Content-Length", "99"),
        ("Content-Type", "application/octet-stream"),
        ("content-length", "7"),
        ("CSeq", "5"),
    ]);

    assert_eq!(
        written(&response(200, "OK", given, b"ab")),
        "RTSP/1.0 200 OK\r\nServer: x\r\nContent-Length: 2\r\n\
         Content-Type: application/octet-stream\r\nCSeq: 5\r\n\r\nab"
    );
}

#[test]
fn a_response_comes_back_from_its_bytes_with_or_without_a_reason() {
    let ok = response(
        200,
        "OK",
        headers([
            ("CSeq", "3"),
            ("Public", "OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN"),
        ]),
        b"body",
    );
    let read = read_response(written(&ok).as_bytes())
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(read.status, 200);
    assert_eq!(read.reason, "OK");
    assert_eq!(
        read.headers.get("public"),
        Some("OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN")
    );
    assert_eq!(read.body, Bytes::from_static(b"body"));

    let bare = read_response(b"RTSP/1.0 200\r\n\r\n")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!((bare.status, bare.reason.as_str()), (200, ""));
    let long = read_response(b"RTSP/1.0 453 Not Enough Bandwidth\r\n\r\n")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(long.reason, "Not Enough Bandwidth");
}

#[test]
fn either_protocol_name_is_read_and_a_response_answers_in_the_name_of_its_request() {
    let http = read(b"GET /info HTTP/1.1\r\nCSeq: 2\r\n\r\n")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(http.version, Version::Http);
    assert_eq!(asked(&http), b"GET /info HTTP/1.1\r\nCSeq: 2\r\n\r\n");

    let reply = response(200, "OK", Headers::new(), b"").replying(&http);
    assert_eq!(
        written(&reply),
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
    );
    assert_eq!(
        read_response(b"HTTP/1.1 200 OK\r\n\r\n").map(|read| read.map(|read| read.version)),
        Ok(Some(Version::Http))
    );
    assert_eq!(Version::default(), Version::Rtsp);
}

#[test]
fn another_protocol_name_or_a_start_line_missing_a_part_is_refused() {
    let refused: [&[u8]; 9] = [
        b"OPTIONS * RTSP/2.0\r\n\r\n",
        b"OPTIONS * rtsp/1.0\r\n\r\n",
        b"OPTIONS * HTTP/1.0\r\n\r\n",
        b"OPTIONS RTSP/1.0\r\n\r\n",
        b"OPTIONS\r\n\r\n",
        b" * RTSP/1.0\r\n\r\n",
        b"OPTIONS  RTSP/1.0\r\n\r\n",
        b"\r\nCSeq: 1\r\n\r\n",
        b"OPTIONS * RTSP/1.0 \r\n\r\n",
    ];

    for bytes in refused {
        assert_eq!(
            read(bytes),
            Err(Error::Malformed),
            "{:?}",
            Bytes::copy_from_slice(bytes)
        );
    }
    // 地址中有空格时：中间各段重新连接。
    let spaced = read(b"GET /a b c RTSP/1.0\r\n\r\n")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(spaced.uri, "/a b c");
}

#[test]
fn a_status_line_that_is_not_one_is_refused() {
    let refused: [&[u8]; 5] = [
        b"RTSP/1.0\r\n\r\n",
        b"RTSP/1.0 OK\r\n\r\n",
        b"RTSP/1.0 99999 Big\r\n\r\n",
        b"SIP/2.0 200 OK\r\n\r\n",
        b"200 OK\r\n\r\n",
    ];

    for bytes in refused {
        assert_eq!(
            read_response(bytes),
            Err(Error::Malformed),
            "{:?}",
            Bytes::copy_from_slice(bytes)
        );
    }
}

#[test]
fn a_header_line_without_a_colon_or_without_a_name_is_refused_and_spaces_around_are_dropped() {
    assert_eq!(
        read(b"OPTIONS * RTSP/1.0\r\nCSeq 1\r\n\r\n"),
        Err(Error::Malformed)
    );
    assert_eq!(
        read(b"OPTIONS * RTSP/1.0\r\n: 1\r\n\r\n"),
        Err(Error::Malformed)
    );
    assert_eq!(
        read(b"OPTIONS * RTSP/1.0\r\n \t: 1\r\n\r\n"),
        Err(Error::Malformed)
    );
    assert_eq!(
        read(b"OPTIONS * RTSP/1.0\r\nCSeq: \xFF\r\n\r\n"),
        Err(Error::Malformed)
    );

    let read = read(b"OPTIONS * RTSP/1.0\r\n CSeq \t:\t 7 \r\nEmpty:\r\nX: a: b\r\n\r\n")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(
        read.headers,
        headers([("CSeq", "7"), ("Empty", ""), ("X", "a: b")])
    );
}

#[test]
fn a_carriage_return_or_a_line_feed_alone_inside_the_head_is_refused_and_in_the_body_is_just_bytes()
{
    let refused: [&[u8]; 4] = [
        b"OPTIONS * RTSP/1.0\r\nCSeq: 1\nInjected: yes\r\n\r\n",
        b"OPTIONS * RTSP/1.0\r\nCSeq: 1\rInjected: yes\r\n\r\n",
        b"OPTIONS *\n RTSP/1.0\r\n\r\n",
        b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\r\n\r\n",
    ];
    for bytes in refused {
        assert_eq!(
            read(bytes),
            Err(Error::Malformed),
            "{:?}",
            Bytes::copy_from_slice(bytes)
        );
    }

    let read = read(b"POST /x RTSP/1.0\r\nContent-Length: 5\r\n\r\na\rb\nc")
        .expect("可以解析")
        .expect("有一条");
    assert_eq!(read.body, Bytes::from_static(b"a\rb\nc"));
}

#[test]
fn the_names_of_headers_are_matched_whatever_their_case() {
    let mut headers = headers([("CSeq", "1"), ("X-Flag", "a"), ("cseq", "2")]);

    assert_eq!(headers.get("CSEQ"), Some("1"), "同名的头取第一条");
    assert_eq!(headers.cseq(), Some(1));
    assert_eq!(headers.get("Missing"), None);

    headers.set("cSeq", "9");
    assert_eq!(
        headers.iter().collect::<Vec<_>>(),
        [("X-Flag", "a"), ("cSeq", "9")],
        "替换为一条，放在最后"
    );
    assert_eq!(self::headers([("CSeq", "x")]).cseq(), None);
}

#[test]
fn a_length_that_is_not_a_number_is_refused_rather_than_taken_for_none() {
    for length in ["abc", "-1", "1.5", "", "0x10", "99999999999999999999999"] {
        let bytes = format!("POST /x RTSP/1.0\r\nContent-Length: {length}\r\n\r\n");
        assert_eq!(read(bytes.as_bytes()), Err(Error::Malformed), "{length:?}");
    }
}

#[test]
fn a_body_up_to_the_limit_is_awaited_and_one_byte_more_is_refused_at_once() {
    let at_the_limit = format!("POST /x RTSP/1.0\r\nContent-Length: {MAX_BODY}\r\n\r\n");
    assert_eq!(read(at_the_limit.as_bytes()), Ok(None));

    let beyond = format!(
        "POST /x RTSP/1.0\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY + 1
    );
    assert_eq!(read(beyond.as_bytes()), Err(Error::BodyTooLong));
}

/// 一条头部恰为 `len` 字节的请求（不含结尾的空行）。
fn with_head_of(len: usize) -> Vec<u8> {
    let start = "OPTIONS * RTSP/1.0\r\nPad: ";
    let mut bytes = start.as_bytes().to_vec();
    bytes.resize(len, b'x');
    bytes.extend(b"\r\n\r\n");
    bytes
}

#[test]
fn a_head_up_to_the_limit_is_read_and_one_byte_more_is_refused() {
    assert!(matches!(read(&with_head_of(MAX_HEAD)), Ok(Some(_))));
    assert_eq!(read(&with_head_of(MAX_HEAD + 1)), Err(Error::HeadTooLong));
}

#[test]
fn a_head_that_never_ends_is_refused_once_it_cannot_fit_and_not_before() {
    let whole = with_head_of(MAX_HEAD);
    let mut decoder = Decoder::new();

    // 头部恰好达到上限、结尾还差一个字节：仍可能合乎格式。
    decoder.push(&whole[..whole.len() - 1]);
    assert_eq!(decoder.poll_request(), Ok(None));
    decoder.push(&whole[whole.len() - 1..]);
    assert!(matches!(decoder.poll_request(), Ok(Some(_))));

    // 已达到上限加结尾的长度而仍无结尾：头部必然超出上限。
    let mut endless = Decoder::new();
    endless.push(&vec![b'x'; MAX_HEAD + 3]);
    assert_eq!(endless.poll_request(), Ok(None));
    endless.push(b"x");
    assert_eq!(endless.poll_request(), Err(Error::HeadTooLong));
}

#[test]
fn a_message_is_read_however_its_bytes_are_cut_and_the_next_follows_it() {
    let first = asked(&request(
        "POST",
        "/command",
        headers([("CSeq", "1")]),
        b"first body",
    ));
    let second = asked(&request(
        "TEARDOWN",
        "rtsp://x",
        headers([("CSeq", "2")]),
        b"",
    ));
    let third = asked(&request(
        "POST",
        "/feedback",
        headers([("CSeq", "3")]),
        b"\r\n\r\n",
    ));
    let stream = [first, second, third].concat();

    for size in [1, 2, 3, 5, 17, stream.len()] {
        let mut decoder = Decoder::new();
        let mut read = Vec::new();
        for piece in stream.chunks(size) {
            decoder.push(piece);
            while let Some(request) = decoder.poll_request().expect("各条均合乎格式") {
                read.push((request.method, request.headers.cseq(), request.body));
            }
        }
        assert_eq!(
            read,
            [
                (
                    "POST".to_string(),
                    Some(1),
                    Bytes::from_static(b"first body")
                ),
                ("TEARDOWN".to_string(), Some(2), Bytes::new()),
                ("POST".to_string(), Some(3), Bytes::from_static(b"\r\n\r\n")),
            ],
            "每 {size} 字节一段"
        );
    }
}

#[test]
fn a_head_or_a_body_not_yet_whole_yields_nothing() {
    assert_eq!(read(b"SETUP rtsp://x RTSP/1.0\r\nCSeq: 2\r\n"), Ok(None));
    assert_eq!(
        read(b"RECORD rtsp://x RTSP/1.0\r\nContent-Length: 10\r\n\r\nabc"),
        Ok(None)
    );
    assert_eq!(read(b""), Ok(None));
}

#[test]
fn after_a_refusal_nothing_more_comes_out_even_if_a_good_message_follows() {
    let mut decoder = Decoder::new();
    decoder.push(b"BROKEN\r\n\r\n");
    decoder.push(b"OPTIONS * RTSP/1.0\r\n\r\n");

    assert_eq!(decoder.poll_request(), Err(Error::Malformed));
    assert_eq!(decoder.poll_request(), Ok(None));
    decoder.push(b"OPTIONS * RTSP/1.0\r\n\r\n");
    assert_eq!(decoder.poll_request(), Ok(None));

    // 头部已读完、正文只到达一半时出错同样如此：改用另一种方式读取，起始行格式不符。
    let mut halfway = Decoder::new();
    halfway.push(b"POST /x RTSP/1.0\r\nContent-Length: 4\r\n\r\nab");
    assert_eq!(halfway.poll_request(), Ok(None));
    halfway.push(b"cd");
    assert_eq!(halfway.poll_response(), Err(Error::Malformed));
    assert_eq!(halfway.poll_request(), Ok(None));
}

#[test]
fn no_bytes_bring_the_reader_down_and_taking_until_nothing_is_left_comes_to_an_end() {
    let mut rng = Rng::new(51);
    let good = asked(&request(
        "POST",
        "/command",
        headers([("CSeq", "1")]),
        b"body",
    ));
    for round in 0..5000 {
        let mut bytes = if round % 3 == 0 {
            let len = rng.below(200) as usize;
            rng.bytes(len)
        } else {
            good.repeat(1 + rng.below(3) as usize)
        };
        for _ in 0..rng.below(4) {
            let at = rng.below(bytes.len().max(1) as u64) as usize;
            if let Some(byte) = bytes.get_mut(at) {
                *byte = rng.below(256) as u8;
            }
        }
        let mut decoder = Decoder::new();
        let mut taken = 0;
        for piece in bytes.chunks(1 + rng.below(40) as usize) {
            decoder.push(piece);
            loop {
                let polled = if round % 2 == 0 {
                    decoder.poll_request().map(|read| read.is_some())
                } else {
                    decoder.poll_response().map(|read| read.is_some())
                };
                if polled == Ok(false) {
                    break;
                }
                taken += 1;
                assert!(
                    taken <= bytes.len(),
                    "取了 {taken} 次，而到达的只有 {} 字节",
                    bytes.len()
                );
            }
        }
    }
}

#[test]
fn the_bytes_not_yet_read_as_a_message_can_be_taken_away() {
    let mut decoder = Decoder::new();
    decoder.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\nwhat follows");

    assert!(decoder.poll_request().expect("可以解析").is_some());
    assert_eq!(&decoder.take_rest()[..], b"what follows");
    assert_eq!(&decoder.take_rest()[..], b"");

    decoder.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 2\r\n\r\n");
    let next = decoder.poll_request().expect("可以解析").expect("一条");
    assert_eq!(next.headers.cseq(), Some(2));
}

#[test]
fn taking_the_rest_away_drops_a_message_read_half_way() {
    let mut decoder = Decoder::new();
    decoder.push(b"POST /x RTSP/1.0\r\nContent-Length: 10\r\n\r\nhalf");
    assert_eq!(decoder.poll_request(), Ok(None));

    assert_eq!(&decoder.take_rest()[..], b"half");

    decoder.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 3\r\n\r\n");
    let next = decoder.poll_request().expect("可以解析").expect("一条");
    assert_eq!(
        (next.method.as_str(), next.headers.cseq()),
        ("OPTIONS", Some(3))
    );

    // 头部查找到一半时取走：此后到达的字节从头查找。
    decoder.push(b"OPTIONS * RTSP/1.0\r\nCSeq: 4\r");
    assert_eq!(decoder.poll_request(), Ok(None));
    assert_eq!(decoder.take_rest().len(), 28);
    decoder.push(b"OPTIONS * RTSP/1.0\r\n\r\n");
    assert!(decoder.poll_request().expect("可以解析").is_some());
}

#[test]
fn requests_and_replies_mixed_on_one_connection_are_told_apart_by_their_first_line() {
    let mut decoder = Decoder::new();
    decoder.push(
        b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n\
          POST /command RTSP/1.0\r\nCSeq: 9\r\nContent-Length: 2\r\n\r\nhi\
          HTTP/1.1 404 Not Found\r\n\r\n\
          GET /info HTTP/1.1\r\n\r\n\
          X/Y /odd RTSP/1.0\r\n\r\n",
    );

    let mut read = Vec::new();
    while let Some(message) = decoder.poll_message().expect("可以解析") {
        read.push(match message {
            Message::Request(request) => format!("{} {}", request.method, request.uri),
            Message::Response(response) => format!("{} {}", response.status, response.reason),
        });
    }

    assert_eq!(
        read,
        [
            "200 OK",
            "POST /command",
            "404 Not Found",
            "GET /info",
            "X/Y /odd"
        ]
    );
}

#[test]
fn a_message_that_is_neither_a_request_nor_a_reply_is_refused_once() {
    for bytes in [
        b"RTSP/1.0 abc OK\r\n\r\n".as_slice(),
        b"RTSP/1.0\r\n\r\n",
        b"POST /command\r\n\r\n",
        b"POST /command RTSP/2.0\r\n\r\n",
        b"\r\n\r\n",
    ] {
        let mut decoder = Decoder::new();
        decoder.push(bytes);
        assert_eq!(decoder.poll_message(), Err(Error::Malformed));
        assert_eq!(decoder.poll_message(), Ok(None));
    }
}
