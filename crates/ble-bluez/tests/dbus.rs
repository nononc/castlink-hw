//! D-Bus 连接的场景。总线一端由测试扮演：经一对相连的套接字逐步读出客户端所发的字节，并给出总线的应答。
//! 两端在同一个线程中交替进行，没有等待。

mod support;

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use ble_bluez::dbus::{Dbus, LIMIT, LINE, MOST_FDS};
use support::{bus, Bus, GUID};
use zbus::message::{Message, Type};
use zbus::wire::Endian;
use zbus::{Fd, ObjectPath, OwnedVariant};

/// 向客户端发出超过套接字容量的字节：套接字已满时由客户端读走已写入的部分，其间它没有整条的消息可交。
fn feed(bus: &mut Bus, dbus: &mut Dbus, mut bytes: &[u8]) {
    bus.0.set_nonblocking(true).expect("可以改为不阻塞");
    while !bytes.is_empty() {
        match bus.0.write(bytes) {
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == ErrorKind::WouldBlock => nothing(dbus),
            Err(error) => panic!("写入出错：{error}"),
        }
    }
    bus.0.set_nonblocking(false).expect("可以改回阻塞");
}

/// 一条刚开始认证的连接，以及总线一端。
fn connecting() -> (Dbus, Bus) {
    let (ours, theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    (Dbus::over(ours).expect("可以开始认证"), bus(theirs))
}

/// 一条已经认证并报到的连接，以及总线一端。报到的调用序号为 1。
fn connected() -> (Dbus, Bus) {
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    let hello = bus.receives();
    bus.sends(&reply(&hello, ":1.7"));
    nothing(&mut dbus);
    (dbus, bus)
}

/// 连接此刻没有消息可交。
fn nothing(dbus: &mut Dbus) {
    match dbus.recv() {
        Ok(None) => {}
        Ok(Some(message)) => panic!("不应有消息，却得到 {message:?}"),
        Err(error) => panic!("连接出错：{error}"),
    }
}

/// 连接交出的下一条消息。
fn takes(dbus: &mut Dbus) -> Message {
    match dbus.recv() {
        Ok(Some(message)) => message,
        Ok(None) => panic!("应当有一条消息"),
        Err(error) => panic!("连接出错：{error}"),
    }
}

/// 连接出的错。
fn fails(dbus: &mut Dbus) -> io::Error {
    match dbus.recv() {
        Err(error) => error,
        Ok(message) => panic!("应当出错，却得到 {message:?}"),
    }
}

/// 对 `call` 的应答，内容为一个字符串。
fn reply(call: &Message, body: &str) -> Message {
    Message::method_return(&call.header())
        .build(&body)
        .expect("可以构造应答")
}

/// 对 `call` 的出错应答。
fn refusal(call: &Message) -> Message {
    Message::error(&call.header(), "org.freedesktop.DBus.Error.Failed")
        .build(&"不予受理")
        .expect("可以构造出错应答")
}

/// 一条信号，内容为一个字符串。
fn signal(body: &str) -> Message {
    Message::signal("/org/bluez/hci0", "org.bluez.Adapter1", "Changed")
        .build(&body)
        .expect("可以构造信号")
}

/// 一条信号，内容为 `len` 个字节。
fn bulk(len: usize) -> Message {
    Message::signal("/org/bluez/hci0", "org.bluez.Adapter1", "Changed")
        .build(&vec![0u8; len])
        .expect("可以构造信号")
}

/// 消息中的字符串。
fn text(message: &Message) -> String {
    message
        .body()
        .deserialize::<String>()
        .expect("内容是一个字符串")
}

/// 测试专用的一个路径。
fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("castlink-dbus-{}-{name}", std::process::id()))
}

