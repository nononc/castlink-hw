//! 事件通道：命令在线上的格式，发送速度不足时哪些命令被替换，以及手机发来的请求与应答。

mod support;

use box_model::input::{Key, Phase, Turn};
use bytes::BytesMut;
use proto_carplay::events::{Events, Failure, MOST_WAITING};
use proto_carplay::hid::{click, touch_report, turned, Contact};
use proto_carplay::modes;
use proto_carplay::plist::{self, Value};
use proto_carplay::rtsp::{self, Request};
use proto_carplay::secure::{self, Channel, Opener, Sealer};
use proto_carplay::touch::Contacts;
use support::{night_mode, report};

const SHARED: &[u8] = b"the shared secret of this call";

/// 手机一侧：读取配件发来的命令，向配件发送应答与请求。
struct Phone {
    sealer: Sealer,
    opener: Opener,
    requests: rtsp::Decoder,
}

impl Phone {
    fn new() -> Self {
        let (sealer, opener) = secure::phone(SHARED, Channel::Events);
        Phone {
            sealer,
            opener,
            requests: rtsp::Decoder::new(),
        }
    }

    /// 取出配件当前排队的全部内容，并解密为明文。
    fn plain(&mut self, events: &mut Events) -> Vec<u8> {
        let mut plain = Vec::new();
        while let Some(bytes) = events.transmit().expect("可以发送") {
            self.opener.push(BytesMut::from(&bytes[..]));
            while let Some(frame) = self.opener.poll().expect("可以解密") {
                plain.extend(frame);
            }
        }
        plain
    }

    /// 配件当前排队的命令。
    fn commands(&mut self, events: &mut Events) -> Vec<Request> {
        let plain = self.plain(events);
        self.requests.push(&plain);
        let mut commands = Vec::new();
        while let Some(command) = self.requests.poll_request().expect("可以解析") {
            assert_eq!(
                (command.method.as_str(), command.uri.as_str()),
                ("POST", "/command")
            );
            commands.push(command);
        }
        commands
    }

    /// 配件当前排队的命令的序号与正文。
    fn said(&mut self, events: &mut Events) -> Vec<(u32, Value)> {
        self.commands(events)
            .iter()
            .map(|command| {
                let sequence = command.headers.cseq().expect("有序号");
                (sequence, plist::parse(&command.body).expect("可以解析"))
            })
            .collect()
    }

    fn seal(&mut self, plain: &[u8]) -> BytesMut {
        let mut sealed = BytesMut::new();
        self.sealer.seal(plain, &mut sealed).expect("计数尚未耗尽");
        sealed
    }
}

fn day() -> Events {
    Events::new(SHARED, false, false)
}

fn touch(first: Option<(u16, u16, bool)>, second: Option<(u16, u16, bool)>) -> Value {
    let contact =
        |given: Option<(u16, u16, bool)>| given.map(|(x, y, down)| Contact { x, y, down });
    report(
        "2a2a2a2a",
        &touch_report(&[contact(first), contact(second)]),
    )
}

fn keyframe() -> Value {
    Value::dict([("type", Value::string("forceKeyFrame"))])
}

#[test]
fn the_first_command_tells_day_or_night_with_these_headers_in_this_order() {
    let mut events = day();
    let mut phone = Phone::new();
    let body = plist::serialize(&night_mode(false)).expect("可以序列化");

    let opening = phone.plain(&mut events);

    let head = format!(
        "POST /command RTSP/1.0\r\nContent-Type: application/x-apple-binary-plist\r\n\
         Content-Length: {}\r\nCSeq: 1\r\n\r\n",
        body.len()
    );
    assert_eq!(opening, [head.as_bytes(), &body].concat());

    events.night(true).expect("可以加入队列");
    assert_eq!(phone.said(&mut events), [(2, night_mode(true))]);
}

#[test]
fn an_accessory_that_holds_the_main_audio_takes_it_right_after_telling_day_or_night() {
    let mut events = Events::new(SHARED, true, true);

    assert_eq!(
        Phone::new().said(&mut events),
        [(1, night_mode(true)), (2, modes::take_main_audio())]
    );
}

