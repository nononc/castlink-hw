//! 配置页：按给出的内容写成网页；提交的操作上报一次并回到首页；设定页上填写的内容可用时上报，
//! 不可用时指出原因；运行日志页显示上层给出的各行中最近的若干行；不予办理的请求；
//! 与虚拟浏览器经仿真的网络往来。

use std::net::SocketAddr;
use std::time::Duration;

use box_console::html::{escape, remaining, REFRESH, STYLE};
use box_console::page::{
    name, pin, Change, Command, Event, Page, Pairing, View, FORGET, HOME, JOURNAL, MOST_JOURNAL,
    MOST_LINE, MOST_NAME_BYTES, NAME, PAIR, PIN, SETTINGS, SHEET, UNPAIR,
};
use box_sim::{sweep, Sim};
use box_types::{Input, Instant, Machine, Output, Stack, Strict};
use link_http::form::encode;
use link_http::request::{Decoder, Request};
use link_http::response::{Response, Status, CSS};
use link_http::server::{Answer, Asked, Exchange, Server};
use link_http::visitor::{self, get, post, Reply, Visitor};

const HOST: &str = "192.0.2.1";

fn at(seconds: u64) -> Instant {
    Instant::from_origin(Duration::from_secs(seconds))
}

fn view(pairing: Pairing) -> View {
    View {
        name: "CastLink 样机".to_string(),
        status: vec!["等待车机与手机".to_string()],
        pairing,
        bonded: None,
        pin: Some("3939".to_string()),
        applying: false,
    }
}

/// 起初显示 `view` 的配置页。
fn page(view: View) -> Strict<Page> {
    let mut page = Strict::new(Page::new(view));
    assert!(page.poll_output(at(0)).is_none());
    page
}

/// 把线上的字节读成一个请求。
fn request(wire: &[u8]) -> Request {
    let read = Decoder::new().push(wire);
    read.expect("可以读取").expect("已到齐")
}

/// 在时刻 `now` 把请求交给配置页；返回它的应答与上报的操作。
fn ask(page: &mut Strict<Page>, now: Instant, wire: &[u8]) -> (Response, Vec<Event>) {
    let exchange = Exchange(7);
    let asked = Asked {
        exchange,
        request: request(wire),
    };
    page.handle(now, Input::Below(asked));
    let (mut responses, mut events) = (Vec::new(), Vec::new());
    while let Some(output) = page.poll_output(now) {
        match output {
            Output::Below(Answer {
                exchange: of,
                response,
            }) => {
                assert_eq!(of, exchange, "应答须指明所应答的请求");
                responses.push(response);
            }
            Output::Above(event) => events.push(event),
            Output::Job(never) => match never {},
        }
    }
    assert_eq!(responses.len(), 1, "每个请求恰有一个应答");
    (responses.remove(0), events)
}

/// 首页此刻的内容。
fn home(page: &mut Strict<Page>, now: Instant) -> String {
    let (response, events) = ask(page, now, &get(HOST, HOME));
    assert_eq!(response.status, Status::Ok);
    assert!(events.is_empty());
    String::from_utf8(response.body.to_vec()).expect("网页应当是文字")
}

/// 设定页此刻的内容。
fn settings(page: &mut Strict<Page>, now: Instant) -> String {
    let (response, events) = ask(page, now, &get(HOST, SETTINGS));
    assert_eq!(response.status, Status::Ok);
    assert!(events.is_empty());
    String::from_utf8(response.body.to_vec()).expect("网页应当是文字")
}

/// 运行日志页此刻的内容。
fn journal(page: &mut Strict<Page>, now: Instant) -> String {
    let (response, events) = ask(page, now, &get(HOST, JOURNAL));
    assert_eq!(response.status, Status::Ok);
    assert!(events.is_empty());
    String::from_utf8(response.body.to_vec()).expect("网页应当是文字")
}

/// 运行日志页上列出的各行，自上而下。
fn listed(html: &str) -> Vec<&str> {
    let (_, rest) = html.split_once("<pre>").expect("应当有列出各行的一段");
    let (listed, _) = rest.split_once("</pre>").expect("该段应当结束");
    listed.lines().collect()
}

