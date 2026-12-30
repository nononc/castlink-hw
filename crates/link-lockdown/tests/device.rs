//! 配对服务的设备一侧：主机一端由用例扮演，逐个请求核对应答；其余端口上的往来原样通过。

mod support;

use std::net::{Ipv4Addr, SocketAddr};

use box_sim::Rng;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, Instant, Machine, Output, OutputOf, Segments, Strict};
use bytes::{Bytes, BytesMut};
use link_lockdown::device::{
    Device, Outcome, Preflight, Step, MAX_CONNECTIONS, MAX_REQUEST, MOST_UNSENT, PRODUCT_VERSION,
};
use link_lockdown::key::{PublicKey, MODULUS};
use link_lockdown::plist::{self, Value};
use link_lockdown::wire::PORT;
use support::{framed, messages, request, string};

const NOW: Instant = Instant::ORIGIN;

fn key() -> PublicKey {
    PublicKey::from_bytes([0x5A; MODULUS])
}

/// 取尽状态机的动作。
fn outputs(device: &mut Strict<Device>) -> Vec<OutputOf<Device>> {
    std::iter::from_fn(|| device.poll_output(NOW)).collect()
}

/// 刚构造的设备一侧：它已要求监听配对服务的端口。
fn listening() -> Strict<Device> {
    let mut device = Strict::new(Device::new(key()));
    assert_eq!(
        outputs(&mut device),
        [Output::Below(Request::Listen { port: PORT })]
    );
    device
}

fn from_host() -> SocketAddr {
    SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 1)
}

/// 主机在配对服务的端口上建立连接 `conn`。
fn accept(device: &mut Strict<Device>, conn: u32) -> Vec<OutputOf<Device>> {
    let accepted = Notice::Accepted {
        port: PORT,
        conn: ConnId(conn),
        from: from_host(),
    };
    device.handle(NOW, Input::Below(accepted));
    outputs(device)
}

/// 连接 `conn` 上到达一段字节。
fn receive(device: &mut Strict<Device>, conn: u32, bytes: &[u8]) -> Vec<OutputOf<Device>> {
    let data = Notice::Data {
        conn: ConnId(conn),
        bytes: BytesMut::from(bytes),
    };
    device.handle(NOW, Input::Below(data));
    outputs(device)
}

/// 下层在连接 `conn` 上至多取走 `budget` 个字节。上层被拉取时交出 `above`。
fn pull(device: &mut Strict<Device>, conn: u32, budget: usize, above: &[u8]) -> Vec<u8> {
    let mut out = Segments::new();
    let mut upper = |_conn: ConnId, budget: usize, out: &mut Segments| {
        out.push(Bytes::copy_from_slice(&above[..above.len().min(budget)]));
    };
    device.poll_transmit(NOW, ConnId(conn), budget, &mut out, &mut upper);
    assert_eq!(outputs(device), []);
    out.parts().concat()
}

/// 连接 `conn` 上待取走的全部应答，各自写成文字。
fn replies(device: &mut Strict<Device>, conn: u32) -> Vec<String> {
    let sent = pull(device, conn, 1 << 20, b"");
    let bodies = messages(&sent).into_iter();
    bodies
        .map(|body| String::from_utf8(body).expect("应答是文字"))
        .collect()
}

/// 在一条新的连接上发出一个请求，给出它的应答中顶层字典之内的各项，各写成「键=值」。
fn asked(body: &[u8]) -> Vec<String> {
    let mut device = listening();
    assert_eq!(accept(&mut device, 1), []);
    assert_eq!(receive(&mut device, 1, &framed(body)), []);
    let replies = replies(&mut device, 1);
    let [reply] = &replies[..] else {
        panic!("应当恰有一个应答：{replies:?}");
    };
    // 主机只认以 XML 的声明开头的正文。
    assert!(reply.starts_with("<?xml"), "{reply}");
    let items = plist::entries(reply.as_bytes()).expect("应答可以读出");
    let written = items.map(|item| {
        let (key, value) = item.expect("应答的各项可以读出");
        let value = match value {
            Value::String(raw) => plist::text(raw).expect("是文字"),
            Value::Data(raw) => {
                let decoded = plist::data(raw).expect("是数据");
                format!("data:{}", String::from_utf8_lossy(&decoded))
            }
            Value::Bool(flag) => flag.to_string(),
            other => panic!("应答中不应有 {other:?}"),
        };
        format!("{}={value}", String::from_utf8_lossy(key))
    });
    written.collect()
}

