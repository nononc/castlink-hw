//! 控制连接：应答的字节、请求的次序、验证之后的加密，以及使连接到此结束的各种情形。
//!
//! 验证的四步与加密之后的前两条请求采用另行计算的值，与 CastLink 的用例出自同一批：
//! 按手机一侧的方式计算得到的请求与密钥，其中的密钥与标识均为虚构。

mod support;

use box_entropy::Random;
use box_sim::Rng;
use box_types::Job;
use bytes::BytesMut;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use proto_carplay::control::{Asked, Control, Event, Failure, Keys, MOST_HELD};
use proto_carplay::pairing::setup::Paired;
use proto_carplay::pairing::verify::Verified;
use proto_carplay::pairing::{phone, Identity, Phones, Work, Worked};
use proto_carplay::plist::{self, Value};
use proto_carplay::rtsp::{Response, Version};
use proto_carplay::secure::{Channel, CHUNK};
use proto_carplay::srp::Challenge;
use proto_carplay::tlv8;
use support::{counting, hex, plist_of, posted, request, response, responses, written, Sealed};

const ACCESSORY_ID: &[u8] = b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33";
const PHONE_ID: &[u8] = b"9A6F1C0E-7B2D-4F3A-8E15-0D4C6B7A2E91";
const PHONE_KEY: &str = "2543b92ff1095511476adc8369db6ddc933665a11978dda1404ee1066ca9559d";
const VERIFY_1: &str = "0601010320244fe3b963e899dd295baffce248d3530f3a9a7479ba063002680ebfe7adad49";
const VERIFY_3: &str = "\
    06010305786924c4ad933adce917d8296c7b4c78b27d88e0f50e3970703b06122dfe8d982b09b07d23b8c60e\
    c1c87d9aee73a6dd608aca5c3619296ac95ea87b222eefb2b6f9328b2867fdf1154d85bbe26285b594822156\
    75ae1258b0c5c541727f995cb0caf46e859a7186df33ec2ea1a7fbb97b036d7d83bb269c24";
const SHARED: &str = "f14f39609e38389ffdbbd30e7f789ef10ba2d111f891063485de45fcb2700f58";
const ACCESSORY_WRITES_WITH: &str =
    "52a9405f40d3624c76e3d65e70e6e6d28a5aa3501c151f204de0406202312d10";
/// 手机已加密的前两条请求，均为 `OPTIONS *`、`CSeq: 7`。
const SEALED_REQUESTS: [&str; 2] = [
    "1f003351f6959b8e2fee7f7ca3396e1d49d4f86ce48a55d1a2b07bbb9b20516296e5bb3bece181cb6dd4a16c\
     a996b55c15",
    "1f0058576dccf3d24c9ead288aec7540e16b7615f4a3fef86630dc79c68927142c36cc16116ba91b0ef238ea\
     a6a7e4c962",
];

/// 每次均从同一个字节开始计数：对照值中配件的临时私钥是自 0x01 起的 32 个字节。
struct Counting(u8);

impl Random for Counting {
    fn fill(&mut self, out: &mut [u8]) {
        for (at, byte) in out.iter_mut().enumerate() {
            *byte = self.0.wrapping_add(at as u8);
        }
    }
}

/// 配件一侧：一条控制连接，以及用例中代替其上层的部分。
struct Receiver {
    control: Control,
    identity: Identity,
    known: Phones,
    random: Counting,
    /// 发送给手机的字节，按发送的先后依次相接。
    sent: Vec<u8>,
    asked: Vec<Asked>,
    /// 对下一条请求的答复；使用之后改为空的应答。
    answers: Vec<Option<Value>>,
    paired: Vec<Paired>,
    verified: Option<Verified>,
    failed: Vec<Failure>,
    /// 计算不立即执行，暂存于此。
    holding: Option<Vec<Work>>,
    /// 请求不立即答复。
    silent: bool,
    /// 手机要求的各次配件认证中，交给配件身份签名的摘要。
    attests: Vec<[u8; 32]>,
    /// 配件身份的答复：证书与签名；无法给出时为空；暂不答复时没有。
    proof: Option<Option<(Vec<u8>, Vec<u8>)>>,
    /// 此刻是否受理配件认证。
    admitting: bool,
}

/// 用例中配件身份给出的证书与签名：虚构的取值，与对照值所用的相同。
const CHAIN: &str = "308201020366616b652d636861696e";

fn proof() -> (Vec<u8>, Vec<u8>) {
    (hex(CHAIN), (0..64).collect())
}

impl Receiver {
    fn new() -> Self {
        let mut known = Phones::new();
        known.remember(PHONE_ID, hex(PHONE_KEY).try_into().expect("32 字节"));
        Receiver {
            control: Control::new(),
            identity: Identity::new(ACCESSORY_ID, counting(0x20)),
            known,
            random: Counting(0x01),
            sent: Vec::new(),
            asked: Vec::new(),
            answers: Vec::new(),
            paired: Vec::new(),
            verified: None,
            failed: Vec::new(),
            holding: None,
            silent: false,
            attests: Vec::new(),
            proof: Some(Some(proof())),
            admitting: true,
        }
    }

