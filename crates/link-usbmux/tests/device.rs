//! 直接驱动复用通道的设备一侧：它在线上的每一个包，以及主机不遵守协议时的表现。

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_sim::Rng;

use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::usb::{self, ToHost};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict};
use bytes::{Bytes, BytesMut};
use link_usbmux::device::{Device, MAX_CONNECTIONS, MAX_QUEUED, RECEIVE_WINDOW, STALLED_AFTER};
use link_usbmux::packet::{
    Header, Protocol, Sequence, Tcp, Version, VersionBody, ACK, RST, SYN, TCP_HEADER,
};

const PORT: u16 = 7300;
/// 主机向设备报告的窗口。
const HOST_WINDOW: u32 = 131_072;

/// 上层各条连接上等待发送的数据。
#[derive(Default)]
struct Above(BTreeMap<ConnId, Bytes>);

impl box_types::Supply<ConnId> for Above {
    fn pull(&mut self, lane: ConnId, budget: usize, out: &mut Segments) {
        if let Some(waiting) = self.0.get_mut(&lane) {
            let len = waiting.len().min(budget);
            if len > 0 {
                out.push(waiting.split_to(len));
            }
        }
    }
}

struct Driven {
    device: Strict<Device>,
    now: Instant,
    above: Above,
    /// 主机发出的下一个包的序号。
    host_sent: u16,
}

impl Driven {
    fn new() -> Self {
        let mut driven = Driven {
            device: Strict::new(Device::new()),
            now: Instant::ORIGIN,
            above: Above::default(),
            host_sent: 0,
        };
        assert!(driven.device.poll_output(driven.now).is_none());
        driven
    }

    fn feed(&mut self, input: InputOf<Device>) -> Vec<OutputOf<Device>> {
        self.device.handle(self.now, input);
        std::iter::from_fn(|| self.device.poll_output(self.now)).collect()
    }

    fn receive(&mut self, bytes: &[u8]) -> Vec<OutputOf<Device>> {
        self.feed(Input::Below(usb::Notice::Received(BytesMut::from(bytes))))
    }

    /// 拉取一次，返回交出的字节。
    fn pull(&mut self, budget: usize) -> Vec<u8> {
        let mut out = Segments::new();
        self.device
            .poll_transmit(self.now, ToHost, budget, &mut out, &mut self.above);
        assert!(self.device.poll_output(self.now).is_none());
        out.parts().concat()
    }

    /// 主机的一个第 2 版的 TCP 包。
    fn host_tcp(&mut self, tcp: Tcp, payload: &[u8]) -> Vec<u8> {
        let header = Header {
            protocol: Protocol::Tcp,
            sequence: Some(Sequence {
                sent: self.host_sent,
                received: u16::MAX,
            }),
        };
        self.host_sent += 1;
        let mut packet = Vec::new();
        header
            .put(TCP_HEADER + payload.len(), &mut packet)
            .expect("包不超长");
        tcp.put(&mut packet);
        packet.extend_from_slice(payload);
        packet
    }

    /// 管道可用，版本已商定为第 2 版，上层在 [`PORT`] 上监听。应答的版本包已取走。
    fn ready() -> Self {
        let mut driven = Driven::new();
        assert!(driven.feed(Input::Below(usb::Notice::Enabled)).is_empty());
        assert!(driven.receive(&version_request(2)).is_empty());
        driven.pull(4096);
        let setup = driven.host_setup();
        assert!(driven.receive(&setup).is_empty());
        assert!(driven
            .feed(Input::Above(Request::Listen { port: PORT }))
            .is_empty());
        driven
    }

    fn host_setup(&mut self) -> Vec<u8> {
        let header = Header {
            protocol: Protocol::Setup,
            sequence: Some(Sequence {
                sent: self.host_sent,
                received: u16::MAX,
            }),
        };
        self.host_sent += 1;
        let mut packet = Vec::new();
        header.put(1, &mut packet).expect("包不超长");
        packet.push(0x07);
        packet
    }

    /// 主机从它的端口 `host` 连接 [`PORT`] 并确认：连接建立。返回上层得知的连接编号。
    fn connected(&mut self, host: u16) -> ConnId {
        let syn = self.host_tcp(from_host(host, 0, 0, SYN), &[]);
        assert!(self.receive(&syn).is_empty());
        self.pull(4096);
        self.connected_after_syn(host)
    }