#[test]
fn asked_for_its_type_it_answers_as_the_pairing_service() {
    assert_eq!(
        asked(support::QUERY_TYPE.as_bytes()),
        ["Request=QueryType", "Type=com.apple.mobile.lockdown"]
    );
}

#[test]
fn the_answer_to_a_real_host_is_the_expected_bytes() {
    let mut device = listening();
    accept(&mut device, 1);
    receive(&mut device, 1, &framed(support::QUERY_TYPE.as_bytes()));

    let body = format!(
        "{}<dict>\n<key>Request</key>\n<string>QueryType</string>\n\
         <key>Type</key>\n<string>com.apple.mobile.lockdown</string>\n</dict>\n</plist>\n",
        support::PROLOG
    );
    assert_eq!(pull(&mut device, 1, 4_096, b""), framed(body.as_bytes()));
}

#[test]
fn asked_for_the_system_version_it_reports_one_hosts_pair_with_directly() {
    assert_eq!(
        asked(support::GET_PRODUCT_VERSION.as_bytes()),
        [
            "Request=GetValue".to_string(),
            "Key=ProductVersion".to_string(),
            format!("Value={PRODUCT_VERSION}"),
        ]
    );
    let major: u32 = PRODUCT_VERSION
        .split('.')
        .next()
        .and_then(|major| major.parse().ok())
        .expect("以主版本开头");
    assert!(major >= 7);
}

#[test]
fn asked_for_the_device_key_it_gives_the_key_it_was_built_with() {
    let body = request("GetValue", &string("Key", "DevicePublicKey"));

    assert_eq!(
        asked(&body),
        [
            "Request=GetValue".to_string(),
            "Key=DevicePublicKey".to_string(),
            format!("Value=data:{}", String::from_utf8_lossy(key().pem())),
        ]
    );
}

#[test]
fn a_value_it_does_not_have_is_reported_missing() {
    for key in ["WiFiAddress", "DeviceClass", "UniqueDeviceID", "DeviceName"] {
        assert_eq!(
            asked(&request("GetValue", &string("Key", key))),
            [
                "Request=GetValue".to_string(),
                format!("Key={key}"),
                "Error=MissingValue".to_string(),
            ]
        );
    }
    // 没有指明键，或指明了域：同样没有该值，即使键是它在域之外持有的。
    assert_eq!(
        asked(&request("GetValue", "")),
        ["Request=GetValue", "Error=MissingValue"]
    );
    let in_domain = format!(
        "{}{}",
        string("Domain", "com.apple.mobile.battery"),
        string("Key", "ProductVersion")
    );
    assert_eq!(
        asked(&request("GetValue", &in_domain)),
        [
            "Request=GetValue",
            "Key=ProductVersion",
            "Error=MissingValue"
        ]
    );
}

#[test]
fn the_identifier_of_the_host_may_be_written_and_nothing_else() {
    let value = string("Value", "3F2504E0-4F89-41D3-9A0C-0305E82C3301");
    let buid = format!("{}{value}", string("Key", "UntrustedHostBUID"));
    assert_eq!(
        asked(&request("SetValue", &buid)),
        ["Request=SetValue", "Key=UntrustedHostBUID"]
    );

    let name = format!("{}{value}", string("Key", "DeviceName"));
    assert_eq!(
        asked(&request("SetValue", &name)),
        ["Request=SetValue", "Key=DeviceName", "Error=SetProhibited"]
    );
    let in_domain = format!("{}{buid}", string("Domain", "com.apple.mobile.data_sync"));
    assert_eq!(
        asked(&request("SetValue", &in_domain)),
        [
            "Request=SetValue",
            "Key=UntrustedHostBUID",
            "Error=SetProhibited"
        ]
    );
    assert_eq!(
        asked(&request("SetValue", &value)),
        ["Request=SetValue", "Error=SetProhibited"]
    );
}

#[test]
fn pairing_is_accepted_whatever_the_record() {
    assert_eq!(asked(&support::pair()), ["Request=Pair"]);
    // 没有配对记录的请求同样被接受：记录不被查看。
    assert_eq!(asked(&request("Pair", "")), ["Request=Pair"]);
    assert_eq!(
        asked(&request("ValidatePair", "")),
        ["Request=ValidatePair"]
    );
}

