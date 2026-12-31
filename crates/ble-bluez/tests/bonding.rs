//! 蓝牙配对的端口的场景。总线与 `bluetoothd` 由用例扮演，时刻由用例拨动。

mod support;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::Duration;

use ble_bluez::bonding::{Agent, Host, CAPABILITY, REPLY, REST};
use ble_bluez::channel::ACCESSORY;
use ble_bluez::dbus::Dbus;
use box_ports::Port;
use box_types::bonding::{Notice, Request};
use box_types::Instant;
use support::{bus, target, Bus, GUID};
use zbus::message::{Message, Type};
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

/// `bluetoothd` 在总线上的名称。
const DAEMON: &str = ":1.3";
const AGENT: &str = "/org/castlink/box/agent";
const AGENT_INTERFACE: &str = "org.bluez.Agent1";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
/// 本机的适配器。
const HCI0: &str = "/org/bluez/hci0";
/// 一部手机。
const IPHONE: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";

/// 没有已配对的设备的适配器成为可用时的两项报告。
const USABLE: [Notice; 2] = [Notice::Bonds(0), Notice::Usable(true)];

type Properties = HashMap<String, OwnedVariant>;
type Interfaces = HashMap<String, Properties>;
type Objects = HashMap<OwnedObjectPath, Interfaces>;

struct World {
    now: Instant,
    /// 最近一次建立的连接的总线一端。
    bus: Option<Bus>,
    /// 端口要求与总线建立连接的次数。
    connects: usize,
    /// 为真时无法与总线建立连接。
    unreachable: bool,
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
}

/// 一个场景：端口，以及它所处的环境。
struct Scene {
    agent: Agent<Env>,
    world: Rc<RefCell<World>>,
    /// 端口已交出而用例尚未核对的各项报告。
    held: Vec<Notice>,
}

fn path(text: &str) -> OwnedObjectPath {
    ObjectPath::try_from(text).expect("路径合乎格式").into()
}