    /// 处理当前可以处理的全部事项。
    fn run(&mut self) {
        loop {
            let keys = Keys {
                identity: &self.identity,
                pin: "3939",
                known: &self.known,
                attesting: self.admitting,
            };
            let Some(event) = self.control.poll(&keys, &mut self.random) else {
                return;
            };
            match event {
                Event::Send(bytes) => self.sent.extend(bytes),
                Event::Work(work) => match &mut self.holding {
                    Some(held) => held.push(*work),
                    None => self.control.worked(work.run()),
                },
                Event::Paired(paired) => {
                    self.known.remember(&paired.id, paired.key);
                    self.paired.push(paired);
                }
                Event::Verified(verified) => self.verified = Some(verified),
                Event::Attest(challenge) => {
                    self.attests.push(challenge);
                    if let Some(proof) = &self.proof {
                        let proof = proof
                            .as_ref()
                            .map(|(chain, signature)| (&chain[..], &signature[..]));
                        self.control.attested(proof);
                    }
                }
                Event::Asked(asked) => {
                    self.asked.push(asked);
                    if !self.silent {
                        let answer = if self.answers.is_empty() {
                            None
                        } else {
                            self.answers.remove(0)
                        };
                        self.control.answer(answer);
                    }
                }
                Event::Failed(failure) => self.failed.push(failure),
            }
        }
    }

    /// 送入一段字节，给出由此发送给手机的字节。
    fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        let before = self.sent.len();
        self.control.push(BytesMut::from(bytes));
        self.run();
        self.sent.split_off(before)
    }

    fn receive_text(&mut self, bytes: &[u8]) -> String {
        String::from_utf8(self.receive(bytes)).expect("这些应答均为文字")
    }

    /// 用对照值完成验证，此后加密。
    fn verify(&mut self) {
        self.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
        self.receive(&posted("/pair-verify", 2, &hex(VERIFY_3)));
        assert!(self.verified.is_some());
    }
}

/// 手机一侧验证之后的两个方向。
fn phone_side() -> Sealed {
    Sealed::new(&hex(SHARED), Channel::Control)
}

/// 发送一条加密的请求，给出解密之后的应答。
trait Asks {
    fn ask(&mut self, receiver: &mut Receiver, plain: &[u8]) -> Response;
}

impl Asks for Sealed {
    fn ask(&mut self, receiver: &mut Receiver, plain: &[u8]) -> Response {
        let sealed = self.seal(plain);
        let reply = receiver.receive(&sealed);
        response(&self.open(&reply))
    }
}

/// 用对照值中「配件写」的密钥另行解密一帧。
fn open_frame(frame: &[u8], counter: u64) -> String {
    let length = usize::from(u16::from_le_bytes([frame[0], frame[1]]));
    assert_eq!(frame.len(), 2 + length + 16, "应当恰好是一帧");
    let cipher = ChaCha20Poly1305::new_from_slice(&hex(ACCESSORY_WRITES_WITH)).expect("密钥");
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    let mut plain = frame[2..2 + length].to_vec();
    let tag: [u8; 16] = frame[2 + length..].try_into().expect("16 字节");
    cipher
        .decrypt_inout_detached(
            &nonce.into(),
            &frame[..2],
            plain.as_mut_slice().into(),
            &tag.into(),
        )
        .expect("可以解密");
    String::from_utf8(plain).expect("文字")
}

#[test]
fn a_phone_computed_elsewhere_gets_through_verification_and_talks_over_the_sealed_connection() {
    let mut receiver = Receiver::new();

    let second = receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
    assert!(second.starts_with(b"RTSP/1.0 200 OK\r\n"));
    assert!(receiver.verified.is_none());

    let fourth = receiver.receive(&posted("/pair-verify", 2, &hex(VERIFY_3)));
    assert!(
        fourth.starts_with(b"RTSP/1.0 200 OK\r\n"),
        "最后一步的应答是明文"
    );
    assert!(fourth.ends_with(&hex("060104")));
    let verified = receiver.verified.as_ref().expect("验证通过");
    assert_eq!(verified.shared.as_bytes().to_vec(), hex(SHARED));
    assert_eq!(verified.phone, PHONE_ID);

    let first = open_frame(&receiver.receive(&hex(SEALED_REQUESTS[0])), 0);
    assert_eq!(
        first,
        "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
         Content-Type: application/octet-stream\r\nCSeq: 7\r\n\
         Public: OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN\r\n\r\n"
    );
    let again = open_frame(&receiver.receive(&hex(SEALED_REQUESTS[1])), 1);
    assert_eq!(again, first);
    assert!(receiver.failed.is_empty());
}

#[test]
fn a_sealed_request_that_arrives_out_of_turn_ends_the_connection() {
    let mut receiver = Receiver::new();
    receiver.verify();

    assert_eq!(receiver.receive(&hex(SEALED_REQUESTS[1])), []);
    assert_eq!(receiver.failed, [Failure::Authentication]);

    assert_eq!(receiver.receive(&hex(SEALED_REQUESTS[0])), []);
    assert_eq!(receiver.failed, [Failure::Authentication]);
}

