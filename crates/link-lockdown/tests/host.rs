//! 虚拟主机的预检：设备一端由用例扮演，逐步核对主机发出的请求、对各种应答的处理，以及上层的连接何时下达。

mod support;

use std::net::{Ipv4Addr, SocketAddr};

use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, Instant, Machine, Output, OutputOf, Segments, Strict};
use bytes::{Bytes, BytesMut};
use link_lockdown::host::{Exit, Failure, Host, MAX_REPLY, MAX_WAITING, REPLY_WITHIN};
use link_lockdown::key::{PublicKey, MODULUS};
use link_lockdown::message;
use link_lockdown::plist::{self, Value, Writer};
use link_lockdown::wire::PORT;
use support::{framed, messages};

const START: Instant = Instant::ORIGIN;
/// 预检的连接在下方的编号。
const PREFLIGHT: ConnId = ConnId(70);

fn device(port: u16) -> SocketAddr {
    SocketAddr::new(Ipv4Addr::new(192, 0, 2, 9).into(), port)
}

/// 虚拟主机，连同用例扮演的设备所需的状态。
struct Bench {
    host: Strict<Host>,
    now: Instant,
}

impl Bench {
    fn new(host: Host) -> Self {
        let mut bench = Bench {
            host: Strict::new(host),
            now: START,
        };
        assert_eq!(bench.outputs(), []);
        bench
    }

    fn outputs(&mut self) -> Vec<OutputOf<Host>> {
        std::iter::from_fn(|| self.host.poll_output(self.now)).collect()
    }

    fn above(&mut self, request: Request) -> Vec<OutputOf<Host>> {
        self.host.handle(self.now, Input::Above(request));
        self.outputs()
    }

    fn below(&mut self, notice: Notice) -> Vec<OutputOf<Host>> {
        self.host.handle(self.now, Input::Below(notice));
        self.outputs()
    }

    /// 上层要求连接设备上的端口 `port`。
    fn want(&mut self, request: u32, port: u16) -> Vec<OutputOf<Host>> {
        self.above(Request::Connect {
            request: ConnectRequest(request),
            to: device(port),
        })
    }

    /// 主机在连接 `conn` 上写出的字节。上层被拉取时交出 `above`。
    fn written(&mut self, conn: ConnId, above: &[u8]) -> Vec<u8> {
        let mut out = Segments::new();
        let mut upper = |_conn: ConnId, _budget: usize, out: &mut Segments| {
            out.push(Bytes::copy_from_slice(above));
        };
        self.host
            .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut upper);
        assert_eq!(self.outputs(), []);
        out.parts().concat()
    }

    /// 主机在预检的连接上发出的下一个请求：它的正文。此刻恰有一个请求待发出。
    fn asked(&mut self) -> String {
        let sent = self.written(PREFLIGHT, b"");
        let mut bodies = messages(&sent);
        assert_eq!(bodies.len(), 1, "应当恰有一个请求");
        String::from_utf8(bodies.remove(0)).expect("请求是文字")
    }

    /// 主机发出的下一个请求的名称，带有键时写成「名称 键」。
    fn asked_for(&mut self) -> String {
        let body = self.asked();
        let request = message::Request::parse(body.as_bytes()).expect("请求可以读出");
        match request.key {
            Some(key) => format!("{} {}", request.name.as_str(), key.as_str()),
            None => request.name.as_str().to_string(),
        }
    }

    /// 设备在预检的连接上应答。
    fn reply(&mut self, body: &[u8]) -> Vec<OutputOf<Host>> {
        self.below(Notice::Data {
            conn: PREFLIGHT,
            bytes: BytesMut::from(&framed(body)[..]),
        })
    }

    /// 上层要求连接之后，预检的连接建立：主机此前只要求连接配对服务的端口。给出那次连接在下方的编号。
    fn begin(&mut self, request: u32, port: u16) -> ConnectRequest {
        let outputs = self.want(request, port);
        let [Output::Below(Request::Connect { request, to })] = outputs[..] else {
            panic!("应当只要求连接配对服务：{outputs:?}");
        };
        assert_eq!(to, device(PORT));
        let connected = Notice::Connected {
            request,
            conn: PREFLIGHT,
        };
        assert_eq!(self.below(connected), []);
        request
    }
}

/// 设备的一个应答：顶层字典中的各项由 `fill` 写入。
fn answer(fill: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut writer = Writer::new();
    fill(&mut writer);
    writer.finish()
}