#[test]
fn each_command_is_written_the_way_the_phone_reads_it() {
    let mut events = day();
    let mut phone = Phone::new();
    phone.said(&mut events);

    events.keyframe().expect("可以加入队列");
    events.siri(true).expect("可以加入队列");
    events.siri(false).expect("可以加入队列");
    events.main_audio(true).expect("可以加入队列");
    events.main_audio(false).expect("可以加入队列");
    events
        .clicked(click(Key::Home).expect("有该键"))
        .expect("可以加入队列");
    events
        .clicked(click(Key::Next).expect("有该键"))
        .expect("可以加入队列");
    events
        .clicked(turned(Turn::CounterClockwise))
        .expect("可以加入队列");
    events
        .released(&touch_report(&[None, None]))
        .expect("可以加入队列");

    let siri = |action: i64| {
        Value::dict([
            ("type", Value::string("requestSiri")),
            (
                "params",
                Value::dict([("siriAction", Value::integer(action))]),
            ),
        ])
    };
    let expected = vec![
        keyframe(),
        siri(2),
        siri(3),
        modes::take_main_audio(),
        modes::untake_main_audio(),
        report("2a2a2a2b", &[2, 0, 0, 0]),
        report("2a2a2a2b", &[0, 0, 0, 0]),
        report("2a2a2a2c", &[4]),
        report("2a2a2a2c", &[0]),
        report("2a2a2a2b", &[0, 0, 0, 0xFF]),
        report("2a2a2a2b", &[0, 0, 0, 0]),
        touch(None, None),
    ];
    let said = phone.said(&mut events);
    assert_eq!(
        said.iter()
            .map(|(_, command)| command.clone())
            .collect::<Vec<_>>(),
        expected
    );
    let numbers: Vec<u32> = said.iter().map(|(number, _)| *number).collect();
    assert_eq!(numbers, (2..14).collect::<Vec<_>>());
}

/// 一根手指的一次变化，按事件通道当前的排队情况记录并加入队列。
fn finger(events: &mut Events, contacts: &mut Contacts, x: u16, y: u16, phase: Phase) {
    let update = contacts
        .apply(0, x, y, phase, events.last_is_a_move())
        .expect("有空闲的槽位");
    events.touched(&update).expect("可以加入队列");
}

#[test]
fn when_sending_is_slow_only_the_latest_of_a_run_of_moves_is_kept() {
    let mut events = day();
    let mut phone = Phone::new();
    let mut contacts = Contacts::new();
    phone.said(&mut events);

    finger(&mut events, &mut contacts, 100, 100, Phase::Began);
    assert!(!events.last_is_a_move());
    for x in [110, 120, 130] {
        finger(&mut events, &mut contacts, x, 100, Phase::Moved);
        assert!(events.last_is_a_move());
    }
    finger(&mut events, &mut contacts, 130, 100, Phase::Ended);

    assert_eq!(
        phone.said(&mut events),
        [
            (2, touch(Some((100, 100, true)), None)),
            (3, touch(Some((130, 100, true)), None)),
            (4, touch(Some((130, 100, false)), None)),
        ]
    );
}

#[test]
fn when_sending_keeps_up_every_move_goes_out() {
    let mut events = day();
    let mut phone = Phone::new();
    let mut contacts = Contacts::new();
    phone.said(&mut events);
    finger(&mut events, &mut contacts, 100, 100, Phase::Began);
    phone.said(&mut events);

    for (number, x) in [(3, 110), (4, 120), (5, 130)] {
        finger(&mut events, &mut contacts, x, 100, Phase::Moved);
        assert_eq!(
            phone.said(&mut events),
            [(number, touch(Some((x, 100, true)), None))]
        );
    }
}

