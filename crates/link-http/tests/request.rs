//! 请求的读取：到齐才给出，各个部分的上限，以及不符合格式的请求。

use box_sim::{sweep, Rng};
use link_http::request::{Decoder, Method, Refusal, Request, MOST_BODY, MOST_HEAD, MOST_HEADERS};

/// 浏览器打开首页时发出的请求。
const VISIT: &str = "GET / HTTP/1.1\r\nHost: 192.0.2.1\r\nAccept: text/html\r\n\r\n";
/// 页面提交的一项操作。
const SUBMIT: &str = "POST /pair?from=home HTTP/1.1\r\nHost: 192.0.2.1\r\n\
                      Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 9\r\n\r\nminutes=5";

/// 一次交给读取器全部字节时的结果。
fn read(wire: &[u8]) -> Result<Option<Request>, Refusal> {
    Decoder::new().push(wire)
}

fn refused(wire: &str) -> Refusal {
    read(wire.as_bytes()).expect_err("应当不予采用")
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

#[test]
fn a_request_is_given_once_its_lines_and_its_body_have_arrived() {
    let visit = read(VISIT.as_bytes()).expect("可以读取").expect("已到齐");
    let expected = Request {
        method: Method::Get,
        target: "/".to_string(),
        headers: vec![pair("host", "192.0.2.1"), pair("accept", "text/html")],
        body: Default::default(),
    };
    assert_eq!(visit, expected);

    let submit = read(SUBMIT.as_bytes()).expect("可以读取").expect("已到齐");
    assert_eq!(submit.method, Method::Post);
    assert_eq!(submit.target, "/pair?from=home");
    assert_eq!(&submit.body[..], b"minutes=5");
    // 头的名称读出时为小写；取值保持原样。
    let kind = submit.header("content-type");
    assert_eq!(kind, Some("application/x-www-form-urlencoded"));
    assert_eq!(submit.header("cookie"), None);

    // 少一个字节时尚未到齐。
    for whole in [VISIT, SUBMIT] {
        let short = &whole.as_bytes()[..whole.len() - 1];
        assert_eq!(read(short), Ok(None), "{whole:?}");
    }
}

/// 带有 `headers` 各行的一个请求。
fn with(headers: &str) -> Request {
    let wire = format!("GET / HTTP/1.1\r\n{headers}\r\n");
    read(wire.as_bytes()).expect("可以读取").expect("已到齐")
}

#[test]
fn a_request_is_opened_by_the_address_when_its_only_host_is_an_ipv4_address_with_or_without_a_port()
{
    for headers in [
        "Host: 192.0.2.1\r\n",
        "Host: 192.0.2.1:8080\r\n",
        "Host: 10.0.0.1:80\r\n",
    ] {
        assert!(with(headers).addressed(), "{headers:?}");
    }
    for headers in [
        "",
        "Host: \r\n",
        "Host: castlink.example\r\n",
        "Host: 192.0.2.1.example\r\n",
        "Host: 192.0.2.1:http\r\n",
        "Host: 192.0.2.1:\r\n",
        "Host: 192.0.2.1:80:80\r\n",
        "Host: 192.0.2.1:65536\r\n",
        "Host: [2001:db8::1]\r\n",
        "Host: 192.0.2.1\r\nHost: 192.0.2.1\r\n",
    ] {
        assert!(!with(headers).addressed(), "{headers:?}");
    }
}

#[test]
fn a_request_comes_from_the_page_of_the_box_when_it_has_no_origin_or_one_that_matches_its_host() {
    for headers in [
        "Host: 192.0.2.1:8080\r\n",
        "Host: 192.0.2.1:8080\r\nOrigin: http://192.0.2.1:8080\r\n",
        "Host: 192.0.2.1\r\nOrigin: http://192.0.2.1\r\n",
    ] {
        assert!(with(headers).own(), "{headers:?}");
    }
    for headers in [
        "Host: 192.0.2.1:8080\r\nOrigin: http://evil.example\r\n",
        "Host: 192.0.2.1:8080\r\nOrigin: null\r\n",
        "Host: 192.0.2.1:8080\r\nOrigin: http://192.0.2.1\r\n",
        "Host: 192.0.2.1:8080\r\nOrigin: https://192.0.2.1:8080\r\n",
        "Origin: http://192.0.2.1\r\n",
    ] {
        assert!(!with(headers).own(), "{headers:?}");
    }
}

#[test]
fn however_the_bytes_are_cut_the_same_request_comes_out_and_only_once() {
    let whole = read(SUBMIT.as_bytes()).expect("可以读取");
    sweep(0..200, |seed| {
        let mut rng = Rng::new(seed);
        let mut decoder = Decoder::new();
        let mut rest = SUBMIT.as_bytes();
        let mut given = Vec::new();
        while !rest.is_empty() {
            let take = 1 + rng.below(rest.len() as u64 - 1 + 1).min(12) as usize;
            let (piece, later) = rest.split_at(take.min(rest.len()));
            rest = later;
            given.extend(decoder.push(piece).expect("可以读取"));
        }
        assert_eq!(given.first(), whole.as_ref(), "种子 {seed}");
        assert_eq!(given.len(), 1, "种子 {seed}");
    });
}

#[test]
fn a_reader_is_idle_until_the_first_byte_arrives() {
    let mut decoder = Decoder::new();
    assert!(decoder.idle());
    assert_eq!(decoder.push(b""), Ok(None));
    assert!(decoder.idle());

    assert_eq!(decoder.push(b"G"), Ok(None));
    assert!(!decoder.idle());

    // 请求行与各个头已读出、正文尚未到达时，没有尚未归入请求的字节，但已不是空闲。
    let mut decoder = Decoder::new();
    let head = "POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\n";
    assert_eq!(decoder.push(head.as_bytes()), Ok(None));
    assert_eq!(decoder.pending(), 0);
    assert!(!decoder.idle());
    // 给出请求或不予采用之后同样不是空闲。
    assert!(matches!(decoder.push(b"abc"), Ok(Some(_))));
    assert!(!decoder.idle());
}

#[test]
fn after_one_request_nothing_more_is_read_from_the_connection() {
    let mut decoder = Decoder::new();
    let twice = [VISIT, VISIT].concat();

    assert!(matches!(decoder.push(twice.as_bytes()), Ok(Some(_))));
    assert_eq!(decoder.push(b""), Ok(None));
    assert_eq!(decoder.push(SUBMIT.as_bytes()), Ok(None));
    // 其后到达的字节不予保留。
    assert_eq!(decoder.pending(), 0);
}

#[test]
fn other_methods_are_read_and_the_method_must_be_capital_letters() {
    for method in ["HEAD", "PUT", "DELETE", "OPTIONS"] {
        let wire = format!("{method} /x HTTP/1.0\r\n\r\n");
        let request = read(wire.as_bytes()).expect("可以读取").expect("已到齐");
        assert_eq!(request.method, Method::Other, "{method}");
    }
    for method in ["get", "Get", "", "G3T"] {
        let wire = format!("{method} / HTTP/1.1\r\n\r\n");
        assert_eq!(refused(&wire), Refusal::Malformed, "{method:?}");
    }
}

#[test]
fn a_request_line_or_a_header_that_is_not_well_formed_is_refused() {
    let malformed = [
        // 请求行：缺少部分、多出部分、版本不符、目标不以斜杠开头或含有控制字符。
        "GET /\r\n\r\n",
        "GET / HTTP/1.1 extra\r\n\r\n",
        "GET  / HTTP/1.1\r\n\r\n",
        "GET / HTTP/2.0\r\n\r\n",
        "GET / HTTP/1.2\r\n\r\n",
        "GET / http/1.1\r\n\r\n",
        "GET index.html HTTP/1.1\r\n\r\n",
        "GET /a\tb HTTP/1.1\r\n\r\n",
        // 头：没有冒号、名称为空或含有空格、取值含有控制字符、以空白开头的续行。
        "GET / HTTP/1.1\r\nHost\r\n\r\n",
        "GET / HTTP/1.1\r\n: value\r\n\r\n",
        "GET / HTTP/1.1\r\nBad Name: value\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\u{1}b\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\r\n continued\r\n\r\n",
        // 行以单独的换行结束。
        "GET / HTTP/1.1\nHost: a\r\n\r\n",
        // 正文的长度不是十进制数，或几个长度不一致。
        "POST / HTTP/1.1\r\nContent-Length: nine\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: \r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: +9\r\n\r\n",
        "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
    ];
    for wire in malformed {
        assert_eq!(refused(wire), Refusal::Malformed, "{wire:?}");
    }
    // 不是文字的字节。
    let bytes = [b"GET /\xFF HTTP/1.1".as_slice(), b"\r\n\r\n"].concat();
    assert_eq!(read(&bytes), Err(Refusal::Malformed));

    // 取值两端的空白除去，其中可以有制表符；几个长度相同时采用。
    let spaced =
        "POST / HTTP/1.1\r\nX-Note: \t a\tb \r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nab";
    let request = read(spaced.as_bytes()).expect("可以读取").expect("已到齐");
    assert_eq!(request.header("x-note"), Some("a\tb"));
    assert_eq!(&request.body[..], b"ab");
}

#[test]
fn a_body_sent_in_chunks_is_not_supported() {
    let chunked = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";

    assert_eq!(refused(chunked), Refusal::Unsupported);
}

/// 请求行与各个头合计 `len` 字节（含结尾的空行）的一个请求。
fn with_head_of(len: usize) -> String {
    let fixed = "GET / HTTP/1.1\r\nX: \r\n\r\n".len();
    format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(len - fixed))
}