/// 只有请求的名称的应答：设备接受了该请求。
fn accepted(name: &str) -> Vec<u8> {
    answer(|reply| {
        reply.string("Request", name);
    })
}

/// 拒绝名为 `name` 的请求的应答。
fn refused(name: &str, error: &str) -> Vec<u8> {
    answer(|reply| {
        reply.string("Request", name).string("Error", error);
    })
}

fn kind(kind: &str) -> Vec<u8> {
    answer(|reply| {
        reply.string("Request", "QueryType").string("Type", kind);
    })
}

fn lockdown() -> Vec<u8> {
    kind("com.apple.mobile.lockdown")
}

fn version(version: &str) -> Vec<u8> {
    answer(|reply| {
        reply.string("Request", "GetValue").string("Value", version);
    })
}

fn public_key() -> Vec<u8> {
    let key = PublicKey::from_bytes([0x33; MODULUS]);
    answer(|reply| {
        reply.string("Request", "GetValue").data("Value", key.pem());
    })
}

/// 预检通过之后主机的动作：关闭预检的连接，把上层等待的连接下达到 `port`。给出后者在下方的编号。
fn passed(outputs: &[OutputOf<Host>], port: u16) -> ConnectRequest {
    let [Output::Below(Request::Close { conn: PREFLIGHT }), Output::Below(Request::Connect { request, to })] =
        outputs
    else {
        panic!("应当关闭预检的连接并下达上层的连接：{outputs:?}");
    };
    assert_eq!(*to, device(port));
    *request
}

/// 预检失败之后主机的动作：关闭预检的连接，上层等待的连接 `request` 失败。
fn failed(request: u32) -> Vec<OutputOf<Host>> {
    vec![
        Output::Below(Request::Close { conn: PREFLIGHT }),
        Output::Above(Notice::ConnectFailed {
            request: ConnectRequest(request),
        }),
    ]
}

/// 没有配对记录的主机进行到要求配对为止，设备逐项如常应答。
fn up_to_pairing(bench: &mut Bench) {
    bench.begin(1, 10_922);
    assert_eq!(bench.asked_for(), "QueryType");
    assert_eq!(bench.reply(&lockdown()), []);
    assert_eq!(bench.asked_for(), "GetValue ProductVersion");
    assert_eq!(bench.reply(&version("17.0")), []);
    assert_eq!(bench.asked_for(), "SetValue UntrustedHostBUID");
    assert_eq!(bench.reply(&accepted("SetValue")), []);
    assert_eq!(bench.asked_for(), "GetValue DevicePublicKey");
    assert_eq!(bench.reply(&public_key()), []);
    assert_eq!(bench.asked_for(), "GetValue WiFiAddress");
    assert_eq!(bench.reply(&refused("GetValue", "MissingValue")), []);
    assert_eq!(bench.asked_for(), "Pair");
}

#[test]
fn an_unpaired_host_checks_the_device_step_by_step_then_pairs_and_lets_the_connection_through() {
    let mut bench = Bench::new(Host::new());
    up_to_pairing(&mut bench);

    let outputs = bench.reply(&accepted("Pair"));

    let dialled = passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().last(), Some(Ok(Exit::Paired)));
    assert_eq!(bench.host.inner().runs(), 1);
    assert!(bench.host.inner().has_record());
    // 下方的结果以上层的编号上报。
    let connected = Notice::Connected {
        request: dialled,
        conn: ConnId(71),
    };
    let reported = Notice::Connected {
        request: ConnectRequest(1),
        conn: ConnId(71),
    };
    assert_eq!(bench.below(connected), [Output::Above(reported)]);
}

#[test]
fn each_request_carries_the_label_of_the_host_and_starts_as_a_real_one_does() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);

    let body = bench.asked();

    assert!(body.starts_with(support::PROLOG), "{body}");
    let items: Vec<_> = plist::entries(body.as_bytes())
        .expect("可以读出")
        .map(|item| item.expect("可以读出"))
        .collect();
    assert_eq!(
        items,
        [
            (&b"Label"[..], Value::String(b"usbmuxd")),
            (&b"Request"[..], Value::String(b"QueryType")),
        ]
    );
}

