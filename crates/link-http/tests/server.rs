//! 服务一侧的状态机：请求交给上层，应答写出之后关闭连接；占用的上限与期限；与虚拟浏览器经仿真的网络往来。

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, Census, End, Rng, Sim};
use box_types::stream::{ConnId, ConnectRequest, Notice};
use box_types::{
    Input, InputOf, Instant, Machine, Nothing, Output, OutputOf, Segments, Stack, Strict, Top,
};
use bytes::{Bytes, BytesMut};
use link_http::request::{Method, MOST_HEAD};
use link_http::response::Response;
use link_http::server::{Answer, Asked, Exchange, Server, Serving, MOST_CONNECTIONS, PATIENCE};
use link_http::visitor::{get, post, Command, Event, Reply, Visitor, MOST_REPLY};

const PORT: u16 = 80;
const VISIT: &[u8] = b"GET /status HTTP/1.1\r\nHost: 192.0.2.1\r\n\r\n";

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

type Serve = Strict<Server>;

/// 取尽动作，以 `Debug` 输出记录。
fn drain<M>(machine: &mut M, now: Instant) -> Vec<String>
where
    M: Machine,
    OutputOf<M>: std::fmt::Debug,
{
    let mut seen = Vec::new();
    while let Some(output) = machine.poll_output(now) {
        seen.push(format!("{output:?}"));
    }
    seen
}

/// 在时刻 `now` 交付一项输入，返回由此产生的动作。
fn feed(server: &mut Serve, now: Instant, input: InputOf<Serve>) -> Vec<String> {
    server.handle(now, input);
    drain(server, now)
}

/// 已开始监听的服务一侧。
fn serving() -> Serve {
    let mut server = Strict::new(Server::new(Some(PORT)));
    drain(&mut server, Instant::ORIGIN);
    server
}

fn accepted(conn: u32) -> InputOf<Serve> {
    let from = SocketAddr::from(([192, 0, 2, 9], 0));
    Input::Below(Notice::Accepted {
        port: PORT,
        conn: ConnId(conn),
        from,
    })
}

fn data(conn: u32, bytes: &[u8]) -> InputOf<Serve> {
    Input::Below(Notice::Data {
        conn: ConnId(conn),
        bytes: BytesMut::from(bytes),
    })
}

fn closed(conn: u32) -> InputOf<Serve> {
    Input::Below(Notice::Closed { conn: ConnId(conn) })
}

fn answer(conn: u32, body: &'static str) -> InputOf<Serve> {
    let response = Response::page(body.to_string());
    Input::Above(Answer {
        exchange: Exchange(conn),
        response,
    })
}

/// 自连接 `conn` 拉取至多 `budget` 字节；返回取到的字节与其后的动作。
fn pull(server: &mut Serve, now: Instant, conn: u32, budget: usize) -> (Vec<u8>, Vec<String>) {
    let mut out = Segments::new();
    server.poll_transmit(now, ConnId(conn), budget, &mut out, &mut Top);
    (out.parts().concat(), drain(server, now))
}

/// 没有取到任何字节，其后也没有动作。
fn nothing() -> (Vec<u8>, Vec<String>) {
    (Vec::new(), Vec::new())
}

/// 反复拉取，直至不再有所得；返回取到的全部字节与其间的动作。
fn pull_all(server: &mut Serve, now: Instant, conn: u32) -> (Vec<u8>, Vec<String>) {
    let (mut all, mut acted) = nothing();
    loop {
        let (piece, after) = pull(server, now, conn, 7);
        if piece.is_empty() {
            return (all, acted);
        }
        all.extend(piece);
        acted.extend(after);
    }
}

fn close_of(conn: u32) -> String {
    format!("Below(Close {{ conn: ConnId({conn}) }})")
}

#[test]
fn it_listens_on_its_port_from_the_start() {
    let mut server = Strict::new(Server::new(Some(PORT)));

    assert_eq!(
        drain(&mut server, Instant::ORIGIN),
        ["Below(Listen { port: 80 })"]
    );
    assert_eq!(server.next_wake(), None);
}