#[test]
fn a_session_starts_for_any_host_without_encryption_and_without_a_number() {
    let host = format!(
        "{}{}",
        string("HostID", "7B6D1C4E-2A0F-4C55-9E21-5D0A3B8F1C02"),
        string("SystemBUID", "3F2504E0-4F89-41D3-9A0C-0305E82C3301")
    );

    assert_eq!(
        asked(&request("StartSession", &host)),
        ["Request=StartSession", "EnableSessionSSL=false"]
    );
    assert_eq!(
        asked(&request("StartSession", "")),
        ["Request=StartSession", "EnableSessionSSL=false"]
    );
    assert_eq!(
        asked(&request("StopSession", &string("SessionID", "any"))),
        ["Request=StopSession"]
    );
}

#[test]
fn no_other_service_can_be_started() {
    let service = string("Service", "com.apple.mobile.insecure_notification_proxy");

    assert_eq!(
        asked(&request("StartService", &service)),
        ["Request=StartService", "Error=InvalidService"]
    );
}

#[test]
fn a_request_it_does_not_know_is_answered_as_invalid_under_its_own_name() {
    for name in ["EnterRecovery", "Goodbye", "Unpair", "querytype", "x"] {
        assert_eq!(
            asked(&request(name, "")),
            [
                format!("Request={name}"),
                "Error=InvalidRequest".to_string()
            ]
        );
    }
}

#[test]
fn requests_on_one_connection_are_answered_in_order_however_they_arrive() {
    let bodies = [
        support::QUERY_TYPE.as_bytes().to_vec(),
        support::GET_PRODUCT_VERSION.as_bytes().to_vec(),
        support::pair(),
    ];
    let stream: Vec<u8> = bodies.iter().flat_map(|body| framed(body)).collect();
    let mut rng = Rng::new(17);
    for _ in 0..50 {
        let mut device = listening();
        accept(&mut device, 4);
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let take = 1 + rng.below(rest.len().min(700) as u64) as usize;
            assert_eq!(receive(&mut device, 4, &rest[..take]), []);
            rest = &rest[take..];
        }

        let replies = replies(&mut device, 4);
        let named: Vec<bool> = ["QueryType", "GetValue", "Pair"]
            .iter()
            .zip(&replies)
            .map(|(name, reply)| reply.contains(&format!("<string>{name}</string>")))
            .collect();
        assert_eq!(named, [true, true, true], "{replies:?}");
        assert_eq!(replies.len(), 3);
    }
}

#[test]
fn an_answer_is_one_piece_with_its_length_in_front() {
    let mut device = listening();
    accept(&mut device, 1);
    receive(&mut device, 1, &framed(support::QUERY_TYPE.as_bytes()));
    let mut out = Segments::new();
    let mut nothing = |_conn: ConnId, _budget: usize, _out: &mut Segments| {};

    device.poll_transmit(NOW, ConnId(1), 4_096, &mut out, &mut nothing);

    // 主机要求长度的 4 个字节一次到齐：长度与正文是内存中相连的一段，下层一次取走。
    let [whole] = out.parts() else {
        panic!("应当是一段：{} 段", out.count());
    };
    let length = u32::from_be_bytes([whole[0], whole[1], whole[2], whole[3]]);
    assert_eq!(length as usize, whole.len() - 4);
}

#[test]
fn an_answer_is_handed_over_as_much_as_the_layer_below_takes() {
    let mut device = listening();
    accept(&mut device, 1);
    receive(&mut device, 1, &framed(support::QUERY_TYPE.as_bytes()));
    let mut whole = listening();
    accept(&mut whole, 1);
    receive(&mut whole, 1, &framed(support::QUERY_TYPE.as_bytes()));
    let expected = pull(&mut whole, 1, 4_096, b"");

    let mut pieces = Vec::new();
    while pieces.len() < expected.len() {
        let piece = pull(&mut device, 1, 7, b"");
        assert!((1..=7).contains(&piece.len()));
        pieces.extend(piece);
    }

    assert_eq!(pieces, expected);
    assert_eq!(pull(&mut device, 1, 7, b""), []);
}

