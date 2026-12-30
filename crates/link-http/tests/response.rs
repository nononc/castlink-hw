//! 应答的写出：线上的字节，以及请求不予采用时应答的状态。

use link_http::request::Refusal;
use link_http::response::{Response, Status, CSS, HTML, JSON, SCRIPT, STANDING, TEXT};

#[test]
fn a_page_is_written_with_its_kind_its_length_and_the_standing_instructions() {
    let page = Response::page("<p>状态：正在投屏</p>".to_string());
    assert_eq!(
        (page.status, page.kind, page.location),
        (Status::Ok, HTML, None)
    );

    let wire = page.encode();

    // 长度按字节计；其后是每个应答均附带的几个头。
    let expected = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 28\r\n\
         {STANDING}\r\n<p>状态：正在投屏</p>"
    );
    assert_eq!(&wire[..], expected.as_bytes());
}

#[test]
fn a_style_sheet_is_written_as_one() {
    let sheet = Response::sheet("p{margin:0}");

    assert_eq!(
        (sheet.status, sheet.kind, sheet.location),
        (Status::Ok, CSS, None)
    );
    let wire = String::from_utf8(sheet.encode().to_vec()).expect("应当是文字");
    assert!(wire.contains("\r\nContent-Type: text/css; charset=utf-8\r\nContent-Length: 11\r\n"));
    assert!(wire.ends_with("\r\n\r\np{margin:0}"));
}

#[test]
fn a_script_and_the_data_it_reads_are_each_written_as_their_kind() {
    let script = Response::script("var a=1");
    assert_eq!(
        (script.status, script.kind, script.location),
        (Status::Ok, SCRIPT, None)
    );
    let wire = String::from_utf8(script.encode().to_vec()).expect("应当是文字");
    assert!(
        wire.contains("\r\nContent-Type: text/javascript; charset=utf-8\r\nContent-Length: 7\r\n")
    );
    assert!(wire.ends_with("\r\n\r\nvar a=1"));

    let data = Response::data("{\"名称\":1}".to_string());
    assert_eq!(
        (data.status, data.kind, data.location),
        (Status::Ok, JSON, None)
    );
    let wire = String::from_utf8(data.encode().to_vec()).expect("应当是文字");
    assert!(wire.contains("\r\nContent-Type: application/json\r\nContent-Length: 12\r\n"));
    assert!(wire.ends_with("\r\n\r\n{\"名称\":1}"));
}

#[test]
fn every_answer_closes_the_connection_and_tells_the_browser_what_it_must_not_do() {
    let lines: Vec<&str> = STANDING.split("\r\n").collect();

    assert_eq!(
        lines,
        [
            "Connection: close",
            "Cache-Control: no-store",
            "X-Content-Type-Options: nosniff",
            "X-Frame-Options: DENY",
            "Content-Security-Policy: default-src 'none'; style-src 'self'; script-src 'self'; \
             connect-src 'self'; form-action 'self'; frame-ancestors 'none'",
            ""
        ]
    );
}

#[test]
fn an_answer_to_a_submission_sends_the_browser_to_a_path() {
    let see = Response::see("/");
    assert_eq!((see.status, see.location), (Status::SeeOther, Some("/")));

    let wire = String::from_utf8(see.encode().to_vec()).expect("应当是文字");

    assert!(wire.starts_with("HTTP/1.1 303 See Other\r\n"));
    assert!(wire.contains(&format!("\r\nLocation: /\r\n{STANDING}\r\n")));
    // 没有给出路径的应答不写出这一行。
    let bare = Response::bare(Status::Ok).encode();
    assert!(!String::from_utf8_lossy(&bare).contains("Location"));
}

#[test]
fn a_bare_answer_says_its_status_in_plain_text() {
    let statuses = [
        (Status::Ok, 200, "OK"),
        (Status::SeeOther, 303, "See Other"),
        (Status::BadRequest, 400, "Bad Request"),
        (Status::Forbidden, 403, "Forbidden"),
        (Status::NotFound, 404, "Not Found"),
        (Status::MethodNotAllowed, 405, "Method Not Allowed"),
        (Status::TooLarge, 413, "Content Too Large"),
        (Status::NotImplemented, 501, "Not Implemented"),
        (Status::Unavailable, 503, "Service Unavailable"),
    ];
    for (status, code, reason) in statuses {
        assert_eq!((status.code(), status.reason()), (code, reason));
        let bare = Response::bare(status);
        assert_eq!(
            (bare.status, bare.kind, &bare.body[..], bare.location),
            (status, TEXT, reason.as_bytes(), None)
        );
        let wire = bare.encode();
        let line = format!("HTTP/1.1 {code} {reason}\r\n");
        assert!(wire.starts_with(line.as_bytes()), "{status:?}");
        assert!(
            wire.ends_with(format!("\r\n\r\n{reason}").as_bytes()),
            "{status:?}"
        );
    }
}

#[test]
fn a_request_that_was_refused_is_answered_with_the_status_that_says_why() {
    assert_eq!(Status::from(Refusal::Malformed), Status::BadRequest);
    assert_eq!(Status::from(Refusal::TooLarge), Status::TooLarge);
    assert_eq!(Status::from(Refusal::Unsupported), Status::NotImplemented);
}