    /// 主机确认它此前从端口 `host` 发起的连接。返回上层得知的连接编号。
    fn connected_after_syn(&mut self, host: u16) -> ConnId {
        let confirm = self.host_tcp(from_host(host, 1, 1, ACK), &[]);
        match self.receive(&confirm).as_slice() {
            [Output::Above(Notice::Accepted {
                port: PORT, conn, ..
            })] => *conn,
            other => panic!("主机确认之后上层应当得知该连接：{other:?}"),
        }
    }
}

fn version_request(major: u32) -> Vec<u8> {
    let header = Header {
        protocol: Protocol::Version,
        sequence: None,
    };
    let mut packet = Vec::new();
    header
        .put(VersionBody::LENGTH, &mut packet)
        .expect("包不超长");
    VersionBody { major, minor: 0 }.put(&mut packet);
    packet
}

/// 主机从端口 `host` 发往 [`PORT`] 的 TCP 头。
fn from_host(host: u16, sequence: u32, acknowledgement: u32, flags: u8) -> Tcp {
    Tcp {
        source: host,
        destination: PORT,
        sequence,
        acknowledgement,
        flags,
        window: HOST_WINDOW,
    }
}

/// 解析设备交出的一个第 2 版的 TCP 包：包头中的序号、TCP 头、载荷。
fn sent_tcp(packet: &[u8]) -> (Sequence, Tcp, Vec<u8>) {
    let (header, body) = Header::parse(packet, Version::Two).expect("交出的应当恰好是一个包");
    assert_eq!(header.protocol, Protocol::Tcp);
    let body = &packet[body];
    let (tcp, payload) = Tcp::parse(body).expect("TCP 头无误");
    (
        header.sequence.expect("第 2 版的包头带序号"),
        tcp,
        body[payload..].to_vec(),
    )
}

fn above(notice: Notice) -> OutputOf<Device> {
    Output::Above(notice)
}

fn reconnect() -> OutputOf<Device> {
    Output::Below(usb::Request::Reconnect)
}

