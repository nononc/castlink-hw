//! 由车机公布的服务实例得出邀请它时连接的地址与端口。

use std::net::{Ipv4Addr, SocketAddr};

use box_types::lookup::Instance;
use proto_easyconn::discovery::{invited_at, PORT_NOTE, SERVICE};
use proto_easyconn::invite;

const CAR: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 1);

/// 车机公布的实例：服务的端口为 `port`，附加说明为 `txt`。
fn instance(port: u16, txt: &[(&str, &str)]) -> Instance {
    let pair = |(key, value): &(&str, &str)| (key.to_string(), value.to_string());
    Instance {
        name: "EasyConn".to_string(),
        host: "car.local".to_string(),
        address: CAR,
        port,
        txt: txt.iter().map(pair).collect(),
    }
}

fn at(port: u16) -> SocketAddr {
    SocketAddr::new(CAR.into(), port)
}

#[test]
fn the_port_noted_by_the_car_is_preferred_to_the_port_of_the_service() {
    assert_eq!((SERVICE, PORT_NOTE), ("_EasyConn._tcp", "port"));
    let notes = [("huid", "0123"), ("port", "20930"), ("huname", "DemoHU")];

    assert_eq!(invited_at(&instance(10_930, &notes)), at(20_930));
    // 键不区分大小写；同名的项以第一项为准。
    let notes = [("PORT", "20931"), ("port", "20932")];
    assert_eq!(invited_at(&instance(10_930, &notes)), at(20_931));
}

#[test]
fn without_a_usable_note_the_port_of_the_service_is_used_and_failing_that_the_usual_one() {
    // 没有该项，或该项不是 1 到 65535 的十进制数。
    let unusable = ["", "0", "65536", "-1", "10930 ", "0x2AB2", "port"];
    assert_eq!(invited_at(&instance(20_930, &[])), at(20_930));
    for value in unusable {
        let notes = [("port", value)];
        assert_eq!(
            invited_at(&instance(20_930, &notes)),
            at(20_930),
            "{value:?}"
        );
        // 服务的端口为零时取惯用的邀请端口。
        assert_eq!(
            invited_at(&instance(0, &notes)),
            at(invite::PORT),
            "{value:?}"
        );
    }
    assert_eq!(invited_at(&instance(0, &[])), at(invite::PORT));
}

#[test]
fn an_instance_shaped_like_that_of_a_head_unit_gives_the_port_it_notes() {
    // 车机公布的各项，先后与形式同它实际公布的；主机名由地址写成，其前多出一个斜杠。
    let notes = [
        ("flavor", "1"),
        ("huname", "HeadUnit-0001"),
        ("port", "10930"),
        ("ip", "192.0.2.2"),
        ("channel", "10001"),
        ("packagename", "net.easyconn.example"),
        ("huid", "0123456789abcdef0123456789abcdef"),
        ("ec_name", "EC_MIRROR_0001"),
    ];
    let published = Instance {
        host: "/192-0-2-2.local".to_string(),
        address: Ipv4Addr::new(192, 0, 2, 2),
        // 服务的端口与附加说明中的端口不同时，以后者为准。
        port: 10_931,
        ..instance(0, &notes)
    };

    let at = invited_at(&published);

    assert_eq!(
        at,
        SocketAddr::new(Ipv4Addr::new(192, 0, 2, 2).into(), 10_930)
    );
}
