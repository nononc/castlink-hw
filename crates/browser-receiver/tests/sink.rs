//! 浏览器接收端的状态机，浏览器一端由用例扮演：页面与各种不予办理的请求；升级为观众的条件与人数上限；
//! 观众就绪时报告能力，画面的大小取自它的窗口；两种解码途径各自得到的格式、画面与片段；观众中途到来、
//! 要求关键帧、接收过慢时的处置；声音；触控的按下、移动、抬起与取消；没有消息的观众、迟迟不发请求的连接
//! 被关闭；最后一个观众离开之后经过一段时间才报告结束；会话要求停止时观众被告知并关闭。

use std::mem;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Duck, Format, Lane, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoPlan};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Phase, Point, Ratio, Touch};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, Segments, Strict, Top};
use browser_receiver::fmp4::{self, Track};
use browser_receiver::page;
use browser_receiver::sink::{
    accepted, fitted, Browser, Settings, COMMON, KEYFRAME_EVERY, LINGER, MOST_CONNECTIONS,
    MOST_LATE, MOST_MESSAGE, MOST_POINTERS, MOST_UNSENT, MOST_VIEWERS, PATIENCE, RESUME_LATE,
    RESUME_UNSENT, SILENCE,
};
use browser_receiver::wire::View;
use bytes::{Bytes, BytesMut};
use link_http::websocket::{self, masked, Message, Opcode, Role};
use serde_json::{json, Value};

const PORT: u16 = 8080;
const HOST: &str = "192.168.4.1:8080";
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

/// 1280×720 的序列参数集与图像参数集（取自 CastLink 的用例素材），各以起始码开头。
const SETS: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac, 0xb2, 0x00, 0xa0, 0x0b, 0x76, 0x02, 0x20, 0x00, 0x00,
    0x03, 0x00, 0x20, 0x00, 0x00, 0x07, 0x81, 0xe3, 0x06, 0x49, 0, 0, 0, 1, 0x68, 0xeb, 0xc3, 0xcb,
    0x22, 0xc0,
];
const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xA0];
const DELTA: &[u8] = &[0, 0, 0, 1, 0x41, 0x9A, 0x38, 0x11];

const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

fn settings() -> Settings {
    Settings::on(Some(PORT), "前排的屏")
}

fn plan() -> Plan {
    let stereo = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: SIZE,
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(stereo),
            guidance: Some(stereo),
            voice: None,
            call: None,
        },
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            keys: false,
            rotary: false,
        },
    }
}

/// 同 [`plan`]，画面的大小不同。
fn resized() -> Plan {
    let mut plan = plan();
    plan.video = Some(VideoPlan {
        codec: Codec::H264,
        size: Size {
            width: 1904,
            height: 672,
        },
        frame_rate: 30,
    });
    plan
}

fn close(conn: ConnId) -> Request {
    Request::Close { conn }
}

fn keyframe_needed() -> SinkNotice {
    SinkNotice::Feedback(Feedback::KeyframeNeeded)
}

fn touch(pointer: u8, phase: Phase, x: u16, y: u16) -> SinkNotice {
    let point = Point {
        x: Ratio(x),
        y: Ratio(y),
    };
    let touch = Touch {
        pointer,
        phase,
        point,
    };
    SinkNotice::Feedback(Feedback::Input(Entered::Touch(touch)))
}

/// 由用例驱动的状态机。
struct Driven {
    sink: Strict<Browser>,
    now: Instant,
    next: u32,
    reported: Vec<SinkNotice>,
    asked: Vec<Request>,
}

impl Driven {
    /// 在端口上监听的状态机；监听的要求已取走。
    fn new() -> Self {
        let mut driven = Driven::with(settings());
        assert_eq!(driven.asked(), [Request::Listen { port: PORT }]);
        driven
    }

    fn with(settings: Settings) -> Self {
        let mut driven = Driven {
            sink: Strict::new(Browser::new(settings)),
            now: Instant::from_origin(Duration::from_secs(100)),
            next: 0,
            reported: Vec::new(),
            asked: Vec::new(),
        };
        driven.settle();
        driven
    }

    fn settle(&mut self) {
        while let Some(output) = self.sink.poll_output(self.now) {
            match output {
                Output::Above(notice) => self.reported.push(notice),
                Output::Below(request) => self.asked.push(request),
                Output::Job(never) => match never {},
            }
        }
    }

    fn feed(&mut self, input: InputOf<Browser>) {
        self.sink.handle(self.now, input);
        self.settle();
    }

    fn command(&mut self, request: SinkRequest) {
        self.feed(Input::Above(request));
    }

    fn content(&mut self, content: Content) {
        self.command(SinkRequest::Content(content));
    }

    /// 经过一段时间，并触发定时唤醒。
    fn pass(&mut self, time: Duration) {
        self.now = self.now + time;
        self.feed(Input::Tick);
    }

    fn wakes_in(&self) -> Option<Duration> {
        let wake = self.sink.next_wake()?;
        Some(wake.saturating_duration_since(self.now))
    }

    /// 建立一条连接。
    fn connect(&mut self) -> ConnId {
        self.next += 1;
        let conn = ConnId(self.next);
        let from = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 4, 20)), 50_000);
        self.feed(Input::Below(Notice::Accepted {
            port: PORT,
            conn,
            from,
        }));
        conn
    }

    fn send(&mut self, conn: ConnId, bytes: &[u8]) {
        self.feed(Input::Below(Notice::Data {
            conn,
            bytes: BytesMut::from(bytes),
        }));
    }

    fn hang_up(&mut self, conn: ConnId) {
        self.feed(Input::Below(Notice::Closed { conn }));
    }

    /// 状态机当前要在该连接上发送的字节，至多 `budget` 个。
    fn sent_within(&mut self, conn: ConnId, budget: usize) -> Vec<u8> {
        let mut out = Segments::new();
        self.sink
            .poll_transmit(self.now, conn, budget, &mut out, &mut Top);
        self.settle();
        out.parts().concat()
    }

    fn sent(&mut self, conn: ConnId) -> Vec<u8> {
        self.sent_within(conn, usize::MAX)
    }

    fn reported(&mut self) -> Vec<SinkNotice> {
        mem::take(&mut self.reported)
    }

    fn asked(&mut self) -> Vec<Request> {
        mem::take(&mut self.asked)
    }

    /// 在一条新的连接上发出一个请求，给出应答的状态行、各个头与正文；应答之后连接被关闭。
    fn fetch(&mut self, request: &str) -> (String, String, Vec<u8>) {
        let conn = self.connect();
        self.send(conn, request.as_bytes());
        let reply = self.sent(conn);
        assert_eq!(self.asked(), [close(conn)], "应答取尽之后关闭连接");
        let end = reply.windows(4).position(|window| window == b"\r\n\r\n");
        let end = end.expect("应答有头");
        let head = String::from_utf8(reply[..end].to_vec()).expect("头是文字");
        let (status, headers) = head.split_once("\r\n").unwrap_or((&head, ""));
        (
            status.to_string(),
            headers.to_string(),
            reply[end + 4..].to_vec(),
        )
    }

    /// 以 `request` 应答的状态码。
    fn status(&mut self, request: &str) -> String {
        let (status, _, _) = self.fetch(request);
        status
    }

    /// 会话下达计划与画面的配置。
    fn start(&mut self) {
        self.command(SinkRequest::Start(plan()));
        self.configure();
    }

    /// 会话下达画面的配置。
    fn configure(&mut self) {
        self.content(Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: Bytes::from_static(SETS),
        }));
    }

    /// 会话下达一帧画面，到达的时刻是此刻。
    fn frame(&mut self, keyframe: bool) {
        let data = if keyframe { IDR } else { DELTA };
        self.content(Content::Video(VideoFrame {
            data: Bytes::from_static(data),
            keyframe,
            received: self.now,
        }));
    }
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {HOST}\r\n\r\n")
}

fn upgrade(extra: &str) -> String {
    format!(
        "GET /stream HTTP/1.1\r\nHost: {HOST}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: {KEY}\r\nSec-WebSocket-Version: 13\r\n{extra}\r\n"
    )
}

/// 浏览器一侧的一个观众。
struct Watcher {
    conn: ConnId,
    frames: websocket::Decoder,
    /// 已读出而尚未交给用例的消息。
    held: Vec<Message>,
}

impl Watcher {
    /// 升级为观众，尚未就绪。
    fn open(driven: &mut Driven) -> Watcher {
        let conn = driven.connect();
        driven.send(conn, upgrade("").as_bytes());
        assert_eq!(driven.sent(conn), websocket::switching(KEY));
        assert_eq!(driven.asked(), []);
        Watcher {
            conn,
            frames: websocket::Decoder::new(Role::Client, 64 << 20),
            held: Vec::new(),
        }
    }

    /// 升级并就绪：`decoder` 是解码的途径，`view` 是窗口的大小。问候已取走。
    fn join(driven: &mut Driven, decoder: &str, view: Option<(u32, u32)>) -> Watcher {
        let mut watcher = Watcher::open(driven);
        let mut ready = json!({"type": "ready", "decoder": decoder});
        if let Some((width, height)) = view {
            ready["viewW"] = json!(width);
            ready["viewH"] = json!(height);
        }
        watcher.say(driven, &ready);
        // 第一条消息是问候；投屏正在进行时其后还有格式等，留给用例。
        let mut messages = watcher.messages(driven);
        let expected = json!({
            "type": "hello", "page": page::version(), "showTouches": true, "audio": true,
            "securePort": 0,
        });
        assert_eq!(messages.remove(0), Message::Text(expected.to_string()));
        watcher.held = messages;
        watcher
    }