/// 在时刻 `now` 把各行记入运行日志。
fn note(page: &mut Strict<Page>, now: Instant, lines: &[&str]) {
    let lines = lines.iter().map(|line| line.to_string()).collect();
    page.handle(now, Input::Above(Command::Note(lines)));
    assert!(page.poll_output(now).is_none());
}

/// 提交一份只有一项的表单。
fn fill(path: &str, item: &str, value: &str) -> bytes::Bytes {
    post(HOST, path, &encode(&[(item, value)]))
}

fn show(page: &mut Strict<Page>, now: Instant, view: View) {
    page.handle(now, Input::Above(Command::Show(view)));
    assert!(page.poll_output(now).is_none());
}

#[test]
fn the_home_page_shows_the_name_and_each_line_of_the_status() {
    let mut shown = view(Pairing::Closed);
    shown.status.push("车机：屏幕 1920 × 720".to_string());
    let mut page = page(shown.clone());

    let html = home(&mut page, at(0));

    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("<title>CastLink 样机</title>"));
    assert!(html.contains("<h1>CastLink 样机</h1>"));
    assert!(
        html.contains("<h2>状态</h2><p>等待车机与手机</p><p>车机：屏幕 1920 × 720</p></section>")
    );
    assert!(html.contains(&format!("content=\"{REFRESH}\"")));
    assert!(!html.contains("<script"), "网页不使用脚本");
    assert!(html.contains("<link rel=\"stylesheet\" href=\"/style.css\">"));
    assert!(!html.contains("<style"), "样式不写在网页之内");
    assert_eq!(page.inner().view(), &shown);
    // 查询不影响打开的页面。
    let (response, _) = ask(&mut page, at(0), &get(HOST, "/?from=bookmark"));
    assert_eq!(response.status, Status::Ok);
}

#[test]
fn the_style_of_the_page_is_fetched_separately() {
    let mut page = page(view(Pairing::Closed));

    let (response, events) = ask(&mut page, at(0), &get(HOST, SHEET));

    assert_eq!((response.status, response.kind), (Status::Ok, CSS));
    assert_eq!(&response.body[..], STYLE.as_bytes());
    assert!(events.is_empty());
}

#[test]
fn what_is_shown_follows_what_the_layer_above_gives() {
    let mut page = page(view(Pairing::Unavailable));
    assert!(home(&mut page, at(0)).contains("等待车机与手机"));

    let mut later = view(Pairing::Unavailable);
    later.status = vec!["正在投屏".to_string()];
    show(&mut page, at(0), later);

    let html = home(&mut page, at(0));
    assert!(html.contains("<p>正在投屏</p>"));
    assert!(!html.contains("等待车机与手机"));
}

#[test]
fn the_pairing_section_offers_what_can_be_done_now() {
    let forms = |html: &str| html.matches("<form").count();

    let mut page = page(view(Pairing::Unavailable));
    let html = home(&mut page, at(0));
    assert!(html.contains("无法以蓝牙配对"));
    assert_eq!(forms(&html), 0, "无法配对时没有按钮");

    show(&mut page, at(0), view(Pairing::Closed));
    let html = home(&mut page, at(0));
    assert!(
        html.contains("<form method=\"post\" action=\"/pair\"><button>开始配对</button></form>")
    );
    assert!(html.contains("选择「CastLink 样机」"));
    assert_eq!(forms(&html), 1);

    show(&mut page, at(0), view(Pairing::Open { until: at(200) }));
    let html = home(&mut page, at(75));
    assert!(html.contains("将在 2 分 5 秒后关闭"));
    assert!(
        html.contains("<form method=\"post\" action=\"/unpair\"><button>结束配对</button></form>")
    );
    assert_eq!(forms(&html), 1);
    assert!(!html.contains("最近一次配对"));

    let mut bonded = view(Pairing::Closed);
    bonded.bonded = Some("某人的手机".to_string());
    show(&mut page, at(80), bonded);
    assert!(home(&mut page, at(80)).contains("<p>最近一次配对：某人的手机</p>"));
}