#[test]
fn the_version_request_is_answered_in_the_same_form_with_the_version_agreed() {
    let mut driven = Driven::new();
    driven.feed(Input::Below(usb::Notice::Enabled));

    assert!(driven.receive(&version_request(2)).is_empty());

    // 应答与请求同形：第 1 版的 8 字节包头，正文是版本 2.0 与 4 字节的填充。
    assert_eq!(driven.pull(4096), version_request(2));
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn a_host_that_only_speaks_the_first_version_is_answered_in_it_from_then_on() {
    let mut driven = Driven::new();
    driven.feed(Input::Below(usb::Notice::Enabled));
    driven.feed(Input::Above(Request::Listen { port: PORT }));

    driven.receive(&version_request(1));
    assert_eq!(driven.pull(4096), version_request(1));

    // 此后双方均使用 8 字节的包头。
    let header = Header {
        protocol: Protocol::Tcp,
        sequence: None,
    };
    let mut syn = Vec::new();
    header.put(TCP_HEADER, &mut syn).expect("包不超长");
    from_host(1, 0, 0, SYN).put(&mut syn);
    driven.receive(&syn);
    let reply = driven.pull(4096);
    assert_eq!(reply.len(), 8 + TCP_HEADER);
    let (header, _) = Header::parse(&reply, Version::One).expect("第 1 版的包");
    assert_eq!(header.sequence, None);
}

#[test]
fn a_connection_to_a_port_someone_listens_on_is_accepted_and_reported_once_confirmed() {
    let mut driven = Driven::ready();

    let syn = driven.host_tcp(from_host(1, 0, 0, SYN), &[]);
    assert!(driven.receive(&syn).is_empty());
    let (sequence, tcp, payload) = sent_tcp(&driven.pull(4096));
    // 设备的第一个第 2 版的包：自身的序号从 0 开始，对方的序号取自刚收到的包。
    assert_eq!(
        sequence,
        Sequence {
            sent: 0,
            received: 1
        }
    );
    assert_eq!(
        tcp,
        Tcp {
            source: PORT,
            destination: 1,
            sequence: 0,
            acknowledgement: 1,
            flags: SYN | ACK,
            window: RECEIVE_WINDOW,
        }
    );
    assert!(payload.is_empty());

    let confirm = driven.host_tcp(from_host(1, 1, 1, ACK), &[]);
    assert_eq!(
        driven.receive(&confirm),
        [above(Notice::Accepted {
            port: PORT,
            conn: ConnId(0),
            from: SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 1),
        })],
        "线上没有地址：对端的地址是未指定地址加主机一侧的端口"
    );
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn bytes_from_the_host_reach_the_layer_above_and_are_acknowledged() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);

    let data = driven.host_tcp(from_host(1, 1, 1, ACK), b"hello");
    assert_eq!(
        driven.receive(&data),
        [above(Notice::Data {
            conn,
            bytes: BytesMut::from(&b"hello"[..])
        })]
    );

    let (_, tcp, payload) = sent_tcp(&driven.pull(4096));
    assert_eq!((tcp.flags, tcp.sequence, tcp.acknowledgement), (ACK, 1, 6));
    assert!(payload.is_empty());
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn bytes_from_the_layer_above_go_out_one_whole_packet_per_pull() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    driven.above.0.insert(conn, Bytes::from(vec![7; 1000]));

    let first = driven.pull(436);
    let second = driven.pull(4096);

    let (sequence, tcp, payload) = sent_tcp(&first);
    assert_eq!(first.len(), 436);
    assert_eq!(sequence.sent, 1);
    assert_eq!((tcp.sequence, tcp.acknowledgement, tcp.flags), (1, 1, ACK));
    assert_eq!(payload, vec![7; 400]);
    let (sequence, tcp, payload) = sent_tcp(&second);
    assert_eq!(sequence.sent, 2);
    assert_eq!(tcp.sequence, 401);
    assert_eq!(payload, vec![7; 600]);
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn an_answer_waits_until_a_pull_has_room_for_all_of_it() {
    let mut driven = Driven::ready();
    let syn = driven.host_tcp(from_host(1, 0, 0, SYN), &[]);
    driven.receive(&syn);

    assert_eq!(driven.pull(35), []);
    assert_eq!(driven.pull(36).len(), 36);
}

#[test]
fn a_pull_too_small_for_a_packet_hands_out_nothing() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    driven.above.0.insert(conn, Bytes::from_static(b"x"));

    assert_eq!(driven.pull(36), []);
    assert_eq!(driven.pull(37).len(), 37);
}

#[test]
fn no_more_is_sent_than_the_host_has_room_for_until_it_acknowledges() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    let total = HOST_WINDOW as usize + 5_000;
    driven.above.0.insert(conn, Bytes::from(vec![1; total]));

    let mut sent = 0;
    loop {
        let packet = driven.pull(1 << 20);
        if packet.is_empty() {
            break;
        }
        assert!(packet.len() <= 65_536);
        sent += sent_tcp(&packet).2.len();
    }
    assert_eq!(sent, HOST_WINDOW as usize);

    // 主机确认已收到一半：窗口又空出一半。
    let half = HOST_WINDOW / 2;
    let acknowledged = driven.host_tcp(from_host(1, 1, 1 + half, ACK), &[]);
    driven.receive(&acknowledged);
    let more: usize = std::iter::from_fn(|| Some(driven.pull(1 << 20)).filter(|p| !p.is_empty()))
        .map(|packet| sent_tcp(&packet).2.len())
        .sum();
    assert_eq!(more, 5_000);
}

#[test]
fn connections_with_something_to_send_take_turns() {
    let mut driven = Driven::ready();
    let first = driven.connected(1);
    let second = driven.connected(2);
    driven.above.0.insert(first, Bytes::from(vec![1; 300]));
    driven.above.0.insert(second, Bytes::from(vec![2; 300]));

    let order: Vec<u8> = (0..6).map(|_| sent_tcp(&driven.pull(136)).2[0]).collect();

    // 先建立的一条先发送，此后轮流。
    assert_eq!(order, [1, 2, 1, 2, 1, 2]);
}