    fn say(&mut self, driven: &mut Driven, message: &Value) {
        let text = message.to_string();
        driven.send(
            self.conn,
            &masked(Opcode::Text, text.as_bytes(), [1, 2, 3, 4]),
        );
    }

    fn touches(&mut self, driven: &mut Driven, points: &[(i64, f64, f64)]) {
        let point = |(id, x, y): &(i64, f64, f64)| json!({"id": id, "x": x, "y": y});
        let points: Vec<Value> = points.iter().map(point).collect();
        self.say(driven, &json!({"type": "touches", "points": points}));
    }

    /// 状态机发来的各条消息。
    fn messages(&mut self, driven: &mut Driven) -> Vec<Message> {
        self.frames.push(&driven.sent(self.conn));
        let mut messages = mem::take(&mut self.held);
        while let Some(message) = self.frames.take().expect("帧合格") {
            messages.push(message);
        }
        messages
    }

    /// 状态机发来的各条消息：均为文本，读作 JSON。
    fn texts(&mut self, driven: &mut Driven) -> Vec<Value> {
        let text = |message| match message {
            Message::Text(text) => serde_json::from_str(&text).expect("是 JSON"),
            other => panic!("不是文本：{other:?}"),
        };
        self.messages(driven).into_iter().map(text).collect()
    }

    /// 状态机发来的各条消息：均为二进制。
    fn media(&mut self, driven: &mut Driven) -> Vec<Bytes> {
        let binary = |message| match message {
            Message::Binary(bytes) => bytes,
            other => panic!("不是二进制：{other:?}"),
        };
        self.messages(driven).into_iter().map(binary).collect()
    }
}

fn offered(reported: &[SinkNotice]) -> &SinkOffer {
    match reported {
        [SinkNotice::Offer(offer)] => offer,
        other => panic!("应当恰好报告一次能力：{other:?}"),
    }
}

/// 一个逐帧解码的观众已就绪、会话已下达计划与配置；能力与格式均已取走。
fn showing(decoder: &str) -> (Driven, Watcher) {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, decoder, Some((1280, 720)));
    offered(&driven.reported());
    driven.start();
    watcher.messages(&mut driven);
    (driven, watcher)
}

#[test]
fn without_a_port_nothing_is_listened_on() {
    let mut driven = Driven::with(Settings::on(None, "x"));

    assert_eq!(driven.asked(), []);
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(driven.sink.inner().viewers(), 0);
}

#[test]
fn the_page_is_served_whole_with_its_version_filled_in() {
    let mut driven = Driven::new();

    let (status, headers, body) = driven.fetch(&get("/"));

    assert_eq!(status, "HTTP/1.1 200 OK");
    let body = String::from_utf8(body).expect("页面是文字");
    for header in [
        "Content-Type: text/html; charset=utf-8".to_string(),
        format!("Content-Length: {}", body.len()),
        "Connection: close".to_string(),
        "Cache-Control: no-store".to_string(),
        "X-Content-Type-Options: nosniff".to_string(),
        "X-Frame-Options: DENY".to_string(),
        "Referrer-Policy: no-referrer".to_string(),
        "Content-Security-Policy: frame-ancestors 'none'".to_string(),
    ] {
        assert!(headers.split("\r\n").any(|line| line == header), "{header}");
    }
    assert_eq!(body.len(), page::len());
    assert!(body.starts_with("<!doctype html>") && body.trim_end().ends_with("</html>"));
    let version = page::version();
    assert_eq!(version.len(), 8);
    assert!(body.contains(&format!("var PAGE='{version}';")));
    assert!(!body.contains("@PAGE@"));
    // 查询不影响所取的路径。
    assert_eq!(driven.fetch(&get("/?decoder=mse")).2.len(), body.len());
    assert_eq!(driven.sink.inner().connections(), 0);
}

#[test]
fn the_version_of_the_page_follows_its_text() {
    let (before, after) = page::around();

    // 原文的 FNV-1a：与另行算出的相同。
    let text = format!("{before}@PAGE@{after}");
    let hash = text.bytes().fold(2_166_136_261u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
    });
    assert_eq!(page::version(), format!("{hash:08x}"));
    assert!(before.ends_with("var PAGE='") && after.starts_with("';"));
    assert_eq!(page::KIND, "text/html; charset=utf-8");
}

