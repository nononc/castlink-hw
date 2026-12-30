//! 直接驱动配件的状态机：它发出的字节与参照字节逐个相同，以及重发、拆包、越界等各种边界情形。
//!
//! 参照字节取自 CastLink 的 `Tests/CarPlaySameDeviceTests/IAP2ReferenceBytesTests.swift`。

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::{Rng, Signer};
use box_types::identity;
use box_types::stream::{ConnId, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top,
};
use bytes::{Bytes, BytesMut};
use link_iap2::accessory::{
    Wifi, AUTHENTICATION_SUCCEEDED, CARPLAY_AVAILABLE, IDENTIFICATION_ACCEPTED,
    REQUEST_CERTIFICATE, REQUEST_CHALLENGE, START_IDENTIFICATION,
};
use link_iap2::control::{Message, Param};
use link_iap2::packet::{encode, Header, ACK, SYN};
use link_iap2::session::{
    Accessory, Command, Event, Invitation, Reason, Settings, MOST_UNSENT, SETUP_LIMIT, SYN_DELAY,
};

const PORT: u16 = 3000;
const CONN: ConnId = ConnId(5);

/// 由十六进制的文字得出字节。
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .bytes()
        .map(|digit| (digit as char).to_digit(16).expect("十六进制数字") as u8)
        .collect();
    digits
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair[1])
        .collect()
}

/// 手机指定的控制会话号。
const SESSION: u8 = 4;

/// 下层报告的一条入站连接。
fn accepted(port: u16, conn: ConnId) -> Notice {
    Notice::Accepted {
        port,
        conn,
        from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
    }
}

struct Driven {
    accessory: Strict<Accessory>,
    now: Instant,
}

impl Driven {
    fn new() -> Self {
        let settings = Settings {
            port: PORT,
            name: String::from("CastLink"),
            id: [0x02, 0x43, 0x4C, 0x53, 0x44, 0x01],
        };
        let mut driven = Driven {
            accessory: Strict::new(Accessory::new(settings)),
            now: Instant::ORIGIN,
        };
        assert_eq!(
            driven.drain(),
            [Output::Below(Either::Left(Request::Listen { port: PORT }))]
        );
        driven
    }