#[test]
fn the_pairing_request_carries_a_record_options_and_the_protocol_version() {
    // 进行到要求配对的一步，查看该请求的正文。
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    for reply in [
        lockdown(),
        version("17.0"),
        accepted("SetValue"),
        public_key(),
        refused("GetValue", "MissingValue"),
    ] {
        bench.asked();
        bench.reply(&reply);
    }

    let body = bench.asked();

    let keys: Vec<String> = plist::entries(body.as_bytes())
        .expect("可以读出")
        .map(|item| String::from_utf8_lossy(item.expect("可以读出").0).into_owned())
        .collect();
    assert_eq!(
        keys,
        [
            "Label",
            "Request",
            "PairRecord",
            "PairingOptions",
            "ProtocolVersion"
        ]
    );
    for inner in [
        "<key>DeviceCertificate</key>\n<data>",
        "<key>HostCertificate</key>\n<data>",
        "<key>RootCertificate</key>\n<data>",
        "<key>HostID</key>\n<string>",
        "<key>SystemBUID</key>\n<string>",
        "<key>ExtendedPairingErrors</key>\n<true/>",
        "<key>ProtocolVersion</key>\n<string>2</string>",
    ] {
        assert!(body.contains(inner), "{inner}");
    }
    // 三份证书使请求的长度与真实的主机写出的相近。
    assert!((4_000..6_000).contains(&body.len()), "{}", body.len());
}

#[test]
fn a_host_with_a_record_only_starts_a_session() {
    let mut bench = Bench::new(Host::paired());
    bench.begin(1, 10_922);
    assert_eq!(bench.asked_for(), "QueryType");
    assert_eq!(bench.reply(&lockdown()), []);

    let body = bench.asked();
    assert!(body.contains("<string>StartSession</string>"));
    assert!(body.contains("<key>HostID</key>"));
    assert!(body.contains("<key>SystemBUID</key>"));
    let plain = answer(|reply| {
        reply
            .string("Request", "StartSession")
            .boolean("EnableSessionSSL", false);
    });
    let outputs = bench.reply(&plain);

    passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().last(), Some(Ok(Exit::Session)));
    assert!(bench.host.inner().has_record());
}

#[test]
fn a_session_given_a_number_is_stopped_before_the_device_is_let_through() {
    let mut bench = Bench::new(Host::paired());
    bench.begin(1, 10_922);
    bench.asked();
    bench.reply(&lockdown());
    bench.asked();
    let numbered = answer(|reply| {
        reply
            .string("Request", "StartSession")
            .string("SessionID", "A1B2");
    });

    assert_eq!(bench.reply(&numbered), []);

    let body = bench.asked();
    assert!(body.contains("<string>StopSession</string>"));
    assert!(body.contains("<key>SessionID</key>\n<string>A1B2</string>"));
    let outputs = bench.reply(&accepted("StopSession"));
    passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().last(), Some(Ok(Exit::Session)));
}

#[test]
fn a_record_the_device_does_not_know_is_dropped_and_the_host_pairs_anew() {
    let mut bench = Bench::new(Host::paired());
    bench.begin(1, 10_922);
    bench.asked();
    bench.reply(&lockdown());
    assert_eq!(bench.asked_for(), "StartSession");

    assert_eq!(bench.reply(&refused("StartSession", "InvalidHostID")), []);

    assert!(!bench.host.inner().has_record());
    assert_eq!(bench.asked_for(), "GetValue ProductVersion");
}

#[test]
fn a_device_that_is_not_the_pairing_service_is_let_through_at_once() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    bench.asked();

    let outputs = bench.reply(&kind("com.apple.mobile.restored"));

    passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().last(), Some(Ok(Exit::Foreign)));
    assert!(!bench.host.inner().has_record());
}

/// 主机进行到 `steps` 个应答之后，设备以 `last` 应答：预检以 `failure` 失败，上层的连接随之失败。
fn assert_fails(host: Host, steps: &[Vec<u8>], last: &[u8], failure: Failure) {
    let mut bench = Bench::new(host);
    bench.begin(1, 10_922);
    for reply in steps {
        bench.asked();
        assert_eq!(bench.reply(reply), []);
    }
    bench.asked();

    assert_eq!(bench.reply(last), failed(1), "{failure:?}");
    assert_eq!(bench.host.inner().last(), Some(Err(failure)));
    assert_eq!(bench.host.next_wake(), None);
}

#[test]
fn an_answer_without_a_type_fails_the_check() {
    assert_fails(
        Host::new(),
        &[],
        &accepted("QueryType"),
        Failure::Unreadable,
    );
    let not_text = answer(|reply| {
        reply.string("Request", "QueryType").boolean("Type", true);
    });
    assert_fails(Host::new(), &[], &not_text, Failure::Unreadable);
}

