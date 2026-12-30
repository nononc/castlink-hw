//! 直接驱动虚拟 iPhone：配件一侧由用例逐步扮演，检查它提出请求的顺序、对事件连接上命令的应答、
//! 接受哪些数据报，以及各种结束情形。

mod support;

use std::mem;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_entropy::Entropy;
use box_model::video::Codec;
use box_types::datagram;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Either, Input, InputOf, Instant, Job, Machine, Output, Segments, Strict, Top};
use bytes::{Bytes, BytesMut};
use proto_carplay::audio;
use proto_carplay::control::{Asked, Control, Event as Served, Keys};
use proto_carplay::pairing::Phones;
use proto_carplay::phone::{
    Command, Event, Manner, Phone, Sound, FEEDBACK, SCREEN_STREAM, SOUND, TIMING, VOICE,
};
use proto_carplay::plist::{self, Value};
use proto_carplay::receiver::{CONTROL, EVENTS, SCREEN};
use proto_carplay::rtsp::{self, encode_response, Headers, Response, Version};
use proto_carplay::screen::{Decoder, Key};
use proto_carplay::secure::{self, Channel, Opener};
use proto_carplay::streams::{self, Kind, Setup, Stream};
use proto_carplay::timing::{Clock, Stamp};
use support::{
    accessory, annex_b, avc_record, counting, feed, frame, knowing, known, length_prefixed, owner,
    responses, sets, written, Sealed, EPOCH, IDR, PIN, PPS, SPS,
};

/// 转接盒的地址。
const BOX: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
/// 同一网络中的另一台设备。
const BYSTANDER: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
/// 配件应答的、接收声音的端口。
const DATA: u16 = 7300;
/// 与流有关的各种请求所用的地址。
const SESSION: &str = "rtsp://192.0.2.1/1";

/// 被直接驱动的虚拟手机，以及用例中代替其下各层的部分。
struct Driven {
    phone: Strict<Phone>,
    now: Instant,
    conns: u32,
    events: Vec<Event>,
    asked: Vec<Request>,
    datagrams: Vec<datagram::Request>,
}

impl Driven {
    fn new(manner: Manner) -> Self {
        let mut driven = Driven {
            phone: Strict::new(Phone::new(BOX, manner)),
            now: Instant::ORIGIN,
            conns: 0,
            events: Vec::new(),
            asked: Vec::new(),
            datagrams: Vec::new(),
        };
        driven.settle();
        driven
    }

    fn settle(&mut self) {
        while let Some(output) = self.phone.poll_output(self.now) {
            match output {
                Output::Above(event) => self.events.push(event),
                Output::Below(Either::Left(request)) => self.asked.push(request),
                Output::Below(Either::Right(request)) => self.datagrams.push(request),
                Output::Job(never) => match never {},
            }
        }
    }

    fn feed(&mut self, input: InputOf<Phone>) {
        self.phone.handle(self.now, input);
        self.settle();
    }

    fn command(&mut self, command: Command) {
        self.feed(Input::Above(command));
    }

    fn below(&mut self, notice: Notice) {
        self.feed(Input::Below(Either::Left(notice)));
    }

    /// 它当前提出的唯一要求是建立连接：目的端口，以及本次连接请求的编号。
    fn dialed(&mut self) -> (u16, ConnectRequest) {
        let asked = self.asked();
        let [Request::Connect { request, to }] = asked.as_slice() else {
            panic!("它应当请求建立一条连接：{asked:?}");
        };
        assert_eq!(to.ip(), BOX);
        (to.port(), *request)
    }

    /// 它请求的连接已建立：目的端口，以及连接的编号。
    fn connected(&mut self) -> (u16, ConnId) {
        let (port, request) = self.dialed();
        self.conns += 1;
        let conn = ConnId(self.conns);
        self.below(Notice::Connected { request, conn });
        (port, conn)
    }

    /// 它此刻在该连接上待发送的全部字节。
    fn sent(&mut self, conn: ConnId) -> Vec<u8> {
        let mut out = Segments::new();
        let lane = Either::Left(conn);
        self.phone
            .poll_transmit(self.now, lane, usize::MAX, &mut out, &mut Top);
        self.settle();
        out.parts().concat()
    }

    fn receive(&mut self, conn: ConnId, bytes: &[u8]) {
        let bytes = BytesMut::from(bytes);
        self.below(Notice::Data { conn, bytes });
    }

    /// 数据报端口 `port` 上收到 `from` 发来的一份数据报。
    fn datagram(&mut self, port: u16, from: IpAddr, payload: &[u8]) {
        let received = datagram::Notice::Received {
            port,
            from: SocketAddr::new(from, 7010),
            payload: BytesMut::from(payload),
        };
        self.feed(Input::Below(Either::Right(received)));
    }

    fn events(&mut self) -> Vec<Event> {
        mem::take(&mut self.events)
    }

    fn asked(&mut self) -> Vec<Request> {
        mem::take(&mut self.asked)
    }

    fn datagrams(&mut self) -> Vec<datagram::Request> {
        mem::take(&mut self.datagrams)
    }
}