#[test]
fn without_a_port_it_does_not_listen() {
    let mut server = Strict::new(Server::new(None));

    assert!(drain(&mut server, Instant::ORIGIN).is_empty());
    assert!(feed(&mut server, at(1), Input::Tick).is_empty());
    assert_eq!(server.next_wake(), None);
}

#[test]
fn a_request_goes_up_once_it_has_arrived_and_the_connection_is_closed_after_the_answer() {
    let mut server = serving();
    let now = at(5);
    let (first, second) = VISIT.split_at(11);

    assert!(feed(&mut server, now, accepted(3)).is_empty());
    assert!(feed(&mut server, now, data(3, first)).is_empty());
    server.handle(now, data(3, second));
    let Some(Output::Above(Asked { exchange, request })) = server.poll_output(now) else {
        panic!("请求到齐时应当交给上层");
    };
    assert_eq!(exchange, Exchange(3));
    assert_eq!(
        (request.method, request.target.as_str()),
        (Method::Get, "/status")
    );
    assert!(drain(&mut server, now).is_empty());
    // 应答给出之前没有可发出的字节。
    assert_eq!(pull(&mut server, now, 3, 100), nothing());

    assert!(feed(&mut server, now, answer(3, "<p>ready</p>")).is_empty());
    assert_eq!(server.inner().visits(), 1);
    let (wire, after) = pull_all(&mut server, now, 3);

    let reply = Reply::parse(&wire).expect("应当是一份完整的应答");
    assert_eq!((reply.status, reply.text().as_str()), (200, "<p>ready</p>"));
    assert_eq!(reply.header("connection"), Some("close"));
    assert_eq!(after, [close_of(3)], "应答取尽之后关闭连接");
    assert_eq!(server.inner().visits(), 0);
    assert_eq!(server.next_wake(), None);
}

#[test]
fn the_answer_is_cut_to_the_budget_and_the_connection_closes_only_when_all_of_it_is_taken() {
    let mut server = serving();
    let now = at(5);
    feed(&mut server, now, accepted(1));
    feed(&mut server, now, data(1, VISIT));
    feed(&mut server, now, answer(1, "body"));

    assert_eq!(pull(&mut server, now, 1, 0), nothing());
    let (piece, after) = pull(&mut server, now, 1, 12);
    assert_eq!(piece, b"HTTP/1.1 200");
    assert!(after.is_empty(), "尚未取尽：不关闭");
    // 其他连接的通道上没有这份应答。
    assert_eq!(pull(&mut server, now, 2, 100), nothing());

    let (rest, after) = pull(&mut server, now, 1, 4096);
    assert!(rest.ends_with(b"\r\n\r\nbody"));
    assert_eq!(after, [close_of(1)]);
    assert_eq!(pull(&mut server, now, 1, 100), nothing());
}

#[test]
fn a_request_that_is_not_adopted_is_answered_by_the_server_itself() {
    let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MOST_HEAD));
    let cases = [
        ("GET / HTTP/3\r\n\r\n", 400),
        (long.as_str(), 413),
        ("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", 501),
    ];
    for (wire, status) in cases {
        let mut server = serving();
        let now = at(1);
        feed(&mut server, now, accepted(4));

        assert!(
            feed(&mut server, now, data(4, wire.as_bytes())).is_empty(),
            "不交给上层"
        );
        let (wire, after) = pull_all(&mut server, now, 4);

        let reply = Reply::parse(&wire).expect("应当是一份完整的应答");
        assert_eq!(reply.status, status);
        assert_eq!(after, [close_of(4)]);
    }
}

#[test]
fn bytes_that_arrive_after_the_request_are_not_handled() {
    let mut server = serving();
    let now = at(1);
    feed(&mut server, now, accepted(1));
    assert_eq!(feed(&mut server, now, data(1, VISIT)).len(), 1);

    assert!(
        feed(&mut server, now, data(1, VISIT)).is_empty(),
        "等待应答期间"
    );
    feed(&mut server, now, answer(1, "once"));
    assert!(
        feed(&mut server, now, data(1, VISIT)).is_empty(),
        "应答写出期间"
    );
    let (wire, _) = pull_all(&mut server, now, 1);
    assert_eq!(
        Reply::parse(&wire).map(|reply| reply.text()),
        Some("once".to_string())
    );

    // 连接已不存在：到达的字节不予处理。
    assert!(feed(&mut server, now, data(1, VISIT)).is_empty());
    assert!(feed(&mut server, now, data(9, VISIT)).is_empty());
}