#[test]
fn the_time_left_is_written_in_minutes_and_seconds() {
    assert_eq!(remaining(at(200), at(75)), "2 分 5 秒");
    assert_eq!(remaining(at(200), at(80)), "2 分 0 秒");
    assert_eq!(remaining(at(200), at(141)), "59 秒");
    assert_eq!(remaining(at(200), at(200)), "0 秒");
    assert_eq!(remaining(at(200), at(300)), "0 秒", "已过该时刻");
}

#[test]
fn text_from_outside_is_escaped_wherever_it_is_written() {
    assert_eq!(escape("a&b<c>d\"e'f"), "a&amp;b&lt;c&gt;d&quot;e&#39;f");
    assert_eq!(escape("某人的手机"), "某人的手机");

    let hostile = "<script>alert(1)</script>\"'&";
    let mut shown = view(Pairing::Open { until: at(60) });
    shown.name = hostile.to_string();
    shown.status = vec![hostile.to_string()];
    shown.bonded = Some(hostile.to_string());
    let mut page = page(shown);

    let html = home(&mut page, at(0));

    assert!(!html.contains("<script"));
    assert!(!html.contains("alert(1)</"));
    // 标题、名称、配对的说明、状态、对端的名称：共五处。
    assert_eq!(html.matches(&escape(hostile)).count(), 5);

    // 设定页：标题、名称、表单中现有的名称，以及口令。
    let mut shown = view(Pairing::Closed);
    shown.name = hostile.to_string();
    shown.pin = Some(format!("{hostile}pin"));
    show(&mut page, at(0), shown);
    let html = settings(&mut page, at(0));
    assert!(!html.contains("<script"));
    assert_eq!(html.matches(&escape(hostile)).count(), 4);
    assert!(html.contains(&format!("value=\"{}\"", escape(hostile))));
}

#[test]
fn a_submitted_action_is_reported_once_and_the_browser_is_sent_back_home() {
    let mut page = page(view(Pairing::Closed));

    let (response, events) = ask(&mut page, at(0), &post(HOST, PAIR, ""));

    assert_eq!(events, [Event::Pair]);
    assert_eq!(
        (response.status, response.location),
        (Status::SeeOther, Some(HOME))
    );

    show(&mut page, at(0), view(Pairing::Open { until: at(180) }));
    let (response, events) = ask(&mut page, at(1), &post(HOST, UNPAIR, ""));
    assert_eq!(events, [Event::Unpair]);
    assert_eq!(
        (response.status, response.location),
        (Status::SeeOther, Some(HOME))
    );
}

#[test]
fn an_action_that_is_not_available_now_is_not_reported() {
    let cases = [
        (Pairing::Unavailable, PAIR),
        (Pairing::Unavailable, UNPAIR),
        (Pairing::Open { until: at(180) }, PAIR),
        (Pairing::Closed, UNPAIR),
    ];
    for (pairing, path) in cases {
        let mut page = page(view(pairing));

        let (response, events) = ask(&mut page, at(0), &post(HOST, path, ""));

        assert!(events.is_empty(), "{pairing:?} {path}");
        // 页面可能是此前打开的：回到首页即可看到此刻的内容。
        assert_eq!(response.status, Status::SeeOther, "{pairing:?} {path}");
    }
}

#[test]
fn a_request_that_is_not_opened_by_the_address_of_the_box_is_refused() {
    let refused = [
        "GET / HTTP/1.1\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: castlink.example\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: 192.0.2.1.example\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: 192.0.2.1:http\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: 192.0.2.1:\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: 192.0.2.1:80:80\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: [2001:db8::1]\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: 192.0.2.1\r\nHost: 192.0.2.1\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: \r\n\r\n",
        "POST /pair HTTP/1.1\r\nHost: castlink.example\r\nOrigin: http://castlink.example\r\n\r\n",
    ];
    for wire in refused {
        let mut page = page(view(Pairing::Closed));

        let (response, events) = ask(&mut page, at(0), wire.as_bytes());

        assert_eq!(response.status, Status::Forbidden, "{wire:?}");
        assert!(events.is_empty(), "{wire:?}");
    }

    let mut page = page(view(Pairing::Closed));
    for host in ["192.0.2.1", "192.0.2.1:8080", "10.0.0.1:80"] {
        let (response, _) = ask(&mut page, at(0), &get(host, HOME));
        assert_eq!(response.status, Status::Ok, "{host}");
    }
}