#[test]
fn every_reply_carries_the_same_headers_in_the_same_order() {
    let mut receiver = Receiver::new();

    assert_eq!(
        receiver.receive_text(&request("OPTIONS", "*", 2)),
        "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
         Content-Type: application/octet-stream\r\nCSeq: 2\r\n\
         Public: OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN\r\n\r\n"
    );
    assert_eq!(
        receiver.receive_text(&request("GET_PARAMETER", "rtsp://x", 3)),
        "RTSP/1.0 501 Not Implemented\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
         Content-Type: application/octet-stream\r\nCSeq: 3\r\n\r\n"
    );

    receiver.answers = vec![Some(Value::dict([("name", Value::string("box"))]))];
    let info = receiver.receive(&request("GET", "/info", 4));
    let body =
        plist::serialize(&Value::dict([("name", Value::string("box"))])).expect("可以序列化");
    let head = format!(
        "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: {}\r\n\
         Content-Type: application/x-apple-binary-plist\r\nCSeq: 4\r\n\r\n",
        body.len()
    );
    assert_eq!(info, [head.as_bytes(), &body].concat());

    let pairing = receiver.receive(&posted("/pair-setup", 5, &hex("060101")));
    let pairing_body = response(&pairing).body;
    let head = format!(
        "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: {}\r\n\
         Content-Type: application/pairing+tlv8\r\nCSeq: 5\r\n\r\n",
        pairing_body.len()
    );
    assert!(pairing.starts_with(head.as_bytes()));

    // 配对无法继续时立即给出的应答同样如此。
    for path in ["/pair-setup", "/pair-verify"] {
        let refusal = response(&receiver.receive(&posted(path, 6, &hex("060109"))));
        assert_eq!(
            refusal.headers.get("Content-Type"),
            Some("application/pairing+tlv8")
        );
        assert!(!refusal.body.is_empty());
    }

    assert_eq!(
        receiver.receive_text(b"OPTIONS * RTSP/1.0\r\n\r\n"),
        "RTSP/1.0 200 OK\r\nServer: CastLink/1.0\r\nContent-Length: 0\r\n\
         Content-Type: application/octet-stream\r\n\
         Public: OPTIONS, GET, POST, SETUP, RECORD, TEARDOWN\r\n\r\n"
    );
    assert!(receiver
        .receive_text(b"OPTIONS * RTSP/1.0\r\nCSeq: 007\r\n\r\n")
        .contains("\r\nCSeq: 007\r\n"));
}

#[test]
fn a_reply_uses_the_protocol_name_of_its_request() {
    let mut receiver = Receiver::new();

    let http = written("GET", "/info", Some(1), b"", Version::Http);
    assert!(receiver.receive(&http).starts_with(b"HTTP/1.1 200 OK\r\n"));
    let rtsp = written("GET", "/info", Some(2), b"", Version::Rtsp);
    assert!(receiver.receive(&rtsp).starts_with(b"RTSP/1.0 200 OK\r\n"));
    let unknown = written("PLAY", "/", Some(3), b"", Version::Http);
    assert!(receiver
        .receive(&unknown)
        .starts_with(b"HTTP/1.1 501 Not Implemented\r\n"));
}

#[test]
fn the_capability_list_is_asked_for_by_either_method_before_or_after_verification() {
    let mut receiver = Receiver::new();
    let list = Value::dict([("features", Value::integer(7))]);
    receiver.answers = vec![Some(list.clone()), Some(list.clone()), Some(list.clone())];

    assert_eq!(
        plist_of(&response(&receiver.receive(&request("GET", "/info", 1)))),
        list
    );
    assert_eq!(
        plist_of(&response(&receiver.receive(&posted("/info?x=1", 2, b"")))),
        list
    );

    receiver.verify();
    let mut phone = phone_side();
    assert_eq!(
        plist_of(&phone.ask(&mut receiver, &request("GET", "/info", 3))),
        list
    );
    assert_eq!(receiver.asked, [Asked::Info, Asked::Info, Asked::Info]);
}

#[test]
fn requests_that_belong_after_verification_end_the_connection_before_it() {
    let body = plist::serialize(&Value::dict([])).expect("可以序列化");
    for early in [
        written("SETUP", "rtsp://x", Some(1), &body, Version::Rtsp),
        request("RECORD", "rtsp://x", 1),
        posted("/command", 1, &body),
    ] {
        let mut receiver = Receiver::new();

        assert_eq!(receiver.receive(&early), []);

        assert_eq!(receiver.failed, [Failure::OutOfTurn]);
        assert!(receiver.asked.is_empty());
        assert_eq!(receiver.receive(&request("OPTIONS", "*", 2)), []);

        // 紧随其后一同到达的请求同样不处理。
        let mut receiver = Receiver::new();
        let glued = [early.as_slice(), &request("OPTIONS", "*", 2)].concat();
        assert_eq!(receiver.receive(&glued), []);
        assert_eq!(receiver.failed, [Failure::OutOfTurn]);
    }
}

#[test]
fn pairing_and_verification_inside_the_sealed_connection_end_it() {
    for path in ["/pair-setup", "/pair-verify"] {
        let mut receiver = Receiver::new();
        receiver.verify();
        let mut phone = phone_side();

        let reply = receiver.receive(&phone.seal(&posted(path, 3, &hex("060101"))));

        assert_eq!(reply, []);
        assert_eq!(receiver.failed, [Failure::OutOfTurn]);
    }
}