#[test]
fn connections_on_other_ports_pass_through_untouched() {
    let mut device = listening();
    accept(&mut device, 1);
    let accepted = Notice::Accepted {
        port: 10_922,
        conn: ConnId(2),
        from: from_host(),
    };
    let data = Notice::Data {
        conn: ConnId(2),
        bytes: BytesMut::from(&framed(support::QUERY_TYPE.as_bytes())[..]),
    };
    let connected = Notice::Connected {
        request: ConnectRequest(5),
        conn: ConnId(3),
    };
    let failed = Notice::ConnectFailed {
        request: ConnectRequest(6),
    };
    let closed = Notice::Closed { conn: ConnId(2) };

    for notice in [accepted, data, connected, failed, closed] {
        device.handle(NOW, Input::Below(notice.clone()));
        assert_eq!(outputs(&mut device), [Output::Above(notice)]);
    }

    // 上层的数据在它自身的连接上发出；配对服务的连接上没有上层的数据。
    assert_eq!(pull(&mut device, 2, 100, b"from above"), b"from above");
    assert_eq!(pull(&mut device, 2, 4, b"from above"), b"from");
    assert_eq!(pull(&mut device, 1, 100, b"from above"), b"");
    assert_eq!(device.inner().serving(), 1);
}

#[test]
fn the_requests_of_the_layer_above_go_down_except_for_the_port_of_the_service() {
    let mut device = listening();
    let passed = [
        Request::Listen { port: 10_922 },
        Request::Unlisten { port: 10_922 },
        Request::Connect {
            request: ConnectRequest(1),
            to: from_host(),
        },
        Request::Close { conn: ConnId(9) },
    ];
    for request in passed {
        device.handle(NOW, Input::Above(request.clone()));
        assert_eq!(outputs(&mut device), [Output::Below(request)]);
    }

    // 上层不能停止配对服务的监听，也不会使它被监听两次。
    for request in [
        Request::Unlisten { port: PORT },
        Request::Listen { port: PORT },
    ] {
        device.handle(NOW, Input::Above(request));
        assert_eq!(outputs(&mut device), []);
    }
}

#[test]
fn a_closed_connection_is_forgotten_and_not_reported_above() {
    let mut device = listening();
    accept(&mut device, 1);
    receive(&mut device, 1, &framed(support::QUERY_TYPE.as_bytes()));

    device.handle(NOW, Input::Below(Notice::Closed { conn: ConnId(1) }));

    assert_eq!(outputs(&mut device), []);
    assert_eq!(device.inner().serving(), 0);
    // 该编号此后不属于配对服务：其上的数据来自上层。
    assert_eq!(pull(&mut device, 1, 100, b"above"), b"above");
}

/// 主机断开连接 `conn`：配对服务的连接断开时没有任何动作。
fn closed(device: &mut Strict<Device>, conn: u32) {
    let conn = ConnId(conn);
    device.handle(NOW, Input::Below(Notice::Closed { conn }));
    assert_eq!(outputs(device), []);
}

/// 连接 `conn` 上到达一个请求之后，主机的核对进行到何处。
fn reached(device: &mut Strict<Device>, conn: u32, body: &[u8]) -> Preflight {
    assert_eq!(receive(device, conn, &framed(body)), []);
    device.inner().preflight()
}

#[test]
fn how_far_the_host_has_come_is_kept_step_by_step_until_it_pairs() {
    let mut device = listening();
    accept(&mut device, 1);
    // 连接建立而尚无请求时，没有可以说明的内容。
    assert_eq!(device.inner().preflight(), Preflight::default());

    let value = string("Value", "3F2504E0-4F89-41D3-9A0C-0305E82C3301");
    let buid = format!("{}{value}", string("Key", "UntrustedHostBUID"));
    let steps = [
        (request("QueryType", ""), Step::Type),
        (
            request("GetValue", &string("Key", "ProductVersion")),
            Step::Version,
        ),
        (request("SetValue", &buid), Step::HostId),
        (
            request("GetValue", &string("Key", "DevicePublicKey")),
            Step::Key,
        ),
        (
            request("GetValue", &string("Key", "WiFiAddress")),
            Step::Other,
        ),
    ];
    for (body, step) in steps {
        let expected = Preflight {
            round: 1,
            reached: Some(step),
            outcome: None,
        };
        assert_eq!(reached(&mut device, 1, &body), expected, "{step:?}");
        replies(&mut device, 1);
    }

    let paired = Preflight {
        round: 1,
        reached: Some(Step::Pair),
        outcome: Some(Outcome::Passed),
    };
    assert_eq!(reached(&mut device, 1, &support::pair()), paired);
    // 通过之后主机断开连接：结果不变。
    closed(&mut device, 1);
    assert_eq!(device.inner().preflight(), paired);
}