#[test]
fn a_submission_that_does_not_come_from_the_page_itself_is_refused() {
    let submit =
        |extra: &str| format!("POST /pair HTTP/1.1\r\nHost: 192.0.2.1:8080\r\n{extra}\r\n");
    let refused = [
        "Origin: http://evil.example\r\n",
        "Origin: null\r\n",
        "Origin: http://192.0.2.1\r\n",
        "Origin: https://192.0.2.1:8080\r\n",
        "Origin: http://192.0.2.1:8080\r\nSec-Fetch-Site: cross-site\r\n",
        "Sec-Fetch-Site: same-site\r\n",
        "Sec-Fetch-Site: none\r\n",
    ];
    for extra in refused {
        let mut page = page(view(Pairing::Closed));

        let (response, events) = ask(&mut page, at(0), submit(extra).as_bytes());

        assert_eq!(response.status, Status::Forbidden, "{extra:?}");
        assert!(events.is_empty(), "{extra:?}");
    }

    let accepted = [
        "",
        "Origin: http://192.0.2.1:8080\r\n",
        "Sec-Fetch-Site: same-origin\r\n",
        "Origin: http://192.0.2.1:8080\r\nSec-Fetch-Site: same-origin\r\n",
    ];
    for extra in accepted {
        let mut page = page(view(Pairing::Closed));

        let (response, events) = ask(&mut page, at(0), submit(extra).as_bytes());

        assert_eq!(response.status, Status::SeeOther, "{extra:?}");
        assert_eq!(events, [Event::Pair], "{extra:?}");
    }
    // 打开页面不受这两项限制：地址栏中输入地址时没有 `Origin`。
    let mut page = page(view(Pairing::Closed));
    let visit = "GET / HTTP/1.1\r\nHost: 192.0.2.1\r\nSec-Fetch-Site: none\r\n\r\n";
    assert_eq!(ask(&mut page, at(0), visit.as_bytes()).0.status, Status::Ok);

    // 更改设定与忘记手机的提交同样如此，填写的内容是否可用不影响。
    for (path, form) in [
        (NAME, "name=x"),
        (NAME, "name="),
        (PIN, "pin=2468"),
        (PIN, "pin=x"),
        (FORGET, ""),
    ] {
        let wire = format!(
            "POST {path} HTTP/1.1\r\nHost: 192.0.2.1\r\nOrigin: http://evil.example\r\n\
             Content-Length: {}\r\n\r\n{form}",
            form.len()
        );
        let (response, events) = ask(&mut page, at(0), wire.as_bytes());
        assert_eq!(response.status, Status::Forbidden, "{path} {form}");
        assert!(events.is_empty(), "{path} {form}");
    }
}

#[test]
fn other_paths_are_not_found_and_other_methods_are_not_allowed() {
    let cases = [
        ("GET /favicon.ico HTTP/1.1", Status::NotFound),
        ("GET /pair/ HTTP/1.1", Status::NotFound),
        ("POST /settings/ HTTP/1.1", Status::NotFound),
        ("GET /settings/name HTTP/1.1", Status::NotFound),
        ("POST /settings HTTP/1.1", Status::MethodNotAllowed),
        ("GET /name HTTP/1.1", Status::MethodNotAllowed),
        ("GET /pin HTTP/1.1", Status::MethodNotAllowed),
        ("GET /forget HTTP/1.1", Status::MethodNotAllowed),
        ("HEAD /settings HTTP/1.1", Status::MethodNotAllowed),
        ("POST /journal HTTP/1.1", Status::MethodNotAllowed),
        ("GET /journal/1 HTTP/1.1", Status::NotFound),
        ("HEAD /nothing HTTP/1.1", Status::NotFound),
        ("GET /pair HTTP/1.1", Status::MethodNotAllowed),
        ("GET /unpair HTTP/1.1", Status::MethodNotAllowed),
        ("POST /style.css HTTP/1.1", Status::MethodNotAllowed),
        ("POST / HTTP/1.1", Status::MethodNotAllowed),
        ("HEAD / HTTP/1.1", Status::MethodNotAllowed),
        ("DELETE /pair HTTP/1.1", Status::MethodNotAllowed),
    ];
    for (line, status) in cases {
        let mut page = page(view(Pairing::Closed));
        let wire = format!("{line}\r\nHost: 192.0.2.1\r\n\r\n");

        let (response, events) = ask(&mut page, at(0), wire.as_bytes());

        assert_eq!(response.status, status, "{line}");
        assert!(events.is_empty(), "{line}");
    }
}

