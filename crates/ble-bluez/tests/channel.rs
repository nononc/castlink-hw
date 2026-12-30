//! 配件通道的端口的场景。总线与 `bluetoothd` 由用例扮演，时刻由用例拨动；交来的连接是一对相连的套接字的一端，
//! 另一端由用例扮演手机。`bluetoothd` 交出连接之后仍持有该套接字，用例同样保留它。
//! 两端在同一个线程中交替进行，没有等待。

mod support;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use ble_bluez::channel::{
    Channel, Host, ACCESSORY, BUDGET, CHANNEL, DIAL, DIAL_AFTER, DIAL_AGAIN, MOST_LINKS, PHONE,
    REPLY, REST,
};
use ble_bluez::dbus::Dbus;
use box_ports::Port;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request};
use box_types::{Instant, Segments};
use bytes::Bytes;
use support::{bus, target, Bus, GUID};
use zbus::message::{Message, Type};
use zbus::{Fd, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

/// 状态机要求监听的端口。
const PORT: u16 = 3000;
/// `bluetoothd` 在总线上的名称。
const DAEMON: &str = ":1.3";
const SERVED: &str = "/org/castlink/box/accessory";
const DIALED: &str = "/org/castlink/box/phone";
const PROFILE: &str = "org.bluez.Profile1";
/// 一台已配对且提供手机一侧服务的设备。
const IPHONE: &str = "/org/bluez/hci0/dev_AA";

struct World {
    now: Instant,
    /// 最近一次建立的连接的总线一端。
    bus: Option<Bus>,
    /// 端口要求与总线建立连接的次数。
    connects: usize,
    /// 为真时无法与总线建立连接。
    unreachable: bool,
    /// 为真时无法接手交来的套接字。
    clumsy: bool,
    /// 端口在最近一次被询问时要求的再次询问的时刻。
    recalled: Option<Instant>,
}

struct Env(Rc<RefCell<World>>);

impl Host for Env {
    fn connect(&mut self) -> io::Result<Dbus> {
        let mut world = self.0.borrow_mut();
        world.connects += 1;
        if world.unreachable {
            return Err(io::Error::from(ErrorKind::ConnectionRefused));
        }
        let (ours, theirs) = UnixStream::pair()?;
        world.bus = Some(bus(theirs));
        Dbus::over(ours)
    }

    fn now(&mut self) -> Instant {
        self.0.borrow().now
    }

    fn recall(&mut self, at: Instant) {
        self.0.borrow_mut().recalled = Some(at);
    }

    fn adopt(&mut self, socket: OwnedFd) -> io::Result<mio::net::UnixStream> {
        if self.0.borrow().clumsy {
            return Err(io::Error::from(ErrorKind::Other));
        }
        let socket = UnixStream::from(socket);
        socket.set_nonblocking(true)?;
        Ok(mio::net::UnixStream::from_std(socket))
    }
}

/// 一个场景：端口，以及它所处的环境。
struct Scene {
    channel: Channel<Env>,
    world: Rc<RefCell<World>>,
    /// 端口已交出而用例尚未核对的一项报告。
    held: Option<Notice>,
    /// `bluetoothd` 交出的各条连接的套接字：交出之后它仍持有，端口关闭自身的描述符时连接依然存在。
    kept: Vec<UnixStream>,
}

impl Scene {
    /// 尚未被要求监听的端口。
    fn new(dials: bool) -> Scene {
        let world = Rc::new(RefCell::new(World {
            now: Instant::from_origin(Duration::from_secs(100)),
            bus: None,
            connects: 0,
            unreachable: false,
            clumsy: false,
            recalled: None,
        }));
        let channel = Channel::new(Env(Rc::clone(&world)), dials);
        Scene {
            channel,
            world,
            held: None,
            kept: Vec::new(),
        }
    }

    /// 端口要求的再次询问的时刻距此刻的时长。
    fn recalled_in(&self) -> Option<Duration> {
        let world = self.world.borrow();
        world
            .recalled
            .map(|at| at.saturating_duration_since(world.now))
    }

    /// 经过一段时间。
    fn pass(&mut self, time: Duration) {
        let mut world = self.world.borrow_mut();
        world.now = world.now + time;
        world.recalled = None;
    }

    /// 询问端口一次。端口要求的再次询问的时刻只对下一次等待有效：询问之前清除。
    fn poll(&mut self) -> Option<Notice> {
        self.world.borrow_mut().recalled = None;
        self.channel.poll()
    }

    /// 状态机提出一项要求。
    fn request(&mut self, request: Request) {
        self.world.borrow_mut().recalled = None;
        self.channel.request(request);
    }

    /// 端口此刻没有可报告的。
    fn quiet(&mut self) {
        assert_eq!(self.poll(), None);
    }

    /// 以总线一端做一件事。
    fn bus<T>(&mut self, act: impl FnOnce(&mut Bus) -> T) -> T {
        let mut world = self.world.borrow_mut();
        act(world.bus.as_mut().expect("已与总线建立连接"))
    }

    /// 端口接下来发给总线的一条调用。
    fn receives(&mut self) -> Message {
        self.bus(Bus::receives)
    }

    /// `bluetoothd` 应答一条调用。
    fn answers(&mut self, call: &Message) {
        let reply = Message::method_return(&call.header()).sender(DAEMON);
        let reply = reply.build(&()).expect("可以构造应答");
        self.bus(|bus| bus.sends(&reply));
        self.quiet();
    }

    /// `bluetoothd` 以出错应答一条调用。
    fn refuses(&mut self, call: &Message) {
        let reply = Message::error(&call.header(), "org.bluez.Error.Failed").sender(DAEMON);
        let reply = reply.build(&"no").expect("可以构造应答");
        self.bus(|bus| bus.sends(&reply));
    }

    /// 完成握手与报到；端口此前发出的调用随后到达。
    fn greets(&mut self) {
        self.bus(|bus| bus.hears(b"\0AUTH EXTERNAL\r\n"));
        self.bus(|bus| bus.says(format!("OK {GUID}\r\n").as_bytes()));
        self.quiet();
        self.bus(|bus| bus.hears(b"NEGOTIATE_UNIX_FD\r\n"));
        self.bus(|bus| bus.says(b"AGREE_UNIX_FD\r\n"));
        self.quiet();
        self.bus(|bus| bus.hears(b"BEGIN\r\n"));
        let hello = self.receives();
        assert_eq!(target(&hello).2, "Hello");
        self.bus(|bus| bus.returns(&hello, &":1.7"));
        self.quiet();
    }

    /// 完成握手，并应答登记的各条调用。给出登记的各条调用。
    fn registers(&mut self, dials: bool) -> Vec<Message> {
        self.greets();
        let matched = self.receives();
        assert_eq!(target(&matched).2, "AddMatch");
        self.answers(&matched);
        let mut registered = Vec::new();
        for _ in 0..(1 + usize::from(dials)) {
            let call = self.receives();
            assert_eq!(
                target(&call),
                (
                    "/org/bluez".to_string(),
                    "org.bluez.ProfileManager1".to_string(),
                    "RegisterProfile".to_string()
                )
            );
            registered.push(call);
        }
        for call in &registered {
            self.answers(call);
        }
        registered
    }

    /// 已登记、等待连接的端口。
    fn serving(dials: bool) -> Scene {
        let mut scene = Scene::new(dials);
        scene.request(Request::Listen { port: PORT });
        scene.registers(dials);
        scene
    }

    /// `bluetoothd` 把 `device` 的一条连接交给 `path` 处的对象。给出手机一端，以及总线收到的答复。
    fn hands(&mut self, path: &str, device: &str) -> (UnixStream, Message) {
        let (phone, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
        phone
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("可以设置时限");
        let device = ObjectPath::try_from(device).expect("路径合乎格式");
        let properties: HashMap<String, OwnedVariant> = HashMap::new();
        let body = (device, Fd::from(given.as_fd()), properties);
        self.bus(|bus| bus.calls(path, PROFILE, "NewConnection", &body));
        self.kept.push(given);
        (phone, self.receives_after_poll())
    }

    /// 端口处理总线上的调用之后发回的答复。其间得出的报告留在端口中。
    fn receives_after_poll(&mut self) -> Message {
        // 端口先处理调用，答复随即写入总线；报告由用例另行取出。
        let pending = self.poll();
        self.held = pending;
        self.receives()
    }
}

/// 取出端口的全部报告。
fn reports(scene: &mut Scene) -> Vec<Notice> {
    let mut all: Vec<Notice> = scene.held.take().into_iter().collect();
    while let Some(notice) = scene.poll() {
        all.push(notice);
    }
    all
}

fn accepted(conn: u32) -> Notice {
    Notice::Accepted {
        port: PORT,
        conn: ConnId(conn),
        from: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    }
}

fn closed(conn: u32) -> Notice {
    Notice::Closed { conn: ConnId(conn) }
}

/// 连接在手机一端已在两个方向上结束：读取到达末尾，写入出错。
fn ended(phone: &mut UnixStream) -> bool {
    let finished = matches!(phone.read(&mut [0; 1]), Ok(0));
    finished && phone.write_all(b"x").is_err()
}

/// 登记的调用的内容：对象、服务、各项设定。
fn registration(call: &Message) -> (String, String, HashMap<String, OwnedVariant>) {
    let body = call.body();
    let (object, service, options): (OwnedObjectPath, String, HashMap<String, OwnedVariant>) =
        body.deserialize().expect("内容合乎签名");
    (object.to_string(), service, options)
}

/// 设定中的一项。
fn option<'a>(options: &'a HashMap<String, OwnedVariant>, name: &str) -> &'a Variant<'static> {
    options.get(name).unwrap_or_else(|| panic!("没有 {name}"))
}

#[test]
fn nothing_is_asked_of_the_bus_before_the_machine_listens() {
    let mut scene = Scene::new(true);

    scene.quiet();

    assert_eq!(scene.world.borrow().connects, 0);
    assert_eq!(scene.recalled_in(), None);
}

#[test]
fn listening_registers_the_accessory_service_with_bluetoothd() {
    let mut scene = Scene::new(false);
    scene.request(Request::Listen { port: PORT });
    scene.greets();

    let matched = scene.receives();
    let rule: String = matched.body().deserialize().expect("规则是文字");
    assert!(rule.contains("member='NameOwnerChanged'") && rule.contains("arg0='org.bluez'"));
    let call = scene.receives();
    assert_eq!(target(&call).2, "RegisterProfile");
    let (object, service, options) = registration(&call);
    assert_eq!((object.as_str(), service.as_str()), (SERVED, ACCESSORY));
    assert_eq!(option(&options, "Name"), &Variant::from("Wireless iAP"));
    assert_eq!(option(&options, "Role"), &Variant::from("server"));
    assert_eq!(option(&options, "Channel"), &Variant::from(CHANNEL));
    assert_eq!(
        option(&options, "RequireAuthentication"),
        &Variant::from(true)
    );
    assert_eq!(
        option(&options, "RequireAuthorization"),
        &Variant::from(false)
    );
    assert_eq!(options.len(), 5);
    // 应答之前有时限；应答之后没有待办的事，也不连接手机一侧的服务。
    assert_eq!(scene.recalled_in(), Some(REPLY));
    scene.answers(&matched);
    scene.answers(&call);
    scene.bus(Bus::hears_nothing);
    assert_eq!(scene.recalled_in(), None);
    assert_eq!(
        (ACCESSORY, CHANNEL),
        ("00000000-deca-fade-deca-deafdecacaff", 22)
    );
}

#[test]
fn a_port_that_dials_also_registers_the_phone_side_service_as_a_client() {
    let mut scene = Scene::new(true);
    scene.request(Request::Listen { port: PORT });

    let registered = scene.registers(true);

    let (object, service, options) = registration(&registered[1]);
    assert_eq!((object.as_str(), service.as_str()), (DIALED, PHONE));
    assert_eq!(option(&options, "Role"), &Variant::from("client"));
    assert_eq!(
        option(&options, "RequireAuthentication"),
        &Variant::from(true)
    );
    assert_eq!(options.len(), 3);
    assert_eq!(PHONE, "00000000-deca-fade-deca-deafdecacafe");
}

#[test]
fn a_connection_handed_over_is_reported_and_carries_bytes_both_ways() {
    let mut scene = Scene::serving(false);

    let (mut phone, answer) = scene.hands(SERVED, IPHONE);

    assert_eq!(answer.message_type(), Type::MethodReturn);
    assert_eq!(reports(&mut scene), [accepted(1)]);
    assert_eq!(scene.channel.links(), 1);

    // 手机发来的字节报告给状态机。
    phone.write_all(b"from the phone").expect("可以写入");
    let heard = reports(&mut scene);
    let [Notice::Data { conn, bytes }] = heard.as_slice() else {
        panic!("应当恰好报告一段字节：{heard:?}");
    };
    assert_eq!((*conn, &bytes[..]), (ConnId(1), &b"from the phone"[..]));

    // 状态机待发送的字节写给手机。
    let mut asked = Vec::new();
    let mut supply = |lane: ConnId, budget: usize, out: &mut Segments| {
        asked.push((lane, budget));
        if asked.len() == 1 {
            out.push(Bytes::from_static(b"to the "));
            out.push(Bytes::from_static(b"phone"));
        }
    };
    assert!(scene.channel.pull(&mut supply));
    assert!(!scene.channel.pull(&mut supply), "没有待发送的字节");
    assert_eq!(asked, [(ConnId(1), BUDGET), (ConnId(1), BUDGET)]);
    let mut read = [0; 12];
    phone.read_exact(&mut read).expect("应当到达");
    assert_eq!(&read, b"to the phone");

    // 手机关闭连接。
    drop(phone);
    assert_eq!(reports(&mut scene), [closed(1)]);
    assert_eq!(scene.channel.links(), 0);
}

#[test]
fn a_connection_the_machine_closes_is_closed_without_a_report() {
    let mut scene = Scene::serving(false);
    let (mut phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);

    scene.request(Request::Close { conn: ConnId(1) });

    assert_eq!(reports(&mut scene), []);
    // `bluetoothd` 仍持有该套接字：端口在两个方向上结束该连接，手机才得知。
    assert!(ended(&mut phone));
    // 不存在的连接上的要求不处理。
    scene.request(Request::Close { conn: ConnId(9) });
    assert_eq!(reports(&mut scene), []);
}

#[test]
fn a_disconnection_bluetoothd_asks_for_closes_that_device_s_connections() {
    let mut scene = Scene::serving(false);
    let (mut phone, _) = scene.hands(SERVED, IPHONE);
    let (mut other, _) = scene.hands(SERVED, "/org/bluez/hci0/dev_BB");
    reports(&mut scene);

    let device = ObjectPath::try_from(IPHONE).expect("路径合乎格式");
    scene.bus(|bus| bus.calls(SERVED, PROFILE, "RequestDisconnection", &(device,)));
    let answer = scene.receives_after_poll();

    assert_eq!(answer.message_type(), Type::MethodReturn);
    assert_eq!(reports(&mut scene), [closed(1)]);
    assert_eq!(scene.channel.links(), 1);
    assert!(ended(&mut phone));
    // 另一台设备的连接仍可往来。
    other.write_all(b"still here").expect("可以写入");
    assert_eq!(reports(&mut scene).len(), 1);
}

#[test]
fn only_bluetoothd_calling_the_profile_on_one_of_the_two_objects_is_served() {
    let mut scene = Scene::serving(true);
    let refused = |scene: &mut Scene, call: Message| {
        scene.bus(|bus| bus.sends(&call));
        let answer = scene.receives_after_poll();
        assert_eq!(answer.message_type(), Type::Error);
        assert_eq!(reports(scene), []);
        answer.header().error_name().map(|name| name.to_string())
    };
    let (_phone, given) = UnixStream::pair().expect("可以建立一对相连的套接字");
    let content = || {
        let device = ObjectPath::try_from(IPHONE).expect("路径合乎格式");
        let properties: HashMap<String, OwnedVariant> = HashMap::new();
        (device, Fd::from(given.as_fd()), properties)
    };
    let call = |path: &str, interface: &str, member: &str, sender: &str| {
        let call = Message::method_call(path, member).interface(interface);
        call.sender(sender).build(&()).expect("可以构造调用")
    };
    let rejected = Some("org.bluez.Error.Rejected".to_string());

    // 不是 `bluetoothd` 发来的。
    scene.bus(|bus| {
        let handing = Message::method_call(SERVED, "NewConnection").interface(PROFILE);
        let handing = handing.sender(":1.99").build(&content());
        let handing = handing.expect("可以构造调用");
        let fds: Vec<_> = handing.data().fds().iter().map(|fd| fd.as_fd()).collect();
        bus.passes(handing.data().bytes(), &fds);
    });
    let answer = scene.receives_after_poll();
    assert_eq!(answer.message_type(), Type::Error);
    assert_eq!(reports(&mut scene), []);
    assert_eq!(scene.channel.links(), 0);
    // 不是本进程的对象，或不是该接口。
    let elsewhere = call("/org/castlink/box/other", PROFILE, "Release", DAEMON);
    assert_eq!(refused(&mut scene, elsewhere), rejected);
    let other = call(SERVED, "org.example.Other", "Release", DAEMON);
    assert_eq!(refused(&mut scene, other), rejected);
    // 没有的方法。
    let unknown = call(DIALED, PROFILE, "Dance", DAEMON);
    assert_eq!(
        refused(&mut scene, unknown),
        Some("org.freedesktop.DBus.Error.UnknownMethod".to_string())
    );
}

#[test]
fn a_socket_that_cannot_be_taken_over_or_a_call_without_one_is_refused() {
    let mut scene = Scene::serving(false);
    scene.world.borrow_mut().clumsy = true;

    let (_phone, answer) = scene.hands(SERVED, IPHONE);

    assert_eq!(answer.message_type(), Type::Error);
    assert_eq!(reports(&mut scene), []);

    // 内容不合签名的交付。
    scene.world.borrow_mut().clumsy = false;
    scene.bus(|bus| bus.calls(SERVED, PROFILE, "NewConnection", &("nothing",)));
    let answer = scene.receives_after_poll();
    assert_eq!(answer.message_type(), Type::Error);
    assert_eq!(reports(&mut scene), []);
}

#[test]
fn with_more_connections_than_are_kept_the_earliest_is_closed() {
    let mut scene = Scene::serving(false);
    let mut phones = Vec::new();
    for _ in 0..MOST_LINKS {
        phones.push(scene.hands(SERVED, IPHONE).0);
    }
    reports(&mut scene);

    let (_newest, _) = scene.hands(SERVED, IPHONE);

    assert_eq!(reports(&mut scene), [closed(1), accepted(3)]);
    assert_eq!(scene.channel.links(), MOST_LINKS);
    assert!(ended(&mut phones[0]));
    assert_eq!(MOST_LINKS, 2);
}

/// 端口放弃了与总线的连接；经过 [`REST`] 之后重新连接并登记。
fn recovers(scene: &mut Scene, dials: bool) {
    let before = scene.world.borrow().connects;
    assert_eq!(scene.recalled_in(), Some(REST));
    scene.pass(REST - Duration::from_millis(1));
    scene.quiet();
    assert_eq!(scene.world.borrow().connects, before);
    scene.pass(Duration::from_millis(1));
    scene.quiet();
    assert_eq!(scene.world.borrow().connects, before + 1);
    scene.registers(dials);
}

#[test]
fn a_registration_that_is_refused_is_made_again_after_a_rest() {
    let mut scene = Scene::new(false);
    scene.request(Request::Listen { port: PORT });
    scene.greets();
    scene.receives();
    let call = scene.receives();

    scene.refuses(&call);
    scene.quiet();

    assert!(scene.bus(Bus::closed), "与总线的连接已放弃");
    recovers(&mut scene, false);
    assert_eq!(REST, Duration::from_secs(2));
}

#[test]
fn a_call_that_is_never_answered_is_given_up_after_its_time() {
    let mut scene = Scene::new(false);
    scene.request(Request::Listen { port: PORT });
    scene.greets();

    scene.pass(REPLY - Duration::from_millis(1));
    scene.quiet();
    assert!(!scene.bus(Bus::closed));
    scene.pass(Duration::from_millis(1));
    scene.quiet();

    assert!(scene.bus(Bus::closed));
    recovers(&mut scene, false);
    assert_eq!(REPLY, Duration::from_secs(5));
}

#[test]
fn a_bus_that_cannot_be_reached_is_tried_again_after_a_rest() {
    let mut scene = Scene::new(false);
    scene.world.borrow_mut().unreachable = true;

    scene.request(Request::Listen { port: PORT });

    assert_eq!(scene.world.borrow().connects, 1);
    scene.world.borrow_mut().unreachable = false;
    recovers(&mut scene, false);
}

#[test]
fn when_the_bus_goes_away_the_service_is_registered_again_and_connections_stay() {
    let mut scene = Scene::serving(false);
    let (mut phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);

    scene.world.borrow_mut().bus = None;
    scene.quiet();

    recovers(&mut scene, false);
    // 已交来的连接不经总线：仍可往来。
    phone.write_all(b"still here").expect("可以写入");
    assert_eq!(reports(&mut scene).len(), 1);
    assert_eq!(scene.channel.links(), 1);
}

#[test]
fn when_bluetoothd_restarts_or_withdraws_the_registration_it_is_made_again() {
    // `bluetoothd` 退出或重新启动。
    let mut scene = Scene::serving(false);
    let bus = "org.freedesktop.DBus";
    scene.bus(|far| far.renames(bus, "org.bluez", DAEMON, ""));
    scene.quiet();
    assert!(scene.bus(Bus::closed));
    recovers(&mut scene, false);

    // 其他名称的变化与此无关。
    scene.bus(|far| far.renames(bus, "org.example", "", ":1.50"));
    scene.quiet();
    assert!(!scene.bus(Bus::closed));

    // 不是总线发出的同名信号不作处理。
    scene.bus(|far| far.renames(":1.50", "org.bluez", DAEMON, ""));
    scene.quiet();
    assert!(!scene.bus(Bus::closed));

    // 总线发出的其他信号不作处理，即使内容的形式相同。
    let (path, other) = ("/org/freedesktop/DBus", ("org.bluez", DAEMON, ""));
    scene.bus(|far| far.emits_from(bus, path, bus, "NameRetained", &other));
    scene.quiet();
    assert!(!scene.bus(Bus::closed));

    // `bluetoothd` 撤销登记：答复之后重新登记。
    scene.bus(|bus| bus.calls(SERVED, PROFILE, "Release", &()));
    scene.quiet();
    assert_eq!(scene.receives().message_type(), Type::MethodReturn);
    recovers(&mut scene, false);
}

/// 列出对象的应答：三台设备，只有 [`IPHONE`] 已配对且提供手机一侧的服务。
fn devices(
    extra: &[&str],
) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>> {
    let device = |paired: bool, services: &[&str]| {
        let services: Vec<String> = services.iter().map(|uuid| uuid.to_string()).collect();
        let paired = OwnedVariant::try_from(Variant::from(paired)).expect("可以取得所有权");
        let services = OwnedVariant::try_from(Variant::from(services)).expect("可以取得所有权");
        let properties = HashMap::from([
            ("Paired".to_string(), paired),
            ("UUIDs".to_string(), services),
        ]);
        HashMap::from([("org.bluez.Device1".to_string(), properties)])
    };
    let path = |text: &str| OwnedObjectPath::try_from(text).expect("路径合乎格式");
    // 手机一侧服务的写法为大写：标识不区分大小写。
    let upper = PHONE.to_uppercase();
    let mut objects = HashMap::from([
        (path(IPHONE), device(true, &[ACCESSORY, &upper])),
        (path("/org/bluez/hci0/dev_BB"), device(false, &[PHONE])),
        (path("/org/bluez/hci0/dev_CC"), device(true, &[ACCESSORY])),
        (path("/org/bluez/hci0"), HashMap::new()),
    ]);
    for more in extra {
        objects.insert(path(more), device(true, &[PHONE]));
    }
    objects
}

/// 端口列出对象；`bluetoothd` 以 `objects` 应答。给出端口随后要求连接的设备。
fn lists(scene: &mut Scene, extra: &[&str]) -> Message {
    scene.quiet();
    let listing = scene.receives();
    assert_eq!(
        target(&listing),
        (
            "/".to_string(),
            "org.freedesktop.DBus.ObjectManager".to_string(),
            "GetManagedObjects".to_string()
        )
    );
    let reply = Message::method_return(&listing.header()).sender(DAEMON);
    let reply = reply.build(&(devices(extra),)).expect("可以构造应答");
    scene.bus(|bus| bus.sends(&reply));
    scene.quiet();
    scene.receives()
}

#[test]
fn a_phone_that_does_not_come_is_dialed_on_its_side_of_the_channel() {
    let mut scene = Scene::serving(true);
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
    scene.pass(DIAL_AFTER - Duration::from_millis(1));
    scene.quiet();
    scene.bus(Bus::hears_nothing);
    scene.pass(Duration::from_millis(1));

    // 只有已配对且提供手机一侧服务的设备被要求连接。
    let dialing = lists(&mut scene, &[]);
    assert_eq!(
        target(&dialing),
        (
            IPHONE.to_string(),
            "org.bluez.Device1".to_string(),
            "ConnectProfile".to_string()
        )
    );
    let service: String = dialing.body().deserialize().expect("服务是文字");
    assert_eq!(service, PHONE);
    assert_eq!(scene.recalled_in(), Some(DIAL));

    // 没有成功：隔一段时间再来，间隔逐次加长，直至最后一项。
    scene.refuses(&dialing);
    scene.quiet();
    for wait in [
        DIAL_AGAIN[0],
        DIAL_AGAIN[1],
        DIAL_AGAIN[2],
        DIAL_AGAIN[3],
        DIAL_AGAIN[3],
    ] {
        assert_eq!(scene.recalled_in(), Some(wait));
        scene.pass(wait);
        let again = lists(&mut scene, &[]);
        scene.refuses(&again);
        scene.quiet();
    }
    assert_eq!(DIAL_AFTER, Duration::from_secs(3));
    assert_eq!(DIAL_AGAIN.map(|wait| wait.as_secs()), [3, 6, 12, 30],);
}

#[test]
fn once_the_dialed_phone_s_connection_is_handed_over_dialing_stops_until_it_is_gone() {
    /// 要求连接的调用如何得到应答。
    #[derive(Clone, Copy, PartialEq)]
    enum Answered {
        /// `bluetoothd` 把建立的连接交给手机一侧服务的对象之后，才应答要求连接的调用。
        After,
        /// 应答先于连接到达。
        Before,
        /// 手机自行在配件一侧的服务上建立了连接，要求连接的调用其后被拒绝。
        RefusedAfter,
    }
    for answered in [Answered::After, Answered::Before, Answered::RefusedAfter] {
        let mut scene = Scene::serving(true);
        scene.pass(DIAL_AFTER);
        let dialing = lists(&mut scene, &[]);
        if answered == Answered::Before {
            scene.answers(&dialing);
        }
        let object = match answered {
            Answered::RefusedAfter => SERVED,
            _ => DIALED,
        };
        let (phone, answer) = scene.hands(object, IPHONE);
        assert_eq!(answer.message_type(), Type::MethodReturn);
        match answered {
            Answered::After => scene.answers(&dialing),
            Answered::Before => {}
            Answered::RefusedAfter => {
                scene.refuses(&dialing);
                scene.quiet();
            }
        }
        assert_eq!(reports(&mut scene), [accepted(1)]);
        assert_eq!(scene.recalled_in(), None, "有连接时不再连接手机");
        scene.pass(Duration::from_secs(120));
        scene.quiet();
        scene.bus(Bus::hears_nothing);

        // 连接断开之后重新计时，间隔自第一项取起。
        drop(phone);
        assert_eq!(reports(&mut scene), [closed(1)]);
        assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
        scene.pass(DIAL_AFTER);
        let again = lists(&mut scene, &[]);
        scene.refuses(&again);
        scene.quiet();
        assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[0]));
    }
}