    fn drain(&mut self) -> Vec<OutputOf<Accessory>> {
        std::iter::from_fn(|| self.accessory.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Accessory>) -> Vec<OutputOf<Accessory>> {
        self.accessory.handle(self.now, input);
        self.drain()
    }

    /// 取走排队待发送给手机的全部字节。
    fn sent(&mut self) -> Vec<u8> {
        let mut out = Segments::new();
        self.accessory
            .poll_transmit(self.now, Either::Left(CONN), 1 << 20, &mut out, &mut Top);
        assert!(self.drain().is_empty());
        out.parts().concat()
    }

    fn receive(&mut self, bytes: &[u8]) -> Vec<OutputOf<Accessory>> {
        let bytes = BytesMut::from(bytes);
        self.feed(Input::Below(Either::Left(Notice::Data {
            conn: CONN,
            bytes,
        })))
    }

    fn answer(&mut self, notice: identity::Notice) -> Vec<OutputOf<Accessory>> {
        self.feed(Input::Below(Either::Right(notice)))
    }

    /// 手机接入，配件发出在线标记与 SYN，手机应答它的 SYN：链路建立。发出的字节均已取走。
    fn linked() -> Self {
        let mut driven = Driven::new();
        let accepted = accepted(PORT, CONN);
        assert!(driven.feed(Input::Below(Either::Left(accepted))).is_empty());
        driven.now = driven.now + SYN_DELAY;
        assert!(driven.feed(Input::Tick).is_empty());
        driven.sent();
        assert_eq!(driven.receive(&phone_syn()), [event(Event::Linked)]);
        driven.sent();
        driven
    }

    /// 进行到认证与识别均完成。
    fn identified() -> Self {
        let mut driven = Driven::linked();
        assert_eq!(
            driven.receive(&from_phone(
                0x2B,
                &message(AUTHENTICATION_SUCCEEDED, vec![])
            )),
            [event(Event::Authenticated)]
        );
        assert_eq!(
            driven.receive(&from_phone(0x2C, &message(IDENTIFICATION_ACCEPTED, vec![]))),
            [event(Event::Identified)]
        );
        driven.sent();
        driven
    }
}

fn event(event: Event) -> OutputOf<Accessory> {
    Output::Above(event)
}

fn ended(reason: Reason) -> Vec<OutputOf<Accessory>> {
    vec![
        Output::Below(Either::Left(Request::Close { conn: CONN })),
        event(Event::Ended(reason)),
    ]
}

fn packet(control: u8, sequence: u8, session: u8, payload: &[u8]) -> Vec<u8> {
    let header = Header {
        control,
        sequence,
        acknowledgement: 0x10,
        session,
    };
    let mut out = BytesMut::new();
    encode(header, payload, &mut out).expect("载荷不超长");
    out.to_vec()
}

/// 手机的 SYN：序号 0x2A，载荷中它指定的会话号是 [`SESSION`]。
fn phone_syn() -> Vec<u8> {
    packet(
        SYN | ACK,
        0x2A,
        0,
        &[1, 5, 8, 0, 7, 0xD0, 0, 0xFA, 3, 3, SESSION, 0, 1],
    )
}

/// 手机在控制会话上发来的一个包。
fn from_phone(sequence: u8, payload: &[u8]) -> Vec<u8> {
    packet(ACK, sequence, SESSION, payload)
}

fn message(id: u16, params: Vec<Param>) -> Vec<u8> {
    let mut out = BytesMut::new();
    Message::new(id, params)
        .encode(&mut out)
        .expect("消息不超长");
    out.to_vec()
}

fn certificate_wanted() -> OutputOf<Accessory> {
    Output::Below(Either::Right(identity::Request::Certificate))
}

#[test]
fn the_first_bytes_on_a_new_connection_are_the_reference_bytes() {
    let mut driven = Driven::new();
    let accepted = accepted(PORT, CONN);

    driven.feed(Input::Below(Either::Left(accepted)));
    assert_eq!(driven.sent(), hex("ff550200ee10"));
    assert_eq!(driven.accessory.next_wake(), Some(driven.now + SYN_DELAY));

    driven.now = driven.now + SYN_DELAY;
    driven.feed(Input::Tick);
    assert_eq!(
        driven.sent(),
        hex("ff5a001780100000000105080007d000fa030301000119")
    );
    assert_eq!(
        driven.accessory.next_wake(),
        Some(Instant::ORIGIN + SETUP_LIMIT),
        "此后等待的是认证与识别完成"
    );

    // 手机的 SYN：配件的确认中序号仍为 0x10，确认号是它的序号，会话 0，没有载荷。
    assert_eq!(driven.receive(&phone_syn()), [event(Event::Linked)]);
    assert_eq!(driven.sent(), hex("ff5a000940102a0024"));
}

#[test]
fn the_certificate_goes_out_in_the_reference_bytes_once_the_identity_has_answered() {
    let mut driven = Driven::linked();

    // 它请求证书（序号 0x2B）：先回复一个确认，证书须待配件身份给出。
    let request = from_phone(0x2B, &message(REQUEST_CERTIFICATE, vec![]));
    assert_eq!(driven.receive(&request), [certificate_wanted()]);
    assert_eq!(driven.sent(), hex("ff5a000940102b0023"));

    // 带载荷的包序号加一，为 0x11，会话采用它指定的 4。
    let certificate = identity::Notice::Certificate(Bytes::from_static(&Signer::CERTIFICATE));
    assert!(driven.answer(certificate).is_empty());
    assert_eq!(
        driven.sent(),
        hex("ff5a001840112b040f4040000eaa0100080000deadbeef87")
    );
}

#[test]
fn a_challenge_is_handed_to_the_identity_and_its_signature_sent_back() {
    let mut driven = Driven::linked();
    let challenge = Param::new(0, b"prove it");

    let outputs = driven.receive(&from_phone(
        0x2B,
        &message(REQUEST_CHALLENGE, vec![challenge]),
    ));
    assert_eq!(
        outputs,
        [Output::Below(Either::Right(identity::Request::Sign {
            challenge: Bytes::from_static(b"prove it")
        }))]
    );
    driven.sent();
    driven.answer(identity::Notice::Signature(Bytes::from_static(b"signed")));

    let reply = message(0xAA03, vec![Param::new(0, b"signed")]);
    let mut expected = BytesMut::new();
    let header = Header {
        control: ACK,
        sequence: 0x11,
        acknowledgement: 0x2B,
        session: SESSION,
    };
    encode(header, &reply, &mut expected).expect("载荷不超长");
    assert_eq!(driven.sent(), expected.to_vec());
}

#[test]
fn a_packet_sent_twice_is_acknowledged_twice_and_acted_on_once() {
    let mut driven = Driven::linked();
    let request = from_phone(0x2B, &message(REQUEST_CERTIFICATE, vec![]));

    assert_eq!(driven.receive(&request), [certificate_wanted()]);
    assert_eq!(driven.receive(&request), []);

    assert_eq!(driven.sent(), hex("ff5a000940102b0023").repeat(2));
}

#[test]
fn a_repeated_syn_is_acknowledged_again_without_starting_over() {
    let mut driven = Driven::identified();

    assert_eq!(driven.receive(&phone_syn()), []);

    // 确认号仍是最近收到的带载荷的包的序号。
    assert_eq!(driven.sent(), hex("ff5a000940102c0022"));
    assert_eq!(
        driven.receive(&from_phone(0x2D, &message(CARPLAY_AVAILABLE, vec![]))),
        [event(Event::Available)]
    );
}

#[test]
fn a_message_spread_over_two_packets_is_put_back_together() {
    let mut driven = Driven::linked();
    let whole = message(REQUEST_CERTIFICATE, vec![Param::new(9, &[0; 40])]);
    let (first, second) = whole.split_at(17);

    assert_eq!(driven.receive(&from_phone(0x2B, first)), []);
    assert_eq!(
        driven.receive(&from_phone(0x2C, second)),
        [certificate_wanted()]
    );
}

#[test]
fn two_messages_in_one_packet_are_both_acted_on() {
    let mut driven = Driven::linked();
    let mut both = message(AUTHENTICATION_SUCCEEDED, vec![]);
    both.extend(message(IDENTIFICATION_ACCEPTED, vec![]));

    assert_eq!(
        driven.receive(&from_phone(0x2B, &both)),
        [event(Event::Authenticated), event(Event::Identified)]
    );
}

#[test]
fn the_identification_is_sent_when_the_phone_asks_for_it() {
    let mut driven = Driven::linked();

    assert_eq!(
        driven.receive(&from_phone(0x2B, &message(START_IDENTIFICATION, vec![]))),
        []
    );

    let sent = driven.sent();
    let name = b"CastLink\0";
    assert!(sent.windows(name.len()).any(|window| window == name));
    assert!(sent.starts_with(&hex("ff5a000940102b0023")));
}

#[test]
fn packets_on_another_session_or_another_connection_are_ignored() {
    let mut driven = Driven::linked();
    let request = message(REQUEST_CERTIFICATE, vec![]);

    assert_eq!(
        driven.receive(&packet(ACK, 0x2B, SESSION + 1, &request)),
        []
    );
    let elsewhere = Notice::Data {
        conn: ConnId(99),
        bytes: BytesMut::from(&from_phone(0x2B, &request)[..]),
    };
    assert_eq!(driven.feed(Input::Below(Either::Left(elsewhere))), []);

    assert_eq!(driven.sent(), []);
}

#[test]
fn a_syn_too_short_to_name_a_session_ends_the_connection() {
    let mut driven = Driven::new();
    let accepted = accepted(PORT, CONN);
    driven.feed(Input::Below(Either::Left(accepted)));

    let short = packet(
        SYN | ACK,
        0x2A,
        0,
        &[1, 5, 8, 0, 7, 0xD0, 0, 0xFA, 3, 3, SESSION, 0],
    );

    assert_eq!(driven.receive(&short), ended(Reason::Malformed));
}

#[test]
fn bytes_that_are_not_packets_end_the_connection() {
    let mut driven = Driven::linked();

    assert_eq!(driven.receive(b"GET / HTTP/1.1"), ended(Reason::Malformed));
    assert_eq!(driven.receive(&phone_syn()), []);
}

#[test]
fn a_challenge_without_its_content_ends_the_connection() {
    let mut driven = Driven::linked();
    let empty = message(REQUEST_CHALLENGE, vec![Param::new(1, b"elsewhere")]);

    assert_eq!(
        driven.receive(&from_phone(0x2B, &empty)),
        ended(Reason::Malformed)
    );
}

#[test]
fn a_message_that_is_not_a_message_ends_the_connection() {
    let mut driven = Driven::linked();

    assert_eq!(
        driven.receive(&from_phone(0x2B, &[0x41, 0x41, 0x00, 0x06, 0xAA, 0x00])),
        ended(Reason::Malformed)
    );
}

#[test]
fn the_longest_message_arrives_whole_across_several_packets() {
    let mut driven = Driven::linked();
    let challenge = vec![0x5A; 65_525];
    let whole = message(REQUEST_CHALLENGE, vec![Param::new(0, &challenge)]);
    assert_eq!(whole.len(), 65_535);
    let (first, rest) = whole.split_at(30_000);
    let (second, third) = rest.split_at(30_000);

    assert_eq!(driven.receive(&from_phone(0x2B, first)), []);
    assert_eq!(driven.receive(&from_phone(0x2C, second)), []);

    assert_eq!(
        driven.receive(&from_phone(0x2D, third)),
        [Output::Below(Either::Right(identity::Request::Sign {
            challenge: Bytes::from(challenge)
        }))]
    );
}

#[test]
fn what_is_queued_is_handed_out_within_whatever_room_there_is() {
    let mut driven = Driven::linked();
    driven.receive(&from_phone(0x2B, &message(START_IDENTIFICATION, vec![])));
    let mut whole = Driven::linked();
    whole.receive(&from_phone(0x2B, &message(START_IDENTIFICATION, vec![])));
    let expected = whole.sent();

    let mut pieces = Vec::new();
    loop {
        let mut out = Segments::new();
        driven
            .accessory
            .poll_transmit(driven.now, Either::Left(CONN), 5, &mut out, &mut Top);
        assert!(driven.drain().is_empty());
        if out.is_empty() {
            break;
        }
        assert!(out.bytes() <= 5);
        pieces.extend(out.parts().concat());
    }

    assert!(expected.len() > 200);
    assert_eq!(pieces, expected);
}

#[test]
fn saying_carplay_is_available_before_the_earlier_steps_ends_the_connection() {
    let mut driven = Driven::linked();

    assert_eq!(
        driven.receive(&from_phone(0x2B, &message(CARPLAY_AVAILABLE, vec![]))),
        ended(Reason::OutOfOrder)
    );
}

#[test]
fn an_answer_of_the_wrong_kind_or_too_long_to_send_ends_the_connection() {
    let certificate = message(REQUEST_CERTIFICATE, vec![]);
    let challenge = message(REQUEST_CHALLENGE, vec![Param::new(0, b"prove it")]);
    let short = Bytes::from_static(b"short");
    let long = Bytes::from(vec![0; 65_530]);
    for (request, answer) in [
        (&certificate, identity::Notice::Signature(short.clone())),
        (&certificate, identity::Notice::Unavailable),
        (&certificate, identity::Notice::Certificate(long.clone())),
        (&challenge, identity::Notice::Certificate(short)),
        (&challenge, identity::Notice::Unavailable),
        (&challenge, identity::Notice::Signature(long)),
    ] {
        let mut driven = Driven::linked();
        driven.receive(&from_phone(0x2B, request));

        assert_eq!(driven.answer(answer), ended(Reason::IdentityUnavailable));
    }
}

#[test]
fn asking_again_before_the_identity_has_answered_ends_the_connection() {
    let certificate = message(REQUEST_CERTIFICATE, vec![]);
    let challenge = message(REQUEST_CHALLENGE, vec![Param::new(0, b"prove it")]);
    for request in [&certificate, &challenge] {
        let mut driven = Driven::linked();
        assert_eq!(driven.receive(&from_phone(0x2B, request)).len(), 1);

        assert_eq!(
            driven.receive(&from_phone(0x2C, request)),
            ended(Reason::OutOfOrder)
        );
    }
}

#[test]
fn the_certificate_and_the_signature_may_be_awaited_together_and_asked_for_again_once_answered() {
    let mut driven = Driven::linked();
    let certificate = from_phone(0x2B, &message(REQUEST_CERTIFICATE, vec![]));
    let challenge = message(REQUEST_CHALLENGE, vec![Param::new(0, b"prove it")]);

    assert_eq!(driven.receive(&certificate), [certificate_wanted()]);
    assert_eq!(driven.receive(&from_phone(0x2C, &challenge)).len(), 1);
    let answer = identity::Notice::Certificate(Bytes::from_static(&Signer::CERTIFICATE));
    assert!(driven.answer(answer).is_empty());

    let again = from_phone(0x2D, &message(REQUEST_CERTIFICATE, vec![]));
    assert_eq!(driven.receive(&again), [certificate_wanted()]);
}

/// 手机在控制会话上接连发来的第 `index` 个包：一条配件不作答复的消息，配件只回复确认。
fn unanswered(index: usize) -> Vec<u8> {
    from_phone(0x2B + (index % 2) as u8, &message(0x4E00, vec![]))
}

#[test]
fn a_phone_that_sends_on_without_taking_what_is_sent_to_it_is_cut_off() {
    let mut driven = Driven::linked();
    assert!(driven.receive(&unanswered(0)).is_empty());
    let acknowledgement = driven.sent().len();
    let most = MOST_UNSENT / acknowledgement;

    for index in 1..=most {
        assert_eq!(driven.receive(&unanswered(index)), [], "第 {index} 个包");
    }

    assert_eq!(driven.receive(&unanswered(most + 1)), ended(Reason::Unread));
    assert_eq!(driven.sent(), []);
}

#[test]
fn a_phone_that_takes_what_is_sent_to_it_may_send_as_much_as_it_likes() {
    let mut driven = Driven::linked();
    let acknowledgement = hex("ff5a000940102b0023").len();

    for index in 0..2 * MOST_UNSENT / acknowledgement {
        assert_eq!(driven.receive(&unanswered(index)), [], "第 {index} 个包");
        assert_eq!(driven.sent().len(), acknowledgement);
    }
}

#[test]
fn an_answer_meant_for_an_earlier_connection_is_dropped() {
    let mut driven = Driven::linked();
    driven.receive(&from_phone(0x2B, &message(REQUEST_CERTIFICATE, vec![])));
    let closed = Notice::Closed { conn: CONN };
    assert_eq!(
        driven.feed(Input::Below(Either::Left(closed))),
        [event(Event::Ended(Reason::PeerClosed))]
    );
    let accepted = accepted(PORT, CONN);
    driven.feed(Input::Below(Either::Left(accepted)));
    driven.sent();

    let late = identity::Notice::Certificate(Bytes::from_static(&Signer::CERTIFICATE));

    assert_eq!(driven.answer(late), []);
    assert_eq!(driven.sent(), []);
    // 无人等待的答复同样不予采用。
    assert_eq!(driven.answer(identity::Notice::Unavailable), []);
}

#[test]
fn an_invitation_is_not_sent_before_the_phone_says_it_is_ready() {
    let mut driven = Driven::identified();
    let invitation = Invitation {
        address: String::from("192.168.1.23"),
        port: 7000,
        wifi: None,
    };

    assert_eq!(driven.feed(Input::Above(Command::Invite(invitation))), []);
    assert_eq!(driven.sent(), []);
    assert_eq!(driven.accessory.next_wake(), None);

    // 手机告知可用：发出的邀请即为参照字节中不带热点的一条，位于序号 0x11 的包中。
    assert_eq!(
        driven.receive(&from_phone(0x2D, &message(CARPLAY_AVAILABLE, vec![]))),
        [event(Event::Available), event(Event::Invited)]
    );
    let sent = driven.sent();
    let invite = hex(concat!(
        "40400049430100150000001100003139322e3136382e312e3233000008000200001b580016000330323a34333a34433a",
        "35333a34343a3031000005000400000b00053530392e313100",
    ));
    assert_eq!(&sent[..9], &hex("ff5a000940102d0021")[..]);
    assert_eq!(&sent[18..18 + invite.len()], &invite[..]);
    assert_eq!(
        driven.accessory.next_wake(),
        Some(driven.now + Duration::from_secs(3))
    );
}

/// 手机发来的一个不带载荷的包：确认它收到了序号为 `acknowledgement` 的包。
fn acknowledging(control: u8, acknowledgement: u8) -> Vec<u8> {
    let header = Header {
        control,
        sequence: 0x2D,
        acknowledgement,
        session: 0,
    };
    let mut out = BytesMut::new();
    encode(header, &[], &mut out).expect("没有载荷");
    out.to_vec()
}

#[test]
fn an_invitation_is_delivered_once_the_phone_acknowledges_the_packet_it_went_out_in() {
    let mut driven = Driven::identified();
    let invitation = Invitation {
        address: String::from("192.168.1.23"),
        port: 7000,
        wifi: None,
    };
    driven.feed(Input::Above(Command::Invite(invitation)));
    // 邀请位于序号 0x11 的包中；手机这个包确认的是此前的 0x10。
    assert_eq!(
        driven.receive(&from_phone(0x2D, &message(CARPLAY_AVAILABLE, vec![]))),
        [event(Event::Available), event(Event::Invited)]
    );
    driven.sent();

    // 确认的是此前的包、或包上没有确认的标志：邀请尚未送达。
    assert_eq!(driven.receive(&acknowledging(ACK, 0x10)), []);
    assert_eq!(driven.receive(&acknowledging(0, 0x11)), []);

    // 确认的是邀请所在的包：送达，只报告一次；配件不应答不带载荷的包。
    assert_eq!(
        driven.receive(&acknowledging(ACK, 0x11)),
        [event(Event::Delivered)]
    );
    assert_eq!(driven.receive(&acknowledging(ACK, 0x11)), []);
    assert_eq!(driven.sent(), []);

    // 再次邀请（序号 0x12）之后，对先前一次的确认不说明它已送达；带载荷的包上的确认同样有效。
    driven.now = driven.now + Duration::from_secs(3);
    assert_eq!(driven.feed(Input::Tick), [event(Event::Invited)]);
    assert_eq!(driven.receive(&acknowledging(ACK, 0x11)), []);
    let header = Header {
        control: ACK,
        sequence: 0x2E,
        acknowledgement: 0x12,
        session: SESSION,
    };
    let mut carrying = BytesMut::new();
    encode(header, &message(0x4E0F, vec![]), &mut carrying).expect("载荷不超长");
    assert_eq!(driven.receive(&carrying), [event(Event::Delivered)]);
}

/// 一步随机的输入：手机建立或关闭连接，发来合乎格式的包（各种控制位、序号、会话号，载荷是各种消息或任意字节）
/// 或任意字节；身份一方的各种答复；上层的各种命令；时间流逝；各种上限的拉取。返回由此产生的动作。
fn chaos_step(driven: &mut Driven, rng: &mut Rng) -> Vec<OutputOf<Accessory>> {
    let conn = |rng: &mut Rng| [CONN, CONN, CONN, ConnId(6)][rng.below(4) as usize];
    let some = |rng: &mut Rng, most: u64| {
        let len = rng.below(most) as usize;
        rng.bytes(len)
    };
    match rng.below(14) {
        0 => {
            let port = [PORT, PORT, 9][rng.below(3) as usize];
            let notice = accepted(port, conn(rng));
            driven.feed(Input::Below(Either::Left(notice)))
        }
        1 if rng.below(3) == 0 => {
            let conn = conn(rng);
            driven.feed(Input::Below(Either::Left(Notice::Closed { conn })))
        }
        1 | 2 => driven.receive(&phone_syn()),
        3..=6 => {
            // 控制会话上的一条消息：握手各步所用的，以及没有定义的。
            let ids = [
                REQUEST_CERTIFICATE,
                REQUEST_CHALLENGE,
                AUTHENTICATION_SUCCEEDED,
                START_IDENTIFICATION,
                IDENTIFICATION_ACCEPTED,
                CARPLAY_AVAILABLE,
                0x7777,
            ];
            let id = ids[rng.below(ids.len() as u64) as usize];
            let params = match rng.below(3) {
                0 => vec![],
                _ => {
                    let value = some(rng, 40);
                    vec![Param::new(rng.below(3) as u16, &value)]
                }
            };
            let sequence = 0x2B + rng.below(4) as u8;
            driven.receive(&from_phone(sequence, &message(id, params)))
        }
        7 => {
            let controls = [ACK, SYN, SYN | ACK, 0, 0xFF];
            let control = controls[rng.below(controls.len() as u64) as usize];
            let session = [SESSION, 0, 9][rng.below(3) as usize];
            let payload = some(rng, 30);
            driven.receive(&packet(control, rng.below(256) as u8, session, &payload))
        }
        8 => {
            let garbage = some(rng, 40);
            let on = conn(rng);
            let bytes = BytesMut::from(&garbage[..]);
            driven.feed(Input::Below(Either::Left(Notice::Data { conn: on, bytes })))
        }
        9 => {
            let answer = match rng.below(3) {
                0 => identity::Notice::Certificate(Bytes::from(some(rng, 700))),
                1 => identity::Notice::Signature(Bytes::from(some(rng, 80))),
                _ => identity::Notice::Unavailable,
            };
            driven.answer(answer)
        }
        10 => {
            let wifi = match rng.below(2) {
                0 => None,
                _ => Some(Wifi::new("CastLink", "password-1", 36).expect("合乎要求")),
            };
            let command = match rng.below(4) {
                0 | 1 => Command::Invite(Invitation {
                    address: String::from("192.0.2.1"),
                    port: 7000,
                    wifi,
                }),
                2 => Command::Joined,
                _ => Command::Left,
            };
            driven.feed(Input::Above(command))
        }
        11 | 12 => {
            // 时间流逝；到达唤醒时刻时唤醒。
            driven.now = driven.now + Duration::from_millis(rng.below(3000));
            match driven.accessory.next_wake() {
                Some(wake) if wake <= driven.now => driven.feed(Input::Tick),
                _ => Vec::new(),
            }
        }
        _ => {
            let budget = rng.below(3000) as usize;
            let lane = match rng.below(4) {
                0 => Either::Left(ConnId(6)),
                _ => Either::Left(CONN),
            };
            let mut out = Segments::new();
            driven
                .accessory
                .poll_transmit(driven.now, lane, budget, &mut out, &mut Top);
            assert!(out.bytes() <= budget, "交出的字节不应当超过拉取的上限");
            driven.drain()
        }
    }
}

#[test]
fn whatever_a_phone_does_in_whatever_order_the_accessory_holds_together() {
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        // 各个种子轮流从三种状态开始：手机尚未接入、链路已建立、认证与识别均已完成。
        let mut driven = match seed % 3 {
            0 => Driven::new(),
            1 => Driven::linked(),
            _ => Driven::identified(),
        };
        let mut linked = seed % 3 != 0;
        for step in 0..300 {
            for output in chaos_step(&mut driven, &mut rng) {
                let which = format!("种子 {seed} 第 {step} 步");
                match output {
                    Output::Above(Event::Linked) => {
                        assert!(!linked, "{which}：链路已建立时不应当再次报告建立");
                        linked = true;
                    }
                    // 一条连接在链路建立之前也可能结束：手机接入之后发来的字节不符合协议。
                    Output::Above(Event::Ended(_)) => linked = false,
                    Output::Above(event) => {
                        assert!(linked, "{which}：链路尚未建立时不应当报告 {event:?}");
                    }
                    Output::Below(Either::Left(Request::Connect { .. })) => {
                        panic!("{which}：配件一侧不发起连接");
                    }
                    Output::Below(_) => {}
                    Output::Job(never) => match never {},
                }
            }
        }
    }
}