#[test]
fn an_answer_is_dropped_unless_its_request_is_waiting_for_one() {
    let mut server = serving();
    let now = at(1);

    // 没有这条连接。
    assert!(feed(&mut server, now, answer(7, "nobody")).is_empty());
    // 请求尚未到齐。
    feed(&mut server, now, accepted(1));
    feed(&mut server, now, data(1, &VISIT[..5]));
    assert!(feed(&mut server, now, answer(1, "early")).is_empty());
    assert_eq!(pull(&mut server, now, 1, 100), nothing());
    // 已有应答：再次给出的不予处理。
    feed(&mut server, now, data(1, &VISIT[5..]));
    feed(&mut server, now, answer(1, "first"));
    feed(&mut server, now, answer(1, "second"));
    let (wire, _) = pull_all(&mut server, now, 1);
    assert_eq!(
        Reply::parse(&wire).map(|reply| reply.text()),
        Some("first".to_string())
    );

    // 应答给出之前对端已关闭连接。
    feed(&mut server, now, accepted(2));
    feed(&mut server, now, data(2, VISIT));
    assert!(feed(&mut server, now, closed(2)).is_empty());
    assert_eq!(server.inner().visits(), 0);
    assert!(feed(&mut server, now, answer(2, "late")).is_empty());
    assert_eq!(pull(&mut server, now, 2, 100), nothing());
}

#[test]
fn connections_beyond_the_limit_are_closed_at_once() {
    let mut server = serving();
    let now = at(1);
    let most = MOST_CONNECTIONS as u32;
    for conn in 0..most {
        assert!(
            feed(&mut server, now, accepted(conn)).is_empty(),
            "第 {conn} 条"
        );
        // 每条连接均已交出字节。
        feed(&mut server, now, data(conn, &VISIT[..1]));
    }

    assert_eq!(feed(&mut server, now, accepted(most)), [close_of(most)]);
    assert_eq!(server.inner().visits(), MOST_CONNECTIONS);
    // 被关闭的连接上到达的请求不予处理。
    assert!(feed(&mut server, now, data(most, VISIT)).is_empty());

    // 其中一条办理完毕之后可以再接受一条。
    feed(&mut server, now, closed(0));
    assert!(feed(&mut server, now, accepted(most + 1)).is_empty());
    assert_eq!(feed(&mut server, now, data(most + 1, VISIT)).len(), 1);
}