#[test]
fn a_listing_answered_after_a_connection_was_handed_over_starts_no_dial() {
    let mut scene = Scene::serving(true);
    scene.pass(DIAL_AFTER);
    scene.quiet();
    let listing = scene.receives();
    assert_eq!(target(&listing).2, "GetManagedObjects");

    // 列出对象的应答到达之前，手机自行建立的连接已经交来。
    let (_phone, _) = scene.hands(SERVED, IPHONE);
    let reply = Message::method_return(&listing.header()).sender(DAEMON);
    let reply = reply.build(&(devices(&[]),)).expect("可以构造应答");
    scene.bus(|bus| bus.sends(&reply));

    assert_eq!(reports(&mut scene), [accepted(1)]);
    scene.bus(Bus::hears_nothing);
    assert_eq!(scene.recalled_in(), None, "有连接时不再连接手机");
}

#[test]
fn a_dial_that_bluetoothd_accepts_but_that_brings_no_connection_is_made_again() {
    let mut scene = Scene::serving(true);
    scene.pass(DIAL_AFTER);
    let dialing = lists(&mut scene, &[]);

    scene.answers(&dialing);

    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[0]));
    // 要求连接之后迟迟没有应答的同样如此。
    scene.pass(DIAL_AGAIN[0]);
    let _unanswered = lists(&mut scene, &[]);
    scene.pass(DIAL - Duration::from_millis(1));
    scene.quiet();
    scene.pass(Duration::from_millis(1));
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[1]));
    assert!(!scene.bus(Bus::closed), "与总线的连接仍然可用");
    assert_eq!(DIAL, Duration::from_secs(30));
}