#[test]
fn requests_that_are_not_for_the_page_or_the_stream_are_refused() {
    let mut driven = Driven::new();

    assert_eq!(driven.status(&get("/other")), "HTTP/1.1 404 Not Found");
    assert_eq!(driven.status(&get("/stream/x")), "HTTP/1.1 404 Not Found");
    let post = format!("POST / HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(driven.status(&post), "HTTP/1.1 405 Method Not Allowed");
    assert_eq!(
        driven.status("nonsense\r\n\r\n"),
        "HTTP/1.1 400 Bad Request"
    );
    let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(9000));
    assert_eq!(driven.status(&long), "HTTP/1.1 413 Content Too Large");
    // 升级的各项不齐全。
    assert_eq!(driven.status(&get("/stream")), "HTTP/1.1 400 Bad Request");
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_request_not_addressed_to_the_box_by_its_address_is_forbidden() {
    let mut driven = Driven::new();
    let with_host = |host: &str| format!("GET / HTTP/1.1\r\n{host}\r\n");

    for host in [
        "",
        "Host: box.example\r\n",
        "Host: box.example:8080\r\n",
        "Host: 192.168.4.1:port\r\n",
        "Host: 192.168.4.1:99999\r\n",
        "Host: 192.168.4.1\r\nHost: 192.168.4.1\r\n",
    ] {
        assert_eq!(
            driven.status(&with_host(host)),
            "HTTP/1.1 403 Forbidden",
            "{host}"
        );
    }
    // 不带端口的地址同样可以；先于方法与路径核对。
    assert_eq!(
        driven.status(&with_host("Host: 10.0.0.1\r\n")),
        "HTTP/1.1 200 OK"
    );
    let post = "POST /x HTTP/1.1\r\nHost: box.example\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(driven.status(post), "HTTP/1.1 403 Forbidden");
}

#[test]
fn only_the_page_itself_may_upgrade_to_a_viewer() {
    let mut driven = Driven::new();

    // 别处的网页发起的连接带有该网页的来源。
    let foreign = upgrade("Origin: http://evil.example\r\n");
    assert_eq!(driven.status(&foreign), "HTTP/1.1 403 Forbidden");
    let secure = upgrade(&format!("Origin: https://{HOST}\r\n"));
    assert_eq!(driven.status(&secure), "HTTP/1.1 403 Forbidden");

    // 本页的来源，或没有来源（不是浏览器）。
    let conn = driven.connect();
    driven.send(
        conn,
        upgrade(&format!("Origin: http://{HOST}\r\n")).as_bytes(),
    );
    assert_eq!(driven.sent(conn), websocket::switching(KEY));
    assert_eq!(driven.asked(), []);
}

#[test]
fn only_so_many_viewers_are_taken() {
    let mut driven = Driven::new();
    let viewers: Vec<Watcher> = (0..MOST_VIEWERS)
        .map(|_| Watcher::open(&mut driven))
        .collect();

    assert_eq!(
        driven.status(&upgrade("")),
        "HTTP/1.1 503 Service Unavailable"
    );

    // 尚未就绪的观众同样占用名额；其中一个离开之后可以再来一个。
    driven.hang_up(viewers[0].conn);
    Watcher::open(&mut driven);
    assert_eq!(MOST_VIEWERS, 4);
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_first_viewer_to_be_ready_brings_the_offer() {
    let mut driven = Driven::new();
    let _opened = Watcher::open(&mut driven);
    assert_eq!(driven.reported(), [], "尚未就绪的观众不带来能力");

    let _first = Watcher::join(&mut driven, "webcodecs", Some((1280, 800)));

    let reported = driven.reported();
    let offer = offered(&reported);
    let video = offer.video.as_ref().expect("有画面");
    assert_eq!(video.codecs, [Codec::H264]);
    // 首先是窗口的大小；内容源无法提供它时，是几种常见的大小之一。
    let sized = |width, height| Size { width, height };
    assert_eq!(
        video.sizes,
        [
            sized(1280, 800),
            sized(1280, 720),
            sized(1920, 1080),
            sized(800, 480)
        ]
    );
    assert_eq!(video.max_frame_rate, 30);
    let pcm = |sample_rate, channels| Format {
        sample_rate,
        channels,
    };
    assert_eq!(offer.audio.media, [pcm(48_000, 2), pcm(44_100, 2)]);
    assert_eq!(offer.audio.guidance, offer.audio.media);
    assert_eq!(offer.audio.voice, [pcm(24_000, 1), pcm(16_000, 1)]);
    assert_eq!(
        offer.audio.call,
        [pcm(16_000, 1), pcm(24_000, 1), pcm(8_000, 1)]
    );
    assert_eq!(offer.microphone, []);
    assert_eq!(
        offer.inputs,
        InputKinds {
            touch: true,
            keys: false,
            rotary: false
        }
    );
    assert_eq!(driven.sink.inner().viewers(), 1);

    // 其后的观众沿用已定的大小：不再报告。
    let _second = Watcher::join(&mut driven, "mse", Some((640, 480)));
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.sink.inner().viewers(), 2);
}

#[test]
fn a_window_that_is_too_small_gets_the_smallest_picture() {
    let mut driven = Driven::new();
    let _watcher = Watcher::join(&mut driven, "webcodecs", Some((100, 50)));

    let reported = driven.reported();
    let video = offered(&reported).video.as_ref().expect("有画面");
    assert_eq!(
        video.sizes[0],
        Size {
            width: 320,
            height: 320
        }
    );
}

#[test]
fn a_viewer_that_says_it_is_ready_twice_is_greeted_once() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();

    watcher.say(&mut driven, &json!({"type": "ready", "decoder": "mse"}));

    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn the_picture_is_sized_to_the_window_within_the_largest_size() {
    let most = Size {
        width: 1920,
        height: 1080,
    };
    let fit = |width, height| {
        let size = fitted(Some(View { width, height }), most, 320);
        (size.width, size.height)
    };
    // 没有给出窗口：取上限。
    assert_eq!(fitted(None, most, 320), most);
    // 不大于上限的窗口原样采用，只取偶数。
    assert_eq!(fit(1280, 800), (1280, 800));
    assert_eq!(fit(1281, 801), (1280, 800));
    assert_eq!(fit(1920, 1080), (1920, 1080));
    // 较宽的窗口以宽为准缩小，较高的以高为准。
    assert_eq!(fit(3840, 1600), (1920, 800));
    assert_eq!(fit(2560, 1440), (1920, 1080));
    assert_eq!(fit(1170, 2532), (498, 1080));
    assert_eq!(fit(2000, 1000), (1920, 960));
    assert_eq!(fit(1000, 2000), (540, 1080));
    // 较宽而不大于上限的窗口同样不放大。
    assert_eq!(fit(800, 400), (800, 400));
    // 一条边不大于上限、另一条超出：按超出的一条缩小。
    assert_eq!(fit(1000, 1200), (900, 1080));
    assert_eq!(fit(2400, 600), (1920, 480));
    // 过小的一边取下限。
    assert_eq!(fit(4000, 100), (1920, 320));
    assert_eq!(fit(10, 10), (320, 320));
    assert_eq!(fit(0, 0), (320, 320));
    assert_eq!(fit(0, 500), (320, 500));
    assert_eq!(fit(500, 0), (500, 320));
    // 下限为奇数时同样取偶数。
    let odd = fitted(
        Some(View {
            width: 5,
            height: 5,
        }),
        most,
        321,
    );
    assert_eq!((odd.width, odd.height), (320, 320));
}

#[test]
fn common_sizes_follow_the_size_of_the_window_in_the_order_of_preference() {
    let sized = |width, height| Size { width, height };
    let most = sized(1920, 1080);
    let (small, middle, large) = (sized(800, 480), sized(1280, 720), sized(1920, 1080));
    assert_eq!(COMMON, [small, middle, large]);
    let listed = |view: Option<(u32, u32)>, most| {
        let view = view.map(|(width, height)| View { width, height });
        accepted(view, most, 320)
    };
    // 首先是按窗口得出的大小；其后有一边不小于它的各种由小到大，余下的由大到小。
    assert_eq!(
        listed(Some((1200, 600)), most),
        [sized(1200, 600), middle, large, small]
    );
    assert_eq!(
        listed(Some((700, 400)), most),
        [sized(700, 400), small, middle, large]
    );
    assert_eq!(
        listed(Some((1900, 1000)), most),
        [sized(1900, 1000), large, middle, small]
    );
    // 只要有一边不小于：竖放的窗口按比例缩小为宽 540、高 1080，各种大小的宽均不小于它。
    assert_eq!(
        listed(Some((1000, 2000)), most),
        [sized(540, 1080), small, middle, large]
    );
    // 一边恰好相等时视为不小于：宽相等，或高相等。
    assert_eq!(
        listed(Some((800, 600)), most),
        [sized(800, 600), small, middle, large]
    );
    assert_eq!(
        listed(Some((1000, 480)), most),
        [sized(1000, 480), small, middle, large]
    );
    // 按窗口得出的大小恰是其中一种时不重复列出；没有给出窗口时即是上限。
    assert_eq!(listed(Some((1280, 720)), most), [middle, large, small]);
    assert_eq!(listed(None, most), [large, middle, small]);
    // 超出上限的各种不列出：上限小于最小的一种时只有按窗口得出的大小。
    assert_eq!(
        listed(Some((1200, 600)), sized(1280, 720)),
        [sized(1200, 600), middle, small]
    );
    assert_eq!(listed(None, sized(1000, 720)), [sized(1000, 720), small]);
    assert_eq!(listed(None, sized(640, 360)), [sized(640, 360)]);
}

#[test]
fn a_viewer_decoding_frames_is_told_the_format_and_given_each_frame() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", Some((1280, 720)));
    driven.reported();

    driven.start();

    let format = json!({
        "type": "format", "decoder": "webcodecs", "codec": "avc1", "description": "",
        "width": 1280, "height": 720, "fps": 30, "name": "前排的屏",
    });
    assert_eq!(watcher.texts(&mut driven), [format]);
    assert_eq!(driven.reported(), []);

    // 关键帧以参数集开头；其后的帧原样发出。时刻是该帧到达的微秒数。
    driven.frame(true);
    driven.pass(Duration::from_millis(40));
    driven.frame(false);
    let media = watcher.media(&mut driven);
    let key = [&[1, 0, 0, 0, 0, 0x05, 0xF5, 0xE1, 0x00][..], SETS, IDR].concat();
    let delta = [&[2, 0, 0, 0, 0, 0x05, 0xF6, 0x7D, 0x40][..], DELTA].concat();
    assert_eq!(media, [key, delta]);
    // 第一帧交给观众时报告一次进展。
    assert_eq!(
        driven.reported(),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );
    driven.frame(false);
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_viewer_playing_segments_is_given_the_init_segment_and_fragments() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "mse", Some((1280, 720)));
    driven.reported();

    driven.start();

    let track = Track::new(SETS, SIZE).expect("参数集可用");
    let messages = watcher.messages(&mut driven);
    let [Message::Text(format), Message::Binary(init)] = messages.as_slice() else {
        panic!("应当是格式与初始化段：{messages:?}");
    };
    let expected = json!({
        "type": "format", "decoder": "mse", "codec": "avc1.64001F", "description": "",
        "width": 1280, "height": 720, "fps": 30, "name": "前排的屏",
    });
    assert_eq!(
        serde_json::from_str::<Value>(format).expect("是 JSON"),
        expected
    );
    assert_eq!(init, &[&[4][..], &track.init()].concat());

    // 每帧一个片段：序号自 1 起，时刻自零起，逐帧累加各帧占用的时长。
    driven.frame(true);
    driven.pass(Duration::from_millis(10));
    driven.frame(false);
    driven.pass(Duration::from_millis(10));
    driven.frame(false);
    let media = watcher.media(&mut driven);
    let sample = |annex_b: &[u8]| fmp4::sample(annex_b).expect("有切片").to_vec();
    let fragment = |sequence, time, duration, keyframe, annex_b: &[u8]| {
        let sample = sample(annex_b);
        let head = fmp4::fragment(sequence, time, duration, keyframe, sample.len() as u32);
        [&head[..], &sample].concat()
    };
    // 第一帧没有前一帧可比：占六十分之一秒；其后各占与前一帧相隔的十毫秒。
    let first = fragment(1, 0, 1500, true, IDR);
    let second = fragment(2, 1500, 900, false, DELTA);
    let third = fragment(3, 2400, 900, false, DELTA);
    assert_eq!(
        media[0],
        [&[5, 0, 0, 0, 0, 0x05, 0xF5, 0xE1, 0x00][..], &first].concat()
    );
    assert_eq!(media[1][0], 6);
    assert_eq!(media[1][9..], second);
    assert_eq!(media[2][9..], third);
    assert_eq!(media.len(), 3);
    assert_eq!(
        driven.reported(),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );
}

#[test]
fn the_time_a_fragment_takes_is_kept_between_a_millisecond_and_a_sixtieth_of_a_second() {
    let (mut driven, mut watcher) = showing("mse");
    let duration = |fragment: &Bytes| {
        // 片段的头之后：`moof` 中 `trun` 的时长位于固定的位置。
        let at = 9 + 8 + 16 + 8 + 16 + 20 + 12 + 8;
        u32::from_be_bytes(fragment[at..at + 4].try_into().expect("四个字节"))
    };
    driven.frame(true);

    // 相隔过短（成批到达）、过长（画面静止之后）时各取下限与上限。
    for (apart, expected) in [
        (0, 90),
        (1, 90),
        (5, 450),
        (16, 1440),
        (17, 1500),
        (5000, 1500),
    ] {
        driven.pass(Duration::from_millis(apart));
        driven.frame(false);
        let media = watcher.media(&mut driven);
        assert_eq!(duration(media.last().expect("有片段")), expected, "{apart}");
    }
}

#[test]
fn parameter_sets_that_cannot_be_muxed_leave_segment_viewers_uninformed() {
    let mut driven = Driven::new();
    let mut frames = Watcher::join(&mut driven, "webcodecs", None);
    let mut segments = Watcher::join(&mut driven, "mse", None);
    driven.reported();
    driven.command(SinkRequest::Start(plan()));

    // 只有序列参数集，没有图像参数集。
    let sets = Bytes::from_static(&SETS[..28]);
    driven.content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: sets,
    }));
    driven.frame(true);

    assert_eq!(segments.messages(&mut driven), []);
    assert_eq!(
        frames.messages(&mut driven).len(),
        2,
        "逐帧解码的观众不受影响"
    );
}