fn properties(items: &[(&str, Variant<'static>)]) -> Properties {
    let owned = |(name, value): &(&str, Variant<'static>)| {
        let value = OwnedVariant::try_from(value.clone()).expect("可以持有");
        (name.to_string(), value)
    };
    items.iter().map(owned).collect()
}

/// `bluetoothd` 的对象：各个适配器及其是否上电。
fn adapters(listed: &[(&str, bool)]) -> Objects {
    let object = |(at, powered): &(&str, bool)| {
        let adapter = properties(&[("Powered", Variant::from(*powered))]);
        (path(at), HashMap::from([(ADAPTER.to_string(), adapter)]))
    };
    listed.iter().map(object).collect()
}

impl Scene {
    fn new() -> Scene {
        Scene::with(|agent| agent)
    }

    /// 端口由 `fitted` 设定之后的场景。
    fn with(fitted: impl FnOnce(Agent<Env>) -> Agent<Env>) -> Scene {
        let world = Rc::new(RefCell::new(World {
            now: Instant::from_origin(Duration::from_secs(100)),
            bus: None,
            connects: 0,
            unreachable: false,
            recalled: None,
        }));
        let agent = fitted(Agent::new(Env(Rc::clone(&world))));
        Scene {
            agent,
            world,
            held: Vec::new(),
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

    /// 询问端口，直到它没有可报告的；报告留待用例核对。
    fn turn(&mut self) {
        self.world.borrow_mut().recalled = None;
        while let Some(notice) = self.agent.poll() {
            self.held.push(notice);
        }
    }

    /// 取出至此的全部报告。
    fn reports(&mut self) -> Vec<Notice> {
        self.turn();
        std::mem::take(&mut self.held)
    }

    /// 上层提出一项要求。
    fn request(&mut self, request: Request) {
        self.world.borrow_mut().recalled = None;
        self.agent.request(request);
    }

    /// 以总线一端做一件事。
    fn bus<T>(&mut self, act: impl FnOnce(&mut Bus) -> T) -> T {
        let mut world = self.world.borrow_mut();
        act(world.bus.as_mut().expect("已与总线建立连接"))
    }

    /// 端口接下来发给总线的一条消息。
    fn receives(&mut self) -> Message {
        self.turn();
        self.bus(Bus::receives)
    }

    /// 端口此刻没有向总线发出内容。
    fn silent(&mut self) {
        self.turn();
        self.bus(Bus::hears_nothing);
    }

    /// `bluetoothd` 应答一条调用，内容为 `body`。
    fn returns<B>(&mut self, call: &Message, body: &B)
    where
        B: serde::Serialize + DynamicType,
    {
        let reply = Message::method_return(&call.header()).sender(DAEMON);
        let reply = reply.build(body).expect("可以构造应答");
        self.bus(|bus| bus.sends(&reply));
        self.turn();
    }

    /// `bluetoothd` 应答一条调用，没有内容。
    fn answers(&mut self, call: &Message) {
        self.returns(call, &());
    }

    /// `bluetoothd` 以出错应答一条调用。
    fn refuses(&mut self, call: &Message) {
        let reply = Message::error(&call.header(), "org.bluez.Error.Failed").sender(DAEMON);
        let reply = reply.build(&"no").expect("可以构造应答");
        self.bus(|bus| bus.sends(&reply));
        self.turn();
    }

    /// 名为 `sender` 的一方发出一条信号。
    fn signals<B>(&mut self, sender: &str, at: &str, interface: &str, member: &str, body: &B)
    where
        B: serde::Serialize + DynamicType,
    {
        let signal = Message::signal(at, interface, member).sender(sender);
        let signal = signal.build(body).expect("可以构造信号");
        self.bus(|bus| bus.sends(&signal));
        self.turn();
    }

    /// `bluetoothd` 报告 `at` 处的对象在 `interface` 上的属性有变化。
    fn changes(&mut self, at: &str, interface: &str, changed: &[(&str, Variant<'static>)]) {
        let body = (interface, properties(changed), Vec::<String>::new());
        self.signals(DAEMON, at, PROPERTIES, "PropertiesChanged", &body);
    }

    /// 名为 `sender` 的一方调用 `at` 处的对象。给出端口的答复。
    fn asks<B>(
        &mut self,
        sender: &str,
        at: &str,
        interface: &str,
        member: &str,
        body: &B,
    ) -> Message
    where
        B: serde::Serialize + DynamicType,
    {
        let call = Message::method_call(at, member)
            .interface(interface)
            .sender(sender);
        let call = call.build(body).expect("可以构造调用");
        self.bus(|bus| bus.sends(&call));
        self.receives()
    }

    /// `bluetoothd` 调用配对代理的一个方法。给出端口的答复。
    fn agent<B>(&mut self, member: &str, body: &B) -> Message
    where
        B: serde::Serialize + DynamicType,
    {
        self.asks(DAEMON, AGENT, AGENT_INTERFACE, member, body)
    }

    /// 完成握手与报到。端口此前发出的调用随后到达。
    fn greets(&mut self) {
        self.turn();
        self.bus(|bus| bus.hears(b"\0AUTH EXTERNAL\r\n"));
        self.bus(|bus| bus.says(format!("OK {GUID}\r\n").as_bytes()));
        self.turn();
        self.bus(|bus| bus.hears(b"BEGIN\r\n"));
        let hello = self.bus(Bus::receives);
        assert_eq!(target(&hello).2, "Hello");
        self.bus(|bus| bus.returns(&hello, &":1.7"));
        self.turn();
    }

    /// 完成握手、要求信号与登记，直至列出对象的调用到达。给出该调用。
    fn registers(&mut self) -> Message {
        self.greets();
        let matched: Vec<Message> = (0..3).map(|_| self.receives()).collect();
        let registered = self.receives();
        assert_eq!(target(&registered).2, "RegisterAgent");
        for call in &matched {
            self.answers(call);
        }
        self.answers(&registered);
        let defaulted = self.receives();
        assert_eq!(target(&defaulted).2, "RequestDefaultAgent");
        self.answers(&defaulted);
        let listed = self.receives();
        assert_eq!(target(&listed).2, "GetManagedObjects");
        listed
    }

    /// 端口接下来设置适配器的若干项属性：给出各项的名称与值，并逐条应答。
    fn sets(&mut self, count: usize) -> Vec<(String, Variant<'static>)> {
        let mut all = Vec::new();
        for _ in 0..count {
            let call = self.receives();
            assert_eq!(
                target(&call),
                (HCI0.to_string(), PROPERTIES.to_string(), "Set".to_string())
            );
            let body = call.body();
            let (interface, name, value): (String, String, OwnedVariant) =
                body.deserialize().expect("内容合乎签名");
            assert_eq!(interface, ADAPTER);
            all.push((name, Variant::from(value)));
            self.answers(&call);
        }
        all
    }

    /// 已登记、适配器已上电、配对窗口关闭的端口。报告的可用已取走。
    fn usable() -> Scene {
        let mut scene = Scene::new();
        let listed = scene.registers();
        scene.returns(&listed, &adapters(&[(HCI0, true)]));
        scene.sets(2);
        assert_eq!(scene.reports(), USABLE);
        scene
    }

    /// 配对窗口已开启的端口。
    fn open() -> Scene {
        let mut scene = Scene::usable();
        scene.request(Request::Open);
        scene.sets(4);
        scene
    }
}

fn off(name: &str) -> (String, Variant<'static>) {
    (name.to_string(), Variant::from(false))
}

fn on(name: &str) -> (String, Variant<'static>) {
    (name.to_string(), Variant::from(true))
}

fn unlimited(name: &str) -> (String, Variant<'static>) {
    (name.to_string(), Variant::from(0u32))
}

/// 答复是否为没有内容的成功应答；不是时给出出错应答的名称。
fn outcome(reply: &Message) -> Result<(), String> {
    match reply.message_type() {
        Type::MethodReturn => Ok(()),
        _ => {
            let header = reply.header();
            let name = header.error_name().map(|name| name.to_string());
            Err(name.unwrap_or_default())
        }
    }
}

fn rejected() -> Result<(), String> {
    Err("org.bluez.Error.Rejected".to_string())
}

#[test]
fn it_asks_for_the_signals_it_needs_and_registers_an_agent_as_the_default_one() {
    let mut scene = Scene::new();
    assert_eq!(scene.world.borrow().connects, 0, "第一次被询问时才开始");
    scene.greets();
    assert_eq!(scene.world.borrow().connects, 1);

    let rules: Vec<String> = (0..3)
        .map(|_| {
            let call = scene.receives();
            assert_eq!(target(&call).2, "AddMatch");
            call.body().deserialize().expect("规则是文字")
        })
        .collect();
    assert!(
        rules[0].contains("member='NameOwnerChanged'") && rules[0].contains("arg0='org.bluez'")
    );
    assert!(rules[1].contains("sender='org.bluez'") && rules[1].contains("PropertiesChanged"));
    assert!(rules[2].contains("sender='org.bluez'") && rules[2].contains("ObjectManager"));

    let registered = scene.receives();
    assert_eq!(
        target(&registered),
        (
            "/org/bluez".to_string(),
            "org.bluez.AgentManager1".to_string(),
            "RegisterAgent".to_string()
        )
    );
    let (object, capability): (OwnedObjectPath, String) =
        registered.body().deserialize().expect("内容合乎签名");
    assert_eq!((object.as_str(), capability.as_str()), (AGENT, CAPABILITY));
    assert_eq!(CAPABILITY, "DisplayYesNo");
    assert_eq!(scene.recalled_in(), Some(REPLY), "应答之前有时限");

    // 登记得到应答之后才要求成为默认的代理；此后列出对象。
    scene.silent();
    scene.answers(&registered);
    let defaulted = scene.receives();
    assert_eq!(target(&defaulted).2, "RequestDefaultAgent");
    let (object,): (OwnedObjectPath,) = defaulted.body().deserialize().expect("内容合乎签名");
    assert_eq!(object.as_str(), AGENT);
    scene.silent();
    scene.answers(&defaulted);
    let listed = scene.receives();
    assert_eq!(
        target(&listed),
        (
            "/".to_string(),
            MANAGER.to_string(),
            "GetManagedObjects".to_string()
        )
    );
    assert_eq!(scene.reports(), [], "适配器尚未取得：不报告可用");
}

#[test]
fn with_a_powered_adapter_it_becomes_usable_and_first_closes_a_window_left_open() {
    let mut scene = Scene::new();
    let listed = scene.registers();
    // 有两个适配器时取路径最小的一个。
    scene.returns(
        &listed,
        &adapters(&[("/org/bluez/hci1", true), (HCI0, true)]),
    );

    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    assert_eq!(scene.reports(), USABLE);
    scene.silent();
    assert_eq!(scene.recalled_in(), None, "没有待办的事");
}

#[test]
fn a_port_given_a_name_gives_it_to_the_adapter_each_time_it_becomes_usable() {
    let mut scene = Scene::with(|agent| agent.named("前排的屏"));
    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[(HCI0, true)]));

    // 名称在前，其后按窗口关闭设置适配器。
    let named = ("Alias".to_string(), Variant::from("前排的屏"));
    let closed = [named, off("Discoverable"), off("Pairable")];
    assert_eq!(scene.sets(3), closed);
    assert_eq!(scene.reports(), USABLE);

    // 开启与关闭配对窗口时不再设置名称。
    scene.request(Request::Open);
    assert_eq!(scene.sets(4).len(), 4);
    scene.request(Request::Close);
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    scene.silent();

    // 适配器断电之后重新上电：再次设置。
    scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(false))]);
    scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(true))]);
    assert_eq!(scene.sets(3), closed);
}