#[test]
fn a_connection_to_a_port_nobody_listens_on_is_reset() {
    let mut driven = Driven::ready();

    let mut elsewhere = from_host(1, 0, 0, SYN);
    elsewhere.destination = PORT + 1;
    let syn = driven.host_tcp(elsewhere, &[]);
    assert!(driven.receive(&syn).is_empty());

    let (_, tcp, _) = sent_tcp(&driven.pull(4096));
    assert_eq!(
        (tcp.source, tcp.destination, tcp.flags, tcp.acknowledgement),
        (PORT + 1, 1, RST, 1)
    );
}

#[test]
fn a_port_no_longer_listened_on_refuses_new_connections() {
    let mut driven = Driven::ready();
    driven.feed(Input::Above(Request::Unlisten { port: PORT }));

    let syn = driven.host_tcp(from_host(1, 0, 0, SYN), &[]);
    driven.receive(&syn);

    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
}

#[test]
fn a_stray_packet_is_reset_and_a_stray_reset_is_ignored() {
    let mut driven = Driven::ready();

    let stray = driven.host_tcp(from_host(9, 40, 1, ACK), b"??");
    driven.receive(&stray);
    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);

    let reset = driven.host_tcp(from_host(9, 40, 1, RST), &[]);
    driven.receive(&reset);
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn a_reset_from_the_host_closes_the_connection_without_an_answer() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);

    let reset = driven.host_tcp(from_host(1, 1, 1, RST), &[]);

    assert_eq!(driven.receive(&reset), [above(Notice::Closed { conn })]);
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn closing_from_above_resets_the_connection_towards_the_host_and_says_nothing_above() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);

    assert!(driven
        .feed(Input::Above(Request::Close { conn }))
        .is_empty());

    let (_, tcp, _) = sent_tcp(&driven.pull(4096));
    assert_eq!((tcp.flags, tcp.sequence, tcp.acknowledgement), (RST, 1, 1));
    // 该连接已不存在：主机随后发来的数据被视为不属于任何连接的包。
    let late = driven.host_tcp(from_host(1, 1, 1, ACK), b"late");
    assert!(driven.receive(&late).is_empty());
    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
}

#[test]
fn bytes_out_of_sequence_or_unexpected_flags_reset_the_connection() {
    for (sequence, flags) in [(5, ACK), (1, SYN | ACK), (1, SYN)] {
        let mut driven = Driven::ready();
        let conn = driven.connected(1);

        let wrong = driven.host_tcp(from_host(1, sequence, 1, flags), b"x");

        assert_eq!(driven.receive(&wrong), [above(Notice::Closed { conn })]);
        assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
    }
}

#[test]
fn an_acknowledgement_of_bytes_never_sent_or_older_than_the_last_resets_the_connection() {
    // 设备已发送 4 字节（序号 1 至 4），主机已确认其中 2 字节。
    for acknowledgement in [6, 2, 1u32.wrapping_sub(1 << 31)] {
        let mut driven = Driven::ready();
        let conn = driven.connected(1);
        driven.above.0.insert(conn, Bytes::from_static(b"abcd"));
        assert_eq!(sent_tcp(&driven.pull(4096)).2, b"abcd");
        let partly = driven.host_tcp(from_host(1, 1, 3, ACK), &[]);
        assert!(driven.receive(&partly).is_empty());

        let wrong = driven.host_tcp(from_host(1, 1, acknowledgement, ACK), &[]);

        assert_eq!(
            driven.receive(&wrong),
            [above(Notice::Closed { conn })],
            "确认号 {acknowledgement}"
        );
        assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
    }
}

#[test]
fn an_acknowledgement_within_what_was_sent_keeps_the_connection_and_frees_the_window() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    let total = HOST_WINDOW as usize + 3;
    driven.above.0.insert(conn, Bytes::from(vec![1; total]));
    while !driven.pull(1 << 20).is_empty() {}

    // 重复的确认号、恰为已发送到的序号的确认号均在范围之内。
    for acknowledgement in [1, 1, 1 + HOST_WINDOW] {
        let heard = driven.host_tcp(from_host(1, 1, acknowledgement, ACK), &[]);
        assert!(
            driven.receive(&heard).is_empty(),
            "确认号 {acknowledgement}"
        );
    }

    assert_eq!(sent_tcp(&driven.pull(1 << 20)).2, [1; 3]);
}