#[test]
fn a_frame_without_a_slice_makes_no_fragment_and_takes_no_time() {
    let (mut driven, mut watcher) = showing("mse");
    driven.frame(true);
    watcher.media(&mut driven);

    // 只有增强信息的一帧：不是样本。
    driven.content(Content::Video(VideoFrame {
        data: Bytes::from_static(&[0, 0, 0, 1, 0x06, 0x05, 0x01, 0xAA, 0x80]),
        keyframe: false,
        received: driven.now,
    }));
    assert_eq!(watcher.media(&mut driven), [] as [Bytes; 0]);

    // 下一个片段的序号与时刻接在此前的片段之后。
    driven.pass(Duration::from_millis(10));
    driven.frame(false);
    let media = watcher.media(&mut driven);
    let sample = fmp4::sample(DELTA).expect("有切片");
    let head = fmp4::fragment(2, 1500, 900, false, sample.len() as u32);
    assert_eq!(media[0][9..9 + head.len()], head);
}

#[test]
fn content_without_a_plan_or_a_configuration_goes_nowhere() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();

    // 没有计划：配置、画面与声音均不处理。
    driven.content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(SETS),
    }));
    driven.frame(true);
    driven.content(Content::AudioStart {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    });
    driven.content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from_static(&[0; 8]),
        received: driven.now,
    }));
    assert_eq!(watcher.messages(&mut driven), []);

    // 有计划而尚无配置：画面不处理。
    driven.command(SinkRequest::Start(plan()));
    driven.frame(true);
    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn a_plan_without_a_picture_tells_no_format() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();
    let silent = Plan {
        video: None,
        ..plan()
    };

    driven.command(SinkRequest::Start(silent));
    driven.content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(SETS),
    }));

    assert_eq!(watcher.messages(&mut driven), []);
}

#[test]
fn a_viewer_that_arrives_during_a_projection_starts_at_the_next_keyframe() {
    let (mut driven, mut first) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    first.media(&mut driven);

    let mut late = Watcher::join(&mut driven, "mse", None);

    // 它得到格式与初始化段，并为它请求一个关键帧；不再报告能力。
    assert_eq!(late.messages(&mut driven).len(), 2);
    assert_eq!(driven.reported(), [keyframe_needed()]);

    // 关键帧到达之前的帧不发给它，也不为它重复请求；已在接收的观众不受影响。
    driven.frame(false);
    assert_eq!(late.messages(&mut driven), []);
    assert_eq!(first.media(&mut driven).len(), 1);
    assert_eq!(driven.reported(), []);

    driven.frame(true);
    driven.frame(false);
    assert_eq!(late.media(&mut driven).len(), 2);
    assert_eq!(first.media(&mut driven).len(), 2);
    assert_eq!(driven.reported(), [], "进展只报告一次");
}

#[test]
fn a_frame_that_reaches_no_viewer_is_not_the_first_picture() {
    let (mut driven, mut watcher) = showing("webcodecs");

    // 观众尚未接上关键帧：该帧不发给它，只为它请求关键帧。
    driven.frame(false);

    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    driven.frame(true);
    assert_eq!(
        driven.reported(),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );
}

#[test]
fn a_new_configuration_is_told_to_every_viewer_and_restarts_them_at_a_keyframe() {
    let (mut driven, mut watcher) = showing("mse");
    driven.frame(true);
    watcher.media(&mut driven);
    driven.reported();

    driven.content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(SETS),
    }));

    assert_eq!(watcher.messages(&mut driven).len(), 2, "格式与初始化段");
    // 其后的帧在关键帧之前不发；为它请求一个关键帧。
    driven.frame(false);
    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    driven.frame(true);
    assert_eq!(watcher.media(&mut driven).len(), 1);
}

#[test]
fn a_new_plan_with_the_same_picture_leaves_the_viewers_where_they_are() {
    for decoder in ["webcodecs", "mse"] {
        let (mut driven, mut watcher) = showing(decoder);
        driven.frame(true);
        watcher.media(&mut driven);
        driven.reported();

        // 只有声音与输入有变化：不再告知格式，也不请求关键帧，其后的一帧按此前的进度送达。
        let mut changed = plan();
        changed.audio.guidance = None;
        changed.inputs.touch = false;
        driven.command(SinkRequest::Start(changed));
        assert_eq!(watcher.messages(&mut driven), [], "{decoder}");
        driven.frame(false);
        assert_eq!(watcher.media(&mut driven).len(), 1, "{decoder}");
        assert_eq!(driven.reported(), [], "{decoder}");

        // 此后到来的观众得到的仍是此前的配置。
        let mut late = Watcher::join(&mut driven, decoder, None);
        let told = late.messages(&mut driven);
        let format: Value = match &told[0] {
            Message::Text(text) => serde_json::from_str(text).expect("是 JSON"),
            other => panic!("不是文本：{other:?}"),
        };
        assert_eq!(format["type"], "format", "{decoder}");
    }
}

#[test]
fn a_new_plan_with_another_picture_makes_the_viewers_wait_for_its_configuration() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    watcher.media(&mut driven);
    driven.reported();

    driven.command(SinkRequest::Start(resized()));

    // 新的配置到达之前，画面不发给观众，也不为它请求关键帧。
    driven.frame(true);
    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), []);
    // 新的配置到达：告知新的格式，画面的大小是新的计划中的大小；自下一个关键帧起接收。
    driven.configure();
    let told = watcher.texts(&mut driven);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["type"], "format");
    assert_eq!(
        (&told[0]["width"], &told[0]["height"]),
        (&json!(1904), &json!(672))
    );
    driven.frame(true);
    assert_eq!(watcher.media(&mut driven).len(), 1);
}

#[test]
fn a_new_plan_stops_the_lanes_whose_format_changed_and_no_others() {
    let (mut driven, mut watcher) = showing("webcodecs");
    let stereo = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    let piece = |lane| {
        Content::Audio(AudioFrame {
            lane,
            data: Bytes::from_static(&[1, 2, 3, 4]),
            received: Instant::ORIGIN,
        })
    };
    for lane in [Lane::Media, Lane::Guidance] {
        driven.content(Content::AudioStart {
            lane,
            format: stereo,
        });
    }

    // 播报一路的格式有变化：该路停止，媒体一路继续。
    let mut changed = plan();
    changed.audio.guidance = Some(Format {
        sample_rate: 44_100,
        channels: 2,
    });
    driven.command(SinkRequest::Start(changed));
    driven.content(piece(Lane::Guidance));
    assert_eq!(watcher.messages(&mut driven), []);
    driven.content(piece(Lane::Media));
    assert_eq!(watcher.media(&mut driven).len(), 1);

    // 画面有变化的计划使各路一概停止。
    let mut resized = plan();
    resized.video = None;
    driven.command(SinkRequest::Start(resized));
    driven.content(piece(Lane::Media));
    assert_eq!(watcher.messages(&mut driven), []);
}

#[test]
fn a_page_that_asks_for_a_keyframe_is_asked_for_once_until_it_gets_one() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();

    watcher.say(&mut driven, &json!({"type": "keyframe"}));
    watcher.say(&mut driven, &json!({"type": "keyframe"}));
    assert_eq!(driven.reported(), [keyframe_needed()]);

    // 它仍在接收：其后的帧仍然发给它；关键帧到达之后可以再次请求。
    driven.frame(false);
    driven.frame(true);
    assert_eq!(watcher.media(&mut driven).len(), 3);
    watcher.say(&mut driven, &json!({"type": "keyframe"}));
    assert_eq!(driven.reported(), [keyframe_needed()]);
}

#[test]
fn while_a_viewer_plays_segments_a_keyframe_is_asked_for_every_so_many_frames() {
    let (mut driven, _watcher) = showing("mse");
    driven.frame(true);
    driven.reported();
    // 每秒三十帧时取四秒的帧数。
    let every = (30 * 4).max(KEYFRAME_EVERY);

    for _ in 0..every - 1 {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), []);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    // 关键帧到达之前不重复请求；到达之后重新计数。
    for _ in 0..every {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), []);
    driven.frame(true);
    for _ in 0..every {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), [keyframe_needed()]);
    assert_eq!(KEYFRAME_EVERY, 60);
}

#[test]
fn a_keyframe_is_asked_for_periodically_whichever_viewer_plays_segments() {
    // 先到的观众播放分片的 MP4，后到的逐帧解码。
    let (mut driven, _segments) = showing("mse");
    let mut frames = Watcher::join(&mut driven, "webcodecs", None);
    frames.messages(&mut driven);
    driven.frame(true);
    driven.reported();
    let every = (30 * 4).max(KEYFRAME_EVERY);

    for _ in 0..every {
        driven.frame(false);
    }

    assert_eq!(driven.reported(), [keyframe_needed()]);
}

/// 同 [`plan`]，每秒的帧数不同。
fn paced(frame_rate: u8) -> Plan {
    let mut plan = plan();
    plan.video = Some(VideoPlan {
        codec: Codec::H264,
        size: SIZE,
        frame_rate,
    });
    plan
}

#[test]
fn the_frames_between_periodic_keyframes_follow_the_frame_rate_of_the_plan() {
    // 计划由另一个接收端决定时，其中每秒的帧数可以高于本接收端设定的上限。
    let mut driven = Driven::new();
    let _watcher = Watcher::join(&mut driven, "mse", None);
    driven.command(SinkRequest::Start(paced(60)));
    driven.configure();
    driven.frame(true);
    driven.reported();

    // 每秒六十帧时同样取四秒的帧数。
    for _ in 0..60 * 4 - 1 {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), []);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
}