#[test]
fn a_name_the_adapter_does_not_take_leaves_the_port_usable() {
    let mut scene = Scene::with(|agent| agent.named("前排的屏"));
    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[(HCI0, true)]));

    // 适配器不接受给出的名称：其后的设置不受影响，端口可用，与总线的连接没有重新建立。
    let named = scene.receives();
    scene.refuses(&named);
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    assert_eq!(scene.reports(), USABLE);
    assert_eq!(scene.world.borrow().connects, 1);

    // 配对窗口同样可以开启。
    scene.request(Request::Open);
    assert_eq!(scene.sets(4).len(), 4);
    assert_eq!(scene.reports(), []);
}

#[test]
fn opening_the_window_makes_the_adapter_discoverable_and_pairable_without_a_time_limit() {
    let mut scene = Scene::usable();

    scene.request(Request::Open);

    assert_eq!(
        scene.sets(4),
        [
            unlimited("DiscoverableTimeout"),
            unlimited("PairableTimeout"),
            on("Pairable"),
            on("Discoverable"),
        ]
    );
    assert_eq!(scene.reports(), []);

    scene.request(Request::Close);
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    scene.silent();
}

#[test]
fn a_pairing_is_confirmed_only_while_the_window_is_open() {
    let device = path(IPHONE);
    let mut scene = Scene::usable();
    let confirm = (device.clone(), 123_456u32);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        rejected()
    );
    assert_eq!(
        outcome(&scene.agent("RequestAuthorization", &device)),
        rejected()
    );

    scene.request(Request::Open);
    scene.sets(4);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        Ok(())
    );
    assert_eq!(
        outcome(&scene.agent("RequestAuthorization", &device)),
        Ok(())
    );

    scene.request(Request::Close);
    scene.sets(2);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        rejected()
    );
    assert_eq!(scene.reports(), []);
}