/// 配件一侧：一条控制连接。验证通过之后另取一份密钥，用于检查手机发来的各条请求在线上的形式。
struct Accessory {
    control: Control,
    random: Entropy,
    known: Phones,
    /// 验证得到的共享值。
    shared: Vec<u8>,
    tap: Option<Opener>,
    requests: rtsp::Decoder,
    /// 验证通过之后手机提出的各条请求。
    seen: Vec<rtsp::Request>,
    /// 其中须由上层答复的各条。
    asked: Vec<Asked>,
    /// 不同意打开的几种声音。
    refused: Vec<Kind>,
    /// 同意打开的流在应答中均写成该种类。
    relabelled: Option<i64>,
    /// 对 `/feedback` 的答复。
    heard: Option<Value>,
    /// 请求暂不答复。
    silent: bool,
    /// 验证通过之后已答复的条数。
    answered: usize,
    sent: Vec<u8>,
}

/// 应答给手机的能力表。虚拟手机不检查其中的内容。
fn told() -> Value {
    Value::dict([("name", Value::string("前排的屏"))])
}

impl Accessory {
    fn new(known: Phones) -> Self {
        Accessory {
            control: Control::new(),
            random: Entropy::new(counting(0x05)),
            known,
            shared: Vec::new(),
            tap: None,
            requests: rtsp::Decoder::new(),
            seen: Vec::new(),
            asked: Vec::new(),
            refused: Vec::new(),
            relabelled: None,
            heard: None,
            silent: false,
            answered: 0,
            sent: Vec::new(),
        }
    }

    fn answer(&self, asked: &Asked) -> Option<Value> {
        let granted = |stream: &Stream| match stream {
            Stream::Screen { .. } => Some(streams::screen_reply(SCREEN)),
            Stream::Audio(audio) if self.refused.contains(&audio.kind) => None,
            Stream::Audio(audio) => Some(streams::audio_reply(audio, DATA, DATA + 1)),
        };
        match asked {
            Asked::Info => Some(told()),
            Asked::Feedback => self.heard.clone(),
            Asked::Setup(request) => Some(match streams::read(request)? {
                Setup::Session { .. } => streams::session_reply(EVENTS, 7010, &[]),
                Setup::Streams(asked) => {
                    let mut granted: Vec<Value> = asked.iter().filter_map(granted).collect();
                    for stream in &mut granted {
                        if let (Some(number), Value::Dict(fields)) = (self.relabelled, stream) {
                            fields.insert("type".to_string(), Value::integer(number));
                        }
                    }
                    streams::streams_reply(granted)
                }
            }),
            _ => None,
        }
    }

    /// 处理当前可以处理的全部事项。
    fn run(&mut self) {
        let identity = accessory();
        loop {
            let keys = Keys {
                identity: &identity,
                pin: PIN,
                known: &self.known,
                attesting: true,
            };
            let Some(event) = self.control.poll(&keys, &mut self.random) else {
                return;
            };
            match event {
                Served::Send(bytes) => self.sent.extend(bytes),
                Served::Work(work) => self.control.worked(work.run()),
                Served::Paired(paired) => self.known.remember(&paired.id, paired.key),
                Served::Verified(verified) => {
                    self.shared = verified.shared.as_bytes().to_vec();
                    let (_, opener) = secure::accessory(&self.shared, Channel::Control);
                    self.tap = Some(opener);
                }
                Served::Asked(asked) => {
                    if !self.silent {
                        self.control.answer(self.answer(&asked));
                        self.answered += 1;
                    }
                    self.asked.push(asked);
                }
                // 用例中的配件给出虚构的证书，并以摘要本身充当签名。
                Served::Attest(challenge) => {
                    self.control.attested(Some((b"certificate", &challenge)));
                }
                Served::Failed(failure) => panic!("配件无法继续读取：{failure:?}"),
            }
        }
    }

    /// 送入手机发来的一段字节，给出由此发送给手机的字节。
    fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        if let Some(tap) = &mut self.tap {
            tap.push(BytesMut::from(bytes));
            while let Some(plain) = tap.poll().expect("可以解密") {
                self.requests.push(&plain);
            }
            while let Some(request) = self.requests.poll_request().expect("可以解析") {
                self.seen.push(request);
            }
        }
        self.control.push(BytesMut::from(bytes));
        self.run();
        mem::take(&mut self.sent)
    }

    /// 应答先前未应答的请求，此后正常应答。给出发送给手机的字节。
    fn speak_up(&mut self) -> Vec<u8> {
        self.silent = false;
        let pending = self.asked.last().expect("有一条请求正在等待");
        self.control.answer(self.answer(pending));
        self.answered += 1;
        self.run();
        mem::take(&mut self.sent)
    }

    /// 取走至此看到的请求：各条的序号、方法、地址。
    fn seen(&mut self) -> Vec<String> {
        let seen = mem::take(&mut self.seen);
        let summary = |request: &rtsp::Request| {
            let cseq = request.headers.cseq().expect("带有序号");
            format!("{cseq} {} {}", request.method, request.uri)
        };
        seen.iter().map(summary).collect()
    }

    /// 配件在事件连接上的两个方向。
    fn events(&self) -> Sealed {
        Sealed::accessory(&self.shared, Channel::Events)
    }

    /// 配件在控制连接上的两个方向，发送一侧的计数接续已答复的各条。
    fn control(&self) -> Sealed {
        let mut sealed = Sealed::accessory(&self.shared, Channel::Control);
        for _ in 0..self.answered {
            sealed.seal(b"-");
        }
        sealed
    }
}