#[test]
fn the_lines_the_headers_and_the_body_each_have_a_limit() {
    // 请求行与各个头合计恰为上限时采用，多一个字节时不予采用。
    assert!(matches!(
        read(with_head_of(MOST_HEAD).as_bytes()),
        Ok(Some(_))
    ));
    assert_eq!(refused(&with_head_of(MOST_HEAD + 1)), Refusal::TooLarge);
    // 尚未到齐、但已到达的字节已达到上限时即不予采用，不再等待。
    let endless = "x".repeat(MOST_HEAD);
    assert_eq!(refused(&endless), Refusal::TooLarge);
    assert_eq!(read(&endless.as_bytes()[..MOST_HEAD - 1]), Ok(None));

    // 头的个数。
    let many = |count: usize| format!("GET / HTTP/1.1\r\n{}\r\n", "A: b\r\n".repeat(count));
    assert!(matches!(read(many(MOST_HEADERS).as_bytes()), Ok(Some(_))));
    assert_eq!(refused(&many(MOST_HEADERS + 1)), Refusal::TooLarge);

    // 正文的长度：恰为上限时等待正文到齐，超出时当即不予采用；位数过多的长度同样超出上限。
    let sized = |length: &str| format!("POST / HTTP/1.1\r\nContent-Length: {length}\r\n\r\n");
    assert_eq!(read(sized(&MOST_BODY.to_string()).as_bytes()), Ok(None));
    assert_eq!(
        refused(&sized(&(MOST_BODY + 1).to_string())),
        Refusal::TooLarge
    );
    assert_eq!(refused(&sized(&"9".repeat(40))), Refusal::TooLarge);
    let full = [sized(&MOST_BODY.to_string()), "b".repeat(MOST_BODY)].concat();
    let request = read(full.as_bytes()).expect("可以读取").expect("已到齐");
    assert_eq!(request.body.len(), MOST_BODY);
}