#[test]
fn when_full_a_new_connection_takes_the_place_of_the_earliest_one_that_sent_nothing() {
    let mut server = serving();
    let most = MOST_CONNECTIONS as u32;
    // 连接 0 至 2 没有交出任何字节，其中连接 1 建立得最早；连接 3 只交出了请求行与各个头，
    // 正文尚未到达；其余各交出了一个字节。
    let begun = |conn: u32| at(if conn == 1 { 1 } else { 10 + u64::from(conn) });
    let mut order: Vec<u32> = (0..most).collect();
    order.swap(0, 1);
    for conn in order {
        assert!(feed(&mut server, begun(conn), accepted(conn)).is_empty());
    }
    let now = at(100);
    feed(
        &mut server,
        now,
        data(3, b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\n"),
    );
    for conn in 4..most {
        feed(&mut server, now, data(conn, &VISIT[..1]));
    }

    // 取代的次序：最早建立的连接 1，然后是连接 0、连接 2。
    for (new, replaced) in [(most, 1), (most + 1, 0), (most + 2, 2)] {
        assert_eq!(feed(&mut server, now, accepted(new)), [close_of(replaced)]);
        assert_eq!(server.inner().visits(), MOST_CONNECTIONS);
        // 新建立的连接随即交出字节，不再是可以被取代的一条。
        assert_eq!(
            feed(&mut server, now, data(new, VISIT)).len(),
            1,
            "正常办理"
        );
    }

    // 已没有未交出字节的连接：新建立的连接当即关闭。
    assert_eq!(feed(&mut server, now, accepted(99)), [close_of(99)]);
    assert_eq!(server.inner().visits(), MOST_CONNECTIONS);
}

#[test]
fn a_connection_that_is_not_done_in_time_is_closed_at_whatever_step_it_is() {
    /// 使连接 0 处于某一步骤。
    type Bring = fn(&mut Serve, Instant);
    let steps: [(&str, Bring); 3] = [
        ("请求尚未到齐", |server, now| {
            feed(server, now, data(0, &VISIT[..9]));
        }),
        ("应答尚未给出", |server, now| {
            feed(server, now, data(0, VISIT));
        }),
        ("应答尚未被取尽", |server, now| {
            feed(server, now, data(0, VISIT));
            feed(server, now, answer(0, "slow reader"));
            assert_eq!(pull(server, now, 0, 9).0.len(), 9);
        }),
    ];
    for (step, bring) in steps {
        let mut server = serving();
        let begun = at(1_000);
        feed(&mut server, begun, accepted(0));
        bring(&mut server, begun + Duration::from_secs(1));
        let due = begun + PATIENCE;

        assert_eq!(server.next_wake(), Some(due), "{step}");
        let before = begun + (PATIENCE - Duration::from_millis(1));
        assert!(feed(&mut server, before, Input::Tick).is_empty(), "{step}");
        assert_eq!(feed(&mut server, due, Input::Tick), [close_of(0)], "{step}");
        assert_eq!(server.inner().visits(), 0, "{step}");
        assert_eq!(server.next_wake(), None, "{step}");
        // 此后给出的应答不予处理。
        assert!(
            feed(&mut server, due, answer(0, "late")).is_empty(),
            "{step}"
        );
        assert_eq!(pull(&mut server, due, 0, 100), nothing(), "{step}");
    }
}

#[test]
fn the_deadline_of_each_connection_runs_from_when_it_was_accepted() {
    let mut server = serving();
    feed(&mut server, at(100), accepted(0));
    feed(&mut server, at(400), accepted(1));

    assert_eq!(server.next_wake(), Some(at(100) + PATIENCE));
    // 到期的连接在收到任何输入时关闭，不只在被唤醒时。
    let later = at(100) + PATIENCE;
    assert_eq!(
        feed(&mut server, later, data(1, &VISIT[..3])),
        [close_of(0)]
    );
    assert_eq!(server.next_wake(), Some(at(400) + PATIENCE));
    assert_eq!(server.inner().visits(), 1);
}

#[test]
fn notices_about_outgoing_connections_change_nothing() {
    let mut server = serving();
    let request = ConnectRequest(1);
    let connected = Notice::Connected {
        request,
        conn: ConnId(5),
    };

    assert!(feed(&mut server, at(1), Input::Below(connected)).is_empty());
    let failed = Notice::ConnectFailed { request };
    assert!(feed(&mut server, at(1), Input::Below(failed)).is_empty());
    assert!(feed(&mut server, at(1), Input::Tick).is_empty());
    assert_eq!(server.inner().visits(), 0);
}

/// 上层：对每个请求应答它的方法、目标与正文。名为 `/silent` 的目标不应答；
/// 形如 `/fill/<字节数>` 的目标应答该长度的正文。
#[derive(Default)]
struct Echo {
    outputs: Vec<Output<Serving, Nothing, Infallible>>,
}

impl Machine for Echo {
    type Down = Serving;
    type Up = Nothing;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let Input::Below(Asked { exchange, request }) = input else {
            return;
        };
        if request.target == "/silent" {
            return;
        }
        let body = String::from_utf8_lossy(&request.body);
        let fill = request.target.strip_prefix("/fill/");
        let text = match fill.and_then(|length| length.parse().ok()) {
            Some(length) => "z".repeat(length),
            None => format!("{:?} {} {body}", request.method, request.target),
        };
        let response = Response::page(text);
        let answer = Answer { exchange, response };
        self.outputs.push(Output::Below(answer));
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        (!self.outputs.is_empty()).then(|| self.outputs.remove(0))
    }
}