#[test]
fn when_the_pipes_go_away_every_established_connection_is_closed() {
    let mut driven = Driven::ready();
    let first = driven.connected(1);
    let second = driven.connected(2);
    let pending = driven.host_tcp(from_host(3, 0, 0, SYN), &[]);
    driven.receive(&pending);

    assert_eq!(
        driven.feed(Input::Below(usb::Notice::Disabled)),
        [
            above(Notice::Closed { conn: first }),
            above(Notice::Closed { conn: second })
        ]
    );
    assert_eq!(driven.pull(4096), []);
    // 管道重新可用之后一切重新开始：主机须重新报告版本。
    driven.feed(Input::Below(usb::Notice::Enabled));
    assert!(driven.receive(&version_request(2)).is_empty());
    assert_eq!(driven.pull(4096), version_request(2));
}

#[test]
fn bytes_that_are_not_packets_close_everything_and_ask_to_reconnect() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    let mut wrong_magic = driven.host_tcp(from_host(1, 1, 1, ACK), b"x");
    wrong_magic[8] ^= 0xFF;

    assert_eq!(
        driven.receive(&wrong_magic),
        [above(Notice::Closed { conn }), reconnect()]
    );

    // 断开并重新连接之前，主机发来的任何数据均不处理。
    let syn = driven.host_tcp(from_host(2, 0, 0, SYN), &[]);
    assert!(driven.receive(&syn).is_empty());
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn a_length_no_packet_can_have_or_a_broken_tcp_header_asks_to_reconnect() {
    let mut too_long = Driven::ready();
    let mut packet = too_long.host_tcp(from_host(1, 0, 0, SYN), &[]);
    packet[4..8].copy_from_slice(&70_000u32.to_be_bytes());
    assert_eq!(too_long.receive(&packet), [reconnect()]);

    let mut options = Driven::ready();
    let mut packet = options.host_tcp(from_host(1, 0, 0, SYN), &[]);
    packet[16 + 12] = 0x60;
    assert_eq!(options.receive(&packet), [reconnect()]);

    let mut nameless = Driven::new();
    nameless.feed(Input::Below(usb::Notice::Enabled));
    assert_eq!(nameless.receive(&version_request(0)), [reconnect()]);
}

#[test]
fn a_packet_that_never_completes_asks_to_reconnect_after_a_while() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    let packet = driven.host_tcp(from_host(1, 1, 1, ACK), b"never finished");

    assert!(driven.receive(&packet[..20]).is_empty());
    assert_eq!(driven.device.next_wake(), Some(driven.now + STALLED_AFTER));

    driven.now = driven.now + STALLED_AFTER;
    assert_eq!(
        driven.feed(Input::Tick),
        [above(Notice::Closed { conn }), reconnect()]
    );
    assert_eq!(driven.device.next_wake(), None);
}

#[test]
fn a_packet_that_completes_in_time_clears_the_deadline() {
    let mut driven = Driven::ready();
    let conn = driven.connected(1);
    let packet = driven.host_tcp(from_host(1, 1, 1, ACK), b"in two parts");

    driven.receive(&packet[..20]);
    let outputs = driven.receive(&packet[20..]);

    assert_eq!(
        outputs,
        [above(Notice::Data {
            conn,
            bytes: BytesMut::from(&b"in two parts"[..])
        })]
    );
    assert_eq!(driven.device.next_wake(), None);
}

#[test]
fn connections_beyond_the_limit_are_reset() {
    let mut driven = Driven::ready();
    for host in 0..MAX_CONNECTIONS as u16 {
        driven.connected(100 + host);
    }

    let one_more = driven.host_tcp(from_host(9, 0, 0, SYN), &[]);
    driven.receive(&one_more);

    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
}

/// 主机发来远多于队列所能容纳的、不属于任何连接的包，其间不取走任何一个包。
fn flooded() -> Driven {
    let mut driven = Driven::ready();
    for sequence in 0..4 * MAX_QUEUED as u32 {
        let stray = driven.host_tcp(from_host(9, sequence, 1, ACK), b"?");
        assert!(driven.receive(&stray).is_empty());
    }
    driven
}