#[test]
fn pairings_that_need_a_code_are_refused_and_only_the_accessory_service_is_allowed() {
    let device = path(IPHONE);
    for mut scene in [Scene::usable(), Scene::open()] {
        assert_eq!(outcome(&scene.agent("RequestPinCode", &device)), rejected());
        assert_eq!(outcome(&scene.agent("RequestPasskey", &device)), rejected());
        let shown = (device.clone(), 123_456u32, 0u16);
        assert_eq!(outcome(&scene.agent("DisplayPasskey", &shown)), rejected());
        let code = (device.clone(), "0000");
        assert_eq!(outcome(&scene.agent("DisplayPinCode", &code)), rejected());

        // 配件通道的服务予以准许，标识的写法不区分大小写；其他服务、内容不合签名的调用一律拒绝。
        for accessory in [ACCESSORY, "00000000-DECA-FADE-DECA-DEAFDECACAFF"] {
            let service = (device.clone(), accessory);
            assert_eq!(outcome(&scene.agent("AuthorizeService", &service)), Ok(()));
        }
        let hands_free = (device.clone(), "0000111e-0000-1000-8000-00805f9b34fb");
        assert_eq!(
            outcome(&scene.agent("AuthorizeService", &hands_free)),
            rejected()
        );
        assert_eq!(
            outcome(&scene.agent("AuthorizeService", &device)),
            rejected()
        );
        assert_eq!(outcome(&scene.agent("Cancel", &())), Ok(()));
        assert_eq!(
            outcome(&scene.agent("Dance", &())),
            Err("org.freedesktop.DBus.Error.UnknownMethod".to_string())
        );
        assert_eq!(scene.reports(), []);
    }
}

#[test]
fn only_bluetoothd_may_call_the_agent() {
    let device = path(IPHONE);
    let confirm = (device, 123_456u32);
    let mut scene = Scene::open();

    // 另一方的调用、对其他对象的调用、对其他接口的调用：一律拒绝。
    let stranger = scene.asks(
        ":1.9",
        AGENT,
        AGENT_INTERFACE,
        "RequestConfirmation",
        &confirm,
    );
    assert_eq!(outcome(&stranger), rejected());
    let elsewhere = "/org/castlink/box/other";
    let misplaced = scene.asks(
        DAEMON,
        elsewhere,
        AGENT_INTERFACE,
        "RequestConfirmation",
        &confirm,
    );
    assert_eq!(outcome(&misplaced), rejected());
    let other = scene.asks(
        DAEMON,
        AGENT,
        "org.bluez.Profile1",
        "RequestConfirmation",
        &confirm,
    );
    assert_eq!(outcome(&other), rejected());

    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        Ok(())
    );
}

#[test]
fn a_device_that_becomes_paired_is_reported_by_its_name() {
    let mut scene = Scene::open();

    scene.changes(IPHONE, DEVICE, &[("Paired", Variant::from(true))]);
    let asked = scene.receives();
    assert_eq!(
        target(&asked),
        (
            IPHONE.to_string(),
            PROPERTIES.to_string(),
            "Get".to_string()
        )
    );
    let (interface, name): (String, String) = asked.body().deserialize().expect("内容合乎签名");
    assert_eq!((interface.as_str(), name.as_str()), (DEVICE, "Alias"));
    assert_eq!(scene.reports(), [], "名称取得之后才报告");

    scene.returns(&asked, &Variant::from("某人的手机"));
    let bonded = Notice::Bonded {
        name: "某人的手机".to_string(),
    };
    assert_eq!(scene.reports(), [bonded]);
    scene.silent();
}

#[test]
fn a_paired_device_whose_name_cannot_be_had_is_reported_by_its_address() {
    let by_address = Notice::Bonded {
        name: "AA:BB:CC:DD:EE:FF".to_string(),
    };
    // 取名称的调用被拒绝；名称为空；名称不是文字。
    for answer in 0..3 {
        let mut scene = Scene::open();
        scene.changes(IPHONE, DEVICE, &[("Paired", Variant::from(true))]);
        let asked = scene.receives();
        match answer {
            0 => scene.refuses(&asked),
            1 => scene.returns(&asked, &Variant::from("")),
            _ => scene.returns(&asked, &Variant::from(7u32)),
        }
        assert_eq!(
            scene.reports(),
            std::slice::from_ref(&by_address),
            "第 {answer} 种"
        );
        // 被拒绝的只是取名称的调用：与总线的连接仍在。
        assert_eq!(scene.world.borrow().connects, 1);
    }
}