#[test]
fn the_handshake_authenticates_by_the_credentials_of_the_socket_and_then_reports_in() {
    let (mut dbus, mut bus) = connecting();
    // 不报身份：没有初始应答。
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.hears_nothing();

    // 总线要求给出身份，客户端答以空的数据。
    bus.says(b"DATA\r\n");
    nothing(&mut dbus);
    bus.hears(b"DATA\r\n");
    bus.hears_nothing();

    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    let hello = bus.receives();
    bus.hears_nothing();
    let header = hello.header();
    assert_eq!(hello.message_type(), Type::MethodCall);
    assert_eq!(
        header.destination().map(|name| name.as_str()),
        Some("org.freedesktop.DBus")
    );
    assert_eq!(
        header.path().map(|path| path.as_str()),
        Some("/org/freedesktop/DBus")
    );
    assert_eq!(
        header.interface().map(|name| name.as_str()),
        Some("org.freedesktop.DBus")
    );
    assert_eq!(header.member().map(|name| name.as_str()), Some("Hello"));
    assert_eq!(hello.body().len(), 0);

    // 报到的应答不交给使用方；此后的消息均交出。
    bus.sends(&reply(&hello, ":1.7"));
    nothing(&mut dbus);
    bus.sends(&signal("此后"));
    assert_eq!(text(&takes(&mut dbus)), "此后");
    // 不交给使用方的仅有报到的应答：序号用尽之后重新自 1 起，此后带同一序号的应答属于使用方的调用。
    bus.sends(&reply(&hello, "同一序号"));
    assert_eq!(text(&takes(&mut dbus)), "同一序号");
    nothing(&mut dbus);
}

#[test]
fn a_bus_that_accepts_without_asking_for_the_identity_is_reported_in_to_as_well() {
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    assert_eq!(
        bus.receives().header().member().map(|name| name.as_str()),
        Some("Hello")
    );
    bus.hears_nothing();
}

#[test]
fn answers_of_the_handshake_are_read_line_by_line_however_they_arrive() {
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");

    // 一行分两次到达：收全之前不作应答。
    bus.says(b"DA");
    nothing(&mut dbus);
    bus.hears_nothing();
    bus.says(b"TA\r");
    nothing(&mut dbus);
    bus.hears_nothing();

    // 余下的部分与下一行、以及报到之前的一条信号一同到达。
    let mut rest = format!("\nOK {GUID}\r\n").into_bytes();
    rest.extend_from_slice(signal("同来").data().bytes());
    bus.says(&rest);
    assert_eq!(text(&takes(&mut dbus)), "同来");
    bus.hears(b"DATA\r\nBEGIN\r\n");
    assert_eq!(
        bus.receives().header().member().map(|name| name.as_str()),
        Some("Hello")
    );
}

#[test]
fn calls_made_before_the_handshake_ends_go_out_in_order_after_reporting_in() {
    let (mut dbus, mut bus) = connecting();
    let first = dbus
        .call("org.bluez", "/", "org.bluez.A", "First", &())
        .expect("可以发出调用");
    let second = dbus
        .call("org.bluez", "/", "org.bluez.A", "Second", &())
        .expect("可以发出调用");
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.hears_nothing();

    bus.says(b"DATA\r\n");
    nothing(&mut dbus);
    bus.hears(b"DATA\r\n");
    bus.hears_nothing();

    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    // 总线要求第一条消息是报到。
    let hello = bus.receives();
    assert_eq!(
        hello.header().member().map(|name| name.as_str()),
        Some("Hello")
    );
    let sent = [bus.receives(), bus.receives()];
    bus.hears_nothing();
    let members = sent
        .iter()
        .map(|message| message.header().member().map(|name| name.to_string()));
    assert_eq!(
        members.collect::<Vec<_>>(),
        [Some("First".to_string()), Some("Second".to_string())]
    );
    assert_eq!(sent[0].primary_header().serial_num(), first);
    assert_eq!(sent[1].primary_header().serial_num(), second);
    let reporting = hello.primary_header().serial_num();
    assert!(first != second && reporting != first && reporting != second);

    // 留下的调用只送出一次：报到得到应答之后的调用直接发出。
    bus.sends(&reply(&hello, ":1.7"));
    nothing(&mut dbus);
    dbus.call("org.bluez", "/", "org.bluez.A", "Third", &())
        .expect("可以发出调用");
    assert_eq!(
        bus.receives().header().member().map(|name| name.as_str()),
        Some("Third")
    );
    bus.hears_nothing();
}