#[test]
fn once_refused_nothing_more_is_read() {
    let mut decoder = Decoder::new();

    assert_eq!(decoder.push(b"nonsense\r\n\r\n"), Err(Refusal::Malformed));
    assert_eq!(decoder.push(VISIT.as_bytes()), Ok(None));
    assert_eq!(decoder.pending(), 0);

    // 尚未到齐时，已到达的字节予以保留。
    let mut waiting = Decoder::new();
    assert_eq!(waiting.push(b"GET / HT"), Ok(None));
    assert_eq!(waiting.pending(), 8);
}

#[test]
fn whatever_bytes_arrive_reading_them_ends_without_failing_and_gives_at_most_one_request() {
    sweep(0..300, |seed| {
        let mut rng = Rng::new(seed);
        let mut decoder = Decoder::new();
        let mut given = 0;
        let mut ended = false;
        for _ in 0..40 {
            // 有的是请求的片段，有的是任意的字节。
            let piece: Vec<u8> = if rng.below(2) == 0 {
                let from = [VISIT, SUBMIT][rng.below(2) as usize].as_bytes();
                let start = rng.below(from.len() as u64) as usize;
                let len = rng.below((from.len() - start) as u64 + 1) as usize;
                from[start..start + len].to_vec()
            } else {
                (0..rng.below(60)).map(|_| rng.below(256) as u8).collect()
            };
            match decoder.push(&piece) {
                Ok(Some(request)) => {
                    assert!(!ended, "种子 {seed}：结束之后不应当再给出请求");
                    assert!(request.target.starts_with('/'));
                    assert!(request.body.len() <= MOST_BODY);
                    given += 1;
                    ended = true;
                }
                Ok(None) => {}
                Err(_) => {
                    assert!(!ended, "种子 {seed}：结束之后不应当再报错");
                    ended = true;
                }
            }
        }
        assert!(given <= 1, "种子 {seed}");
    });
}