/// 手机接入，配件发出了 SYN，手机尚未应答。
fn syn_sent() -> Driven {
    let mut driven = Driven::new();
    driven.feed(Input::Below(Either::Left(accepted(PORT, CONN))));
    driven.now = driven.now + SYN_DELAY;
    driven.feed(Input::Tick);
    driven.sent();
    driven
}

/// 链路已建立，手机只发来 `id` 一条消息。
fn linked_then(id: u16) -> Driven {
    let mut driven = Driven::linked();
    driven.receive(&from_phone(0x2B, &message(id, vec![])));
    driven
}

#[test]
fn a_phone_that_stalls_before_authentication_and_identification_are_done_is_let_go() {
    let stalled: [fn() -> Driven; 4] = [
        syn_sent,
        Driven::linked,
        || linked_then(AUTHENTICATION_SUCCEEDED),
        || linked_then(IDENTIFICATION_ACCEPTED),
    ];
    for (step, stalled) in stalled.into_iter().enumerate() {
        let mut driven = stalled();
        let due = Instant::ORIGIN + SETUP_LIMIT;
        assert_eq!(driven.accessory.next_wake(), Some(due), "第 {step} 种");

        driven.now = Instant::ORIGIN + (SETUP_LIMIT - Duration::from_millis(1));
        assert!(driven.feed(Input::Tick).is_empty(), "第 {step} 种");

        driven.now = due;
        assert_eq!(
            driven.feed(Input::Tick),
            ended(Reason::Stalled),
            "第 {step} 种"
        );
        assert_eq!(driven.accessory.next_wake(), None, "第 {step} 种");
    }
    assert_eq!(SETUP_LIMIT, Duration::from_secs(30));
}