#[test]
fn a_call_made_while_the_answer_to_reporting_in_is_awaited_goes_out_at_once() {
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    let hello = bus.receives();

    let serial = dbus
        .call("org.bluez", "/", "org.bluez.A", "Early", &())
        .expect("可以发出调用");
    let early = bus.receives();
    assert_eq!(early.primary_header().serial_num(), serial);

    // 它的应答先于报到的应答到达时同样交出，报到的应答仍然不交。
    bus.sends(&reply(&early, "先到"));
    bus.sends(&reply(&hello, ":1.7"));
    let answer = takes(&mut dbus);
    assert_eq!(answer.header().reply_serial(), Some(serial));
    assert_eq!(text(&answer), "先到");
    nothing(&mut dbus);
}

#[test]
fn a_bus_that_does_not_accept_the_authentication_is_an_error() {
    for line in [
        "REJECTED EXTERNAL",
        "REJECTED",
        "ERROR",
        "BEGIN",
        "AGREE_UNIX_FD",
    ] {
        let (mut dbus, mut bus) = connecting();
        bus.says(format!("{line}\r\n").as_bytes());
        fails(&mut dbus);
        // 没有通过认证时不结束握手，也不报到。
        bus.hears(b"\0AUTH EXTERNAL\r\n");
        bus.hears_nothing();
    }
}

#[test]
fn a_line_that_is_not_a_command_of_the_handshake_is_an_error() {
    for line in [&b"WHAT\r\n"[..], b"OK\r\n", b"OK xyz\r\n", b"\xFF\xFE\r\n"] {
        let (mut dbus, mut bus) = connecting();
        bus.says(line);
        fails(&mut dbus);
    }
}

#[test]
fn a_line_of_the_handshake_longer_than_the_limit_is_an_error() {
    let (mut dbus, mut bus) = connecting();
    bus.says(&vec![b'A'; LINE]);
    nothing(&mut dbus);
    bus.says(b"A");
    fails(&mut dbus);
}

#[test]
fn an_error_in_answer_to_reporting_in_is_an_error() {
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    let hello = bus.receives();
    bus.sends(&refusal(&hello));
    fails(&mut dbus);
}

#[test]
fn each_call_carries_its_destination_path_interface_member_and_arguments_under_its_own_serial() {
    let (mut dbus, mut bus) = connected();
    let first = dbus
        .call(
            "org.bluez",
            "/org/bluez/hci0",
            "org.freedesktop.DBus.Properties",
            "Get",
            &("org.bluez.Adapter1", 7u32),
        )
        .expect("可以发出调用");
    let second = dbus
        .call(
            "org.bluez",
            "/org/bluez/hci0",
            "org.bluez.Adapter1",
            "StartDiscovery",
            &(),
        )
        .expect("可以发出调用");
    // 报到占用序号 1，此后逐一递增。
    assert_eq!((first.get(), second.get()), (2, 3));

    let get = bus.receives();
    let header = get.header();
    assert_eq!(get.message_type(), Type::MethodCall);
    assert_eq!(get.primary_header().serial_num(), first);
    assert_eq!(
        header.destination().map(|name| name.as_str()),
        Some("org.bluez")
    );
    assert_eq!(
        header.path().map(|path| path.as_str()),
        Some("/org/bluez/hci0")
    );
    assert_eq!(
        header.interface().map(|name| name.as_str()),
        Some("org.freedesktop.DBus.Properties")
    );
    assert_eq!(header.member().map(|name| name.as_str()), Some("Get"));
    assert_eq!(
        get.body()
            .deserialize::<(String, u32)>()
            .expect("参数是一个字符串与一个整数"),
        ("org.bluez.Adapter1".to_string(), 7)
    );
    let start = bus.receives();
    assert_eq!(start.primary_header().serial_num(), second);
    assert_eq!(
        start.header().member().map(|name| name.as_str()),
        Some("StartDiscovery")
    );
    bus.hears_nothing();

    // 应答按序号对应，与到达的先后无关；出错应答同样交给使用方。
    bus.sends(&refusal(&start));
    bus.sends(&reply(&get, "应答"));
    let refused = takes(&mut dbus);
    assert_eq!(refused.message_type(), Type::Error);
    assert_eq!(refused.header().reply_serial(), Some(second));
    let answered = takes(&mut dbus);
    assert_eq!(answered.message_type(), Type::MethodReturn);
    assert_eq!(answered.header().reply_serial(), Some(first));
    assert_eq!(text(&answered), "应答");
    nothing(&mut dbus);
}