#[test]
fn the_home_page_leads_to_the_settings_and_the_settings_lead_back() {
    let mut page = page(view(Pairing::Closed));

    let html = home(&mut page, at(0));
    assert!(html.contains("<a href=\"/settings\">"));

    let html = settings(&mut page, at(0));
    assert!(html.contains("<title>CastLink 样机</title>"));
    assert!(html.contains("<a href=\"/\">返回</a>"));
    // 填写内容的页面不自动重新打开：重新打开会清除尚未提交的内容。
    assert!(!html.contains("http-equiv"));
    assert!(!html.contains("<script"), "网页不使用脚本");
    assert!(!html.contains("class=\"flaw\""));
    // 三栏各有一个表单：现有的名称已填入，现有的口令写在页面上。
    assert_eq!(html.matches("<form method=\"post\"").count(), 3);
    assert!(html.contains(
        "action=\"/name\"><input name=\"name\" value=\"CastLink 样机\" maxlength=\"63\" required"
    ));
    assert!(html.contains("当前的口令：<strong>3939</strong>"));
    assert!(html.contains(
        "action=\"/pin\"><input name=\"pin\" inputmode=\"numeric\" pattern=\"[0-9]{4,8}\" maxlength=\"8\""
    ));
    assert!(html.contains("action=\"/forget\"><button class=\"grave\">"));
    // 查询不影响打开的页面。
    let (response, _) = ask(&mut page, at(0), &get(HOST, "/settings?from=home"));
    assert_eq!(response.status, Status::Ok);
}

#[test]
fn without_a_pin_the_settings_are_only_the_name() {
    // 手机不经口令配对：没有配对口令与已配对的手机两栏。
    let unpaired = View {
        pin: None,
        ..view(Pairing::Unavailable)
    };
    let mut page = page(unpaired);
    let html = home(&mut page, at(0));
    assert!(html.contains("<a href=\"/settings\">更改名称</a>"));
    let html = settings(&mut page, at(0));
    assert_eq!(html.matches("<form method=\"post\"").count(), 1);
    assert!(html.contains("action=\"/name\"><input name=\"name\" value=\"CastLink 样机\""));
    assert!(!html.contains("口令") && !html.contains("已配对的手机"));
    // 相应的两项操作不存在，不论方法；更改名称仍然可用。
    for wire in [
        fill(PIN, "pin", "4826"),
        post(HOST, FORGET, ""),
        get(HOST, PIN),
        get(HOST, FORGET),
    ] {
        let (response, events) = ask(&mut page, at(0), &wire);
        assert_eq!(response.status, Status::NotFound);
        assert!(events.is_empty());
    }
    let (response, events) = ask(&mut page, at(0), &fill(NAME, "name", "后排的屏"));
    assert_eq!(response.status, Status::SeeOther);
    assert_eq!(
        events,
        [Event::Change(Change::Name("后排的屏".to_string()))]
    );
    // 填写的名称不可用时，指出原因的设定页同样只有名称一栏。
    let (response, _) = ask(&mut page, at(0), &fill(NAME, "name", " "));
    assert_eq!(response.status, Status::BadRequest);
    let html = String::from_utf8(response.body.to_vec()).expect("网页应当是文字");
    assert!(html.contains("class=\"flaw\"") && !html.contains("口令"));

    // 有口令时首页上的链接说明三项。
    let mut page = self::page(view(Pairing::Unavailable));
    let html = home(&mut page, at(0));
    assert!(html.contains("<a href=\"/settings\">更改名称与配对口令，或忘记已配对的手机</a>"));
}