/// 在控制连接上往返传递，直到手机没有待发送的内容。
fn talk(driven: &mut Driven, accessory: &mut Accessory, conn: ConnId) {
    loop {
        let bytes = driven.sent(conn);
        if bytes.is_empty() {
            return;
        }
        let reply = accessory.receive(&bytes);
        if !reply.is_empty() {
            driven.receive(conn, &reply);
        }
    }
}

/// 已连通的手机：手机、配件，以及控制、事件、画面三条连接。途中看到的请求与事件已取走。
fn linked() -> (Driven, Accessory, [ConnId; 3]) {
    let mut driven = Driven::new(known());
    let mut accessory = Accessory::new(knowing(&[owner()]));
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    talk(&mut driven, &mut accessory, control);
    let (_, events) = driven.connected();
    talk(&mut driven, &mut accessory, control);
    let (_, screen) = driven.connected();
    assert_eq!(driven.events(), [Event::Informed(told()), Event::Linked]);
    assert_eq!(driven.datagrams().len(), 3, "只绑定它的三个端口");
    accessory.seen();
    accessory.asked.clear();
    (driven, accessory, [control, events, screen])
}

fn close(conn: ConnId) -> Request {
    Request::Close { conn }
}

/// 一条没有正文的应答在线上的字节。
fn replied(status: u16, cseq: u32) -> Vec<u8> {
    let mut headers = Headers::new();
    headers.add("CSeq", &cseq.to_string());
    let response = Response {
        status,
        reason: "-".to_string(),
        headers,
        body: Bytes::new(),
        version: Version::Rtsp,
    };
    let mut wire = BytesMut::new();
    encode_response(&response, &mut wire);
    wire.to_vec()
}

/// 16 kHz 单声道的一路主声音。
fn call(microphone: bool) -> Sound {
    Sound {
        kind: Kind::Main,
        purpose: "telephony".to_string(),
        format: audio::Format {
            codec: audio::Codec::Pcm,
            sample_rate: 16_000,
            channels: 1,
        },
        connection: 9,
        microphone,
    }
}

#[test]
fn it_takes_its_datagram_ports_at_once_and_connects_nowhere_until_told() {
    let mut driven = Driven::new(known());

    let bind = |port| datagram::Request::Bind { port };
    assert_eq!(driven.datagrams(), [bind(TIMING), bind(SOUND), bind(VOICE)]);
    assert_eq!(driven.asked(), []);
    assert_eq!(driven.events(), []);
}

#[test]
fn it_goes_through_the_steps_in_the_order_a_real_phone_does() {
    let mut driven = Driven::new(known());
    let mut accessory = Accessory::new(knowing(&[owner()]));

    driven.command(Command::Dial);
    driven.command(Command::Dial);
    let (port, control) = driven.connected();
    assert_eq!(port, CONTROL);

    // 验证，然后建立会话；事件连接建立之前不继续。
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), [format!("3 SETUP {SESSION}")]);
    let [Asked::Setup(session)] = accessory.asked.as_slice() else {
        panic!("{:?}", accessory.asked);
    };
    let Some(Setup::Session {
        timing_port,
        proposed: Some(proposed),
    }) = streams::read(session)
    else {
        panic!("{session:?}");
    };
    assert_eq!(timing_port, TIMING);
    assert!(["viewAreas", "hevc", "h.264Level5.1"]
        .iter()
        .all(|name| proposed.iter().any(|proposed| proposed == name)));
    assert_eq!(driven.events(), []);

    let (port, _events) = driven.connected();
    assert_eq!(port, EVENTS);
    talk(&mut driven, &mut accessory, control);
    let kinds: Vec<Option<&str>> = accessory
        .seen
        .iter()
        .map(|request| request.headers.get("Content-Type"))
        .collect();
    let plist = Some("application/x-apple-binary-plist");
    assert_eq!(
        kinds,
        [None, None, plist, plist, plist, plist],
        "带有正文时声明正文是属性列表"
    );
    assert_eq!(
        accessory.seen(),
        [
            "4 GET /info".to_string(),
            format!("5 RECORD {SESSION}"),
            "6 POST /command".to_string(),
            "7 POST /command".to_string(),
            "8 POST /command".to_string(),
            format!("9 SETUP {SESSION}"),
        ]
    );
    let said = |name: &str| {
        Asked::Command(Value::dict([
            ("type", Value::string(name)),
            ("params", Value::dict([])),
        ]))
    };
    let stream = Value::dict([
        ("type", Value::integer(110)),
        ("streamConnectionID", Value::uint64(SCREEN_STREAM)),
    ]);
    assert_eq!(
        accessory.asked.get(1..).expect("建立会话之后的请求"),
        [
            Asked::Info,
            Asked::Record,
            said("modesChanged"),
            said("disableBluetooth"),
            said("modesChanged"),
            Asked::Setup(Value::dict([("streams", Value::Array(vec![stream]))])),
        ]
    );
    assert_eq!(driven.events(), [Event::Informed(told())]);

    let (port, _screen) = driven.connected();
    assert_eq!(port, SCREEN);
    assert_eq!(driven.events(), [Event::Linked]);
    assert_eq!(driven.asked(), []);

    // 已接入时再次要求接入：不处理。
    driven.command(Command::Dial);
    assert_eq!((driven.asked(), driven.events()), (vec![], vec![]));
}