#[test]
fn a_call_whose_names_are_not_valid_is_an_error_and_nothing_is_sent() {
    let (mut dbus, mut bus) = connected();
    assert!(dbus
        .call("org.bluez", "不是路径", "org.bluez.A", "Call", &())
        .is_err());
    assert!(dbus
        .call("org.bluez", "/", "不是接口", "Call", &())
        .is_err());
    bus.hears_nothing();
}

#[test]
fn messages_are_put_back_together_however_they_are_split_in_transit() {
    let (mut dbus, mut bus) = connected();

    // 两条消息一同到达。
    let mut joined = signal("第一条").data().bytes().to_vec();
    joined.extend_from_slice(signal("第二条").data().bytes());
    bus.says(&joined);
    assert_eq!(text(&takes(&mut dbus)), "第一条");
    assert_eq!(text(&takes(&mut dbus)), "第二条");
    nothing(&mut dbus);

    // 一条消息分三次到达：第一次不足以得出长度，第二次不足整条。
    let third = signal("第三条");
    let bytes = third.data().bytes();
    bus.says(&bytes[..5]);
    nothing(&mut dbus);
    bus.says(&bytes[5..15]);
    nothing(&mut dbus);
    bus.says(&bytes[15..bytes.len() - 1]);
    nothing(&mut dbus);
    bus.says(&bytes[bytes.len() - 1..]);
    assert_eq!(text(&takes(&mut dbus)), "第三条");
    nothing(&mut dbus);
}

#[test]
fn a_message_in_the_other_byte_order_is_read_all_the_same() {
    let (other, mark) = if cfg!(target_endian = "little") {
        (Endian::Big, b'B')
    } else {
        (Endian::Little, b'l')
    };
    let message = Message::signal("/org/bluez/hci0", "org.bluez.Adapter1", "Changed")
        .endian(other)
        .build(&("另一种字节序", 0x0102_0304u32))
        .expect("可以构造信号");
    assert_eq!(message.data().bytes()[0], mark);

    let (mut dbus, mut bus) = connected();
    bus.sends(&message);
    bus.sends(&signal("本机的字节序"));
    let received = takes(&mut dbus);
    assert_eq!(
        received
            .body()
            .deserialize::<(String, u32)>()
            .expect("内容是一个字符串与一个整数"),
        ("另一种字节序".to_string(), 0x0102_0304)
    );
    assert_eq!(text(&takes(&mut dbus)), "本机的字节序");
}

#[test]
fn a_message_as_long_as_the_limit_is_read_and_a_longer_one_is_an_error() {
    let overhead = bulk(0).data().bytes().len();
    let longest = bulk(LIMIT - overhead);
    assert_eq!(longest.data().bytes().len(), LIMIT);

    let (mut dbus, mut bus) = connected();
    feed(&mut bus, &mut dbus, longest.data().bytes());
    let received = takes(&mut dbus);
    assert_eq!(received.body().len(), longest.body().len());
    nothing(&mut dbus);

    // 长度取自消息的开头：超过上限时不等其余部分到达即出错。
    let longer = bulk(LIMIT - overhead + 1);
    bus.says(&longer.data().bytes()[..16]);
    fails(&mut dbus);
}