#[test]
fn several_phones_are_dialed_in_turn_and_none_is_dialed_when_there_is_none() {
    let mut scene = Scene::serving(true);
    let other = "/org/bluez/hci0/dev_DD";
    let mut dialed = Vec::new();
    for wait in [DIAL_AFTER, DIAL_AGAIN[0], DIAL_AGAIN[1]] {
        scene.pass(wait);
        let dialing = lists(&mut scene, &[other]);
        dialed.push(target(&dialing).0);
        scene.refuses(&dialing);
        scene.quiet();
    }
    assert_eq!(dialed, [IPHONE, other, IPHONE]);

    // 没有可连接的设备：稍后再列出。
    scene.pass(DIAL_AGAIN[2]);
    scene.quiet();
    let listing = scene.receives();
    let nothing: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>> =
        HashMap::new();
    let reply = Message::method_return(&listing.header()).sender(DAEMON);
    let reply = reply.build(&(nothing,)).expect("可以构造应答");
    scene.bus(|bus| bus.sends(&reply));
    scene.quiet();
    scene.bus(Bus::hears_nothing);
    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[3]));
}

#[test]
fn bytes_the_phone_is_slow_to_read_are_kept_and_arrive_whole_and_in_order() {
    let mut scene = Scene::serving(false);
    let (mut phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);
    // 状态机有取之不尽的数据：每次给满。手机不读取时，套接字写满之后端口不再索取。
    let mut given = 0usize;
    let mut supply = |_: ConnId, budget: usize, out: &mut Segments| {
        let chunk: Vec<u8> = (given..given + budget).map(|at| (at % 251) as u8).collect();
        given += budget;
        out.push(Bytes::from(chunk));
    };
    let mut pulls = 0;
    while scene.channel.pull(&mut supply) {
        pulls += 1;
        assert!(pulls < 10_000, "套接字应当写满");
    }
    assert!(
        !scene.channel.pull(&mut supply),
        "上一次的字节尚未写完时不再索取"
    );
    let taken = given;

    // 手机读走全部：端口把留下的字节写完，各字节依次到达。
    phone.set_nonblocking(true).expect("可以改为不阻塞");
    let mut arrived = Vec::new();
    let mut scratch = [0u8; 65_536];
    let mut idle = 0;
    while arrived.len() < taken && idle < 1000 {
        match phone.read(&mut scratch) {
            Ok(len) => arrived.extend_from_slice(&scratch[..len]),
            Err(_) => {
                idle += 1;
                scene
                    .channel
                    .pull(&mut |_: ConnId, _: usize, _: &mut Segments| {});
            }
        }
    }
    assert_eq!(arrived.len(), taken);
    assert!(arrived
        .iter()
        .enumerate()
        .all(|(at, byte)| *byte == (at % 251) as u8));
    assert_eq!(BUDGET, 16 * 1024);
}