/// 手机在控制连接上发送的、尚未加密的各条请求。
fn plain_requests(wire: &[u8]) -> Vec<rtsp::Request> {
    let mut decoder = rtsp::Decoder::new();
    decoder.push(wire);
    let mut read = Vec::new();
    while let Some(request) = decoder.poll_request().expect("可以解析") {
        read.push(request);
    }
    read
}

#[test]
fn before_the_connection_is_sealed_its_requests_say_what_their_body_is() {
    let mut driven = Driven::new(known());
    driven.command(Command::Dial);
    let (_, control) = driven.connected();

    let requests = plain_requests(&driven.sent(control));

    let [first] = requests.as_slice() else {
        panic!("应当只有验证的第一步：{requests:?}");
    };
    assert_eq!(
        (first.method.as_str(), first.uri.as_str()),
        ("POST", "/pair-verify")
    );
    assert_eq!(first.headers.cseq(), Some(1));
    assert_eq!(
        first.headers.get("Content-Type"),
        Some("application/pairing+tlv8")
    );
    let length = first.body.len().to_string();
    assert_eq!(first.headers.get("Content-Length"), Some(length.as_str()));
}

/// 尚未配对的车主手机。
fn stranger() -> Manner {
    Manner {
        accessory: None,
        ..known()
    }
}

/// 该手机建立连接之后、连接加密之前在控制连接上发送的各条请求的正文，配件每次相同。
fn exchanged(manner: Manner) -> Vec<Bytes> {
    let mut driven = Driven::new(manner);
    let mut accessory = Accessory::new(knowing(&[owner()]));
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    let mut bodies = Vec::new();
    // 配对三步、验证两步，至多五次往返。
    for _ in 0..5 {
        if !accessory.shared.is_empty() {
            break;
        }
        let bytes = driven.sent(control);
        bodies.extend(
            plain_requests(&bytes)
                .into_iter()
                .map(|request| request.body),
        );
        let reply = accessory.receive(&bytes);
        driven.receive(control, &reply);
    }
    assert!(!accessory.shared.is_empty(), "验证已完成");
    bodies
}

#[test]
fn the_random_numbers_of_its_pairing_and_verification_come_from_its_seed() {
    for manner in [known, stranger] {
        let other = Manner {
            seed: counting(0x71),
            ..manner()
        };
        let steps = if manner().accessory.is_some() { 2 } else { 5 };

        let exchange = exchanged(manner());
        assert_eq!(exchange.len(), steps);
        assert_eq!(exchange, exchanged(manner()), "相同的种子给出相同的字节");
        let differing = exchange.iter().zip(exchanged(other));
        let differing = differing.filter(|(one, other)| *one != other).count();
        // 配对的第一步中没有随机数；其余各步均随种子变化。
        assert_eq!(differing, steps - usize::from(steps == 5));
    }
}

#[test]
fn it_asks_one_thing_at_a_time_in_the_order_it_was_told() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    accessory.heard = Some(Value::dict([("streams", Value::Array(Vec::new()))]));
    accessory.silent = true;
    let said = Value::dict([("type", Value::string("modesChanged"))]);

    driven.command(Command::Say(said.clone()));
    driven.command(Command::AskFeedback);
    driven.command(Command::CloseSound(Kind::Alternate));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(
        accessory.seen(),
        ["10 POST /command"],
        "第一条尚未应答，其后的请求排队"
    );

    let reply = accessory.speak_up();
    driven.receive(control, &reply);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(
        accessory.seen(),
        [
            "11 POST /feedback".to_string(),
            format!("12 TEARDOWN {SESSION}")
        ]
    );
    let torn = Value::dict([("type", Value::integer(101))]);
    assert_eq!(
        accessory.asked,
        [
            Asked::Command(said),
            Asked::Feedback,
            Asked::Teardown(Some(Value::dict([("streams", Value::Array(vec![torn]))]))),
        ]
    );
    assert_eq!(driven.events(), [Event::Heard(accessory.heard.clone())]);
}

#[test]
fn before_it_is_linked_it_heeds_only_dialling_and_hanging_up() {
    let mut driven = Driven::new(known());
    let ignored = || {
        [
            Command::Configure(Bytes::from_static(b"record")),
            Command::Picture(Bytes::from_static(b"picture")),
            Command::OpenSound(call(true)),
            Command::CloseSound(Kind::Main),
            Command::Say(told()),
            Command::AskFeedback,
        ]
    };

    // 尚未接入。
    for command in ignored() {
        driven.command(command);
    }
    driven.command(Command::HangUp);
    assert_eq!((driven.asked(), driven.events()), (vec![], vec![]));

    // 控制连接已建立、尚未连通。
    let mut accessory = Accessory::new(knowing(&[owner()]));
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    for command in ignored() {
        driven.command(command);
    }
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), [format!("3 SETUP {SESSION}")]);
    assert_eq!(driven.dialed().0, EVENTS);

    driven.command(Command::HangUp);
    assert_eq!(driven.asked(), [close(control)]);
    assert_eq!(driven.events(), [Event::Ended]);
    driven.command(Command::HangUp);
    assert_eq!((driven.asked(), driven.events()), (vec![], vec![]));
}