#[test]
fn starting_a_session_or_validating_the_pairing_passes_the_check_as_well() {
    for (name, step) in [
        ("StartSession", Step::Session),
        ("ValidatePair", Step::Validate),
    ] {
        let mut device = listening();
        accept(&mut device, 1);

        let expected = Preflight {
            round: 1,
            reached: Some(step),
            outcome: Some(Outcome::Passed),
        };
        assert_eq!(reached(&mut device, 1, &request(name, "")), expected);
        // 此后的请求不改变结果。
        let later = Preflight {
            reached: Some(Step::Other),
            ..expected
        };
        assert_eq!(reached(&mut device, 1, &request("StopSession", "")), later);
    }
}

#[test]
fn a_host_that_hangs_up_before_passing_is_recorded_as_having_left() {
    let mut device = listening();
    accept(&mut device, 1);
    accept(&mut device, 2);
    reached(&mut device, 1, &request("QueryType", ""));

    // 没有提出过请求的连接断开时，记录不变。
    closed(&mut device, 2);
    assert_eq!(device.inner().preflight().outcome, None);

    closed(&mut device, 1);
    let left = Preflight {
        round: 1,
        reached: Some(Step::Type),
        outcome: Some(Outcome::Left),
    };
    assert_eq!(device.inner().preflight(), left);
}

#[test]
fn a_connection_the_device_closes_is_recorded_as_refused() {
    let mut device = listening();
    accept(&mut device, 1);
    reached(&mut device, 1, &request("QueryType", ""));
    receive(&mut device, 1, &framed(b"garbage"));
    let refused = Preflight {
        round: 1,
        reached: Some(Step::Type),
        outcome: Some(Outcome::Refused),
    };
    assert_eq!(device.inner().preflight(), refused);

    // 第一个请求即无法读出的连接同样计为一条：没有进行到任何一步。
    accept(&mut device, 2);
    receive(&mut device, 2, &framed(b"garbage"));
    let unread = Preflight {
        round: 2,
        reached: None,
        outcome: Some(Outcome::Refused),
    };
    assert_eq!(device.inner().preflight(), unread);
}

#[test]
fn the_record_starts_over_with_each_connection_that_asks() {
    let mut device = listening();
    accept(&mut device, 1);
    reached(&mut device, 1, &support::pair());
    accept(&mut device, 2);
    // 新的连接提出请求之前，记录仍属于此前的连接。
    assert_eq!(device.inner().preflight().round, 1);

    let again = Preflight {
        round: 2,
        reached: Some(Step::Type),
        outcome: None,
    };
    assert_eq!(reached(&mut device, 2, &request("QueryType", "")), again);
    // 记录不再属于此前的连接：它断开时记录不变。
    closed(&mut device, 1);
    assert_eq!(device.inner().preflight(), again);
}

/// 发来 `bytes` 之后连接被关闭，没有应答，此后不再占用名额。
fn assert_dropped(bytes: &[u8], why: &str) {
    let mut device = listening();
    accept(&mut device, 1);

    let close = Output::Below(Request::Close { conn: ConnId(1) });
    assert_eq!(receive(&mut device, 1, bytes), [close], "{why}");
    assert_eq!(device.inner().serving(), 0, "{why}");
}

#[test]
fn a_connection_whose_request_cannot_be_read_is_closed() {
    assert_dropped(&framed(b"not a property list"), "不是属性列表");
    assert_dropped(&framed(b""), "正文为空");
    assert_dropped(&framed(b"bplist00\x00"), "二进制的属性列表");
    assert_dropped(&framed(&support::document("")), "没有请求的名称");
    let spaced = request("Get Value", "");
    assert_dropped(&framed(&spaced), "名称中有空格");
    // 此前完好的请求不改变结果：连接关闭，已生成的应答随之作废。
    let mut both = framed(support::QUERY_TYPE.as_bytes());
    both.extend(framed(b"garbage"));
    assert_dropped(&both, "第二个请求无法读出");
}

#[test]
fn a_request_may_be_as_long_as_the_limit_and_no_longer() {
    let padded = |len: usize| {
        let empty = request("QueryType", &string("Padding", ""));
        let padding = "p".repeat(len - empty.len());
        let body = request("QueryType", &string("Padding", &padding));
        assert_eq!(body.len(), len);
        body
    };
    assert_eq!(
        asked(&padded(MAX_REQUEST)),
        ["Request=QueryType", "Type=com.apple.mobile.lockdown"]
    );

    // 只凭声明的长度即关闭，不等待正文到达。
    let declared = (MAX_REQUEST as u32 + 1).to_be_bytes();
    assert_dropped(&declared, "长度超出上限");
    assert_dropped(&[0xFF; 4], "长度远超上限");
}