#[test]
fn a_name_is_usable_when_it_is_not_empty_fits_and_has_no_control_characters() {
    assert_eq!(name("后排的屏").as_deref(), Some("后排的屏"));
    // 两端的空白不计，其间的空白保留。
    assert_eq!(name("  Rear  Screen \t").as_deref(), Some("Rear  Screen"));
    let longest = "屏".repeat(MOST_NAME_BYTES / 3);
    assert_eq!(longest.len(), MOST_NAME_BYTES);
    assert_eq!(name(&longest), Some(longest.clone()));
    assert_eq!(name(&format!(" {longest} ")), Some(longest.clone()));

    assert_eq!(name(""), None);
    assert_eq!(name(" \t "), None);
    assert_eq!(name(&format!("{longest}a")), None, "超出字节数上限");
    assert_eq!(name("a\u{0}b"), None);
    assert_eq!(name("a\nb"), None);
    assert_eq!(name("a\u{7f}b"), None);
    assert_eq!(name("a\u{85}b"), None);
}

#[test]
fn a_pin_is_usable_when_it_is_four_to_eight_digits() {
    for usable in ["0000", "3939", "12345", "12345678", " 2468 "] {
        assert_eq!(pin(usable).as_deref(), Some(usable.trim()), "{usable:?}");
    }
    for unusable in [
        "",
        "123",
        "123456789",
        "12a4",
        "12 34",
        "-1234",
        "１２３４",
        "12.4",
    ] {
        assert_eq!(pin(unusable), None, "{unusable:?}");
    }
}

#[test]
fn what_is_filled_in_is_reported_as_a_change_and_the_browser_is_sent_back_home() {
    let cases = [
        (
            fill(NAME, "name", " 后排的屏 "),
            Change::Name("后排的屏".to_string()),
        ),
        (fill(PIN, "pin", "2468"), Change::Pin("2468".to_string())),
        (post(HOST, FORGET, ""), Change::Forget),
        // 表单中其余的项不计。
        (
            post(HOST, PIN, &encode(&[("other", "x"), ("pin", "13579")])),
            Change::Pin("13579".to_string()),
        ),
    ];
    for (wire, change) in cases {
        let mut page = page(view(Pairing::Closed));

        let (response, events) = ask(&mut page, at(0), &wire);

        assert_eq!(events, [Event::Change(change)]);
        assert_eq!(
            (response.status, response.location),
            (Status::SeeOther, Some(HOME))
        );
    }
}

#[test]
fn what_is_filled_in_but_unusable_is_not_reported_and_the_page_says_why() {
    let too_long = "a".repeat(MOST_NAME_BYTES + 1);
    let cases = [
        (fill(NAME, "name", ""), "名称不可用"),
        (fill(NAME, "name", "   "), "名称不可用"),
        (fill(NAME, "name", &too_long), "名称不可用"),
        (fill(NAME, "name", "a\u{1}b"), "名称不可用"),
        // 表单中没有该项，或该项无法读出。
        (fill(NAME, "title", "后排的屏"), "名称不可用"),
        (post(HOST, NAME, ""), "名称不可用"),
        (post(HOST, NAME, "name=%E5%89"), "名称不可用"),
        (fill(PIN, "pin", "123"), "口令不可用"),
        (fill(PIN, "pin", "abcd"), "口令不可用"),
        (fill(PIN, "name", "2468"), "口令不可用"),
        (post(HOST, PIN, ""), "口令不可用"),
    ];
    for (wire, flaw) in cases {
        let mut page = page(view(Pairing::Closed));

        let (response, events) = ask(&mut page, at(0), &wire);

        assert!(events.is_empty(), "{wire:?}");
        assert_eq!(response.status, Status::BadRequest, "{wire:?}");
        assert_eq!(response.location, None);
        let html = String::from_utf8(response.body.to_vec()).expect("网页应当是文字");
        // 应答是设定页，其中指出原因，使用者可以重新填写。
        assert!(
            html.contains(&format!("<p class=\"flaw\">{flaw}：")),
            "{html}"
        );
        assert_eq!(html.matches("class=\"flaw\"").count(), 1);
        assert_eq!(html.matches("<form method=\"post\"").count(), 3);
    }
    // 两种原因各自写明限度。
    let mut page = page(view(Pairing::Closed));
    let (response, _) = ask(&mut page, at(0), &fill(NAME, "name", ""));
    assert!(String::from_utf8_lossy(&response.body).contains("至多 63 个字节"));
    let (response, _) = ask(&mut page, at(0), &fill(PIN, "pin", ""));
    assert!(String::from_utf8_lossy(&response.body).contains("须为 4 至 8 位数字"));
}