#[test]
fn a_session_that_is_refused_or_must_be_encrypted_fails_the_check() {
    let steps = [lockdown()];
    let refusal = refused("StartSession", "SessionActive");
    assert_fails(Host::paired(), &steps, &refusal, Failure::Session);
    let failure = answer(|reply| {
        reply
            .string("Request", "StartSession")
            .string("Result", "Failure");
    });
    assert_fails(Host::paired(), &steps, &failure, Failure::Session);
    let secured = answer(|reply| {
        reply
            .string("Request", "StartSession")
            .boolean("EnableSessionSSL", true);
    });
    assert_fails(Host::paired(), &steps, &secured, Failure::Session);
}

#[test]
fn a_version_that_is_missing_not_text_or_too_old_fails_the_check() {
    let steps = [lockdown()];
    for unusable in [
        refused("GetValue", "MissingValue"),
        accepted("GetValue"),
        version("6.1.3"),
        version("six"),
        version(""),
        answer(|reply| {
            reply.string("Request", "GetValue").data("Value", b"17.0");
        }),
    ] {
        assert_fails(Host::new(), &steps, &unusable, Failure::Version);
    }
}

#[test]
fn a_version_counts_by_the_number_it_starts_with() {
    for recent in ["7", "7.0", "17.0", "26.1.1", "9A"] {
        let mut bench = Bench::new(Host::new());
        bench.begin(1, 10_922);
        bench.asked();
        bench.reply(&lockdown());
        bench.asked();

        assert_eq!(bench.reply(&version(recent)), [], "{recent}");
        assert_eq!(bench.asked_for(), "SetValue UntrustedHostBUID");
    }
}

#[test]
fn a_key_that_is_missing_or_cannot_be_read_fails_the_check() {
    let steps = [lockdown(), version("17.0"), accepted("SetValue")];
    for unusable in [
        refused("GetValue", "MissingValue"),
        accepted("GetValue"),
        version("-----BEGIN RSA PUBLIC KEY-----"),
        answer(|reply| {
            reply.string("Request", "GetValue").data(
                "Value",
                b"-----BEGIN RSA PUBLIC KEY-----\nAAAA\n-----END RSA PUBLIC KEY-----\n",
            );
        }),
        answer(|reply| {
            reply.string("Request", "GetValue").data("Value", b"");
        }),
    ] {
        assert_fails(Host::new(), &steps, &unusable, Failure::Key);
    }
}

#[test]
fn a_refused_pairing_fails_the_check_and_leaves_no_record() {
    for error in [
        "PasswordProtected",
        "PairingDialogResponsePending",
        "UserDeniedPairing",
    ] {
        let mut bench = Bench::new(Host::new());
        up_to_pairing(&mut bench);

        assert_eq!(bench.reply(&refused("Pair", error)), failed(1));
        assert_eq!(bench.host.inner().last(), Some(Err(Failure::Pairing)));
        assert!(!bench.host.inner().has_record());
    }
}

#[test]
fn what_the_device_says_to_the_identifier_and_the_address_is_not_looked_at() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    for reply in [lockdown(), version("17.0")] {
        bench.asked();
        bench.reply(&reply);
    }
    assert_eq!(bench.asked_for(), "SetValue UntrustedHostBUID");
    // 应答甚至不是对该请求的应答。
    assert_eq!(bench.reply(&refused("Other", "SetProhibited")), []);
    assert_eq!(bench.asked_for(), "GetValue DevicePublicKey");
    bench.reply(&public_key());
    assert_eq!(bench.asked_for(), "GetValue WiFiAddress");
    assert_eq!(bench.reply(&accepted("Other")), []);
    assert_eq!(bench.asked_for(), "Pair");
}

#[test]
fn an_answer_to_another_request_fails_the_check() {
    let steps = [lockdown()];
    assert_fails(
        Host::new(),
        &steps,
        &accepted("QueryType"),
        Failure::Unreadable,
    );
    let nameless = answer(|reply| {
        reply.string("Value", "17.0");
    });
    assert_fails(Host::new(), &steps, &nameless, Failure::Unreadable);
    assert_fails(
        Host::paired(),
        &steps,
        &accepted("Pair"),
        Failure::Unreadable,
    );
}