#[test]
fn after_verification_the_phone_s_requests_reach_the_layer_above_with_their_content() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let wanted = Value::dict([("streams", Value::Array(vec![]))]);
    let granted = Value::dict([("eventPort", Value::integer(7300))]);
    let command = Value::dict([("type", Value::string("modesChanged"))]);
    receiver.answers = vec![Some(granted.clone()), None, None, None];

    let setup = written(
        "SETUP",
        "rtsp://192.0.2.1/1",
        Some(3),
        &plist::serialize(&wanted).expect("可以序列化"),
        Version::Rtsp,
    );
    assert_eq!(plist_of(&phone.ask(&mut receiver, &setup)), granted);

    let record = phone.ask(&mut receiver, &request("RECORD", "rtsp://192.0.2.1/1", 4));
    assert_eq!((record.status, record.body.len()), (200, 0));
    assert_eq!(record.headers.get("CSeq"), Some("4"));

    let body = plist::serialize(&command).expect("可以序列化");
    let replied = phone.ask(&mut receiver, &posted("/command", 5, &body));
    assert_eq!((replied.status, replied.body.len()), (200, 0));

    let feedback = phone.ask(&mut receiver, &posted("/feedback", 6, b""));
    assert_eq!((feedback.status, feedback.body.len()), (200, 0));

    assert_eq!(
        receiver.asked,
        [
            Asked::Setup(wanted),
            Asked::Record,
            Asked::Command(command),
            Asked::Feedback
        ]
    );
    assert!(receiver.failed.is_empty());
}

#[test]
fn a_command_or_feedback_may_be_answered_with_content() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let streams = Value::dict([("streams", Value::Array(vec![]))]);
    receiver.answers = vec![Some(streams.clone()), Some(streams.clone())];

    let body = plist::serialize(&Value::dict([])).expect("可以序列化");
    assert_eq!(
        plist_of(&phone.ask(&mut receiver, &posted("/command", 3, &body))),
        streams
    );
    assert_eq!(
        plist_of(&phone.ask(&mut receiver, &posted("/feedback", 4, b""))),
        streams
    );
}

#[test]
fn feedback_and_teardown_are_taken_before_verification_too_but_the_content_is_left_unread() {
    let mut receiver = Receiver::new();
    let which = Value::dict([("streams", Value::Array(vec![]))]);
    let body = plist::serialize(&which).expect("可以序列化");

    let feedback = response(&receiver.receive(&posted("/feedback", 1, b"")));
    let whole = response(&receiver.receive(&request("TEARDOWN", "rtsp://x", 2)));
    let some = response(&receiver.receive(&written(
        "TEARDOWN",
        "rtsp://x",
        Some(3),
        &body,
        Version::Rtsp,
    )));

    for reply in [feedback, whole, some] {
        assert_eq!((reply.status, reply.body.len()), (200, 0));
    }
    assert_eq!(
        receiver.asked,
        [
            Asked::Feedback,
            Asked::Teardown(None),
            Asked::Teardown(None)
        ]
    );
    assert!(receiver.failed.is_empty());
}

#[test]
fn after_verification_a_teardown_names_the_streams_its_content_lists() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let which = Value::dict([("streams", Value::Array(vec![]))]);
    let body = plist::serialize(&which).expect("可以序列化");
    let teardown = |sequence, body: &[u8]| {
        written("TEARDOWN", "rtsp://x", Some(sequence), body, Version::Rtsp)
    };

    let whole = phone.ask(&mut receiver, &teardown(3, b""));
    let some = phone.ask(&mut receiver, &teardown(4, &body));
    let unreadable = phone.ask(&mut receiver, &teardown(5, b"not a property list"));

    for reply in [whole, some, unreadable] {
        assert_eq!((reply.status, reply.body.len()), (200, 0));
    }
    assert_eq!(
        receiver.asked,
        [
            Asked::Teardown(None),
            Asked::Teardown(Some(which)),
            Asked::Teardown(None)
        ]
    );
    assert!(receiver.failed.is_empty());
}

#[test]
fn content_that_cannot_be_read_ends_the_connection() {
    for (method, uri) in [("SETUP", "rtsp://x"), ("POST", "/command")] {
        let mut receiver = Receiver::new();
        receiver.verify();
        let mut phone = phone_side();
        let unreadable = written(method, uri, Some(3), b"not a property list", Version::Rtsp);

        assert_eq!(receiver.receive(&phone.seal(&unreadable)), []);

        assert_eq!(receiver.failed, [Failure::Malformed]);
        assert!(receiver.asked.is_empty());
    }
}

#[test]
fn bytes_that_are_no_request_end_the_connection_once_and_nothing_more_is_taken() {
    let mut receiver = Receiver::new();

    assert_eq!(receiver.receive(b"\r\n\r\n"), []);
    assert_eq!(receiver.failed, [Failure::Malformed]);

    assert_eq!(receiver.receive(&request("OPTIONS", "*", 1)), []);
    receiver.control.answer(None);
    receiver.run();
    assert_eq!(receiver.failed, [Failure::Malformed]);
}