#[test]
fn at_a_low_frame_rate_a_keyframe_is_still_asked_for_every_sixty_frames() {
    let mut driven = Driven::new();
    let _watcher = Watcher::join(&mut driven, "mse", None);
    driven.command(SinkRequest::Start(paced(10)));
    driven.configure();
    driven.frame(true);
    driven.reported();

    for _ in 0..KEYFRAME_EVERY - 1 {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), []);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
}

#[test]
fn viewers_decoding_frames_need_no_periodic_keyframe() {
    let (mut driven, _watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();

    for _ in 0..500 {
        driven.frame(false);
    }

    assert_eq!(driven.reported(), []);
}

#[test]
fn a_viewer_that_cannot_keep_up_is_skipped_until_it_has_caught_up() {
    let (mut driven, mut slow) = showing("webcodecs");
    let mut quick = Watcher::join(&mut driven, "webcodecs", None);
    quick.messages(&mut driven);
    driven.reported();
    driven.frame(true);
    quick.media(&mut driven);
    // 一帧很大的画面：较慢的观众迟迟不取走，待发送的数据超过上限。
    let large = Bytes::from([DELTA, &vec![0x55; MOST_UNSENT]].concat());
    driven.content(Content::Video(VideoFrame {
        data: large,
        keyframe: false,
        received: driven.now,
    }));
    assert_eq!(quick.media(&mut driven).len(), 1);
    driven.reported();

    // 此后的画面与声音不再向它追加；另一个观众不受影响。
    driven.content(Content::AudioStart {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    });
    driven.frame(false);
    driven.content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from_static(&[1, 2, 3, 4]),
        received: driven.now,
    }));
    driven.frame(true);
    assert_eq!(quick.messages(&mut driven).len(), 3);
    assert_eq!(driven.reported(), []);

    // 它取走了积压的数据：此前的两帧完整到达，此后的三项没有。
    assert_eq!(slow.media(&mut driven).len(), 2);

    // 它自下一个关键帧起继续接收：其间为它请求一个关键帧。
    driven.frame(false);
    assert_eq!(slow.messages(&mut driven), []);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    driven.frame(true);
    driven.frame(false);
    assert_eq!(slow.media(&mut driven).len(), 2);
    assert_eq!(quick.media(&mut driven).len(), 3);
    assert_eq!(MOST_UNSENT, 4 << 20);
}

#[test]
fn a_viewer_that_fell_behind_resumes_only_once_well_below_the_limit() {
    let (mut driven, slow) = showing("webcodecs");
    driven.frame(true);
    let large = Bytes::from([DELTA, &vec![0x55; MOST_UNSENT]].concat());
    driven.content(Content::Video(VideoFrame {
        data: large,
        keyframe: false,
        received: driven.now,
    }));
    driven.reported();
    driven.frame(false);
    assert_eq!(driven.reported(), []);

    // 它取走一小部分：待发送的数据略低于上限，尚不为它请求关键帧。
    driven.sent_within(slow.conn, 64 * 1024);
    driven.frame(false);
    assert_eq!(driven.reported(), []);

    // 待发送的数据恰比恢复的门限多一个字节时仍然如此。
    // 此前排队的是关键帧（帧头两个字节）与很大的一帧（帧头十个字节），各带种类与时刻九个字节。
    let key = 2 + 9 + SETS.len() + IDR.len();
    let queued = key + 10 + 9 + DELTA.len() + MOST_UNSENT - 64 * 1024;
    driven.sent_within(slow.conn, queued - RESUME_UNSENT - 1);
    driven.frame(false);
    assert_eq!(driven.reported(), []);

    // 降到门限时才为它请求关键帧，它自该关键帧起继续接收。
    driven.sent_within(slow.conn, 1);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    assert_eq!(RESUME_UNSENT, MOST_UNSENT / 2);
}

#[test]
fn a_viewer_that_does_not_read_gets_no_answers_so_what_is_queued_for_it_stays_bounded() {
    let (mut driven, mut slow) = showing("webcodecs");
    driven.frame(true);
    let large = Bytes::from([DELTA, &vec![0x55; MOST_UNSENT]].concat());
    driven.content(Content::Video(VideoFrame {
        data: large,
        keyframe: false,
        received: driven.now,
    }));

    // 它不取走数据，却不断探询：均不应答。
    for _ in 0..50 {
        slow.say(&mut driven, &json!({"type": "ping", "t0": 1}));
        driven.send(slow.conn, &masked(Opcode::Ping, b"abc", [9; 4]));
    }
    assert_eq!(slow.media(&mut driven).len(), 2, "只有此前的两帧画面");
    assert_eq!(driven.asked(), [], "它没有因此被关闭");

    // 积压的数据取走之后，探询重新得到应答。
    slow.say(&mut driven, &json!({"type": "ping", "t0": 2}));
    driven.send(slow.conn, &masked(Opcode::Ping, b"abc", [9; 4]));
    assert_eq!(slow.messages(&mut driven).len(), 2);
}

#[test]
fn a_viewer_told_to_go_gets_no_answers() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));

    watcher.say(&mut driven, &json!({"type": "ping", "t0": 1}));
    driven.send(watcher.conn, &masked(Opcode::Ping, b"abc", [9; 4]));

    // 告知结束与关闭之后再无内容。
    let end = json!({"type": "end", "code": "not-started"}).to_string();
    let expected = [
        &websocket::header(Opcode::Text, end.len())[..],
        end.as_bytes(),
        &[0x88, 0x00],
    ]
    .concat();
    assert_eq!(driven.sent(watcher.conn), expected);
}

#[test]
fn data_exactly_at_the_limit_is_not_yet_too_much() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    watcher.media(&mut driven);
    // 待发送的数据恰为上限：帧头十个字节，种类与时刻九个字节。
    let filler = vec![0x55; MOST_UNSENT - 10 - 9 - DELTA.len()];
    driven.content(Content::Video(VideoFrame {
        data: Bytes::from([DELTA, &filler].concat()),
        keyframe: false,
        received: driven.now,
    }));

    driven.frame(false);

    assert_eq!(watcher.media(&mut driven).len(), 2);
}

/// 相邻两帧的间隔：每秒 50 帧。
const APART: Duration = Duration::from_millis(20);
/// 一帧不是关键帧的画面在连接上占用的字节数：帧头两个字节，种类与时刻九个字节。
const EACH: usize = 2 + 9 + DELTA.len();

/// 观众自关键帧起不取走数据，画面每隔 [`APART`] 到达一帧，共 `frames` 帧。
fn unread(frames: u32) -> (Driven, Watcher) {
    let (mut driven, watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    for _ in 0..frames {
        driven.pass(APART);
        driven.frame(false);
    }
    (driven, watcher)
}

#[test]
fn a_viewer_whose_unsent_pictures_span_more_than_the_limit_is_skipped_whatever_their_size() {
    assert_eq!(MOST_LATE, Duration::from_secs(1));
    // 关键帧之后的 50 帧：最后一帧到达时，尚未取走的最早一帧恰已等待了上限的时长。
    let (mut driven, mut slow) = unread(50);
    let mut quick = Watcher::join(&mut driven, "webcodecs", None);
    quick.messages(&mut driven);
    driven.reported();

    // 再到达的画面与声音不再向它追加，它的探询不应答；另一个观众不受影响。
    driven.pass(APART);
    driven.frame(true);
    driven.content(Content::AudioStart {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    });
    driven.content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from_static(&[1, 2, 3, 4]),
        received: driven.now,
    }));
    slow.say(&mut driven, &json!({"type": "ping", "t0": 1}));
    assert_eq!(quick.messages(&mut driven).len(), 2);
    assert_eq!(driven.reported(), []);
    // 待发送的数据远少于字节数的上限。
    let waiting = slow.media(&mut driven);
    assert_eq!(waiting.len(), 51, "关键帧与其后的 50 帧");
    assert!(waiting.iter().map(Bytes::len).sum::<usize>() < MOST_UNSENT / 1000);

    // 它取走了积压的数据：自下一个关键帧起继续接收，其间为它请求一个关键帧。
    driven.frame(false);
    assert_eq!(slow.messages(&mut driven), []);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    driven.frame(true);
    assert_eq!(slow.media(&mut driven).len(), 1);
}

#[test]
fn a_viewer_that_fell_behind_in_time_resumes_only_once_what_waits_spans_half_the_limit() {
    assert_eq!(RESUME_LATE, MOST_LATE / 2);
    let (mut driven, slow) = unread(50);
    driven.pass(APART);
    driven.frame(false);
    assert_eq!(driven.reported(), []);

    // 它取走关键帧与其后的 23 帧：尚未取走的各帧先后相隔 26 个间隔，比恢复的门限多一个间隔。
    let key = 2 + 9 + SETS.len() + IDR.len();
    let taken = key + 23 * EACH;
    assert_eq!(driven.sent_within(slow.conn, taken).len(), taken);
    driven.frame(false);
    assert_eq!(driven.reported(), []);

    // 再取走一帧而差一个字节时仍然如此；该帧取尽时才为它请求关键帧。
    driven.sent_within(slow.conn, EACH - 1);
    driven.frame(false);
    assert_eq!(driven.reported(), []);
    driven.sent_within(slow.conn, 1);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
}