#[test]
fn pictures_go_out_on_the_screen_connection_under_the_stream_s_key() {
    let (mut driven, accessory, [_, _, screen]) = linked();
    let key = Key::derive(&accessory.shared, SCREEN_STREAM);
    let mut decoder = Decoder::new(&key);

    let record = Bytes::from(avc_record(&[SPS], &[PPS]));
    driven.command(Command::Configure(record));
    let picture = Bytes::from(length_prefixed(&[IDR]));
    driven.command(Command::Picture(picture));

    let (items, failure) = feed(&mut decoder, &driven.sent(screen), 7);
    assert!(failure.is_none());
    assert_eq!(
        items,
        [
            sets(Codec::H264, &annex_b(&[SPS, PPS])),
            frame(&annex_b(&[IDR]))
        ]
    );
}

#[test]
fn a_reply_that_is_not_a_success_or_cannot_be_read_ends_it() {
    let refusals: [&[u8]; 2] = [&replied(500, 1), b"RTSP/1.0 two hundred OK\r\n\r\n"];
    for refusal in refusals {
        let mut driven = Driven::new(known());
        driven.command(Command::Dial);
        let (_, control) = driven.connected();
        assert!(!driven.sent(control).is_empty());

        driven.receive(control, refusal);

        assert_eq!(driven.asked(), [close(control)]);
        assert_eq!(driven.events(), [Event::Ended]);
        assert_eq!(driven.sent(control), []);
    }

    // 加密之后同样如此，即使该请求的应答中没有需要读取的内容。
    let (mut driven, mut accessory, conns) = linked();
    accessory.silent = true;
    driven.command(Command::Say(told()));
    talk(&mut driven, &mut accessory, conns[0]);
    let mut box_side = accessory.control();
    driven.receive(conns[0], &box_side.seal(&replied(404, 10)));
    assert_eq!(driven.asked(), conns.map(close));
    assert_eq!(driven.events(), [Event::Ended]);
}

#[test]
fn only_the_stream_it_asked_for_counts_as_granted() {
    // 打开声音：应答中给出的是另一种流，视为未同意。
    let (mut driven, mut accessory, [control, ..]) = linked();
    accessory.relabelled = Some(101);
    driven.command(Command::OpenSound(call(false)));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(driven.events(), [Event::SoundRefused(Kind::Main)]);
    assert_eq!(driven.asked(), []);

    // 打开画面流：应答中给出的是另一种流，没有可连接的画面端口，到此结束。
    let mut driven = Driven::new(known());
    let mut accessory = Accessory::new(knowing(&[owner()]));
    accessory.relabelled = Some(100);
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    talk(&mut driven, &mut accessory, control);
    let (_, events) = driven.connected();
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen().last(), Some(&format!("9 SETUP {SESSION}")));
    assert_eq!(driven.asked(), [close(control), close(events)]);
    assert_eq!(driven.events(), [Event::Informed(told()), Event::Ended]);
}

#[test]
fn a_reply_it_was_not_waiting_for_ends_it() {
    let (mut driven, accessory, conns) = linked();
    let mut box_side = accessory.control();

    driven.receive(conns[0], &box_side.seal(&replied(200, 10)));

    assert_eq!(driven.asked(), conns.map(close));
    assert_eq!(driven.events(), [Event::Ended]);
}

#[test]
fn a_box_that_does_not_know_it_ends_it_at_the_verification() {
    let mut driven = Driven::new(known());
    let mut stranger = Accessory::new(Phones::new());
    driven.command(Command::Dial);
    let (_, control) = driven.connected();

    talk(&mut driven, &mut stranger, control);

    assert_eq!(driven.asked(), [close(control)]);
    assert_eq!(driven.events(), [Event::Ended]);
    assert_eq!(stranger.asked, []);
}