#[test]
fn other_changes_of_properties_report_nothing() {
    let mut scene = Scene::open();

    // 设备不再处于已配对的状态；设备的其他属性；属于其他接口的同名属性。
    scene.changes(IPHONE, DEVICE, &[("Paired", Variant::from(false))]);
    scene.changes(IPHONE, DEVICE, &[("Connected", Variant::from(true))]);
    scene.changes(
        IPHONE,
        "org.bluez.Battery1",
        &[("Paired", Variant::from(true))],
    );
    // 另一个适配器断电。
    scene.changes(
        "/org/bluez/hci1",
        ADAPTER,
        &[("Powered", Variant::from(false))],
    );
    // 不是 `bluetoothd` 发出的信号。
    let forged = (
        DEVICE,
        properties(&[("Paired", Variant::from(true))]),
        Vec::<String>::new(),
    );
    scene.signals(":1.9", IPHONE, PROPERTIES, "PropertiesChanged", &forged);

    scene.silent();
    assert_eq!(scene.reports(), []);
}

#[test]
fn an_adapter_that_loses_power_makes_it_unusable_and_closes_the_window() {
    let device = path(IPHONE);
    let mut scene = Scene::open();

    scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(false))]);
    assert_eq!(scene.reports(), [Notice::Usable(false)]);
    scene.silent();

    // 不可用期间窗口是关闭的：配对不予确认，上层的要求无从办理。
    let confirm = (device, 123_456u32);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        rejected()
    );
    scene.request(Request::Open);
    scene.silent();

    // 重新上电：可用，窗口仍是关闭的，适配器按此设置。
    scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(true))]);
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    assert_eq!(scene.reports(), USABLE);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        rejected()
    );
}

#[test]
fn an_adapter_that_is_absent_or_unpowered_at_first_is_waited_for() {
    // 没有适配器：它出现之后重新列出对象。
    let mut scene = Scene::new();
    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[]));
    assert_eq!(scene.reports(), []);
    scene.silent();
    assert_eq!(scene.recalled_in(), None, "不定时查看：等待信号");

    let adapter = properties(&[("Powered", Variant::from(true))]);
    let added = (path(HCI0), HashMap::from([(ADAPTER.to_string(), adapter)]));
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let listed = scene.receives();
    assert_eq!(target(&listed).2, "GetManagedObjects");
    scene.returns(&listed, &adapters(&[(HCI0, true)]));
    scene.sets(2);
    assert_eq!(scene.reports(), USABLE);

    // 有适配器而没有上电：要求它上电，上电之后可用。要求被拒绝时等待它上电，并不重新开始。
    for granted in [true, false] {
        let mut scene = Scene::new();
        let listed = scene.registers();
        scene.returns(&listed, &adapters(&[(HCI0, false)]));
        if granted {
            assert_eq!(scene.sets(1), [on("Powered")]);
        } else {
            let power = scene.receives();
            scene.refuses(&power);
        }
        scene.silent();
        assert_eq!(scene.reports(), []);
        assert_eq!(scene.recalled_in(), None);
        assert_eq!(scene.world.borrow().connects, 1);

        scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(true))]);
        assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
        assert_eq!(scene.reports(), USABLE);
    }
}

#[test]
fn an_adapter_that_goes_away_makes_it_unusable_and_another_takes_its_place() {
    let mut scene = Scene::usable();

    // 其他对象出现或消失：不重新列出。
    let device = properties(&[("Paired", Variant::from(false))]);
    let added = (path(IPHONE), HashMap::from([(DEVICE.to_string(), device)]));
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let removed = (path(IPHONE), vec![DEVICE.to_string()]);
    scene.signals(DAEMON, "/", MANAGER, "InterfacesRemoved", &removed);
    scene.silent();

    let removed = (path(HCI0), vec![ADAPTER.to_string()]);
    scene.signals(DAEMON, "/", MANAGER, "InterfacesRemoved", &removed);
    let listed = scene.receives();
    assert_eq!(target(&listed).2, "GetManagedObjects");
    scene.returns(&listed, &adapters(&[]));
    assert_eq!(scene.reports(), [Notice::Usable(false)]);

    // 另一个适配器出现：以它为准。
    let adapter = properties(&[("Powered", Variant::from(true))]);
    let added = (
        path("/org/bluez/hci1"),
        HashMap::from([(ADAPTER.to_string(), adapter)]),
    );
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let listed = scene.receives();
    scene.returns(&listed, &adapters(&[("/org/bluez/hci1", true)]));
    let set = scene.receives();
    assert_eq!(target(&set).0, "/org/bluez/hci1");
}