#[test]
fn a_host_that_asks_on_without_taking_the_answers_is_cut_off() {
    let mut device = listening();
    accept(&mut device, 1);
    let ask = framed(support::QUERY_TYPE.as_bytes());
    let reply = {
        let mut other = listening();
        accept(&mut other, 1);
        receive(&mut other, 1, &ask);
        pull(&mut other, 1, 4_096, b"").len()
    };
    let most = MOST_UNSENT / reply;

    for _ in 0..most {
        assert_eq!(receive(&mut device, 1, &ask), []);
    }
    let close = Output::Below(Request::Close { conn: ConnId(1) });
    assert_eq!(receive(&mut device, 1, &ask), [close]);
    assert_eq!(device.inner().serving(), 0);

    // 取走了应答的主机不受此限。
    let mut device = listening();
    accept(&mut device, 1);
    for _ in 0..most * 3 {
        assert_eq!(receive(&mut device, 1, &ask), []);
        assert_eq!(pull(&mut device, 1, 4_096, b"").len(), reply);
    }
}

#[test]
fn when_every_place_is_taken_a_new_connection_replaces_the_earliest() {
    let mut device = listening();
    for conn in 0..MAX_CONNECTIONS as u32 {
        assert_eq!(accept(&mut device, conn), []);
    }
    assert_eq!(device.inner().serving(), MAX_CONNECTIONS);

    // 各条连接均不发送任何字节：新的主机仍然得到应答。
    let close = |conn| Output::Below(Request::Close { conn: ConnId(conn) });
    assert_eq!(accept(&mut device, 100), [close(0)]);
    assert_eq!(accept(&mut device, 101), [close(1)]);
    assert_eq!(device.inner().serving(), MAX_CONNECTIONS);
    receive(&mut device, 101, &framed(support::QUERY_TYPE.as_bytes()));
    assert_eq!(replies(&mut device, 101).len(), 1);

    // 被取代的连接已不属于配对服务。
    assert_eq!(pull(&mut device, 0, 100, b"above"), b"above");
}

#[test]
fn arbitrary_notices_and_bytes_never_break_its_limits() {
    let mut rng = Rng::new(62_078);
    let sound = [
        framed(support::QUERY_TYPE.as_bytes()),
        framed(support::GET_PRODUCT_VERSION.as_bytes()),
        framed(&support::pair()),
    ];
    for _ in 0..300 {
        // `Strict` 在每次调用之后核对状态机内部的条件。
        let mut device = listening();
        let mut open: Vec<u32> = Vec::new();
        let mut next = 0;
        for _ in 0..200 {
            match rng.below(10) {
                0 | 1 => {
                    let port = if rng.below(4) == 0 { 10_922 } else { PORT };
                    let accepted = Notice::Accepted {
                        port,
                        conn: ConnId(next),
                        from: from_host(),
                    };
                    device.handle(NOW, Input::Below(accepted));
                    open.push(next);
                    next += 1;
                }
                2 if !open.is_empty() => {
                    let conn = open.swap_remove(rng.below(open.len() as u64) as usize);
                    let closed = Notice::Closed { conn: ConnId(conn) };
                    device.handle(NOW, Input::Below(closed));
                }
                3 if !open.is_empty() => {
                    let conn = open[rng.below(open.len() as u64) as usize];
                    let budget = rng.below(3_000) as usize;
                    let sent = pull(&mut device, conn, budget, b"");
                    assert!(sent.len() <= budget);
                }
                _ if !open.is_empty() => {
                    let conn = open[rng.below(open.len() as u64) as usize];
                    let mut bytes = sound[rng.below(3) as usize].clone();
                    match rng.below(4) {
                        0 => bytes = rng.bytes(bytes.len().min(64)),
                        1 => {
                            let at = rng.below(bytes.len() as u64) as usize;
                            bytes[at] = rng.below(256) as u8;
                        }
                        2 => bytes.truncate(rng.below(bytes.len() as u64) as usize),
                        _ => {}
                    }
                    let data = Notice::Data {
                        conn: ConnId(conn),
                        bytes: BytesMut::from(&bytes[..]),
                    };
                    device.handle(NOW, Input::Below(data));
                }
                _ => {}
            }
            for output in outputs(&mut device) {
                if let Output::Below(Request::Close { conn }) = output {
                    // 只关闭存在的连接，每条至多一次。
                    let at = open.iter().position(|&known| ConnId(known) == conn);
                    open.swap_remove(at.expect("关闭的是存在的连接"));
                }
            }
            assert!(device.inner().serving() <= MAX_CONNECTIONS);
        }
    }
}