#[test]
fn a_connection_that_fails_while_writing_is_reported_closed() {
    let mut scene = Scene::serving(false);
    let (phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);
    drop(phone);

    let mut supply = |_: ConnId, _: usize, out: &mut Segments| out.push(Bytes::from_static(b"x"));
    scene.channel.pull(&mut supply);
    scene.channel.pull(&mut supply);

    // 写入失败时即不再保留，不待读取时才发现。
    assert_eq!(scene.channel.links(), 0);
    assert_eq!(reports(&mut scene), [closed(1)]);
}

#[test]
fn after_a_connection_fails_while_writing_the_phone_is_dialed_as_after_any_other_loss() {
    let mut scene = Scene::serving(true);
    let (phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);
    assert_eq!(scene.recalled_in(), None, "有连接时不连接手机");
    drop(phone);

    // 状态机有待发送的字节：连接的失效在写入时发现，先于读取。
    let mut supply = |_: ConnId, _: usize, out: &mut Segments| out.push(Bytes::from_static(b"x"));
    scene.channel.pull(&mut supply);
    scene.channel.pull(&mut supply);
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER), "写入失败时即约定");
    assert_eq!(reports(&mut scene), [closed(1)]);

    // 其间没有连接失效的拉取不改变约定的时刻。
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
    let soon = Duration::from_secs(1);
    scene.pass(soon);
    scene.channel.pull(&mut supply);
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER - soon));

    // 到约定的时刻，由本机连接手机一侧的服务。
    scene.pass(DIAL_AFTER - soon);
    let dialing = lists(&mut scene, &[]);
    scene.answers(&dialing);
}