#[test]
fn an_adapter_in_use_is_kept_when_another_with_a_smaller_path_appears() {
    let mut scene = Scene::new();
    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[("/org/bluez/hci1", true)]));
    let first = scene.receives();
    assert_eq!(target(&first).0, "/org/bluez/hci1");
    scene.answers(&first);
    let second = scene.receives();
    scene.answers(&second);
    assert_eq!(scene.reports(), USABLE);

    let adapter = properties(&[("Powered", Variant::from(true))]);
    let added = (path(HCI0), HashMap::from([(ADAPTER.to_string(), adapter)]));
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let listed = scene.receives();
    scene.returns(
        &listed,
        &adapters(&[(HCI0, true), ("/org/bluez/hci1", true)]),
    );
    assert_eq!(scene.reports(), []);

    scene.request(Request::Open);
    let set = scene.receives();
    assert_eq!(target(&set).0, "/org/bluez/hci1", "沿用此前的适配器");
}

/// 端口放弃了与总线的连接：此刻没有连接，经过 [`REST`] 重新开始。
fn rests(scene: &mut Scene, connects: usize) {
    scene.turn();
    assert!(scene.bus(Bus::closed), "与总线的连接已放弃");
    assert_eq!(scene.recalled_in(), Some(REST));
    assert_eq!(scene.world.borrow().connects, connects);
    scene.pass(REST - Duration::from_millis(1));
    scene.turn();
    assert_eq!(scene.world.borrow().connects, connects);
    scene.pass(Duration::from_millis(1));
    scene.turn();
    assert_eq!(scene.world.borrow().connects, connects + 1);
}

#[test]
fn a_call_that_is_refused_while_starting_is_followed_by_a_fresh_start() {
    // 依次是：要求信号的三条、登记、要求成为默认的代理、列出对象。
    for refused in 0..6 {
        let mut scene = Scene::new();
        scene.greets();
        let mut calls: Vec<Message> = (0..4).map(|_| scene.receives()).collect();
        if refused >= 4 {
            for call in &calls {
                scene.answers(call);
            }
            calls.push(scene.receives());
        }
        if refused == 5 {
            let defaulted = &calls[4];
            scene.answers(&defaulted.clone());
            calls.push(scene.receives());
        }
        scene.refuses(&calls[refused].clone());

        rests(&mut scene, 1);
        assert_eq!(scene.reports(), [], "第 {refused} 条：此前不曾可用");
    }
}

#[test]
fn a_setting_the_adapter_refuses_is_followed_by_a_fresh_start() {
    let mut scene = Scene::usable();
    scene.request(Request::Open);
    let set = scene.receives();

    scene.refuses(&set);

    assert_eq!(scene.reports(), [Notice::Usable(false)]);
    rests(&mut scene, 1);
}

#[test]
fn a_call_that_gets_no_answer_in_time_is_followed_by_a_fresh_start() {
    let mut scene = Scene::usable();
    scene.request(Request::Open);
    scene.receives();
    assert_eq!(scene.recalled_in(), Some(REPLY));

    scene.pass(REPLY - Duration::from_millis(1));
    assert_eq!(scene.reports(), []);
    scene.pass(Duration::from_millis(1));

    assert_eq!(scene.reports(), [Notice::Usable(false)]);
    rests(&mut scene, 1);
    assert_eq!(
        (REPLY, REST),
        (Duration::from_secs(5), Duration::from_secs(2))
    );
}

#[test]
fn bluetoothd_leaving_or_withdrawing_the_agent_is_followed_by_a_fresh_start() {
    // `bluetoothd` 退出；`bluetoothd` 撤销登记；总线关闭连接。
    for trouble in 0..3 {
        let mut scene = Scene::open();
        match trouble {
            0 => {
                let changed = ("org.bluez", DAEMON, "");
                let bus = "org.freedesktop.DBus";
                scene.signals(
                    bus,
                    "/org/freedesktop/DBus",
                    bus,
                    "NameOwnerChanged",
                    &changed,
                );
            }
            1 => assert_eq!(outcome(&scene.agent("Release", &())), Ok(())),
            _ => {
                scene.world.borrow_mut().bus = None;
                let (_, theirs) = UnixStream::pair().expect("可以建立一对相连的套接字");
                scene.turn();
                scene.world.borrow_mut().bus = Some(bus(theirs));
            }
        }

        assert_eq!(scene.reports(), [Notice::Usable(false)], "第 {trouble} 种");
        rests(&mut scene, 1);
    }
}

#[test]
fn another_name_changing_hands_is_none_of_its_business() {
    let mut scene = Scene::usable();
    let bus = "org.freedesktop.DBus";

    let changed = ("org.example", ":1.5", "");
    let from = "/org/freedesktop/DBus";
    scene.signals(bus, from, bus, "NameOwnerChanged", &changed);
    // 不是总线发出的。
    let forged = ("org.bluez", DAEMON, "");
    scene.signals(":1.9", from, bus, "NameOwnerChanged", &forged);

    scene.silent();
    assert_eq!(scene.reports(), []);
    assert_eq!(scene.world.borrow().connects, 1);
}