#[test]
fn an_answer_too_long_for_one_frame_goes_out_in_several() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let long = Value::dict([("blob", Value::Data(vec![0x5A; 3 * CHUNK].into()))]);
    receiver.answers = vec![Some(long.clone())];

    let sealed = phone.seal(&request("GET", "/info", 3));
    let reply = receiver.receive(&sealed);

    let mut frames = Vec::new();
    let mut rest = reply.as_slice();
    while !rest.is_empty() {
        let length = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
        frames.push(length);
        rest = &rest[2 + length + 16..];
    }
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[..3], [CHUNK; 3]);
    assert_eq!(plist_of(&response(&phone.open(&reply))), long);
}

#[test]
fn a_request_glued_behind_the_last_verify_step_is_read_as_sealed() {
    let mut receiver = Receiver::new();
    receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
    let mut phone = phone_side();
    let glued = [
        posted("/pair-verify", 2, &hex(VERIFY_3)),
        phone.seal(&request("OPTIONS", "*", 3)),
    ]
    .concat();

    let sent = receiver.receive(&glued);

    let fourth_ends = sent
        .windows(3)
        .position(|window| window == hex("060104"))
        .expect("第四步的应答")
        + 3;
    assert!(sent[..fourth_ends].starts_with(b"RTSP/1.0 200 OK\r\n"));
    let options = response(&phone.open(&sent[fourth_ends..]));
    assert_eq!(options.headers.get("CSeq"), Some("3"));
    assert!(receiver.failed.is_empty());
}

#[test]
fn half_a_sealed_request_glued_behind_the_last_verify_step_is_finished_by_the_next_bytes() {
    let mut receiver = Receiver::new();
    receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
    let mut phone = phone_side();
    let sealed = phone.seal(&request("OPTIONS", "*", 3));
    let glued = [
        posted("/pair-verify", 2, &hex(VERIFY_3)).as_slice(),
        &sealed[..10],
    ]
    .concat();

    let fourth = receiver.receive(&glued);
    assert!(fourth.ends_with(&hex("060104")));

    let options = response(&phone.open(&receiver.receive(&sealed[10..])));
    assert_eq!(options.headers.get("CSeq"), Some("3"));
}

#[test]
fn plain_bytes_glued_behind_the_last_verify_step_are_not_answered_as_a_request() {
    let mut receiver = Receiver::new();
    receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
    let glued = [
        posted("/pair-verify", 2, &hex(VERIFY_3)),
        b"OPTIONS * RTSP/1.0\r\nCSeq: 3\r\n\r\n".to_vec(),
        vec![0; 64],
    ]
    .concat();

    let sent = receiver.receive(&glued);

    // 这几个明文字节被当作一帧的开头，该帧尚未到齐。
    assert!(sent.ends_with(&hex("060104")));
    assert!(receiver.verified.is_some());
    assert!(receiver.failed.is_empty());

    assert_eq!(receiver.receive(&vec![0; 0x504F]), []);
    assert_eq!(receiver.failed, [Failure::Authentication]);
}

#[test]
fn requests_wait_while_a_computation_is_out() {
    let mut receiver = Receiver::new();
    receiver.holding = Some(Vec::new());
    let two = [
        posted("/pair-verify", 1, &hex(VERIFY_1)),
        request("OPTIONS", "*", 2),
    ]
    .concat();

    assert_eq!(receiver.receive(&two), []);
    let mut held = receiver.holding.take().expect("有暂存的计算");
    assert_eq!(held.len(), 1);

    receiver.control.worked(held.remove(0).run());
    receiver.run();

    let replies = responses(&receiver.sent);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].headers.get("CSeq"), Some("1"));
    assert!(phone::accepted(&replies[0].body, 2));
    assert_eq!(replies[1].headers.get("CSeq"), Some("2"));
}

#[test]
fn requests_wait_while_the_layer_above_has_not_answered() {
    let mut receiver = Receiver::new();
    receiver.silent = true;
    let two = [request("GET", "/info", 1), request("OPTIONS", "*", 2)].concat();

    assert_eq!(receiver.receive(&two), []);
    assert_eq!(receiver.asked, [Asked::Info]);

    receiver
        .control
        .answer(Some(Value::dict([("name", Value::string("box"))])));
    receiver.run();

    let replies = responses(&receiver.sent);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].headers.get("CSeq"), Some("1"));
    assert!(!replies[0].body.is_empty());
    assert_eq!(replies[1].headers.get("CSeq"), Some("2"));
}

#[test]
fn bytes_arriving_while_a_request_is_unfinished_are_kept_only_up_to_a_limit() {
    // 验证之前等待的是计算，字节保留在读取请求的一侧；验证之后等待的是答复，字节保留在解密的一侧。
    for sealed in [false, true] {
        let mut receiver = Receiver::new();
        if sealed {
            receiver.verify();
            receiver.silent = true;
            let asking = phone_side().seal(&request("GET", "/info", 3));
            assert_eq!(receiver.receive(&asking), []);
        } else {
            receiver.holding = Some(Vec::new());
            receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
        }
        assert_eq!(receiver.receive(&vec![b'x'; MOST_HELD - 1]), []);
        assert_eq!(receiver.receive(b"x"), [], "恰好达到上限：可以保留");
        assert_eq!(receiver.failed, [], "{sealed}");

        assert_eq!(receiver.receive(b"x"), []);
        assert_eq!(receiver.failed, [Failure::Flooded], "{sealed}");
    }
    assert_eq!(MOST_HELD, 65_536);
}