#[test]
fn once_authenticated_and_identified_a_connection_is_no_longer_timed() {
    let in_order = Driven::identified();
    // 识别先于认证完成时同样如此。
    let mut reversed = linked_then(IDENTIFICATION_ACCEPTED);
    reversed.receive(&from_phone(
        0x2C,
        &message(AUTHENTICATION_SUCCEEDED, vec![]),
    ));

    for mut driven in [in_order, reversed] {
        assert_eq!(driven.accessory.next_wake(), None);
        driven.now = driven.now + SETUP_LIMIT;
        assert!(driven.feed(Input::Tick).is_empty());
    }
}

#[test]
fn the_limit_is_counted_anew_for_each_connection() {
    let mut driven = Driven::linked();
    let later = Instant::ORIGIN + Duration::from_secs(20);
    driven.now = later;

    let another = accepted(PORT, ConnId(6));
    assert_eq!(
        driven.feed(Input::Below(Either::Left(another))),
        ended(Reason::Replaced)
    );
    driven.now = later + SYN_DELAY;
    driven.feed(Input::Tick);
    assert_eq!(driven.accessory.next_wake(), Some(later + SETUP_LIMIT));

    // 先前的连接的时限到达时，新的连接不受影响。
    driven.now = Instant::ORIGIN + SETUP_LIMIT;
    assert!(driven.feed(Input::Tick).is_empty());
}