#[test]
fn a_connection_it_cannot_make_or_loses_ends_it_once_and_closes_the_rest() {
    // 控制连接无法建立。
    let mut driven = Driven::new(known());
    driven.command(Command::Dial);
    let (_, request) = driven.dialed();
    driven.below(Notice::ConnectFailed { request });
    assert_eq!(
        (driven.asked(), driven.events()),
        (vec![], vec![Event::Ended])
    );

    // 事件连接无法建立：关闭控制连接。
    let mut accessory = Accessory::new(knowing(&[owner()]));
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    talk(&mut driven, &mut accessory, control);
    let (_, request) = driven.dialed();
    driven.below(Notice::ConnectFailed { request });
    assert_eq!(driven.asked(), [close(control)]);
    assert_eq!(driven.events(), [Event::Ended]);

    // 仅有控制连接时它断开：没有其他连接可关闭，同样上报一次结束，此后可以重新接入。
    driven.command(Command::Dial);
    let (_, control) = driven.connected();
    driven.sent(control);
    driven.below(Notice::Closed { conn: control });
    assert_eq!(
        (driven.asked(), driven.events()),
        (vec![], vec![Event::Ended])
    );
    driven.command(Command::Dial);
    driven.dialed();

    // 连通之后任一连接断开时，关闭另外两条；已断开的连接不再关闭。
    for lost in 0..3 {
        let (mut driven, _accessory, conns) = linked();
        driven.below(Notice::Closed { conn: conns[lost] });
        let rest: Vec<Request> = conns
            .into_iter()
            .filter(|conn| *conn != conns[lost])
            .map(close)
            .collect();
        assert_eq!(driven.asked(), rest);
        assert_eq!(driven.events(), [Event::Ended]);
    }

    // 断开的不是它的连接：不受影响。
    let (mut driven, _accessory, _) = linked();
    driven.below(Notice::Closed { conn: ConnId(99) });
    assert_eq!((driven.asked(), driven.events()), (vec![], vec![]));
}

#[test]
fn a_connection_that_comes_up_after_it_gave_up_or_that_it_never_asked_for_is_closed() {
    let mut driven = Driven::new(known());
    driven.command(Command::Dial);
    let (_, request) = driven.dialed();
    driven.command(Command::HangUp);
    assert_eq!(driven.events(), [Event::Ended]);

    driven.below(Notice::Connected {
        request,
        conn: ConnId(5),
    });
    assert_eq!(driven.asked(), [close(ConnId(5))]);

    // 它不监听任何端口：入站连接一律关闭。
    driven.below(Notice::Accepted {
        port: 7000,
        conn: ConnId(6),
        from: SocketAddr::new(BOX, 40_000),
    });
    assert_eq!(driven.asked(), [close(ConnId(6))]);
    assert_eq!(driven.events(), []);

    // 此后可以正常接入。先前放弃的连接请求此时才建立的连接，不视为本次接入的连接。
    driven.command(Command::Dial);
    let (port, again) = driven.dialed();
    assert_eq!(port, CONTROL);
    assert_ne!(again, request);
    driven.below(Notice::Connected {
        request,
        conn: ConnId(7),
    });
    assert_eq!(driven.asked(), [close(ConnId(7))]);
    assert_eq!(driven.sent(ConnId(7)), []);
    driven.below(Notice::Connected {
        request: again,
        conn: ConnId(8),
    });
    assert_eq!(plain_requests(&driven.sent(ConnId(8))).len(), 1);
}

#[test]
fn after_hanging_up_the_next_call_starts_from_scratch() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    driven.command(Command::OpenSound(call(true)));
    talk(&mut driven, &mut accessory, control);
    // 一条请求在等待应答，一条在排队。
    accessory.silent = true;
    driven.command(Command::Say(told()));
    driven.command(Command::AskFeedback);
    talk(&mut driven, &mut accessory, control);
    let shared = accessory.shared.clone();

    driven.command(Command::HangUp);
    driven.events();
    driven.asked();
    driven.command(Command::Dial);
    let (_, control) = driven.connected();

    // 从验证的第一步开始，序号重新计数；先前排队的请求不保留。
    let requests = plain_requests(&driven.sent(control));
    let [first] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(first.uri, "/pair-verify");
    assert_eq!(first.headers.cseq(), Some(1));
    // 先前打开的声音、对麦克风的请求不保留。
    driven.command(Command::Play {
        kind: Kind::Main,
        samples: Bytes::from_static(&[1, 2]),
        frames: 1,
    });
    let packet = audio::Sender::microphone(&shared, 9).seal(&[7, 8], 1, &mut BytesMut::new());
    driven.datagram(VOICE, BOX, &packet.expect("可以封装"));
    assert_eq!((driven.datagrams(), driven.events()), (vec![], vec![]));
}

/// 配件在事件连接上发一条命令，正文是 `body`。
fn commanded(events: &mut Sealed, cseq: u32, body: &[u8]) -> Vec<u8> {
    events.seal(&written(
        "POST",
        "/command",
        Some(cseq),
        body,
        Version::Rtsp,
    ))
}

#[test]
fn a_command_on_the_event_connection_is_answered_and_reported() {
    let (mut driven, accessory, [control, events, screen]) = linked();
    let mut box_side = accessory.events();
    let night = Value::dict([("type", Value::string("setNightMode"))]);
    let body = plist::serialize(&night).expect("可以序列化");

    driven.receive(events, &commanded(&mut box_side, 41, &body));
    driven.receive(events, &commanded(&mut box_side, 42, &body));

    assert_eq!(
        driven.events(),
        [Event::Commanded(night.clone()), Event::Commanded(night)]
    );
    let answers = responses(&box_side.open(&driven.sent(events)));
    let answered: Vec<(u16, Option<u32>, usize)> = answers
        .iter()
        .map(|answer| (answer.status, answer.headers.cseq(), answer.body.len()))
        .collect();
    assert_eq!(answered, [(200, Some(41), 0), (200, Some(42), 0)]);

    // 正文无法解析的命令：配件的行为不正确，到此结束。
    driven.receive(events, &commanded(&mut box_side, 43, b"night"));
    assert_eq!(driven.events(), [Event::Ended]);
    assert_eq!(
        driven.asked(),
        [close(control), close(events), close(screen)]
    );
}