#[test]
fn a_move_does_not_replace_one_with_other_fingers_down_or_one_behind_another_command() {
    let mut events = day();
    let mut phone = Phone::new();
    let mut contacts = Contacts::new();
    phone.said(&mut events);
    let mut apply = |events: &mut Events, pointer: u8, x: u16, phase: Phase| {
        let update = contacts
            .apply(pointer, x, 50, phase, events.last_is_a_move())
            .expect("有空闲的槽位");
        events.touched(&update).expect("可以加入队列");
    };

    apply(&mut events, 0, 100, Phase::Began);
    apply(&mut events, 0, 110, Phase::Moved);
    // 第二根手指按下之后的移动，处于按下状态的触点已不同：不替换此前的一份。
    apply(&mut events, 1, 300, Phase::Began);
    apply(&mut events, 0, 120, Phase::Moved);
    // 中间隔有一条其他命令：同样不替换。
    events.keyframe().expect("可以加入队列");
    apply(&mut events, 0, 130, Phase::Moved);
    apply(&mut events, 0, 140, Phase::Moved);

    let said: Vec<Value> = phone
        .said(&mut events)
        .into_iter()
        .map(|(_, command)| command)
        .collect();
    assert_eq!(
        said,
        [
            touch(Some((100, 50, true)), None),
            touch(Some((110, 50, true)), None),
            touch(Some((110, 50, true)), Some((300, 50, true))),
            touch(Some((120, 50, true)), Some((300, 50, true))),
            keyframe(),
            touch(Some((140, 50, true)), Some((300, 50, true))),
        ]
    );
}

#[test]
fn the_report_that_shows_a_finger_away_from_home_is_kept_when_it_comes_back() {
    let mut events = day();
    let mut phone = Phone::new();
    let mut contacts = Contacts::new();
    phone.said(&mut events);

    finger(&mut events, &mut contacts, 100, 100, Phase::Began);
    finger(&mut events, &mut contacts, 150, 100, Phase::Moved);
    finger(&mut events, &mut contacts, 180, 100, Phase::Moved);
    finger(&mut events, &mut contacts, 120, 100, Phase::Moved);
    finger(&mut events, &mut contacts, 100, 100, Phase::Moved);
    finger(&mut events, &mut contacts, 100, 100, Phase::Ended);

    let said: Vec<Value> = phone
        .said(&mut events)
        .into_iter()
        .map(|(_, command)| command)
        .collect();
    assert_eq!(
        said,
        [
            touch(Some((100, 100, true)), None),
            touch(Some((180, 100, true)), None),
            touch(Some((100, 100, true)), None),
            touch(Some((100, 100, false)), None),
        ]
    );
}

#[test]
fn a_keyframe_asked_for_while_one_request_waits_is_not_asked_for_again() {
    let mut events = day();
    let mut phone = Phone::new();
    phone.said(&mut events);

    events.keyframe().expect("可以加入队列");
    events.siri(true).expect("可以加入队列");
    events.keyframe().expect("可以加入队列");
    assert_eq!(phone.said(&mut events).len(), 2);

    // 已发送之后再次请求，是新的一条。
    events.keyframe().expect("可以加入队列");
    assert_eq!(phone.said(&mut events), [(4, keyframe())]);
}

#[test]
fn only_the_latest_day_or_night_waits_and_it_keeps_its_place() {
    let mut events = day();
    let mut phone = Phone::new();

    // 初始的一条尚未发送：替换为新的。
    events.night(true).expect("可以加入队列");
    assert_eq!(phone.said(&mut events), [(1, night_mode(true))]);

    events.keyframe().expect("可以加入队列");
    events.night(false).expect("可以加入队列");
    events.siri(true).expect("可以加入队列");
    events.night(true).expect("可以加入队列");
    events.night(false).expect("可以加入队列");
    let said = phone.said(&mut events);
    assert_eq!(said.len(), 3);
    assert_eq!(said[0], (2, keyframe()));
    assert_eq!(said[1], (3, night_mode(false)));
}

#[test]
fn nothing_waiting_means_nothing_to_send() {
    let mut events = day();

    assert!(events.transmit().expect("可以发送").is_some());
    assert_eq!(events.transmit(), Ok(None));
    assert!(!events.last_is_a_move());
}