#[test]
fn an_answer_that_is_not_xml_or_is_too_long_fails_the_check() {
    assert_fails(Host::new(), &[], b"bplist00", Failure::Unreadable);
    assert_fails(Host::new(), &[], b"", Failure::Unreadable);
    assert_fails(
        Host::new(),
        &[],
        b"<?xml ?><plist><dict>",
        Failure::Unreadable,
    );
    // 没有声明的文档同样不被接受。
    let bare = b"<plist><dict><key>Type</key><string>x</string></dict></plist>";
    assert_fails(Host::new(), &[], bare, Failure::Unreadable);

    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    bench.asked();
    let declared = (MAX_REPLY as u32 + 1).to_be_bytes();
    let oversized = Notice::Data {
        conn: PREFLIGHT,
        bytes: BytesMut::from(&declared[..]),
    };
    assert_eq!(bench.below(oversized), failed(1));
    assert_eq!(bench.host.inner().last(), Some(Err(Failure::Unreadable)));
}

#[test]
fn a_result_of_success_counts_as_accepted_whatever_else_is_said() {
    let mut bench = Bench::new(Host::new());
    up_to_pairing(&mut bench);
    let old_style = answer(|reply| {
        reply
            .string("Request", "Pair")
            .string("Result", "Success")
            .string("Error", "Ignored");
    });

    let outputs = bench.reply(&old_style);

    passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().last(), Some(Ok(Exit::Paired)));
}

#[test]
fn an_answer_that_does_not_come_in_time_fails_the_check() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    bench.asked();
    assert_eq!(bench.host.next_wake(), Some(START + REPLY_WITHIN));
    bench.now = START + REPLY_WITHIN / 2;
    bench.reply(&lockdown());
    bench.asked();
    // 时限自每个请求发出时起算。
    let due = bench.now + REPLY_WITHIN;
    assert_eq!(bench.host.next_wake(), Some(due));

    bench.now = due;
    bench.host.handle(due, Input::Tick);

    assert_eq!(bench.outputs(), failed(1));
    assert_eq!(bench.host.inner().last(), Some(Err(Failure::Silent)));
    assert_eq!(bench.host.next_wake(), None);
}

#[test]
fn a_device_without_the_service_stays_out_of_reach() {
    let mut bench = Bench::new(Host::new());
    let outputs = bench.want(1, 10_922);
    let [Output::Below(Request::Connect { request, .. })] = outputs[..] else {
        panic!("应当只要求连接配对服务：{outputs:?}");
    };

    let refused = bench.below(Notice::ConnectFailed { request });

    let told = Notice::ConnectFailed {
        request: ConnectRequest(1),
    };
    assert_eq!(refused, [Output::Above(told)]);
    assert_eq!(bench.host.inner().last(), Some(Err(Failure::Unreachable)));
}

#[test]
fn a_connection_cut_during_the_check_fails_it_without_closing_it_again() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    bench.asked();

    let outputs = bench.below(Notice::Closed { conn: PREFLIGHT });

    let told = Notice::ConnectFailed {
        request: ConnectRequest(1),
    };
    assert_eq!(outputs, [Output::Above(told)]);
    assert_eq!(bench.host.inner().last(), Some(Err(Failure::Disconnected)));
    // 该编号此后不属于预检：其上的数据来自上层。
    assert_eq!(bench.written(PREFLIGHT, b"above"), b"above");
}

/// 一台已通过预检的主机：上层的连接 1 已下达，尚无结果。给出它在下方的编号。
fn visible(bench: &mut Bench) -> ConnectRequest {
    up_to_pairing(bench);
    let outputs = bench.reply(&accepted("Pair"));
    passed(&outputs, 10_922)
}

#[test]
fn connections_wanted_during_the_check_all_wait_for_its_result() {
    let mut bench = Bench::new(Host::new());
    bench.begin(1, 10_922);
    assert_eq!(bench.want(2, 10_711), []);
    assert_eq!(bench.want(3, 10_710), []);
    for reply in [
        lockdown(),
        version("17.0"),
        accepted("SetValue"),
        public_key(),
    ] {
        bench.asked();
        assert_eq!(bench.reply(&reply), []);
    }
    bench.asked();
    bench.reply(&refused("GetValue", "MissingValue"));
    bench.asked();

    let outputs = bench.reply(&accepted("Pair"));

    let ports: Vec<u16> = outputs
        .iter()
        .filter_map(|output| match output {
            Output::Below(Request::Connect { to, .. }) => Some(to.port()),
            _ => None,
        })
        .collect();
    assert_eq!(ports, [10_922, 10_711, 10_710]);
    assert_eq!(bench.host.inner().runs(), 1);
}