#[test]
fn an_outbound_connection_cannot_be_made_and_unlistening_withdraws_the_registration() {
    let mut scene = Scene::serving(true);
    let (mut phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);

    let to = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1);
    let request = ConnectRequest(4);
    scene.request(Request::Connect { request, to });
    assert_eq!(reports(&mut scene), [Notice::ConnectFailed { request }]);

    // 另一个端口的撤销与此无关。
    scene.request(Request::Unlisten { port: PORT + 1 });
    assert!(!scene.bus(Bus::closed));
    scene.request(Request::Unlisten { port: PORT });
    assert!(scene.bus(Bus::closed));
    assert_eq!(scene.recalled_in(), None);
    scene.pass(Duration::from_secs(60));
    scene.quiet();
    assert_eq!(scene.world.borrow().connects, 1, "不再登记");
    // 已交来的连接不受影响。
    phone.write_all(b"still here").expect("可以写入");
    assert_eq!(reports(&mut scene).len(), 1);

    // 再次要求监听时重新登记。
    scene.request(Request::Listen { port: PORT });
    assert_eq!(scene.world.borrow().connects, 2);
    scene.registers(true);
}

#[test]
fn a_listing_that_fails_or_cannot_be_read_or_never_comes_is_asked_for_again_later() {
    let mut scene = Scene::serving(true);
    scene.pass(DIAL_AFTER);

    // 列出对象被拒绝。
    scene.quiet();
    let listing = scene.receives();
    scene.refuses(&listing);
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[0]));

    // 应答的内容不是对象的列表。
    scene.pass(DIAL_AGAIN[0]);
    scene.quiet();
    let listing = scene.receives();
    let reply = Message::method_return(&listing.header()).sender(DAEMON);
    let reply = reply.build(&("unexpected",)).expect("可以构造应答");
    scene.bus(|bus| bus.sends(&reply));
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[1]));

    // 迟迟没有应答：与总线的连接仍然保留。
    scene.pass(DIAL_AGAIN[1]);
    scene.quiet();
    scene.receives();
    scene.pass(REPLY);
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(DIAL_AGAIN[2]));
    assert!(!scene.bus(Bus::closed));
}