#[test]
fn the_phone_s_requests_are_answered_at_once_and_its_replies_are_dropped() {
    let mut events = day();
    let mut phone = Phone::new();
    phone.said(&mut events);

    let from_phone = [
        b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n".as_slice(),
        b"POST /command RTSP/1.0\r\nCSeq: 9\r\nContent-Length: 2\r\n\r\nhi",
        b"RTSP/1.0 400 Bad Request\r\nCSeq: 2\r\n\r\n",
        b"HTTP/1.1 200 OK\r\n\r\n",
        b"GET /anything HTTP/1.1\r\n\r\n",
    ]
    .concat();
    let sealed = phone.seal(&from_phone);
    events.receive(sealed).expect("可以解析");
    events.keyframe().expect("可以加入队列");

    let plain = phone.plain(&mut events);
    let text = String::from_utf8_lossy(&plain);
    let answers = "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
                   Content-Type: application/octet-stream\r\nCSeq: 9\r\n\r\n\
                   HTTP/1.1 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
                   Content-Type: application/octet-stream\r\n\r\n";
    assert!(text.starts_with(answers), "{text}");
    // 应答不占命令的序号。
    assert!(text[answers.len()..].starts_with("POST /command RTSP/1.0\r\n"));
    assert!(text.contains("\r\nCSeq: 2\r\n\r\n"));
}

#[test]
fn bytes_from_the_phone_may_arrive_in_any_pieces() {
    let mut events = day();
    let mut phone = Phone::new();
    phone.said(&mut events);
    let sealed = [
        phone.seal(b"POST /command RTSP/1.0\r\nCSeq: 5\r\n\r\n"),
        phone.seal(b"POST /command RTSP/1.0\r\nCS"),
        phone.seal(b"eq: 6\r\n\r\n"),
    ]
    .concat();

    for byte in sealed {
        events
            .receive(BytesMut::from(&[byte][..]))
            .expect("可以解析");
    }

    let text = String::from_utf8(phone.plain(&mut events)).expect("文字");
    assert_eq!(text.matches("RTSP/1.0 200 OK").count(), 2);
    assert!(text.find("CSeq: 5").expect("存在") < text.find("CSeq: 6").expect("存在"));
}

#[test]
fn what_cannot_be_opened_or_read_ends_the_channel() {
    let mut events = day();
    let mut phone = Phone::new();
    let mut altered = phone.seal(b"RTSP/1.0 200 OK\r\n\r\n");
    altered[5] ^= 0x01;
    assert_eq!(events.receive(altered), Err(Failure::Authentication));

    let mut events = day();
    let mut phone = Phone::new();
    let unreadable = phone.seal(b"\r\n\r\n");
    assert_eq!(events.receive(unreadable), Err(Failure::Malformed));

    // 以其他通道的密钥加密的内容。
    let mut events = day();
    let (mut control, _) = secure::phone(SHARED, Channel::Control);
    let mut sealed = BytesMut::new();
    control
        .seal(b"RTSP/1.0 200 OK\r\n\r\n", &mut sealed)
        .expect("计数尚未耗尽");
    assert_eq!(events.receive(sealed), Err(Failure::Authentication));
}

#[test]
fn too_many_commands_waiting_ends_the_channel() {
    assert_eq!(MOST_WAITING, 64);
    let mut events = day();
    for _ in 1..MOST_WAITING {
        events.siri(true).expect("可以加入队列");
    }

    assert_eq!(events.siri(true), Err(Failure::Stalled));
    assert_eq!(events.keyframe(), Err(Failure::Stalled));
    assert_eq!(
        events.clicked(click(Key::Home).expect("有该键")),
        Err(Failure::Stalled)
    );
    // 替换排队中的一条不占用额外的位置。
    assert_eq!(events.night(true), Ok(()));

    // 发送一条之后，即可再加入一条。
    events.transmit().expect("可以发送");
    assert_eq!(events.keyframe(), Ok(()));
    assert_eq!(events.keyframe(), Ok(()));
    assert_eq!(events.siri(false), Err(Failure::Stalled));
}

#[test]
fn a_click_needs_room_for_both_of_its_reports() {
    let mut events = day();
    for _ in 2..MOST_WAITING {
        events.siri(true).expect("可以加入队列");
    }

    // 只剩一个位置：按下的报告已加入队列，归位的报告无法加入。
    assert_eq!(
        events.clicked(click(Key::Home).expect("有该键")),
        Err(Failure::Stalled)
    );
}

#[test]
fn answers_to_the_phone_wait_in_the_same_line() {
    let mut events = day();
    let mut phone = Phone::new();
    for _ in 1..MOST_WAITING {
        events.siri(true).expect("可以加入队列");
    }

    let request = phone.seal(b"POST /command RTSP/1.0\r\nCSeq: 5\r\n\r\n");
    assert_eq!(events.receive(request), Err(Failure::Stalled));
}
