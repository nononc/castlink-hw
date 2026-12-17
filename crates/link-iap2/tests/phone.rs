//! 虚拟手机：配件发来的字节不符合链路包的格式时挂断，此后可以重新连接。

use std::net::{Ipv4Addr, SocketAddr};

use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Strict};
use bytes::BytesMut;
use link_iap2::packet::MAX_PENDING;
use link_iap2::phone::{Command, Event, Manner, Phone};

const NOW: Instant = Instant::ORIGIN;

fn accessory() -> SocketAddr {
    SocketAddr::new(Ipv4Addr::new(192, 0, 2, 1).into(), 3000)
}

/// 交付一项输入，给出手机的各项动作。
fn fed(phone: &mut Strict<Phone>, input: InputOf<Phone>) -> Vec<OutputOf<Phone>> {
    phone.handle(NOW, input);
    std::iter::from_fn(|| phone.poll_output(NOW)).collect()
}

/// 连接配件的要求。
fn dial() -> OutputOf<Phone> {
    Output::Below(Request::Connect {
        request: ConnectRequest(0),
        to: accessory(),
    })
}

/// 已经经连接 `conn` 接通配件的一部手机。
fn connected(conn: ConnId) -> Strict<Phone> {
    let mut phone = Strict::new(Phone::new(accessory(), Manner::default()));
    assert!(phone.poll_output(NOW).is_none());
    assert_eq!(fed(&mut phone, Input::Above(Command::Dial)), [dial()]);
    let request = ConnectRequest(0);
    let reached = Notice::Connected { request, conn };
    assert_eq!(fed(&mut phone, Input::Below(reached)), []);
    phone
}

fn data(conn: ConnId, bytes: &[u8]) -> InputOf<Phone> {
    Input::Below(Notice::Data {
        conn,
        bytes: BytesMut::from(bytes),
    })
}

#[test]
fn bytes_that_are_no_packet_make_the_phone_hang_up_and_it_can_dial_again() {
    let conn = ConnId(3);
    let hung_up = [
        Output::Below(Request::Close { conn }),
        Output::Above(Event::Closed),
    ];

    // 开头既不是包的标记，也不是在线标记。
    let mut phone = connected(conn);
    assert_eq!(fed(&mut phone, data(conn, b"neither marker")), hung_up);
    // 该连接上此后到达的字节不再处理。
    assert_eq!(fed(&mut phone, data(conn, b"more")), []);
    // 上层再次要求连接时重新连接。
    assert_eq!(fed(&mut phone, Input::Above(Command::Dial)), [dial()]);

    // 尚未成包的字节超出上限。
    let mut phone = connected(conn);
    let flood = vec![0xFF; MAX_PENDING + 1];
    assert_eq!(fed(&mut phone, data(conn, &flood)), hung_up);
}