#[test]
fn bytes_it_cannot_open_or_that_have_no_business_there_end_it() {
    // 事件连接上无法解密的字节。
    let (mut driven, _accessory, [_, events, _]) = linked();
    let mut frame = vec![16, 0];
    frame.extend([0; 32]);
    driven.receive(events, &frame);
    assert_eq!(driven.events(), [Event::Ended]);

    // 事件连接上收到的是应答：它未在该连接上提出过请求。
    let (mut driven, accessory, [_, events, _]) = linked();
    let mut box_side = accessory.events();
    driven.receive(events, &box_side.seal(&replied(200, 1)));
    assert_eq!(driven.events(), [Event::Ended]);

    // 配件不在画面连接上发送内容，收到的字节不作处理。
    let (mut driven, _accessory, [_, _, screen]) = linked();
    driven.receive(screen, b"anything");
    assert_eq!((driven.asked(), driven.events()), (vec![], vec![]));
}

#[test]
fn a_sound_the_box_grants_is_played_to_the_port_it_named_and_one_it_leaves_out_is_refused() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    let play = |driven: &mut Driven, kind| {
        driven.command(Command::Play {
            kind,
            samples: Bytes::from_static(&[1, 2, 3, 4]),
            frames: 2,
        });
        driven.datagrams()
    };

    // 尚未打开。
    assert_eq!(play(&mut driven, Kind::Main), []);

    driven.command(Command::OpenSound(call(false)));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), [format!("10 SETUP {SESSION}")]);
    let asked = Value::dict([
        ("type", Value::integer(100)),
        ("audioType", Value::string("telephony")),
        ("audioFormat", Value::uint64(0x10)),
        ("streamConnectionID", Value::uint64(9)),
    ]);
    assert_eq!(
        accessory.asked,
        [Asked::Setup(Value::dict([(
            "streams",
            Value::Array(vec![asked])
        )]))]
    );
    assert_eq!(driven.events(), [Event::SoundOpened(Kind::Main)]);

    let sent = play(&mut driven, Kind::Main);
    let [datagram::Request::Send { port, to, payload }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!((*port, *to), (SOUND, SocketAddr::new(BOX, DATA)));
    let mut box_side = audio::Receiver::new(&accessory.shared, 9);
    let heard = audio::Packet {
        timestamp: 0,
        payload: [1, 2, 3, 4][..].into(),
    };
    assert_eq!(box_side.open(payload[..].into()), Ok(heard));
    assert_eq!(play(&mut driven, Kind::Alternate), [], "另一种流尚未打开");

    // 配件的应答中没有该路。
    accessory.refused.push(Kind::Alternate);
    let other = Sound {
        kind: Kind::Alternate,
        ..call(false)
    };
    driven.command(Command::OpenSound(other));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(driven.events(), [Event::SoundRefused(Kind::Alternate)]);
    assert_eq!(play(&mut driven, Kind::Alternate), []);

    // 关闭之后不再发送。
    driven.command(Command::CloseSound(Kind::Main));
    assert_eq!(play(&mut driven, Kind::Main), []);

    // 格式没有对应的标志位：不提出请求。
    accessory.seen();
    let odd = Sound {
        format: audio::Format {
            codec: audio::Codec::Pcm,
            sample_rate: 11_025,
            channels: 1,
        },
        ..call(false)
    };
    driven.command(Command::OpenSound(odd));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), [format!("12 TEARDOWN {SESSION}")]);
}

#[test]
fn the_car_s_voice_is_heard_only_on_the_stream_it_was_asked_on_and_only_from_the_box() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    let mut box_side = audio::Sender::microphone(&accessory.shared, 9);
    let mut voice = |driven: &mut Driven, from| {
        let packet = box_side
            .seal(&[7, 8], 1, &mut BytesMut::new())
            .expect("可以封装");
        driven.datagram(VOICE, from, &packet);
        driven.events()
    };

    assert_eq!(voice(&mut driven, BOX), [], "尚未请求");

    driven.command(Command::OpenSound(call(true)));
    talk(&mut driven, &mut accessory, control);
    let Some(Asked::Setup(asked)) = accessory.asked.last() else {
        panic!("{:?}", accessory.asked);
    };
    let Some(Setup::Streams(asked)) = streams::read(asked) else {
        panic!("{asked:?}");
    };
    let [Stream::Audio(asked)] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(asked.microphone, Some(VOICE), "给出它接收声音的端口");
    let Some(Asked::Setup(raw)) = accessory.asked.last() else {
        panic!("{:?}", accessory.asked);
    };
    let input = raw.get("streams").and_then(Value::as_array);
    let input = input.and_then(|streams| streams.first()?.get("input"));
    assert_eq!(input, Some(&Value::Bool(true)), "明确请求输入");
    assert_eq!(driven.events(), [Event::SoundOpened(Kind::Main)]);

    assert_eq!(voice(&mut driven, BYSTANDER), [], "不是来自转接盒");
    let heard = audio::Packet {
        timestamp: 2,
        payload: [7, 8][..].into(),
    };
    assert_eq!(voice(&mut driven, BOX), [Event::Voice(heard)]);

    // 关闭其他种类的流：不受影响。
    driven.command(Command::CloseSound(Kind::Alternate));
    assert_eq!(voice(&mut driven, BOX).len(), 1);

    // 其他端口上收到的、无法解密的均被丢弃。
    let packet = audio::Sender::microphone(&accessory.shared, 9)
        .seal(&[7, 8], 1, &mut BytesMut::new())
        .expect("可以封装");
    driven.datagram(SOUND, BOX, &packet);
    driven.datagram(VOICE, BOX, &packet[..packet.len() - 1]);
    assert_eq!(driven.events(), []);

    // 同一种流再次打开，本次未请求麦克风：不再接收。
    driven.command(Command::OpenSound(call(false)));
    talk(&mut driven, &mut accessory, control);
    driven.events();
    assert_eq!(voice(&mut driven, BOX), []);

    // 正在请求麦克风的一路关闭：不再接收。
    driven.command(Command::OpenSound(call(true)));
    talk(&mut driven, &mut accessory, control);
    driven.command(Command::CloseSound(Kind::Main));
    driven.events();
    assert_eq!(voice(&mut driven, BOX), []);
}