#[test]
fn messages_that_answer_nothing_asked_and_signals_about_other_things_are_ignored() {
    let mut scene = Scene::serving(false);

    // 序号不属于任何一条调用的应答。
    let stray = Message::method_call("/", "Stray")
        .build(&())
        .expect("可以构造调用");
    let reply = Message::method_return(&stray.header()).sender(DAEMON);
    let reply = reply.build(&()).expect("可以构造应答");
    scene.bus(|bus| bus.sends(&reply));
    // 与 `bluetoothd` 的去留无关的信号。
    scene.bus(|bus| bus.emits("/", "org.example", "Happened", &("org.bluez", "", "")));
    scene.bus(|bus| bus.emits("/", "org.example", "Other", &(7u32,)));

    scene.quiet();

    assert!(!scene.bus(Bus::closed));
    assert_eq!(scene.recalled_in(), None);
}

#[test]
fn a_bus_that_stops_reading_is_given_up_when_a_call_or_an_answer_cannot_be_written() {
    // 总线不再读取：答复无法写入。
    let mut scene = Scene::new(false);
    scene.request(Request::Listen { port: PORT });
    scene.greets();
    scene.receives();
    let call = scene.receives();
    scene.answers(&call);
    // 以大量调用占满套接字：端口的答复因此无法写入。
    let before = scene.world.borrow().connects;
    for _ in 0..20_000 {
        let device = ObjectPath::try_from(IPHONE).expect("路径合乎格式");
        let content = (device,);
        let sent = scene.bus(|bus| {
            bus.0.set_nonblocking(true).expect("可以改为不阻塞");
            let call = Message::method_call(SERVED, "RequestDisconnection").interface(PROFILE);
            let call = call.sender(DAEMON).build(&content).expect("可以构造调用");
            let sent = bus.0.write(call.data().bytes()).is_ok();
            bus.0.set_nonblocking(false).expect("可以改回阻塞");
            sent
        });
        if !sent || scene.world.borrow().connects > before {
            break;
        }
        scene.poll();
        if scene.recalled_in() == Some(REST) {
            break;
        }
    }

    assert_eq!(
        scene.recalled_in(),
        Some(REST),
        "无法写入之后放弃与总线的连接"
    );
}

