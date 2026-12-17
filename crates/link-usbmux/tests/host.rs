//! 虚拟主机：每个包是一次传输，线缆断开之后未写完的包作废。

use std::net::{Ipv4Addr, SocketAddr};

use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, Instant, Machine, Output, Segments, Strict};
use link_usbmux::host::Host;

const NOW: Instant = Instant::ORIGIN;

fn device() -> SocketAddr {
    SocketAddr::new(Ipv4Addr::new(192, 0, 2, 1).into(), 9)
}

/// 取尽主机的动作，给出其中向下层提出的各项要求。
fn requests(host: &mut Strict<Host>) -> Vec<Request> {
    let outputs = std::iter::from_fn(|| host.poll_output(NOW));
    let below = outputs.filter_map(|output| match output {
        Output::Below(request) => Some(request),
        _ => None,
    });
    below.collect()
}

/// 线缆经连接 `cable` 接通。
fn plug(host: &mut Strict<Host>, cable: ConnId) {
    let connected = Notice::Connected {
        request: ConnectRequest(0),
        conn: cable,
    };
    host.handle(NOW, Input::Below(connected));
    assert_eq!(requests(host), []);
}

/// 线缆此刻可以写入 `budget` 个字节时，主机写出的字节。上层没有可发送的内容。
fn written(host: &mut Strict<Host>, cable: ConnId, budget: usize) -> Vec<u8> {
    let mut out = Segments::new();
    let mut nothing = |_conn: ConnId, _budget: usize, _out: &mut Segments| {};
    host.poll_transmit(NOW, cable, budget, &mut out, &mut nothing);
    assert_eq!(requests(host), []);
    out.parts().concat()
}

/// 刚构造的主机：它已要求连接线缆。
fn dialing() -> Strict<Host> {
    let mut host = Strict::new(Host::new(device()));
    let cable = Request::Connect {
        request: ConnectRequest(0),
        to: device(),
    };
    assert_eq!(requests(&mut host), [cable]);
    host
}

#[test]
fn a_packet_goes_out_whole_however_little_the_cable_takes_at_a_time() {
    // 线缆一次可以写入整个包时，主机写出的第一个包：版本包。
    let mut host = dialing();
    plug(&mut host, ConnId(1));
    let whole = written(&mut host, ConnId(1), 4_096);
    assert!(whole.len() > 8, "{whole:?}");
    assert_eq!(written(&mut host, ConnId(1), 4_096), []);

    // 线缆一次只能写入 3 个字节：同一个包分几次写出，内容相同。
    let mut host = dialing();
    plug(&mut host, ConnId(1));
    let mut pieces = Vec::new();
    while pieces.len() < whole.len() {
        let piece = written(&mut host, ConnId(1), 3);
        assert!((1..=3).contains(&piece.len()), "{piece:?}");
        pieces.extend(piece);
    }
    assert_eq!(pieces, whole);
    assert_eq!(written(&mut host, ConnId(1), 3), []);
}

#[test]
fn a_packet_not_yet_written_out_is_void_once_the_cable_is_gone() {
    let mut host = dialing();
    plug(&mut host, ConnId(1));
    let whole = written(&mut host, ConnId(1), 4_096);

    let mut host = dialing();
    plug(&mut host, ConnId(1));
    assert_eq!(written(&mut host, ConnId(1), 3), whole[..3]);
    // 线缆断开；上层再次要求连接时，主机重新连接线缆。
    host.handle(NOW, Input::Below(Notice::Closed { conn: ConnId(1) }));
    assert_eq!(requests(&mut host), []);
    let wanted = Request::Connect {
        request: ConnectRequest(7),
        to: SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 80),
    };
    host.handle(NOW, Input::Above(wanted));
    let cable = Request::Connect {
        request: ConnectRequest(0),
        to: device(),
    };
    assert_eq!(requests(&mut host), [cable]);
    plug(&mut host, ConnId(2));

    // 重新接通之后写出的是一个完整的版本包，不是上一个包余下的部分。
    assert_eq!(written(&mut host, ConnId(2), 4_096), whole);
}