type Site = Stack<Server, Echo>;

fn site() -> Site {
    Stack::new(Server::new(Some(PORT)), Echo::default())
}

fn visit(to: SocketAddr, request: Bytes) -> Command {
    Command::Visit { to, request }
}

/// 只剩服务一侧在监听：没有遗留的连接、在途的字节与排定的唤醒。
fn only_listening() -> Census {
    Census {
        listeners: 1,
        ..Census::default()
    }
}

#[test]
fn visitors_on_a_harsh_network_each_get_the_answer_to_their_own_request() {
    sweep(0..40, |seed| {
        let mut sim = Sim::harsh(seed);
        let mut rng = Rng::new(seed);
        let server = sim.add_node("site", site());
        let to = SocketAddr::new(sim.address(server.id()), PORT);
        let visitor = sim.add_node("visitor", Visitor::new());
        let mut expected = Vec::new();
        for number in 0..6 {
            let path = format!("/page/{number}");
            let form = "x".repeat(rng.below(3000) as usize);
            let (request, answer) = if rng.below(2) == 0 {
                (get("192.0.2.1", &path), format!("Get {path} "))
            } else {
                (
                    post("192.0.2.1", &path, &form),
                    format!("Post {path} {form}"),
                )
            };
            sim.command(visitor, visit(to, request));
            expected.push(answer);
            sim.run_for(Duration::from_millis(rng.below(30)));
        }

        assert!(sim.run_until_quiet(Duration::from_secs(60)));

        let mut answers = vec![String::new(); expected.len()];
        for event in sim.take_events(visitor) {
            let Event::Answered { visit, reply } = event else {
                panic!("每次访问都应当得到应答：{event:?}");
            };
            assert_eq!(reply.status, 200);
            answers[visit as usize] = reply.text();
        }
        assert_eq!(answers, expected);
        assert_eq!(sim.machine(visitor).pending(), 0);
        assert_eq!(sim.census(), only_listening());
    });
}

#[test]
fn whatever_bytes_arrive_the_site_neither_breaks_nor_keeps_the_connection() {
    sweep(0..60, |seed| {
        let mut sim = Sim::harsh(seed);
        let mut rng = Rng::new(seed);
        let server = sim.add_node("site", site());
        let to = SocketAddr::new(sim.address(server.id()), PORT);
        let visitor = sim.add_node("visitor", Visitor::new());
        // 任意字节，或一个完整的请求被改动一个字节、截去末尾。
        let noise = if rng.below(2) == 0 {
            let length = rng.below(400) as usize;
            rng.bytes(length)
        } else {
            let mut wire = post("192.0.2.1", "/pair", "minutes=5").to_vec();
            let at = rng.below(wire.len() as u64) as usize;
            wire[at] = rng.bytes(1)[0];
            wire.truncate(wire.len() - rng.below(3) as usize);
            wire
        };
        sim.command(visitor, visit(to, Bytes::from(noise)));
        sim.command(visitor, visit(to, get("192.0.2.1", "/after")));

        assert!(sim.run_until_quiet(PATIENCE * 3));

        let events = sim.take_events(visitor);
        assert_eq!(events.len(), 2, "两次访问各有一个结果：{events:?}");
        let fine = events.iter().any(|event| {
            matches!(event, Event::Answered { visit: 1, reply } if reply.text() == "Get /after ")
        });
        assert!(fine, "其后的访问仍应当得到应答：{events:?}");
        assert_eq!(sim.machine(server).lower().visits(), 0);
        assert_eq!(sim.census(), only_listening());
    });
}