#[test]
fn a_bus_that_stops_reading_is_given_up_when_a_call_cannot_be_written() {
    let mut scene = Scene::serving(true);

    // 总线不再读取：列出对象的调用逐条留在套接字中，直至无法写入。
    let mut gave_up = false;
    for _ in 0..40_000 {
        let wait = scene.recalled_in().expect("有约定的时刻");
        if wait == REST {
            gave_up = true;
            break;
        }
        scene.pass(wait);
        scene.poll();
    }

    assert!(gave_up, "无法写入之后放弃与总线的连接，稍后重新登记");
}

#[test]
fn while_the_registration_is_being_made_again_the_phone_is_not_dialed() {
    let mut scene = Scene::serving(true);
    let (phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);
    // 有连接时与总线的连接中断：到下一次尝试之前只有该时刻待办。
    scene.pass(Duration::from_secs(2));
    scene.world.borrow_mut().bus = None;
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(REST));

    // 连接在此期间断开：登记尚未完成，不连接手机。
    drop(phone);
    assert_eq!(reports(&mut scene), [closed(1)]);
    assert_eq!(scene.recalled_in(), Some(REST));
    scene.pass(REST);
    scene.quiet();
    scene.greets();
    let pending: Vec<Message> = (0..3).map(|_| scene.receives()).collect();
    scene.pass(DIAL_AFTER - REST + Duration::from_millis(1));
    scene.quiet();
    scene.bus(Bus::hears_nothing);

    // 两项服务之一得到应答时仍在等待另一项：约定的时刻是该调用的时限。
    scene.answers(&pending[0]);
    scene.answers(&pending[1]);
    scene.pass(Duration::from_secs(1));
    scene.quiet();
    assert_eq!(
        scene.recalled_in(),
        Some(REPLY - DIAL_AFTER + REST - Duration::from_millis(1001))
    );
    scene.answers(&pending[2]);
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
}