#[test]
fn a_long_request_arriving_while_nothing_is_unfinished_is_not_refused() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let command = Value::dict([("blob", Value::Data(vec![0x44; 2 * MOST_HELD].into()))]);
    let body = plist::serialize(&command).expect("可以序列化");
    let sealed = phone.seal(&posted("/command", 3, &body));
    let (most, rest) = sealed.split_at(sealed.len() - 1);

    assert_eq!(receiver.receive(most), []);
    let reply = receiver.receive(rest);

    assert_eq!(response(&phone.open(&reply)).status, 200);
    assert_eq!(receiver.asked, [Asked::Command(command)]);
    assert_eq!(receiver.failed, []);
}

#[test]
fn a_result_or_an_answer_nobody_is_waiting_for_changes_nothing() {
    let mut receiver = Receiver::new();
    let stray = || {
        Work::Respond {
            secret: counting(0x01),
            phone: counting(0x40),
            identity: Identity::new(ACCESSORY_ID, counting(0x20)),
        }
        .run()
    };

    receiver.control.worked(stray());
    receiver.control.answer(Some(Value::dict([])));
    receiver.run();
    assert_eq!(receiver.sent, []);

    // 等待答复期间到达一个计算的结果：不处理，答复到达时正常应答。
    receiver.silent = true;
    receiver.receive(&request("GET", "/info", 1));
    receiver.control.worked(stray());
    receiver.run();
    assert_eq!(receiver.sent, []);
    receiver.control.answer(None);
    receiver.run();
    assert_eq!(response(&receiver.sent).headers.get("CSeq"), Some("1"));

    // 等待计算期间到达一个答复：不处理，结果到达时正常应答。
    receiver.sent.clear();
    receiver.holding = Some(Vec::new());
    receiver.receive(&posted("/pair-verify", 2, &hex(VERIFY_1)));
    receiver.control.answer(Some(Value::dict([])));
    receiver.run();
    assert_eq!(receiver.sent, []);
    let mut held = receiver.holding.take().expect("有暂存的计算");
    receiver.control.worked(held.remove(0).run());
    receiver.run();
    assert!(phone::accepted(&response(&receiver.sent).body, 2));
}

#[test]
fn a_result_of_another_computation_does_not_end_the_wait_for_the_right_one() {
    for path in ["/pair-setup", "/pair-verify"] {
        let mut receiver = Receiver::new();
        receiver.holding = Some(Vec::new());
        let first = if path == "/pair-setup" {
            hex("060101")
        } else {
            hex(VERIFY_1)
        };
        receiver.receive(&posted(path, 1, &first));

        receiver.control.worked(Worked::Check(None));
        receiver.control.worked(Worked::Exchange(None));
        receiver.run();
        assert_eq!(receiver.sent, [], "{path}");

        let mut held = receiver.holding.take().expect("有暂存的计算");
        receiver.control.worked(held.remove(0).run());
        receiver.run();
        assert!(phone::accepted(&response(&receiver.sent).body, 2), "{path}");
    }
}

#[test]
fn a_request_sealed_into_several_frames_is_served_as_soon_as_all_of_them_are_in() {
    let mut receiver = Receiver::new();
    receiver.verify();
    let mut phone = phone_side();
    let command = Value::dict([("blob", Value::Data(vec![0x33; 3 * CHUNK].into()))]);
    let body = plist::serialize(&command).expect("可以序列化");

    let reply = phone.ask(&mut receiver, &posted("/command", 3, &body));

    assert_eq!(reply.status, 200);
    assert_eq!(receiver.asked, [Asked::Command(command)]);
}

#[test]
fn a_phone_pairs_and_then_verifies_on_the_same_connection() {
    let mut receiver = Receiver::new();
    receiver.known = Phones::new();
    let identity = Identity::new(b"own phone", counting(0x60));
    let mut pairing = phone::Setup::new(identity.clone(), "3939", counting(0x30));
    let step = |receiver: &mut Receiver, cseq: u32, body: &[u8]| {
        let reply = response(&receiver.receive(&posted("/pair-setup", cseq, body)));
        assert_eq!(
            reply.headers.get("Content-Type"),
            Some("application/pairing+tlv8")
        );
        reply.body.to_vec()
    };

    let second = step(&mut receiver, 1, &pairing.first());
    let salt = tlv8::parse(&second).expect("完整").first(0x02);
    assert_eq!(
        salt,
        Some(counting::<16>(0x01).to_vec()),
        "盐是新取的随机数"
    );
    let expected = Challenge::new("3939", counting(0x01), counting(0x01));
    assert_eq!(
        tlv8::parse(&second).expect("完整").first(0x03),
        Some(expected.public().to_vec()),
        "公钥由新取的随机数得出"
    );
    let fourth = step(
        &mut receiver,
        2,
        &pairing.third(&second).expect("第 2 步的应答可以解析"),
    );
    let sixth = step(&mut receiver, 3, &pairing.fifth(&fourth).expect("口令相同"));
    let accessory = pairing.sixth(&sixth).expect("配对完成");

    assert_eq!(
        receiver.paired,
        [Paired {
            id: b"own phone".to_vec(),
            key: identity.public()
        }]
    );
    assert_eq!(accessory.id, ACCESSORY_ID);

    let verifying = phone::Verify::new(identity, accessory.key, counting(0xA0));
    let second = response(&receiver.receive(&posted("/pair-verify", 4, &verifying.first())));
    let (third, shared) = verifying.third(&second.body).expect("配件的签名有效");
    let fourth = response(&receiver.receive(&posted("/pair-verify", 5, &third)));

    assert!(phone::accepted(&fourth.body, 4));
    let verified = receiver.verified.as_ref().expect("验证通过");
    assert_eq!(verified.shared.as_bytes(), shared.as_bytes());
    assert_eq!(verified.phone, b"own phone");
}