#[test]
fn while_a_change_is_being_applied_the_page_only_says_so_and_takes_no_action() {
    let mut applying = view(Pairing::Closed);
    applying.applying = true;
    let mut page = page(applying.clone());

    let html = home(&mut page, at(0));
    assert!(html.contains("正在应用新的设定，转接盒即将重新启动"));
    assert!(
        html.contains(&format!("content=\"{REFRESH}\"")),
        "页面自行恢复"
    );
    assert!(!html.contains("<form") && !html.contains("<a "));
    assert!(!html.contains("等待车机与手机") && !html.contains("蓝牙配对"));

    // 各项操作均不上报；设定页回到首页；填写的内容不可用时同样回到首页。
    let mut open = applying.clone();
    open.pairing = Pairing::Open { until: at(180) };
    let cases = [
        (applying.clone(), post(HOST, PAIR, "")),
        (open, post(HOST, UNPAIR, "")),
        (applying.clone(), fill(NAME, "name", "后排的屏")),
        (applying.clone(), fill(NAME, "name", "")),
        (applying.clone(), fill(PIN, "pin", "2468")),
        (applying.clone(), fill(PIN, "pin", "x")),
        (applying.clone(), post(HOST, FORGET, "")),
        (applying.clone(), get(HOST, SETTINGS)),
    ];
    for (shown, wire) in cases {
        show(&mut page, at(1), shown);

        let (response, events) = ask(&mut page, at(1), &wire);

        assert!(events.is_empty(), "{wire:?}");
        assert_eq!(
            (response.status, response.location),
            (Status::SeeOther, Some(HOME)),
            "{wire:?}"
        );
    }

    // 办理完毕（转接盒重新组装）之前，上层不会撤回该项说明；撤回之后各项操作仍然可用。
    show(&mut page, at(2), view(Pairing::Closed));
    assert!(home(&mut page, at(2)).contains("等待车机与手机"));
    let (_, events) = ask(&mut page, at(2), &post(HOST, FORGET, ""));
    assert_eq!(events, [Event::Change(Change::Forget)]);
}

#[test]
fn the_journal_page_lists_what_was_noted_newest_first_with_the_time_of_each_line() {
    let mut page = page(view(Pairing::Closed));
    assert!(home(&mut page, at(0)).contains("<a href=\"/journal\">"));

    // 尚未记入任何一行。
    let html = journal(&mut page, at(0));
    assert!(html.contains("<title>CastLink 样机</title>"));
    assert!(html.contains("<a href=\"/\">返回</a>"));
    assert!(
        html.contains(&format!("content=\"{REFRESH}\"")),
        "页面自动更新"
    );
    assert!(html.contains("<pre></pre>"), "{html}");
    assert!(!html.contains("<form") && !html.contains("<script"));

    note(
        &mut page,
        at(0),
        &["配件的身份：沿用已保存的一份", "已配对的手机：0 部"],
    );
    let later = at(75) + Duration::from_millis(1_260);
    note(&mut page, later, &["状态：等待车机"]);
    note(&mut page, at(4_000), &[]);

    // 打开页面的时刻不影响各行的时刻；同一次记入的各行保持先后。
    let html = journal(&mut page, at(9_000));
    assert_eq!(
        listed(&html),
        [
            "[    76.2 秒] 状态：等待车机",
            "[     0.0 秒] 已配对的手机：0 部",
            "[     0.0 秒] 配件的身份：沿用已保存的一份",
        ]
    );
    assert!(html.contains("至多保留最近 100 行"));
    // 有更改在办理时仍然可以查看。
    let mut applying = view(Pairing::Closed);
    applying.applying = true;
    show(&mut page, at(9_000), applying);
    assert_eq!(listed(&journal(&mut page, at(9_001))).len(), 3);
}