#[test]
fn a_viewer_that_takes_each_picture_in_time_is_never_skipped_however_long_the_picture_stood_still()
{
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    assert_eq!(watcher.media(&mut driven).len(), 1);

    // 画面静止的时长超过上限：没有尚未取走的画面，此后到达的一帧仍然交给它。
    driven.pass(MOST_LATE * 3);
    driven.frame(false);
    assert_eq!(watcher.media(&mut driven).len(), 1);
    assert_eq!(driven.reported(), []);

    // 它取走了一帧的一部分之后停下：该帧仍算作尚未取走，等待超过上限之后不再向它追加。
    driven.frame(false);
    let part = driven.sent_within(watcher.conn, EACH - 1);
    watcher.frames.push(&part);
    driven.pass(MOST_LATE);
    driven.frame(false);
    driven.pass(Duration::from_millis(1));
    driven.frame(false);
    assert_eq!(watcher.media(&mut driven).len(), 2);
}

#[test]
fn pictures_that_arrive_together_do_not_count_as_time_fallen_behind() {
    // 成批到达的各帧之间没有时间：为数再多也不致被跳过。
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    for _ in 0..500 {
        driven.frame(false);
    }
    assert_eq!(watcher.media(&mut driven).len(), 501);
    assert_eq!(driven.reported(), []);
}

#[test]
fn pictures_that_arrive_together_wait_until_the_last_of_them_is_taken() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    assert_eq!(watcher.media(&mut driven).len(), 1);

    // 同一时刻到达的两帧，它只取走前一帧：后一帧仍算作尚未取走，等待超过上限之后不再向它追加。
    driven.frame(false);
    driven.frame(false);
    let first = driven.sent_within(watcher.conn, EACH);
    watcher.frames.push(&first);
    driven.pass(MOST_LATE);
    driven.frame(false);
    driven.pass(Duration::from_millis(1));
    driven.frame(false);
    assert_eq!(watcher.media(&mut driven).len(), 3);
}

#[test]
fn sound_is_sent_in_the_format_its_lane_started_with() {
    let (mut driven, mut watcher) = showing("webcodecs");
    let mono = Format {
        sample_rate: 24_000,
        channels: 1,
    };
    let piece = |lane| {
        Content::Audio(AudioFrame {
            lane,
            data: Bytes::from_static(&[1, 2, 3, 4]),
            received: Instant::from_origin(Duration::from_micros(0x0102_0304)),
        })
    };

    // 尚未开始的一路不出声。
    driven.content(piece(Lane::Voice));
    assert_eq!(watcher.messages(&mut driven), []);

    driven.content(Content::AudioStart {
        lane: Lane::Voice,
        format: mono,
    });
    driven.content(piece(Lane::Voice));
    driven.content(piece(Lane::Media));
    let expected = [
        3, 0, 0, 0, 0, 1, 2, 3, 4, 0x00, 0x00, 0x5D, 0xC0, 1, 3, 1, 2, 3, 4,
    ];
    assert_eq!(
        watcher.media(&mut driven),
        [Bytes::copy_from_slice(&expected)]
    );

    // 停止之后不再出声；其余几种内容不发给页面。
    driven.content(Content::AudioStop { lane: Lane::Voice });
    driven.content(piece(Lane::Voice));
    driven.content(Content::Duck(Duck {
        percent: 30,
        ramp: Duration::ZERO,
    }));
    driven.content(Content::MicrophoneOpen { format: mono });
    driven.content(Content::MicrophoneClose);
    assert_eq!(watcher.messages(&mut driven), []);
    assert_eq!(driven.reported(), []);
}

#[test]
fn sound_goes_to_every_ready_viewer_but_not_to_one_still_unready() {
    let (mut driven, mut first) = showing("webcodecs");
    let mut second = Watcher::join(&mut driven, "mse", None);
    second.messages(&mut driven);
    let mut unready = Watcher::open(&mut driven);
    driven.content(Content::AudioStart {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    });

    driven.content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from_static(&[0; 8]),
        received: driven.now,
    }));

    assert_eq!(first.media(&mut driven).len(), 1);
    assert_eq!(second.media(&mut driven).len(), 1);
    assert_eq!(unready.messages(&mut driven), []);
}

#[test]
fn touches_are_reported_as_they_begin_move_and_end() {
    let (mut driven, mut watcher) = showing("webcodecs");

    watcher.touches(&mut driven, &[(7, 0.0, 1.0)]);
    assert_eq!(driven.reported(), [touch(0, Phase::Began, 0, 65_535)]);

    // 位置不变时不报告；有变时报告移动。第二个触点按下。
    watcher.touches(&mut driven, &[(7, 0.0, 1.0)]);
    assert_eq!(driven.reported(), []);
    watcher.touches(&mut driven, &[(7, 0.5, 0.25), (9, 1.0, 0.0)]);
    assert_eq!(
        driven.reported(),
        [
            touch(0, Phase::Moved, 32_768, 16_384),
            touch(1, Phase::Began, 65_535, 0)
        ]
    );

    // 列表中不再出现的触点抬起，位置是它最后报告的位置；空出的编号可以再用。
    watcher.touches(&mut driven, &[(9, 1.0, 0.0)]);
    assert_eq!(driven.reported(), [touch(0, Phase::Ended, 32_768, 16_384)]);
    watcher.touches(&mut driven, &[(9, 1.0, 0.0), (3, 0.1, 0.1)]);
    assert_eq!(driven.reported(), [touch(0, Phase::Began, 6_554, 6_554)]);
    watcher.touches(&mut driven, &[]);
    assert_eq!(
        driven.reported(),
        [
            touch(1, Phase::Ended, 65_535, 0),
            touch(0, Phase::Ended, 6_554, 6_554)
        ]
    );
}

#[test]
fn positions_outside_the_picture_are_taken_at_its_edge() {
    let (mut driven, mut watcher) = showing("webcodecs");

    watcher.touches(&mut driven, &[(1, -0.5, 1.5)]);

    assert_eq!(driven.reported(), [touch(0, Phase::Began, 0, 65_535)]);
}

#[test]
fn viewers_share_one_set_of_pointer_numbers_up_to_the_limit() {
    let (mut driven, mut first) = showing("webcodecs");
    let mut second = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();

    first.touches(&mut driven, &[(1, 0.5, 0.5)]);
    second.touches(&mut driven, &[(1, 0.5, 0.5)]);
    assert_eq!(
        driven.reported(),
        [
            touch(0, Phase::Began, 32_768, 32_768),
            touch(1, Phase::Began, 32_768, 32_768)
        ]
    );

    // 第一个观众换成十个新的触点：原有的一个抬起，空闲的九个编号各给一个，第十个不予采用。
    let many: Vec<(i64, f64, f64)> = (10..20).map(|id| (id, 0.0, 0.0)).collect();
    first.touches(&mut driven, &many);
    let began = driven.reported();
    assert_eq!(began.len(), 1 + usize::from(MOST_POINTERS) - 1);
    assert_eq!(began[0], touch(0, Phase::Ended, 32_768, 32_768));
    assert_eq!(began[1], touch(0, Phase::Began, 0, 0));
    assert_eq!(
        began[2],
        touch(2, Phase::Began, 0, 0),
        "编号 1 由另一个观众占用"
    );
    assert_eq!(began[9], touch(9, Phase::Began, 0, 0));
    assert_eq!(MOST_POINTERS, 10);

    // 编号已用尽：另一个观众新的触点不予采用；有触点抬起之后才有编号可用。
    second.touches(&mut driven, &[(1, 0.5, 0.5), (2, 0.0, 0.0)]);
    assert_eq!(driven.reported(), []);
    first.touches(&mut driven, &many[..8]);
    assert_eq!(driven.reported(), [touch(9, Phase::Ended, 0, 0)]);
    second.touches(&mut driven, &[(1, 0.5, 0.5), (2, 0.25, 0.0)]);
    assert_eq!(driven.reported(), [touch(9, Phase::Began, 16_384, 0)]);
}

#[test]
fn the_touches_of_a_viewer_that_leaves_are_cancelled() {
    let (mut driven, mut leaving) = showing("webcodecs");
    let mut staying = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();
    leaving.touches(&mut driven, &[(1, 0.0, 0.0), (2, 1.0, 1.0)]);
    staying.touches(&mut driven, &[(1, 0.5, 0.5)]);
    driven.reported();

    driven.hang_up(leaving.conn);

    assert_eq!(
        driven.reported(),
        [
            touch(0, Phase::Cancelled, 0, 0),
            touch(1, Phase::Cancelled, 65_535, 65_535)
        ]
    );
    // 另一个观众的触点不受影响。
    staying.touches(&mut driven, &[]);
    assert_eq!(driven.reported(), [touch(2, Phase::Ended, 32_768, 32_768)]);
}

#[test]
fn a_ping_from_the_page_is_answered_with_the_time_of_the_box() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);

    watcher.say(&mut driven, &json!({"type": "ping", "t0": 77.5}));

    let pong = json!({"type": "pong", "t0": 77.5, "s": 100_000_000});
    assert_eq!(watcher.texts(&mut driven), [pong]);
    // 页面自报的播放情况不必应答。
    watcher.say(&mut driven, &json!({"type": "report", "framesIn": 3}));
    assert_eq!(watcher.messages(&mut driven), []);
}

#[test]
fn a_protocol_ping_is_answered_and_a_pong_is_ignored() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);

    driven.send(watcher.conn, &masked(Opcode::Ping, b"abc", [9; 4]));
    driven.send(watcher.conn, &masked(Opcode::Pong, b"x", [9; 4]));

    assert_eq!(
        watcher.messages(&mut driven),
        [Message::Pong(Bytes::from_static(b"abc"))]
    );
    assert_eq!(driven.asked(), []);
}