#[test]
fn a_failed_verification_leaves_the_connection_open_for_another() {
    let mut receiver = Receiver::new();
    receiver.receive(&posted("/pair-verify", 1, &hex(VERIFY_1)));
    let mut altered = hex(VERIFY_3);
    altered[60] ^= 0x01;

    let refused = response(&receiver.receive(&posted("/pair-verify", 2, &altered)));
    assert!(!phone::accepted(&refused.body, 4));
    assert!(receiver.verified.is_none());
    assert!(receiver.failed.is_empty());

    // 未通过验证的连接仍为明文。
    assert!(receiver
        .receive(&request("OPTIONS", "*", 3))
        .starts_with(b"RTSP/1.0 200 OK\r\n"));
    receiver.receive(&posted("/pair-verify", 4, &hex(VERIFY_1)));
    receiver.receive(&posted("/pair-verify", 5, &hex(VERIFY_3)));
    assert!(receiver.verified.is_some());
}

#[test]
fn a_whole_exchange_arriving_a_byte_at_a_time_is_answered_the_same() {
    let mut whole = Receiver::new();
    let mut trickled = Receiver::new();
    let mut phones = [phone_side(), phone_side()];
    let plain = [
        request("OPTIONS", "*", 1),
        posted("/pair-verify", 2, &hex(VERIFY_1)),
        posted("/pair-verify", 3, &hex(VERIFY_3)),
    ]
    .concat();
    let later = [request("GET", "/info", 4), request("OPTIONS", "*", 5)].concat();

    whole.receive(&plain);
    whole.receive(&phones[0].seal(&later));
    for byte in plain.iter().chain(&phones[1].seal(&later)) {
        trickled.receive(&[*byte]);
    }

    assert_eq!(trickled.sent, whole.sent);
    assert_eq!(trickled.asked, whole.asked);
    assert!(trickled.failed.is_empty());
}

#[test]
fn no_bytes_bring_the_connection_down_and_handling_them_comes_to_an_end() {
    let mut rng = Rng::new(0xC0);
    let samples = [
        request("OPTIONS", "*", 1),
        posted("/pair-verify", 2, &hex(VERIFY_1)),
        posted("/pair-setup", 3, &hex("060101")),
        request("GET", "/info", 4),
    ];
    for _ in 0..300 {
        let mut receiver = Receiver::new();
        for _ in 0..4 {
            let mut bytes = samples[rng.below(samples.len() as u64) as usize].clone();
            match rng.below(4) {
                0 => {
                    let length = rng.below(80) as usize + 1;
                    bytes = rng.bytes(length);
                }
                1 => {
                    let at = rng.below(bytes.len() as u64) as usize;
                    bytes[at] ^= 1 << rng.below(8);
                }
                2 => bytes.truncate(rng.below(bytes.len() as u64) as usize),
                _ => {}
            }
            receiver.receive(&bytes);
        }
        assert!(receiver.failed.len() <= 1);
    }
}

/// 手机要求配件认证的请求正文：版本 1 与它的临时公钥。出自 CastLink 的用例，见 `src/attest.rs` 中的对照值。
const ATTEST: &str = "01605a725d2a4adfeeb1a29e17edd621c1b7593ee8cdbc44ac6c4ab6e2f805d23c";
/// 配件的临时私钥为 0x40 起的三十二个字节、证书与签名为 [`proof`] 时，应答的正文。
const ATTESTED: &str = "\
    79a631eede1bf9c98f12032cdeadd0e7a079398fc786b88cc846ec89af85a51a\
    0000000f308201020366616b652d636861696e00000040\
    b503e0ab6f37f5f88cdc063c3a78fbcaf80fc3d6e17617a6a52cd05c7ae958aa\
    2cab93e210bf6b24f9396d2d88d071d63394b4b642c13c373d6b8f9c82c6a2f5";
const DIGEST: &str = "6e2b03eda4695650cc08a77c7f1b31a0220b1459f6372dcaef1dc6ddac206ad6";