#[test]
fn a_host_that_sends_on_without_taking_anything_has_only_so_many_resets_queued() {
    let mut driven = flooded();

    let queued = std::iter::from_fn(|| Some(driven.pull(4096)).filter(|p| !p.is_empty()))
        .inspect(|packet| assert_eq!(sent_tcp(packet).1.flags, RST))
        .count();
    assert_eq!(queued, MAX_QUEUED);

    // 队列空出之后一切如常：连接被接受，不属于任何连接的包得到重置。
    driven.connected(1);
    let stray = driven.host_tcp(from_host(9, 0, 1, ACK), b"?");
    driven.receive(&stray);
    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
}

#[test]
fn while_the_queue_is_full_a_connection_is_not_accepted() {
    let mut driven = flooded();

    let syn = driven.host_tcp(from_host(1, 0, 0, SYN), &[]);
    assert!(driven.receive(&syn).is_empty());
    while !driven.pull(4096).is_empty() {}

    // 连接请求没有被接受：主机随后的确认被视为不属于任何连接的包。
    let confirm = driven.host_tcp(from_host(1, 1, 1, ACK), &[]);
    assert!(driven.receive(&confirm).is_empty());
    assert_eq!(sent_tcp(&driven.pull(4096)).1.flags, RST);
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn a_host_that_keeps_asking_for_the_version_without_taking_the_answers_is_asked_to_reconnect() {
    let mut driven = Driven::new();
    assert!(driven.feed(Input::Below(usb::Notice::Enabled)).is_empty());
    for _ in 0..MAX_QUEUED {
        assert!(driven.receive(&version_request(1)).is_empty());
    }

    assert_eq!(driven.receive(&version_request(1)), [reconnect()]);
    assert_eq!(driven.pull(4096), []);
}

#[test]
fn each_time_the_pipes_become_usable_counts_as_one_attachment() {
    let mut driven = Driven::new();
    assert_eq!(driven.device.inner().attachments(), 0);

    driven.feed(Input::Below(usb::Notice::Enabled));
    driven.receive(&version_request(2));
    assert_eq!(driven.device.inner().attachments(), 1);

    driven.feed(Input::Below(usb::Notice::Disabled));
    assert_eq!(driven.device.inner().attachments(), 1);
    driven.feed(Input::Below(usb::Notice::Enabled));
    assert_eq!(driven.device.inner().attachments(), 2);
}

#[test]
fn the_layer_above_cannot_connect_outwards() {
    let mut driven = Driven::ready();
    let request = ConnectRequest(4);
    let to = SocketAddr::new(Ipv4Addr::new(192, 0, 2, 1).into(), 80);

    assert_eq!(
        driven.feed(Input::Above(Request::Connect { request, to })),
        [above(Notice::ConnectFailed { request })]
    );
}

#[test]
fn nothing_is_read_or_sent_while_the_pipes_are_not_there() {
    let mut driven = Driven::new();

    assert!(driven.receive(&version_request(2)).is_empty());
    assert_eq!(driven.pull(4096), []);
}

/// 长度随机、不到 `most` 个的随机字节。
fn some_bytes(rng: &mut Rng, most: u64) -> Vec<u8> {
    let len = rng.below(most) as usize;
    rng.bytes(len)
}

/// 一步随机的输入：主机发来合乎格式或不合乎格式的包，管道启用或停用，上层的各种要求，时间流逝，拉取。
fn chaos_step(driven: &mut Driven, rng: &mut Rng, known: &[ConnId]) -> Vec<OutputOf<Device>> {
    let flags = [SYN, ACK, RST, SYN | ACK, ACK | RST, 0, 0xFF];
    let port = |rng: &mut Rng| [PORT, PORT + 1, 9][rng.below(3) as usize];
    let conn = |rng: &mut Rng, known: &[ConnId]| match known.len() {
        0 => ConnId(rng.below(4) as u32),
        some if rng.below(4) == 0 => ConnId(some as u32 + 100),
        some => known[rng.below(some as u64) as usize],
    };
    match rng.below(14) {
        0 => driven.feed(Input::Below(usb::Notice::Enabled)),
        1 if rng.below(4) == 0 => driven.feed(Input::Below(usb::Notice::Disabled)),
        1 | 2 => driven.receive(&version_request(1 + rng.below(3) as u32)),
        3 => {
            let setup = driven.host_setup();
            driven.receive(&setup)
        }
        4..=7 => {
            let tcp = Tcp {
                source: 40_000 + rng.below(3) as u16,
                destination: port(rng),
                sequence: rng.below(4) as u32,
                acknowledgement: rng.below(4) as u32,
                flags: flags[rng.below(flags.len() as u64) as usize],
                window: HOST_WINDOW,
            };
            let payload = some_bytes(rng, 40);
            let mut packet = driven.host_tcp(tcp, &payload);
            // 有时只送达包起始的一段，有时在包后附上多余的字节。
            match rng.below(6) {
                0 => packet.truncate(rng.below(packet.len() as u64) as usize),
                1 => packet.extend(some_bytes(rng, 8)),
                _ => {}
            }
            driven.receive(&packet)
        }
        8 => {
            let garbage = some_bytes(rng, 64);
            driven.receive(&garbage)
        }
        9 => driven.feed(Input::Above(Request::Listen { port: port(rng) })),
        10 if rng.below(3) == 0 => driven.feed(Input::Above(Request::Unlisten { port: port(rng) })),
        10 => driven.feed(Input::Above(Request::Connect {
            request: ConnectRequest(rng.below(3) as u32),
            to: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port(rng)),
        })),
        11 => {
            let conn = conn(rng, known);
            driven.feed(Input::Above(Request::Close { conn }))
        }
        12 => {
            // 时间流逝；到达唤醒时刻时唤醒。
            driven.now = driven.now + Duration::from_millis(rng.below(4000));
            match driven.device.next_wake() {
                Some(wake) if wake <= driven.now => driven.feed(Input::Tick),
                _ => Vec::new(),
            }
        }
        _ => {
            let conn = conn(rng, known);
            driven
                .above
                .0
                .insert(conn, Bytes::from(some_bytes(rng, 3000)));
            let budget = rng.below(5000) as usize;
            let pulled = driven.pull(budget);
            assert!(pulled.len() <= budget, "交出的字节不应当超过拉取的上限");
            Vec::new()
        }
    }
}