#[test]
fn adapters_that_come_and_go_are_listed_once_and_only_after_the_registration() {
    let adapter = || properties(&[("Powered", Variant::from(true))]);
    let added = |at: &str| (path(at), HashMap::from([(ADAPTER.to_string(), adapter())]));

    // 登记已得到应答、尚未成为默认的代理：适配器出现的信号不引起列出，登记完成之后才列出。
    let mut scene = Scene::new();
    scene.greets();
    let calls: Vec<Message> = (0..4).map(|_| scene.receives()).collect();
    for call in &calls {
        scene.answers(call);
    }
    let defaulted = scene.receives();
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added(HCI0));
    scene.silent();
    scene.answers(&defaulted);
    let listed = scene.receives();
    assert_eq!(target(&listed).2, "GetManagedObjects");

    // 已有一条列出的调用尚未应答：其间的信号不再引起一条。
    let mut scene = Scene::usable();
    let first = added("/org/bluez/hci1");
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &first);
    let second = added("/org/bluez/hci2");
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &second);
    let listed = scene.receives();
    assert_eq!(target(&listed).2, "GetManagedObjects");
    scene.silent();
}

#[test]
fn a_bus_that_cannot_be_reached_is_tried_again_after_a_rest() {
    let mut scene = Scene::new();
    scene.world.borrow_mut().unreachable = true;

    scene.turn();
    assert_eq!(scene.world.borrow().connects, 1);
    assert_eq!(scene.recalled_in(), Some(REST));
    scene.pass(REST);
    scene.turn();
    assert_eq!(scene.world.borrow().connects, 2);

    scene.world.borrow_mut().unreachable = false;
    scene.pass(REST);
    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[(HCI0, true)]));
    scene.sets(2);
    assert_eq!(scene.reports(), USABLE);
}

#[test]
fn after_a_fresh_start_the_window_is_closed_until_it_is_opened_again() {
    let device = path(IPHONE);
    let mut scene = Scene::open();
    assert_eq!(outcome(&scene.agent("Release", &())), Ok(()));
    assert_eq!(scene.reports(), [Notice::Usable(false)]);
    scene.pass(REST);

    let listed = scene.registers();
    scene.returns(&listed, &adapters(&[(HCI0, true)]));
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    assert_eq!(scene.reports(), USABLE);
    let confirm = (device, 123_456u32);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        rejected()
    );

    scene.request(Request::Open);
    scene.sets(4);
    assert_eq!(
        outcome(&scene.agent("RequestConfirmation", &confirm)),
        Ok(())
    );
}

#[test]
fn calls_made_to_the_agent_before_its_registration_is_answered_are_refused() {
    let device = path(IPHONE);
    let mut scene = Scene::new();
    scene.greets();
    for _ in 0..4 {
        scene.receives();
    }

    // 登记尚未得到应答：尚不知道 `bluetoothd` 在总线上的名称。
    let service = (device, ACCESSORY);
    assert_eq!(
        outcome(&scene.agent("AuthorizeService", &service)),
        rejected()
    );
}

#[test]
fn requests_made_while_it_is_unusable_are_not_acted_on() {
    let mut scene = Scene::new();
    let listed = scene.registers();

    scene.request(Request::Open);
    scene.request(Request::Close);
    scene.silent();

    // 此后成为可用：窗口是关闭的。
    scene.returns(&listed, &adapters(&[(HCI0, true)]));
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
}

#[test]
fn it_has_nothing_to_send() {
    struct Nothing;
    impl box_types::Supply<core::convert::Infallible> for Nothing {
        fn pull(
            &mut self,
            lane: core::convert::Infallible,
            _budget: usize,
            _out: &mut box_types::Segments,
        ) {
            match lane {}
        }
    }
    let mut scene = Scene::usable();

    assert!(!scene.agent.pull(&mut Nothing));
}

/// 一个上电的适配器 `hci0`，及各台设备与其是否已配对。
fn paired(devices: &[(&str, bool)]) -> Objects {
    let mut objects = adapters(&[(HCI0, true)]);
    for (at, paired) in devices {
        let device = properties(&[("Paired", Variant::from(*paired))]);
        objects.insert(path(at), HashMap::from([(DEVICE.to_string(), device)]));
    }
    objects
}

/// 一条移除设备的调用：所在的适配器与要移除的设备。
fn removed(call: &Message) -> (String, String) {
    let (at, interface, member) = target(call);
    assert_eq!(
        (interface.as_str(), member.as_str()),
        (ADAPTER, "RemoveDevice")
    );
    let body = call.body();
    let device: OwnedObjectPath = body.deserialize().expect("内容合乎签名");
    (at, device.to_string())
}