#[test]
fn once_the_device_is_through_connections_go_down_at_once_under_numbers_of_their_own() {
    let mut bench = Bench::new(Host::new());
    let first = visible(&mut bench);

    // 上层再次使用同一个编号，也使用预检用过的编号：下方的编号各不相同。
    let mut seen = vec![first];
    for request in [1, 0, 1] {
        let outputs = bench.want(request, 10_711);
        let [Output::Below(Request::Connect { request, to })] = outputs[..] else {
            panic!("应当随即下达：{outputs:?}");
        };
        assert_eq!(to, device(10_711));
        assert!(!seen.contains(&request));
        seen.push(request);
    }
    assert_eq!(bench.host.inner().runs(), 1);
}

#[test]
fn after_a_connection_fails_or_closes_the_device_is_checked_again() {
    let mut bench = Bench::new(Host::new());
    let first = visible(&mut bench);
    let told = Notice::ConnectFailed {
        request: ConnectRequest(1),
    };
    assert_eq!(
        bench.below(Notice::ConnectFailed { request: first }),
        [Output::Above(told)]
    );

    // 下一次连接之前重新预检；主机已有配对记录，只开始会话。
    bench.begin(2, 10_922);
    assert_eq!(bench.asked_for(), "QueryType");
    bench.reply(&lockdown());
    assert_eq!(bench.asked_for(), "StartSession");
    let outputs = bench.reply(&accepted("StartSession"));
    let second = passed(&outputs, 10_922);
    assert_eq!(bench.host.inner().runs(), 2);
    let connected = Notice::Connected {
        request: second,
        conn: ConnId(80),
    };
    bench.below(connected);

    let closed = Notice::Closed { conn: ConnId(80) };
    assert_eq!(bench.below(closed.clone()), [Output::Above(closed)]);
    let outputs = bench.want(3, 10_922);
    assert!(
        matches!(outputs[..], [Output::Below(Request::Connect { to, .. })] if to == device(PORT)),
        "{outputs:?}"
    );
}

#[test]
fn more_waiting_connections_than_the_limit_fail_at_once() {
    let mut bench = Bench::new(Host::new());
    bench.begin(0, 10_922);
    for request in 1..MAX_WAITING as u32 {
        assert_eq!(bench.want(request, 10_922), []);
    }

    let told = Notice::ConnectFailed {
        request: ConnectRequest(99),
    };
    assert_eq!(bench.want(99, 10_922), [Output::Above(told.clone())]);

    // 通过预检之后，已下达而尚无结果的连接同样有上限。
    for reply in [
        lockdown(),
        version("17.0"),
        accepted("SetValue"),
        public_key(),
    ] {
        bench.asked();
        bench.reply(&reply);
    }
    bench.asked();
    bench.reply(&refused("GetValue", "MissingValue"));
    bench.asked();
    let outputs = bench.reply(&accepted("Pair"));
    assert_eq!(outputs.len(), 1 + MAX_WAITING);
    assert_eq!(bench.want(99, 10_922), [Output::Above(told)]);
}

#[test]
fn everything_else_passes_between_the_layers_untouched() {
    let mut bench = Bench::new(Host::new());
    for request in [
        Request::Listen { port: 5 },
        Request::Unlisten { port: 5 },
        Request::Close { conn: ConnId(3) },
    ] {
        assert_eq!(bench.above(request.clone()), [Output::Below(request)]);
    }
    let accepted = Notice::Accepted {
        port: 5,
        conn: ConnId(3),
        from: device(1),
    };
    let data = Notice::Data {
        conn: ConnId(3),
        bytes: BytesMut::from(&b"bytes"[..]),
    };
    for notice in [accepted, data] {
        assert_eq!(bench.below(notice.clone()), [Output::Above(notice)]);
    }
    assert_eq!(bench.written(ConnId(3), b"above"), b"above");
    // 不是主机发起的连接的结果不上报。
    let stray = Notice::Connected {
        request: ConnectRequest(40),
        conn: ConnId(41),
    };
    assert_eq!(bench.below(stray), []);
    assert_eq!(
        bench.below(Notice::ConnectFailed {
            request: ConnectRequest(40)
        }),
        []
    );
    bench.host.handle(START, Input::Tick);
    assert_eq!(bench.outputs(), []);
}