#[test]
fn the_journal_keeps_only_so_many_lines_and_so_much_of_each_line() {
    let mut page = page(view(Pairing::Closed));

    for number in 0..MOST_JOURNAL + 3 {
        note(&mut page, at(number as u64), &[&format!("第 {number} 行")]);
    }
    let html = journal(&mut page, at(500));
    let lines = listed(&html);
    assert_eq!(lines.len(), MOST_JOURNAL);
    // 最新的在前；最早的三行不再保留。
    assert_eq!(lines[0], "[   102.0 秒] 第 102 行");
    assert_eq!(lines[MOST_JOURNAL - 1], "[     3.0 秒] 第 3 行");

    // 一行恰为上限时原样保留；超出时只保留上限之内的字符，多字节的字符不被截开。
    let exact = "行".repeat(MOST_LINE);
    let longer = format!("{exact}尾");
    note(&mut page, at(600), &[&exact, &longer, "<b>&"]);
    let html = journal(&mut page, at(601));
    let lines = listed(&html);
    assert_eq!(lines[2], format!("[   600.0 秒] {exact}"));
    assert_eq!(lines[1], format!("[   600.0 秒] {exact}"));
    // 写入网页的各行一律转义。
    assert_eq!(lines[0], "[   600.0 秒] &lt;b&gt;&amp;");
    assert_eq!(lines.len(), MOST_JOURNAL);
}

#[test]
fn a_tick_changes_nothing() {
    let mut page = page(view(Pairing::Closed));

    page.handle(at(1), Input::Tick);

    assert!(page.poll_output(at(1)).is_none());
    assert_eq!(page.next_wake(), None);
}

/// 配置页叠在服务一侧之上。
type Site = Stack<Server, Page>;

#[test]
fn a_browser_on_a_harsh_network_opens_the_page_and_submits_an_action() {
    sweep(0..30, |seed| {
        let mut sim = Sim::harsh(seed);
        let site: Site = Stack::new(Server::new(Some(80)), Page::new(view(Pairing::Closed)));
        let site = sim.add_node("box", site);
        let to = SocketAddr::new(sim.address(site.id()), 80);
        let host = to.ip().to_string();
        let browser = sim.add_node("browser", Visitor::new());
        let visit = |request| visitor::Command::Visit { to, request };

        sim.command(browser, visit(get(&host, HOME)));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));
        sim.command(browser, visit(post(&host, PAIR, "")));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));
        sim.command(site, Command::Show(view(Pairing::Open { until: at(600) })));
        sim.command(browser, visit(get(&host, HOME)));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));
        sim.command(browser, visit(get(&host, SETTINGS)));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));
        let form = encode(&[("name", "后排的屏")]);
        sim.command(browser, visit(post(&host, NAME, &form)));
        assert!(sim.run_until_quiet(Duration::from_secs(30)));

        let renamed = Event::Change(Change::Name("后排的屏".to_string()));
        assert_eq!(sim.take_events(site), [Event::Pair, renamed]);
        let replies: Vec<Reply> = sim
            .take_events(browser)
            .into_iter()
            .map(|event| match event {
                visitor::Event::Answered { reply, .. } => reply,
                unanswered => panic!("每次访问都应当得到应答：{unanswered:?}"),
            })
            .collect();
        let statuses: Vec<u16> = replies.iter().map(|reply| reply.status).collect();
        assert_eq!(statuses, [200, 303, 200, 200, 303]);
        assert!(replies[0].text().contains("开始配对"));
        assert_eq!(replies[1].header("location"), Some(HOME));
        assert!(replies[2].text().contains("结束配对"));
        assert!(replies[3].text().contains("更改名称"));
        assert_eq!(replies[4].header("location"), Some(HOME));
    });
}