#[test]
fn a_registration_made_again_while_a_connection_is_kept_starts_no_dialing() {
    let mut scene = Scene::serving(true);
    let (_phone, _) = scene.hands(SERVED, IPHONE);
    reports(&mut scene);
    scene.world.borrow_mut().bus = None;
    scene.quiet();

    recovers(&mut scene, true);

    assert_eq!(scene.recalled_in(), None, "有连接时不连接手机");
    // 状态机关闭该连接之后才重新计时。
    scene.request(Request::Close { conn: ConnId(1) });
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
}

#[test]
fn of_several_things_due_the_earliest_is_asked_for_and_listening_twice_changes_nothing() {
    let mut scene = Scene::new(true);
    scene.request(Request::Listen { port: PORT });
    scene.greets();
    // 要求转来信号的调用一直没有应答；两项登记得到应答。
    let _matched = scene.receives();
    let first = scene.receives();
    let second = scene.receives();
    scene.answers(&first);
    scene.answers(&second);
    scene.pass(DIAL_AFTER);
    scene.quiet();
    assert_eq!(target(&scene.receives()).2, "GetManagedObjects");

    // 两条调用各有时限：取较早的一个。
    assert_eq!(scene.recalled_in(), Some(REPLY - DIAL_AFTER));

    // 再次要求监听：不重新连接总线。
    scene.request(Request::Listen { port: PORT });
    assert_eq!(scene.world.borrow().connects, 1);
    assert!(!scene.bus(Bus::closed));
}

#[test]
fn when_the_bus_goes_away_a_dial_that_was_due_is_dropped() {
    let mut scene = Scene::serving(true);
    scene.pass(DIAL_AFTER - Duration::from_secs(1));
    scene.quiet();
    assert_eq!(scene.recalled_in(), Some(Duration::from_secs(1)));

    scene.world.borrow_mut().bus = None;
    scene.quiet();

    // 只有下一次尝试的时刻待办：重新登记之后才重新计时。
    assert_eq!(scene.recalled_in(), Some(REST));
    recovers(&mut scene, true);
    assert_eq!(scene.recalled_in(), Some(DIAL_AFTER));
}

/// 端口接连由本机连接手机一侧的服务而没有成功时，依次要求连接的各台设备；可连接的另有 `other`。
fn dialed_in_turn(scene: &mut Scene, other: &str, waits: &[Duration]) -> Vec<String> {
    let mut dialed = Vec::new();
    for wait in waits {
        scene.pass(*wait);
        let dialing = lists(scene, &[other]);
        dialed.push(target(&dialing).0);
        scene.refuses(&dialing);
        scene.quiet();
    }
    dialed
}

#[test]
fn the_phone_that_connected_last_in_the_previous_run_is_dialed_first() {
    let other = "/org/bluez/hci0/dev_DD";
    let mut scene = Scene::new(true);
    let world = Rc::clone(&scene.world);
    scene.channel = Channel::new(Env(world), true).preferring(Some(other.to_string()));
    assert_eq!(scene.channel.last(), Some(other));
    scene.request(Request::Listen { port: PORT });
    scene.registers(true);
    let waits = [DIAL_AFTER, DIAL_AGAIN[0], DIAL_AGAIN[1]];
    assert_eq!(
        dialed_in_turn(&mut scene, other, &waits),
        [other, IPHONE, other]
    );

    // 该设备不在可连接的设备之列时没有作用。
    let mut scene = Scene::new(true);
    let world = Rc::clone(&scene.world);
    let gone = "/org/bluez/hci0/dev_EE".to_string();
    scene.channel = Channel::new(Env(world), true).preferring(Some(gone));
    scene.request(Request::Listen { port: PORT });
    scene.registers(true);
    assert_eq!(
        dialed_in_turn(&mut scene, other, &waits),
        [IPHONE, other, IPHONE]
    );
}

#[test]
fn the_phone_that_handed_over_a_connection_last_is_dialed_first_from_then_on() {
    let other = "/org/bluez/hci0/dev_DD";
    let mut scene = Scene::serving(true);
    assert_eq!(scene.channel.last(), None);
    // 第一次要求的是路径最先的一台；随后另一台接入。
    assert_eq!(dialed_in_turn(&mut scene, other, &[DIAL_AFTER]), [IPHONE]);
    let (phone, _) = scene.hands(SERVED, other);
    assert_eq!(scene.channel.last(), Some(other));
    reports(&mut scene);
    drop(phone);
    reports(&mut scene);
    // 连接断开之后重新自最先的一台起：最近接入的一台。
    let waits = [DIAL_AFTER, DIAL_AGAIN[0], DIAL_AGAIN[1]];
    assert_eq!(
        dialed_in_turn(&mut scene, other, &waits),
        [other, IPHONE, other]
    );
}