#[test]
fn the_accessory_is_attested_before_or_after_verification_with_the_reference_bytes() {
    // 验证之前：应答为明文。
    let mut receiver = Receiver::new();
    receiver.random = Counting(0x40);
    let reply = response(&receiver.receive(&posted("/auth-setup", 1, &hex(ATTEST))));
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.headers.get("Content-Type"),
        Some("application/octet-stream")
    );
    assert_eq!(reply.headers.get("CSeq"), Some("1"));
    assert_eq!(reply.body.to_vec(), hex(ATTESTED));
    // 交给配件身份签名的是两把临时公钥相接之后的摘要，只签一次。
    assert_eq!(
        receiver.attests,
        [<[u8; 32]>::try_from(hex(DIGEST)).expect("32 字节")]
    );

    // 验证之后：同样的请求经加密的连接往来，正文相同。
    let mut receiver = Receiver::new();
    receiver.verify();
    receiver.random = Counting(0x40);
    let mut phone = phone_side();
    let reply = phone.ask(&mut receiver, &posted("/auth-setup", 3, &hex(ATTEST)));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body.to_vec(), hex(ATTESTED));
    assert_eq!(receiver.attests.len(), 1);
    assert_eq!(receiver.failed, []);
}

#[test]
fn an_attestation_request_that_cannot_be_used_ends_the_connection() {
    let asked = hex(ATTEST);
    let mut other_version = asked.clone();
    other_version[0] = 2;
    let mut no_shared_value = vec![1];
    no_shared_value.extend_from_slice(&[0; 32]);
    for body in [&asked[..32], &other_version, &no_shared_value, &[]] {
        let mut receiver = Receiver::new();
        assert_eq!(receiver.receive(&posted("/auth-setup", 1, body)), []);
        assert_eq!(receiver.failed, [Failure::Malformed]);
        // 没有向配件身份提出要求。
        assert_eq!(receiver.attests, [] as [[u8; 32]; 0]);
    }
}

#[test]
fn without_an_accessory_identity_the_attestation_is_answered_as_unsupported() {
    let mut receiver = Receiver::new();
    receiver.proof = Some(None);
    let reply = response(&receiver.receive(&posted("/auth-setup", 1, &hex(ATTEST))));
    assert_eq!(reply.status, 501);
    assert_eq!(reply.headers.get("CSeq"), Some("1"));
    assert!(reply.body.is_empty());
    assert_eq!(receiver.failed, []);

    // 该连接此后继续使用。
    assert!(receiver
        .receive_text(&request("OPTIONS", "*", 2))
        .starts_with("RTSP/1.0 200 OK\r\n"));
}

#[test]
fn an_attestation_that_is_not_admitted_is_answered_as_unsupported_whatever_its_body() {
    let asked = hex(ATTEST);
    for body in [&asked[..], &asked[..32], &[]] {
        let mut receiver = Receiver::new();
        receiver.admitting = false;
        let reply = response(&receiver.receive(&posted("/auth-setup", 1, body)));
        assert_eq!(reply.status, 501);
        assert_eq!(reply.headers.get("CSeq"), Some("1"));
        assert!(reply.body.is_empty());
        // 没有向配件身份提出要求，正文不合格式也不结束该连接。
        assert_eq!(receiver.attests, [] as [[u8; 32]; 0]);
        assert_eq!(receiver.failed, []);

        // 该连接此后继续使用；受理时同一请求得到认证。
        receiver.admitting = true;
        receiver.random = Counting(0x40);
        let reply = response(&receiver.receive(&posted("/auth-setup", 2, &asked)));
        assert_eq!(reply.body.to_vec(), hex(ATTESTED));
    }
}

#[test]
fn requests_wait_while_the_accessory_identity_has_not_answered() {
    let mut receiver = Receiver::new();
    receiver.proof = None;
    receiver.random = Counting(0x40);
    let two = [
        posted("/auth-setup", 1, &hex(ATTEST)),
        request("OPTIONS", "*", 2),
    ]
    .concat();
    assert_eq!(receiver.receive(&two), []);
    assert_eq!(receiver.attests.len(), 1);

    // 其间到达的其他结果与答复不结束这次等待。
    receiver.control.answer(None);
    receiver.run();
    assert_eq!(receiver.sent, []);

    let (chain, signature) = proof();
    receiver.control.attested(Some((&chain, &signature)));
    receiver.run();
    let replies = responses(&receiver.sent);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].headers.get("CSeq"), Some("1"));
    assert_eq!(replies[0].body.to_vec(), hex(ATTESTED));
    assert_eq!(replies[1].headers.get("CSeq"), Some("2"));

    // 不在等待配件身份时，它的答复不作处理；等待上层的答复时也不因它而结束。
    let sent = receiver.sent.len();
    receiver.control.attested(Some((&chain, &signature)));
    receiver.run();
    assert_eq!(receiver.sent.len(), sent);
    receiver.silent = true;
    assert_eq!(receiver.receive(&request("GET", "/info", 3)), []);
    receiver.control.attested(None);
    receiver.run();
    assert_eq!(receiver.sent.len(), sent);
    receiver.control.answer(None);
    receiver.run();
    assert_eq!(responses(&receiver.sent[sent..]).len(), 1);
    assert_eq!(receiver.failed, []);
}