#[test]
fn a_viewer_that_breaks_the_rules_is_closed() {
    let broken: [(&str, Bytes); 6] = [
        ("不是 JSON 的文本", masked(Opcode::Text, b"hello", [1; 4])),
        (
            "种类未知的消息",
            masked(Opcode::Text, br#"{"type":"x"}"#, [1; 4]),
        ),
        ("二进制的消息", masked(Opcode::Binary, &[1, 2, 3], [1; 4])),
        ("要求关闭", masked(Opcode::Close, &[], [1; 4])),
        ("没有掩码的帧", Bytes::from_static(&[0x81, 0x00])),
        (
            "超出上限的消息",
            masked(Opcode::Text, &vec![b' '; MOST_MESSAGE + 1], [1; 4]),
        ),
    ];
    for (what, wire) in broken {
        let mut driven = Driven::new();
        let watcher = Watcher::join(&mut driven, "webcodecs", None);
        driven.reported();

        driven.send(watcher.conn, &wire);

        assert_eq!(driven.asked(), [close(watcher.conn)], "{what}");
        assert_eq!(driven.sink.inner().viewers(), 0, "{what}");
        // 其后到达的字节不再处理。
        driven.send(watcher.conn, &masked(Opcode::Text, b"{}", [1; 4]));
        assert_eq!(driven.asked(), [], "{what}");
    }
    assert_eq!(MOST_MESSAGE, 16 * 1024);
}

#[test]
fn messages_arriving_together_are_each_handled() {
    let (mut driven, mut watcher) = showing("webcodecs");
    let text = |message: Value| masked(Opcode::Text, message.to_string().as_bytes(), [5; 4]);
    let wire = [
        text(json!({"type": "ping", "t0": 1})),
        text(json!({"type": "touches", "points": [{"id": 1, "x": 0, "y": 0}]})),
        text(json!({"type": "ping", "t0": 2})),
    ]
    .concat();

    // 分两段到达，第二段只有最后一个字节。
    driven.send(watcher.conn, &wire[..wire.len() - 1]);
    driven.send(watcher.conn, &wire[wire.len() - 1..]);

    assert_eq!(watcher.texts(&mut driven).len(), 2);
    assert_eq!(driven.reported(), [touch(0, Phase::Began, 0, 0)]);
}

#[test]
fn a_viewer_that_says_nothing_for_too_long_is_closed() {
    let mut driven = Driven::new();
    let mut watcher = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();
    assert_eq!(driven.wakes_in(), Some(SILENCE));

    // 每条消息把期限向后推。
    driven.pass(SILENCE - Duration::from_millis(1));
    watcher.say(&mut driven, &json!({"type": "ping", "t0": 1}));
    assert_eq!(driven.wakes_in(), Some(SILENCE));
    driven.pass(SILENCE - Duration::from_millis(1));
    assert_eq!(driven.asked(), []);

    driven.pass(Duration::from_millis(1));

    assert_eq!(driven.asked(), [close(watcher.conn)]);
    assert_eq!(SILENCE, Duration::from_secs(10));
}

#[test]
fn the_silence_of_a_viewer_is_counted_from_the_time_it_became_one() {
    let mut driven = Driven::new();
    let conn = driven.connect();
    driven.pass(PATIENCE - Duration::from_secs(1));
    driven.send(conn, upgrade("").as_bytes());
    driven.sent(conn);

    // 读取请求的期限不再适用。
    assert_eq!(driven.wakes_in(), Some(SILENCE));
    driven.pass(SILENCE - Duration::from_millis(1));
    assert_eq!(driven.asked(), []);
    driven.pass(Duration::from_millis(1));
    assert_eq!(driven.asked(), [close(conn)]);
}

#[test]
fn a_connection_that_does_not_finish_its_request_in_time_is_closed() {
    let mut driven = Driven::new();
    let idle = driven.connect();
    driven.pass(Duration::from_secs(3));
    let partial = driven.connect();
    driven.send(partial, b"GET / HTTP/1.1\r\n");
    assert_eq!(driven.wakes_in(), Some(PATIENCE - Duration::from_secs(3)));

    driven.pass(PATIENCE - Duration::from_secs(3));
    assert_eq!(driven.asked(), [close(idle)]);
    driven.pass(Duration::from_secs(3));
    assert_eq!(driven.asked(), [close(partial)]);

    // 应答迟迟未被取走的连接同样如此。
    let unread = driven.connect();
    driven.send(unread, get("/").as_bytes());
    driven.pass(PATIENCE);
    assert_eq!(driven.asked(), [close(unread)]);
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(PATIENCE, Duration::from_secs(10));
}

#[test]
fn when_all_connections_are_taken_a_new_one_replaces_the_oldest_idle_one() {
    let mut driven = Driven::new();
    let first = driven.connect();
    driven.pass(Duration::from_secs(1));
    let busy: Vec<ConnId> = (1..MOST_CONNECTIONS).map(|_| driven.connect()).collect();
    for conn in &busy[1..] {
        driven.send(*conn, b"GET");
    }
    assert_eq!(driven.sink.inner().connections(), MOST_CONNECTIONS);

    // 尚未交出任何字节的两条之中，较早建立的一条被取代。
    let newer = driven.connect();
    assert_eq!(driven.asked(), [close(first)]);
    driven.send(newer, b"GET");
    let another = driven.connect();
    assert_eq!(driven.asked(), [close(busy[0])]);
    driven.send(another, b"GET");

    // 每一条都已交出字节：新建立的连接当即关闭。
    let refused = driven.connect();
    assert_eq!(driven.asked(), [close(refused)]);
    assert_eq!(driven.sink.inner().connections(), MOST_CONNECTIONS);
    assert_eq!(MOST_CONNECTIONS, 12);
}

#[test]
fn bytes_after_a_request_was_answered_are_ignored() {
    let mut driven = Driven::new();
    let conn = driven.connect();
    driven.send(conn, get("/other").as_bytes());

    driven.send(conn, get("/").as_bytes());

    let reply = driven.sent(conn);
    assert!(reply.starts_with(b"HTTP/1.1 404 Not Found\r\n"));
    // 不存在的连接上的字节、关闭与拉取均不处理。
    driven.send(ConnId(999), b"x");
    driven.hang_up(ConnId(999));
    assert!(driven.sent(ConnId(999)).is_empty());
    assert_eq!(driven.reported(), []);
}

#[test]
fn an_answer_is_handed_out_within_the_budget_and_the_connection_closes_after_the_last_byte() {
    let mut driven = Driven::new();
    let conn = driven.connect();
    driven.send(conn, get("/").as_bytes());
    let whole = page::len();

    let mut reply = driven.sent_within(conn, 1000);
    assert_eq!(reply.len(), 1000);
    assert_eq!(driven.asked(), []);
    reply.extend(driven.sent_within(conn, whole));
    reply.extend(driven.sent(conn));

    assert_eq!(driven.asked(), [close(conn)]);
    assert!(reply.len() > whole);
}

#[test]
fn the_end_is_reported_some_time_after_the_last_viewer_left() {
    let (mut driven, watcher) = showing("webcodecs");
    let other = Watcher::join(&mut driven, "webcodecs", None);
    driven.reported();

    // 仍有观众时不计时。
    driven.hang_up(watcher.conn);
    assert_eq!(driven.wakes_in(), Some(SILENCE));
    driven.hang_up(other.conn);
    assert_eq!(driven.wakes_in(), Some(LINGER));

    driven.pass(LINGER - Duration::from_millis(1));
    assert_eq!(driven.reported(), []);
    driven.pass(Duration::from_millis(1));

    assert_eq!(driven.reported(), [SinkNotice::Ended(EndReason::Requested)]);
    assert_eq!(driven.wakes_in(), None);
    assert_eq!(LINGER, Duration::from_secs(5));

    // 此后再来的观众重新带来能力；先前的计划已作废。
    let mut again = Watcher::join(&mut driven, "webcodecs", None);
    offered(&driven.reported());
    driven.frame(true);
    assert_eq!(again.messages(&mut driven), []);
}

#[test]
fn a_viewer_that_returns_in_time_carries_on_from_a_keyframe() {
    let (mut driven, watcher) = showing("webcodecs");
    driven.frame(true);
    driven.reported();
    driven.hang_up(watcher.conn);
    driven.pass(LINGER - Duration::from_millis(1));
    // 其间到达的画面没有观众可发，不保留。
    driven.frame(false);

    let mut back = Watcher::join(&mut driven, "webcodecs", None);

    // 不再报告能力：得到格式，并为它请求一个关键帧。
    assert_eq!(back.texts(&mut driven).len(), 1);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    driven.pass(LINGER);
    assert_eq!(driven.reported(), [], "观众已返回，不再计时");
    driven.frame(true);
    assert_eq!(back.media(&mut driven).len(), 1);
    assert_eq!(driven.reported(), [], "进展在本次投屏中已报告过");
}

#[test]
fn an_unready_viewer_leaving_starts_no_wait() {
    let mut driven = Driven::new();
    let unready = Watcher::open(&mut driven);

    driven.hang_up(unready.conn);

    assert_eq!(driven.wakes_in(), None);
    driven.pass(LINGER);
    assert_eq!(driven.reported(), []);
}

#[test]
fn an_unready_viewer_leaving_during_the_wait_does_not_prolong_it() {
    let (mut driven, watcher) = showing("webcodecs");
    let unready = Watcher::open(&mut driven);
    driven.reported();
    driven.hang_up(watcher.conn);
    driven.pass(Duration::from_secs(3));

    driven.hang_up(unready.conn);

    assert_eq!(driven.wakes_in(), Some(LINGER - Duration::from_secs(3)));
    driven.pass(LINGER - Duration::from_secs(3));
    assert_eq!(driven.reported(), [SinkNotice::Ended(EndReason::Requested)]);
}

#[test]
fn a_stop_while_waiting_for_viewers_to_return_ends_the_wait() {
    let (mut driven, watcher) = showing("webcodecs");
    driven.reported();
    driven.hang_up(watcher.conn);
    assert_eq!(driven.wakes_in(), Some(LINGER));

    driven.command(SinkRequest::Stop(EndReason::PeerClosed));

    assert_eq!(driven.wakes_in(), None);
    driven.pass(LINGER);
    assert_eq!(driven.reported(), [], "会话已要求停止，不再报告结束");
}

#[test]
fn a_viewer_told_to_go_before_it_was_ready_cannot_become_ready() {
    let (mut driven, _watcher) = showing("webcodecs");
    let mut unready = Watcher::open(&mut driven);
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));
    driven.reported();

    unready.say(
        &mut driven,
        &json!({"type": "ready", "decoder": "webcodecs"}),
    );

    assert_eq!(driven.reported(), [], "不带来能力");
    assert_eq!(driven.sink.inner().viewers(), 0);
    let end = json!({"type": "end", "code": "not-started"}).to_string();
    assert_eq!(
        unready.messages(&mut driven),
        [Message::Text(end), Message::Close]
    );
}