#[test]
fn bytes_that_are_not_a_message_are_an_error() {
    // 开头即不合格式。
    let (mut dbus, mut bus) = connected();
    bus.says(&[0xFF; 16]);
    fails(&mut dbus);

    // 开头合乎格式、长度也相符，其后的首部字段不合格式。
    let mut bytes = signal("内容").data().bytes().to_vec();
    bytes[16..24].fill(0xFF);
    let (mut dbus, mut bus) = connected();
    bus.says(&bytes);
    fails(&mut dbus);
}

#[test]
fn the_bus_closing_the_connection_is_an_error_once_the_messages_received_are_handed_out() {
    let (mut dbus, mut bus) = connected();
    bus.sends(&signal("最后一条"));
    drop(bus);
    assert_eq!(text(&takes(&mut dbus)), "最后一条");
    assert_eq!(fails(&mut dbus).kind(), ErrorKind::UnexpectedEof);
    // 此后的调用同样出错。
    assert!(dbus
        .call("org.bluez", "/", "org.bluez.A", "Call", &())
        .is_err());
}

#[test]
fn the_bus_closing_the_connection_during_the_handshake_is_an_error() {
    // 总线读完客户端所发的字节之后关闭：读到的是连接的结束。
    let (mut dbus, mut bus) = connecting();
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    drop(bus);
    assert_eq!(fails(&mut dbus).kind(), ErrorKind::UnexpectedEof);

    // 总线没有读取即关闭：内核报告的是连接被重置，同样是出错。
    let (mut dbus, bus) = connecting();
    drop(bus);
    fails(&mut dbus);

    // 认证通过的一行到达之后对端即关闭：报到无法写入。
    let (mut dbus, mut bus) = connecting();
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    drop(bus);
    fails(&mut dbus);
}

#[test]
fn a_bus_that_no_longer_reads_makes_a_call_fail_instead_of_waiting() {
    let (mut dbus, mut bus) = connected();
    let argument = vec![0u8; 64 * 1024];
    let failure = (0..1024).find_map(|_| {
        dbus.call("org.bluez", "/", "org.bluez.A", "Call", &argument)
            .err()
    });
    assert_eq!(
        failure.expect("套接字写满之后调用应当出错").kind(),
        ErrorKind::WouldBlock
    );
    // 总线一端确实没有读取：第一条调用仍在套接字中。
    assert_eq!(
        bus.receives().header().member().map(|name| name.as_str()),
        Some("Call")
    );
}

#[test]
fn connecting_reaches_the_bus_listening_at_a_path_without_waiting_for_it() {
    let path = path("listening");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("可以监听");

    // 总线尚未接受连接、也没有作出任何应答时，连接与取消息都立即返回。
    let mut dbus = Dbus::connect(&path).expect("可以连接");
    nothing(&mut dbus);

    let (socket, _) = listener.accept().expect("可以接受连接");
    let mut bus = bus(socket);
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    assert_eq!(
        bus.receives().header().member().map(|name| name.as_str()),
        Some("Hello")
    );
    std::fs::remove_file(&path).expect("可以删除");
}

#[test]
fn connecting_where_no_bus_listens_is_an_error() {
    let absent = path("absent");
    let _ = std::fs::remove_file(&absent);
    let error = Dbus::connect(&absent)
        .err()
        .expect("没有总线时连接应当出错");
    assert_eq!(error.kind(), ErrorKind::NotFound);

    // 路径存在而无人监听。
    let stale = path("stale");
    let _ = std::fs::remove_file(&stale);
    drop(UnixListener::bind(&stale).expect("可以监听"));
    let error = Dbus::connect(&stale).err().expect("无人监听时连接应当出错");
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
    std::fs::remove_file(&stale).expect("可以删除");
}

#[test]
fn the_socket_given_for_waiting_is_the_one_of_the_connection() {
    let (dbus, mut bus) = connected();
    let socket = dbus.as_fd().try_clone_to_owned().expect("可以复制描述符");
    let mut socket = UnixStream::from(socket);
    // 总线发来的字节可以自该套接字读到。
    bus.says(b"x");
    let mut byte = [0];
    assert_eq!(socket.read(&mut byte).expect("字节已到达"), 1);
    assert_eq!(&byte, b"x");
}