#[test]
fn a_visitor_that_never_finishes_its_request_is_cut_off_and_others_are_served_meanwhile() {
    let mut sim = Sim::new(7);
    let server = sim.add_node("site", site());
    let to = SocketAddr::new(sim.address(server.id()), PORT);
    let slow = sim.add_node("slow", Visitor::new());
    let quick = sim.add_node("quick", Visitor::new());
    // 占满全部连接：请求均不完整，或上层不应答。
    for number in 0..MOST_CONNECTIONS {
        let request = match number % 2 {
            0 => Bytes::from_static(b"GET /unfinished HTTP/1.1\r\n"),
            _ => get("192.0.2.1", "/silent"),
        };
        sim.command(slow, visit(to, request));
    }
    sim.run_for(Duration::from_secs(1));
    assert_eq!(sim.machine(server).lower().visits(), MOST_CONNECTIONS);

    // 此时到达的访问当即被关闭。
    sim.command(quick, visit(to, get("192.0.2.1", "/full")));
    sim.run_for(Duration::from_secs(1));
    assert_eq!(sim.take_events(quick), [Event::Unanswered { visit: 0 }]);

    // 到达期限时，占用的连接全部关闭，其后的访问正常得到应答。
    sim.run_until(Instant::ORIGIN + PATIENCE + Duration::from_millis(100));
    let cut = sim.take_events(slow);
    assert_eq!(cut.len(), MOST_CONNECTIONS);
    assert!(cut
        .iter()
        .all(|event| matches!(event, Event::Unanswered { .. })));
    sim.command(quick, visit(to, get("192.0.2.1", "/free")));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    let events = sim.take_events(quick);
    assert!(
        matches!(&events[..], [Event::Answered { visit: 1, reply }] if reply.text() == "Get /free "),
        "{events:?}"
    );
    assert_eq!(sim.census(), only_listening());
}

#[test]
fn connections_that_send_nothing_do_not_keep_later_visitors_out() {
    let mut sim = Sim::new(11);
    let server = sim.add_node("site", site());
    let to = SocketAddr::new(sim.address(server.id()), PORT);
    let idle = sim.add_node("idle", Visitor::new());
    let quick = sim.add_node("quick", Visitor::new());
    // 占满全部连接，均不交出任何字节：浏览器预先建立而暂不使用的连接即是如此。
    for _ in 0..MOST_CONNECTIONS {
        sim.command(idle, visit(to, Bytes::new()));
        sim.run_for(Duration::from_millis(10));
    }
    assert_eq!(sim.machine(server).lower().visits(), MOST_CONNECTIONS);

    sim.command(quick, visit(to, get("192.0.2.1", "/now")));
    sim.run_for(Duration::from_secs(1));

    let events = sim.take_events(quick);
    assert!(
        matches!(&events[..], [Event::Answered { visit: 0, reply }] if reply.text() == "Get /now "),
        "{events:?}"
    );
    // 被取代的是最早建立的一条。
    assert_eq!(sim.take_events(idle), [Event::Unanswered { visit: 0 }]);
    assert_eq!(sim.machine(server).lower().visits(), MOST_CONNECTIONS - 1);
}

#[test]
fn a_visitor_that_does_not_read_the_answer_is_cut_off_in_time() {
    let mut sim = Sim::new(3);
    let server = sim.add_node("site", site());
    let to = SocketAddr::new(sim.address(server.id()), PORT);
    let visitor = sim.add_node("visitor", Visitor::new());
    // 应答大于链路上在途字节数的上限：对端不读取时无法全部发出。
    for _ in 0..3 {
        sim.command(visitor, visit(to, get("192.0.2.1", "/fill/200000")));
    }
    while sim.links().len() < 3 {
        sim.run_for(Duration::from_micros(100));
    }
    for link in sim.links() {
        sim.stall(link.id, End::Initiator);
    }

    sim.run_for(PATIENCE / 2);
    assert_eq!(sim.machine(server).lower().visits(), 3, "应答尚未被取尽");
    sim.run_until(Instant::ORIGIN + PATIENCE + Duration::from_millis(100));

    assert_eq!(
        sim.machine(server).lower().visits(),
        0,
        "到达期限时全部关闭"
    );
}