#[test]
fn asked_to_forget_it_removes_the_paired_devices_of_its_adapter_once() {
    const OTHER: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
    const UNPAIRED: &str = "/org/bluez/hci0/dev_77_88_99_AA_BB_CC";
    const ELSEWHERE: &str = "/org/bluez/hci01/dev_AA_BB_CC_DD_EE_FF";
    let listed_devices = [
        (IPHONE, true),
        (UNPAIRED, false),
        (OTHER, true),
        (ELSEWHERE, true),
    ];

    let mut scene = Scene::with(Agent::forgetting);
    let listed = scene.registers();
    scene.returns(&listed, &paired(&listed_devices));

    // 所用的适配器上已配对的设备各移除一次，没有配对的与其他适配器上的不动。
    let first = scene.receives();
    let second = scene.receives();
    assert_eq!(removed(&first), (HCI0.to_string(), OTHER.to_string()));
    assert_eq!(removed(&second), (HCI0.to_string(), IPHONE.to_string()));
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    // 已配对的设备正被移除：报告的台数是零。
    assert_eq!(scene.reports(), USABLE);

    // 移除不成：配对照常可用，不再重试。
    scene.refuses(&first);
    scene.answers(&second);
    scene.silent();
    assert_eq!(scene.reports(), []);

    // 适配器再次出现时不再移除。
    let adapter = properties(&[("Powered", Variant::from(true))]);
    let added = (path(HCI0), HashMap::from([(ADAPTER.to_string(), adapter)]));
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let again = scene.receives();
    assert_eq!(target(&again).2, "GetManagedObjects");
    scene.returns(&again, &paired(&listed_devices));
    scene.silent();
}

#[test]
fn asked_to_forget_it_waits_for_an_adapter() {
    let mut scene = Scene::with(Agent::forgetting);
    let listed = scene.registers();
    scene.returns(&listed, &Objects::new());
    scene.silent();

    let adapter = properties(&[("Powered", Variant::from(true))]);
    let added = (path(HCI0), HashMap::from([(ADAPTER.to_string(), adapter)]));
    scene.signals(DAEMON, "/", MANAGER, "InterfacesAdded", &added);
    let again = scene.receives();
    scene.returns(&again, &paired(&[(IPHONE, true)]));
    let call = scene.receives();
    assert_eq!(removed(&call), (HCI0.to_string(), IPHONE.to_string()));
    scene.sets(2);
}

#[test]
fn not_asked_to_forget_it_leaves_the_paired_devices() {
    let mut scene = Scene::new();
    let listed = scene.registers();
    scene.returns(&listed, &paired(&[(IPHONE, true)]));
    assert_eq!(scene.sets(2), [off("Discoverable"), off("Pairable")]);
    scene.silent();
}

#[test]
fn becoming_usable_it_first_reports_how_many_devices_are_paired_on_its_adapter() {
    const OTHER: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
    const UNPAIRED: &str = "/org/bluez/hci0/dev_77_88_99_AA_BB_CC";
    const ELSEWHERE: &str = "/org/bluez/hci01/dev_AA_BB_CC_DD_EE_FF";
    let usable = |kept: usize| [Notice::Bonds(kept), Notice::Usable(true)];

    // 只计所用的适配器上已配对的设备：没有配对的与其他适配器上的不计。
    let mut scene = Scene::new();
    let listed = scene.registers();
    let devices = [
        (IPHONE, true),
        (UNPAIRED, false),
        (OTHER, true),
        (ELSEWHERE, true),
    ];
    scene.returns(&listed, &paired(&devices));
    scene.sets(2);
    assert_eq!(scene.reports(), usable(2));

    // 重新开始之后按新列出的对象报告。
    let vanished = ("org.bluez", DAEMON, "");
    let bus = "org.freedesktop.DBus";
    scene.signals(
        bus,
        "/org/freedesktop/DBus",
        bus,
        "NameOwnerChanged",
        &vanished,
    );
    assert_eq!(scene.reports(), [Notice::Usable(false)]);
    scene.pass(REST);
    let listed = scene.registers();
    scene.returns(&listed, &paired(&[(UNPAIRED, false), (ELSEWHERE, true)]));
    scene.sets(2);
    assert_eq!(scene.reports(), usable(0));

    // 列出对象时适配器尚未上电：上电之后报告的是当时列出的台数。
    let mut scene = Scene::new();
    let listed = scene.registers();
    let mut objects = paired(&[(IPHONE, true)]);
    let unpowered = properties(&[("Powered", Variant::from(false))]);
    objects.insert(
        path(HCI0),
        HashMap::from([(ADAPTER.to_string(), unpowered)]),
    );
    scene.returns(&listed, &objects);
    assert_eq!(scene.sets(1), [on("Powered")]);
    assert_eq!(scene.reports(), []);
    scene.changes(HCI0, ADAPTER, &[("Powered", Variant::from(true))]);
    scene.sets(2);
    assert_eq!(scene.reports(), usable(1));
}