/// 一条要求传递文件描述符、已经认证并报到的连接，以及总线一端。
fn passing() -> (Dbus, Bus) {
    let (ours, theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let mut dbus = Dbus::over(ours).expect("可以开始认证").accepting_fds();
    let mut bus = bus(theirs);
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"NEGOTIATE_UNIX_FD\r\n");
    bus.says(b"AGREE_UNIX_FD\r\n");
    nothing(&mut dbus);
    bus.hears(b"BEGIN\r\n");
    let hello = bus.receives();
    bus.sends(&reply(&hello, ":1.7"));
    nothing(&mut dbus);
    (dbus, bus)
}

/// 总线转来的一条带有一个文件描述符的调用的内容：对象路径、文件描述符、若干属性。
type Handed = (
    zbus::OwnedObjectPath,
    zbus::OwnedFd,
    HashMap<String, OwnedVariant>,
);

/// 一条带有 `fd` 的调用的内容。
fn handing(fd: &UnixStream) -> (ObjectPath<'static>, Fd<'_>, HashMap<String, OwnedVariant>) {
    let device = ObjectPath::try_from("/org/bluez/hci0/dev_X").expect("路径合乎格式");
    (device, Fd::from(fd.as_fd()), HashMap::new())
}

#[test]
fn a_bus_that_declines_to_pass_file_descriptors_is_still_reported_to() {
    let (ours, theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let mut dbus = Dbus::over(ours).expect("可以开始认证").accepting_fds();
    let mut bus = bus(theirs);
    // 认证通过之前发出的调用留到报到之后。
    dbus.call("org.bluez", "/", "org.example", "Early", &())
        .expect("可以发出调用");
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\n").as_bytes());
    nothing(&mut dbus);
    bus.hears(b"NEGOTIATE_UNIX_FD\r\n");
    // 总线答复之前发出的调用同样留到报到之后。
    dbus.call("org.bluez", "/", "org.example", "Meanwhile", &())
        .expect("可以发出调用");
    bus.hears_nothing();

    bus.says(b"ERROR\r\n");
    nothing(&mut dbus);

    bus.hears(b"BEGIN\r\n");
    assert_eq!(support::target(&bus.receives()).2, "Hello");
    assert_eq!(support::target(&bus.receives()).2, "Early");
    assert_eq!(support::target(&bus.receives()).2, "Meanwhile");
}

#[test]
fn an_answer_to_the_negotiation_that_is_neither_yes_nor_no_ends_the_connection() {
    let (ours, theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let mut dbus = Dbus::over(ours).expect("可以开始认证").accepting_fds();
    let mut bus = bus(theirs);
    bus.hears(b"\0AUTH EXTERNAL\r\n");
    bus.says(format!("OK {GUID}\r\nDATA\r\n").as_bytes());

    assert!(dbus.recv().is_err());
}

#[test]
fn a_file_descriptor_sent_with_a_call_arrives_with_it_and_works() {
    let (mut dbus, mut bus) = passing();
    let (mut kept, given) = UnixStream::pair().expect("可以建立一对相连的套接字");

    bus.calls(
        "/box/accessory",
        "org.bluez.Profile1",
        "NewConnection",
        &handing(&given),
    );
    drop(given);

    let call = takes(&mut dbus);
    assert_eq!(support::target(&call).2, "NewConnection");
    let body = call.body();
    let (device, fd, _): Handed = body.deserialize().expect("内容合乎签名");
    assert_eq!(device.as_str(), "/org/bluez/hci0/dev_X");
    // 收到的是同一条套接字的另一端：经它写入的字节到达总线留下的一端。
    let mut ours = UnixStream::from(OwnedFd::from(fd));
    ours.write_all(b"hello").expect("可以写入");
    let mut heard = [0; 5];
    kept.read_exact(&mut heard).expect("应当到达");
    assert_eq!(&heard, b"hello");
}

#[test]
fn a_file_descriptor_that_arrives_before_the_rest_of_its_message_stays_with_it() {
    let (mut dbus, mut bus) = passing();
    let (_kept, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let content = handing(&given);
    let call = Message::method_call("/box/accessory", "NewConnection")
        .interface("org.bluez.Profile1")
        .build(&content)
        .expect("可以构造调用");
    let bytes = call.data().bytes();

    // 文件描述符随消息的头几个字节到达，其余的字节稍后到达；其间另有一条不带文件描述符的信号在后。
    bus.passes(&bytes[..20], &[given.as_fd()]);
    nothing(&mut dbus);
    bus.says(&bytes[20..]);
    bus.emits("/", "org.example", "After", &());

    let first = takes(&mut dbus);
    assert_eq!(first.data().fds().len(), 1);
    let second = takes(&mut dbus);
    assert_eq!(support::target(&second).2, "After");
    assert_eq!(second.data().fds().len(), 0);
}

#[test]
fn a_message_that_counts_a_file_descriptor_that_never_came_ends_the_connection() {
    let (mut dbus, mut bus) = passing();
    let (_kept, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let call = Message::method_call("/box/accessory", "NewConnection")
        .interface("org.bluez.Profile1")
        .build(&handing(&given))
        .expect("可以构造调用");

    bus.says(call.data().bytes());

    assert!(dbus.recv().is_err());
}

#[test]
fn more_file_descriptors_than_are_ever_needed_end_the_connection() {
    // 尚未归入消息的文件描述符多于上限。
    let (mut dbus, mut bus) = passing();
    let (_kept, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let several = vec![given.as_fd(); MOST_FDS];
    bus.passes(b"l", &several);
    nothing(&mut dbus);
    bus.passes(&[1], &[given.as_fd()]);
    assert!(dbus.recv().is_err());

    // 一次送来的多于所能收下的：其余的已被丢弃。收下的个数随平台而定，可能并未超出上限。
    let (mut dbus, mut bus) = passing();
    let many = vec![given.as_fd(); MOST_FDS + 4];
    bus.passes(b"l", &many);
    assert!(dbus.recv().is_err());
    assert_eq!(MOST_FDS, 4);
}

#[test]
fn a_call_from_the_bus_is_answered_with_a_return_or_an_error() {
    let (mut dbus, mut bus) = connected();
    let asked = bus.calls("/box/accessory", "org.bluez.Profile1", "Release", &());
    let call = takes(&mut dbus);

    dbus.reply(&call, &("done", 7u32)).expect("可以应答");

    let answer = bus.receives();
    assert_eq!(answer.message_type(), Type::MethodReturn);
    let serial = asked.primary_header().serial_num();
    assert_eq!(answer.header().reply_serial(), Some(serial));
    assert_eq!(
        answer.header().destination().map(|name| name.as_str()),
        Some(":1.3")
    );
    let body: (String, u32) = answer.body().deserialize().expect("内容合乎签名");
    assert_eq!(body, ("done".to_string(), 7));

    // 出错的应答带有错误的名称与说明；各条发出的消息的序号各不相同。
    dbus.refuse(&call, "org.bluez.Error.Rejected", "不接受")
        .expect("可以应答");
    let refusal = bus.receives();
    assert_eq!(refusal.message_type(), Type::Error);
    assert_eq!(refusal.header().reply_serial(), Some(serial));
    let name = refusal.header().error_name().map(|name| name.to_string());
    assert_eq!(name.as_deref(), Some("org.bluez.Error.Rejected"));
    let text: String = refusal.body().deserialize().expect("说明是文字");
    assert_eq!(text, "不接受");
    // 报到的调用序号为 1，其后发出的消息依次编号。
    assert_eq!(answer.primary_header().serial_num().get(), 2);
    assert_eq!(refusal.primary_header().serial_num().get(), 3);
}