#[test]
fn whatever_arrives_in_whatever_order_the_device_holds_together_and_reports_each_connection_coherently(
) {
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let mut driven = Driven::new();
        // 上层此刻知道的连接：报告过建立、尚未报告关闭。
        let mut known: Vec<ConnId> = Vec::new();
        let mut ever: Vec<ConnId> = Vec::new();
        for step in 0..400 {
            for output in chaos_step(&mut driven, &mut rng, &known) {
                let which = format!("种子 {seed} 第 {step} 步");
                match output {
                    Output::Above(Notice::Accepted { conn, .. }) => {
                        assert!(!ever.contains(&conn), "{which}：连接的编号不应当重复使用");
                        known.push(conn);
                        ever.push(conn);
                    }
                    Output::Above(Notice::Data { conn, .. }) => {
                        assert!(known.contains(&conn), "{which}：数据属于上层不知道的连接");
                    }
                    Output::Above(Notice::Closed { conn }) => {
                        assert!(known.contains(&conn), "{which}：关闭了上层不知道的连接");
                        known.retain(|open| *open != conn);
                    }
                    Output::Above(Notice::Connected { .. }) => {
                        panic!("{which}：设备一侧不发起连接，不应当报告连接建立");
                    }
                    Output::Above(Notice::ConnectFailed { .. })
                    | Output::Below(usb::Request::Reconnect) => {}
                    Output::Job(never) => match never {},
                }
            }
        }
    }
}

#[test]
fn nothing_is_asked_of_the_layer_above_for_a_connection_the_host_has_not_confirmed() {
    let mut driven = Driven::ready();
    let syn = driven.host_tcp(from_host(1, 0, 0, SYN), &[]);
    assert!(driven.receive(&syn).is_empty());
    // 上层尚不知道该连接；即使它为这个编号备有数据，也不取用。
    driven.above.0.insert(ConnId(0), Bytes::from(vec![7; 300]));

    let accepting = driven.pull(4096);
    assert_eq!(sent_tcp(&accepting).1.flags, SYN | ACK);
    assert_eq!(driven.pull(4096), b"");

    // 主机确认之后，同一个编号上的数据才发出。
    assert_eq!(driven.connected_after_syn(1), ConnId(0));
    assert_eq!(sent_tcp(&driven.pull(4096)).2, vec![7; 300]);
}