#[test]
fn a_viewer_told_to_go_is_not_told_the_format_of_the_next_projection() {
    let (mut driven, leaving) = showing("webcodecs");
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));
    let mut next = Watcher::join(&mut driven, "webcodecs", None);
    offered(&driven.reported());

    driven.start();

    assert_eq!(next.texts(&mut driven).len(), 1, "格式");
    // 被告知结束的观众：结束与关闭之后再无内容。
    let end = json!({"type": "end", "code": "not-started"}).to_string();
    let expected = [
        &websocket::header(Opcode::Text, end.len())[..],
        end.as_bytes(),
        &[0x88, 0x00],
    ]
    .concat();
    assert_eq!(driven.sent(leaving.conn), expected);
}

#[test]
fn when_the_session_stops_the_viewers_are_told_and_let_go() {
    let (mut driven, mut watcher) = showing("webcodecs");
    let mut unready = Watcher::open(&mut driven);
    driven.frame(true);
    watcher.media(&mut driven);
    watcher.touches(&mut driven, &[(1, 0.0, 0.0)]);
    driven.reported();

    driven.command(SinkRequest::Stop(EndReason::PeerClosed));

    // 尚未抬起的触点被取消；不报告结束。
    assert_eq!(driven.reported(), [touch(0, Phase::Cancelled, 0, 0)]);
    assert_eq!(driven.sink.inner().viewers(), 0);
    // 出过画面：告知已停止；随后是关闭的帧，取尽之后连接被关闭。
    assert_eq!(driven.asked(), []);
    let told = watcher.messages(&mut driven);
    let end = json!({"type": "end", "code": "stopped"}).to_string();
    assert_eq!(told, [Message::Text(end), Message::Close]);
    assert_eq!(driven.asked(), [close(watcher.conn)]);
    assert_eq!(unready.messages(&mut driven).len(), 2);
    assert_eq!(driven.asked(), [close(unready.conn)]);
    assert_eq!(driven.wakes_in(), None);

    // 页面重新连接之后再次带来能力。
    let _again = Watcher::join(&mut driven, "webcodecs", None);
    offered(&driven.reported());
}

#[test]
fn a_projection_stopped_before_any_picture_is_said_not_to_have_started() {
    let (mut driven, mut watcher) = showing("webcodecs");

    driven.command(SinkRequest::Stop(EndReason::Timeout));

    let end = json!({"type": "end", "code": "not-started"}).to_string();
    assert_eq!(
        watcher.messages(&mut driven),
        [Message::Text(end), Message::Close]
    );
}

#[test]
fn a_viewer_told_to_go_gets_nothing_more_and_is_closed_in_time_if_it_does_not_read() {
    let (mut driven, mut watcher) = showing("webcodecs");
    driven.frame(true);
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));
    driven.reported();

    // 再次要求停止不重复告知；它此后发来的消息不带来能力，新的投屏的内容不发给它。
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));
    watcher.say(&mut driven, &json!({"type": "ready"}));
    watcher.say(&mut driven, &json!({"type": "keyframe"}));
    assert_eq!(driven.reported(), [keyframe_needed()]);
    let mut next = Watcher::join(&mut driven, "webcodecs", None);
    offered(&driven.reported());
    driven.start();
    driven.frame(true);
    assert_eq!(next.messages(&mut driven).len(), 2);
    // 此前的一帧画面、结束与关闭：结束只告知一次，关闭之后再无内容。
    let raw = driven.sent(watcher.conn);
    let mark = b"\"type\":\"end\"";
    let ends = raw.windows(mark.len()).filter(|window| window == mark);
    assert_eq!(ends.count(), 1);
    assert!(raw.ends_with(&[0x88, 0x00]));
    assert_eq!(driven.asked(), [close(watcher.conn)]);

    // 迟迟不取走的，自被告知起到期限时关闭。
    driven.pass(Duration::from_secs(4));
    driven.command(SinkRequest::Stop(EndReason::PeerClosed));
    driven.asked();
    assert_eq!(driven.wakes_in(), Some(PATIENCE));
    driven.pass(PATIENCE);
    assert_eq!(driven.asked(), [close(next.conn)]);
}

#[test]
fn a_new_plan_starts_the_timeline_and_the_formats_afresh() {
    let (mut driven, mut watcher) = showing("mse");
    driven.frame(true);
    driven.frame(false);
    watcher.media(&mut driven);
    driven.reported();

    // 画面有变化的新计划：先前的配置作废，配置到达之前的画面不发。
    driven.command(SinkRequest::Start(resized()));
    driven.frame(true);
    assert_eq!(watcher.messages(&mut driven), []);

    driven.configure();
    driven.frame(true);
    let messages = watcher.messages(&mut driven);
    assert_eq!(messages.len(), 3, "格式、初始化段、片段");
    let Message::Binary(fragment) = &messages[2] else {
        panic!("应当是片段");
    };
    let sample = fmp4::sample(IDR).expect("有切片");
    let head = fmp4::fragment(1, 0, 1500, true, sample.len() as u32);
    assert_eq!(fragment[9..9 + head.len()], head, "序号与时刻重新开始");
    assert_eq!(
        driven.reported(),
        [SinkNotice::Progress(Progress::FirstPicture)],
        "新的投屏重新报告进展"
    );
}

#[test]
fn a_new_plan_forgets_what_the_viewers_and_the_lanes_were_told() {
    let (mut driven, mut watcher) = showing("mse");
    let stereo = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    let piece = |received| {
        Content::Audio(AudioFrame {
            lane: Lane::Media,
            data: Bytes::from_static(&[0; 8]),
            received,
        })
    };
    let every = (30 * 4).max(KEYFRAME_EVERY);
    // 声音已经开始；相隔若干帧的请求已经发出；页面要求过关键帧，尚未得到。
    driven.content(Content::AudioStart {
        lane: Lane::Media,
        format: stereo,
    });
    driven.frame(true);
    for _ in 0..every {
        driven.frame(false);
    }
    watcher.say(&mut driven, &json!({"type": "keyframe"}));
    assert_eq!(driven.reported().len(), 3, "进展与两次请求");
    watcher.messages(&mut driven);

    // 画面有变化的新计划及其配置。
    driven.command(SinkRequest::Start(resized()));
    driven.configure();

    assert_eq!(watcher.messages(&mut driven).len(), 2, "格式与初始化段");
    // 声音须重新开始。
    driven.content(piece(driven.now));
    assert_eq!(watcher.messages(&mut driven), []);
    // 第一帧不是关键帧：为观众请求一次；帧数自此重新计，满若干帧时再请求一次。
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
    for _ in 0..every - 2 {
        driven.frame(false);
    }
    assert_eq!(driven.reported(), []);
    driven.frame(false);
    assert_eq!(driven.reported(), [keyframe_needed()]);
}

#[test]
fn a_new_plan_whose_sets_cannot_be_muxed_leaves_segment_viewers_untold() {
    let (mut driven, mut watcher) = showing("mse");
    driven.frame(true);
    watcher.messages(&mut driven);

    // 画面有变化的新计划之下只有序列参数集：无从告知格式，画面不发给它。
    driven.command(SinkRequest::Start(resized()));
    driven.content(Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(&SETS[..28]),
    }));
    driven.frame(true);

    assert_eq!(watcher.messages(&mut driven), []);
}

#[test]
fn notices_from_below_that_do_not_concern_it_change_nothing() {
    let mut driven = Driven::new();

    driven.feed(Input::Below(Notice::ConnectFailed {
        request: box_types::stream::ConnectRequest(1),
    }));
    driven.feed(Input::Below(Notice::Connected {
        request: box_types::stream::ConnectRequest(1),
        conn: ConnId(50),
    }));
    driven.feed(Input::Tick);

    assert_eq!(driven.asked(), []);
    assert_eq!(driven.reported(), []);
    assert_eq!(driven.sink.inner().connections(), 0);
}