fn listen() -> OutputOf<Accessory> {
    Output::Below(Either::Left(Request::Listen { port: PORT }))
}

fn unlisten() -> OutputOf<Accessory> {
    Output::Below(Either::Left(Request::Unlisten { port: PORT }))
}

fn closed() -> InputOf<Accessory> {
    Input::Below(Either::Left(Notice::Closed { conn: CONN }))
}

#[test]
fn once_the_phone_has_joined_a_connection_that_ends_is_not_waited_for_again() {
    let mut driven = Driven::identified();

    // 手机已接入，已有的连接仍在：继续监听。
    assert!(driven.feed(Input::Above(Command::Joined)).is_empty());

    // 手机断开配件通道上的连接：不再监听。
    assert_eq!(
        driven.feed(closed()),
        [event(Event::Ended(Reason::PeerClosed)), unlisten()]
    );
    driven.now = driven.now + Duration::from_secs(600);
    assert!(driven.feed(Input::Tick).is_empty());

    // 手机离开：重新监听，此后的连接得以建立。
    assert_eq!(driven.feed(Input::Above(Command::Left)), [listen()]);
    let again = accepted(PORT, ConnId(6));
    assert!(driven.feed(Input::Below(Either::Left(again))).is_empty());
    assert_eq!(
        driven.accessory.next_wake(),
        Some(driven.now + SYN_DELAY),
        "新的连接上先发出在线标记，随后是 SYN"
    );
}

#[test]
fn a_phone_that_joins_when_no_connection_is_left_stops_the_listening() {
    let mut driven = Driven::identified();

    // 手机尚未接入：连接结束之后继续监听。
    assert_eq!(
        driven.feed(closed()),
        [event(Event::Ended(Reason::PeerClosed))]
    );

    assert_eq!(driven.feed(Input::Above(Command::Joined)), [unlisten()]);
    assert!(driven.feed(Input::Above(Command::Joined)).is_empty());
    assert_eq!(driven.feed(Input::Above(Command::Left)), [listen()]);
    assert!(driven.feed(Input::Above(Command::Left)).is_empty());
}

#[test]
fn a_connection_the_accessory_gives_up_while_the_phone_is_joined_stops_the_listening_too() {
    let mut driven = Driven::linked();
    assert!(driven.feed(Input::Above(Command::Joined)).is_empty());

    driven.now = Instant::ORIGIN + SETUP_LIMIT;
    let mut expected = ended(Reason::Stalled);
    expected.push(unlisten());
    assert_eq!(driven.feed(Input::Tick), expected);
}