#[test]
fn it_answers_the_box_s_question_about_the_time_from_its_own_clock() {
    let mut driven = Driven::new(known());
    driven.datagrams();
    let behind = Stamp(EPOCH.0 - (90 << 32));
    let mut box_clock = Clock::new(behind, Instant::ORIGIN);
    let asked = box_clock.ask(driven.now);

    driven.datagram(TIMING, BYSTANDER, &asked);
    driven.datagram(SOUND, BOX, &asked);
    assert_eq!(
        driven.datagrams(),
        [],
        "不是来自转接盒的、不在时间同步端口上的均不应答"
    );

    driven.datagram(TIMING, BOX, &asked);
    let sent = driven.datagrams();
    let [datagram::Request::Send { port, to, payload }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!((*port, *to), (TIMING, SocketAddr::new(BOX, 7010)));
    assert_eq!(box_clock.receive(driven.now, payload), None);
    assert_eq!(
        box_clock.now(driven.now),
        EPOCH,
        "按它的应答校正之后，即与它的时钟一致"
    );
}

#[test]
fn while_linked_it_asks_how_the_sound_is_doing_at_intervals_and_reports_nothing() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    let linked_at = driven.now;
    assert_eq!(driven.phone.next_wake(), Some(linked_at + FEEDBACK));

    // 时刻未到：不查询。
    driven.now = linked_at + (FEEDBACK - Duration::from_millis(1));
    driven.feed(Input::Tick);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), Vec::<String>::new());

    // 时刻到达：查询一次，不上报所得的应答；下一次自此刻起计。
    driven.now = linked_at + FEEDBACK;
    driven.feed(Input::Tick);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), ["10 POST /feedback"]);
    assert_eq!(accessory.asked, [Asked::Feedback]);
    assert_eq!(driven.events(), []);
    assert_eq!(driven.phone.next_wake(), Some(driven.now + FEEDBACK));

    // 驱动迟了一些才唤醒它：下一次自被唤醒的时刻起计。
    driven.now = driven.now + FEEDBACK + Duration::from_millis(300);
    driven.feed(Input::Tick);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), ["11 POST /feedback"]);
    assert_eq!(driven.phone.next_wake(), Some(driven.now + FEEDBACK));
    assert_eq!(FEEDBACK, Duration::from_secs(2));
}

#[test]
fn it_skips_the_question_while_a_request_of_its_own_is_unanswered_or_waiting() {
    let (mut driven, mut accessory, [control, ..]) = linked();
    accessory.silent = true;
    let said = Value::dict([("type", Value::string("modesChanged"))]);
    driven.command(Command::Say(said.clone()));
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), ["10 POST /command"]);

    // 有一条请求尚未得到应答：该次查询略过，也不排队。
    driven.now = driven.now + FEEDBACK;
    driven.feed(Input::Tick);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), Vec::<String>::new());
    let reply = accessory.speak_up();
    driven.receive(control, &reply);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), Vec::<String>::new(), "错过的一次不补");

    // 应答之后，下一次查询按时发出。
    driven.now = driven.now + FEEDBACK;
    driven.feed(Input::Tick);
    talk(&mut driven, &mut accessory, control);
    assert_eq!(accessory.seen(), ["11 POST /feedback"]);
}

#[test]
fn it_asks_at_intervals_only_while_it_is_linked() {
    let mut driven = Driven::new(known());
    assert_eq!(driven.phone.next_wake(), None);
    driven.command(Command::Dial);
    driven.connected();
    assert_eq!(driven.phone.next_wake(), None, "尚未连通");

    let (mut driven, _accessory, [.., screen]) = linked();
    driven.below(Notice::Closed { conn: screen });
    assert_eq!(driven.events(), [Event::Ended]);
    assert_eq!(driven.phone.next_wake(), None, "已经断开");
}