#[test]
fn the_visitor_gives_up_on_an_answer_that_is_longer_than_it_reads() {
    // 线上的字节数恰为上限的应答：正文的长度是上限减去其余部分的长度。
    let empty = Response::page(String::new());
    let most = MOST_REPLY - (empty.encode().len() - 1 + 7);
    let mut sim = Sim::new(5);
    let server = sim.add_node("site", site());
    let to = SocketAddr::new(sim.address(server.id()), PORT);
    let visitor = sim.add_node("visitor", Visitor::new());

    sim.command(
        visitor,
        visit(to, get("192.0.2.1", &format!("/fill/{most}"))),
    );
    sim.command(
        visitor,
        visit(to, get("192.0.2.1", &format!("/fill/{}", most + 1))),
    );
    assert!(sim.run_until_quiet(PATIENCE * 2));

    let events = sim.take_events(visitor);
    let read = |event: &Event| match event {
        Event::Answered { visit, reply } => (*visit, Some(reply.body.len())),
        Event::Unanswered { visit } => (*visit, None),
    };
    let mut results: Vec<_> = events.iter().map(read).collect();
    results.sort();
    assert_eq!(results, [(0, Some(most)), (1, None)]);
    assert_eq!(sim.census(), only_listening());
}

#[test]
fn the_visitor_closes_the_connection_as_soon_as_the_answer_is_too_long() {
    let mut visitor = Strict::new(Visitor::new());
    let now = at(1);
    assert!(drain(&mut visitor, now).is_empty());
    let to = SocketAddr::from(([192, 0, 2, 1], PORT));
    let (request, conn) = (ConnectRequest(0), ConnId(4));

    visitor.handle(now, Input::Above(visit(to, get("192.0.2.1", "/"))));
    assert_eq!(drain(&mut visitor, now).len(), 1, "发起连接");
    assert_eq!(visitor.inner().pending(), 1);
    visitor.handle(now, Input::Below(Notice::Connected { request, conn }));
    assert!(drain(&mut visitor, now).is_empty());
    assert_eq!(visitor.inner().pending(), 1);
    let within = BytesMut::zeroed(MOST_REPLY);
    visitor.handle(
        now,
        Input::Below(Notice::Data {
            conn,
            bytes: within,
        }),
    );
    assert!(drain(&mut visitor, now).is_empty(), "恰为上限：继续读取");

    let over = BytesMut::zeroed(1);
    visitor.handle(now, Input::Below(Notice::Data { conn, bytes: over }));
    assert_eq!(
        drain(&mut visitor, now),
        [close_of(4), "Above(Unanswered { visit: 0 })".to_string()]
    );
    assert_eq!(visitor.inner().pending(), 0);
    // 该连接此后的动静不再引起报告。
    visitor.handle(now, Input::Below(Notice::Closed { conn }));
    assert!(drain(&mut visitor, now).is_empty());
}

#[test]
fn the_visitor_reports_what_it_could_not_read() {
    assert_eq!(
        Reply::parse(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab").map(|reply| reply.status),
        Some(200)
    );
    let unreadable: [&[u8]; 8] = [
        b"",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nabc",
        b"HTTP/1.1 200 OK\r\n\r\n",
        b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 OK\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nNo colon\r\nContent-Length: 0\r\n\r\n",
    ];
    for wire in unreadable {
        assert_eq!(
            Reply::parse(wire),
            None,
            "{:?}",
            String::from_utf8_lossy(wire)
        );
    }
    assert_eq!(Reply::parse(b"HTTP/1.1 200 OK\r\n\xFF: 1\r\n\r\n"), None);

    // 没有监听的地址：未能连接。
    let mut sim = Sim::new(1);
    let nobody = sim.add_node("nobody", Visitor::new());
    let visitor = sim.add_node("visitor", Visitor::new());
    let to = SocketAddr::new(sim.address(nobody.id()), PORT);
    sim.command(visitor, visit(to, get("192.0.2.1", "/")));
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
    assert_eq!(sim.take_events(visitor), [Event::Unanswered { visit: 0 }]);
    assert_eq!(sim.census(), Census::default());
}
