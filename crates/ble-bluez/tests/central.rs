//! BlueZ 上中心一侧的后端的场景。总线与 `bluetoothd` 由用例扮演：经一对相连的套接字读出后端发出的调用，
//! 给出应答与信号；时刻由用例拨动。两端在同一个线程中交替进行，没有等待。

mod support;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ble_bluez::central::{Bluez, Host, GATT, LINGER, LINK, REPLY, RESCAN, RESOLVE, REST, SHUN};
use ble_bluez::dbus::Dbus;
use ble_central::{Backend, Event};
use box_types::attribute::central::Ending;
use box_types::attribute::{Characteristic, Uuid, MAX_VALUE};
use bytes::{Bytes, BytesMut};
use support::{bus, target, Bus, GUID};
use zbus::message::Message;
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BEARER: &str = "org.bluez.Bearer.LE1";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const GATT_SERVICE: &str = "org.bluez.GattService1";
const GATT_CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

const HCI0: &str = "/org/bluez/hci0";
const PHONE: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
const OFFERED: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66/service0010";
const NOTIFYING: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66/service0010/char0011";
const WRITABLE: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66/service0010/char0014";

const SERVICE: Uuid = Uuid(0x0000_ffe0_0000_1000_8000_0080_5f9b_34fb);
const NOTIFY: Uuid = Uuid(0x0000_ffe1_0000_1000_8000_0080_5f9b_34fb);
const WRITE: Uuid = Uuid(0x0000_ffe2_0000_1000_8000_0080_5f9b_34fb);
const SERVICE_TEXT: &str = "0000ffe0-0000-1000-8000-00805f9b34fb";
const NOTIFY_TEXT: &str = "0000ffe1-0000-1000-8000-00805f9b34fb";
const WRITE_TEXT: &str = "0000ffe2-0000-1000-8000-00805f9b34fb";
const OTHER_TEXT: &str = "0000180f-0000-1000-8000-00805f9b34fb";

const SIGNALS: &str = "type='signal',sender='org.bluez'";
const OWNER: &str = "type='signal',sender='org.freedesktop.DBus',\
                     interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez'";

type Props = Vec<(&'static str, Variant<'static>)>;
type Table = HashMap<String, Variant<'static>>;

/// 用例掌握的环境。
struct World {
    now: Instant,
    /// 最近一次建立的连接的总线一端。
    bus: Option<Bus>,
    /// 后端要求与总线建立连接的次数。
    connects: usize,
    /// 为真时无法与总线建立连接。
    unreachable: bool,
    /// 后端在最近一次被询问时要求的再次询问的时刻。
    recalled: Option<Instant>,
}

struct Env(Rc<RefCell<World>>);

impl Host for Env {
    fn connect(&mut self) -> io::Result<Dbus> {
        let mut world = self.0.borrow_mut();
        world.connects += 1;
        if world.unreachable {
            return Err(io::Error::from(io::ErrorKind::ConnectionRefused));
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

/// 一组对象及其接口与属性，即列出对象的应答。
#[derive(Default)]
struct Tree(HashMap<OwnedObjectPath, HashMap<String, Table>>);

impl Tree {
    /// 加上 `path` 处对象的一个接口。
    fn with(mut self, path: &str, interface: &str, props: Props) -> Self {
        self.0
            .entry(owned(path))
            .or_default()
            .insert(interface.to_string(), table(props));
        self
    }
}

fn owned(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path.to_string()).expect("路径合乎写法")
}

fn table(props: Props) -> Table {
    props
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

/// 字符串数组的值。
fn list(items: &[&str]) -> Variant<'static> {
    let items: Vec<String> = items.iter().map(|item| item.to_string()).collect();
    Variant::from(items)
}

/// 对象路径的值。
fn at(path: &str) -> Variant<'static> {
    Variant::ObjectPath(ObjectPath::try_from(path.to_string()).expect("路径合乎写法"))
}

/// 字符串的值。
fn word(text: &str) -> Variant<'static> {
    Variant::from(text.to_string())
}

/// 网卡的属性。
fn adapter(powered: bool) -> Props {
    vec![("Powered", powered.into()), ("Discovering", false.into())]
}

/// 设备的属性：所提供的服务，收到其广播的信号强度，是否已连接，服务是否解析完成。
fn device(uuids: &[&str], strength: Option<i16>, connected: bool, resolved: bool) -> Props {
    let mut props = vec![
        ("Adapter", at(HCI0)),
        ("UUIDs", list(uuids)),
        ("Connected", connected.into()),
        ("ServicesResolved", resolved.into()),
    ];
    props.extend(strength.map(|strength| ("RSSI", strength.into())));
    props
}

/// 一台正在广播所查找服务的设备。
fn advertising() -> Props {
    device(&[SERVICE_TEXT], Some(-60), false, false)
}

/// 特征的属性。
fn characteristic(uuid: &str, service: &str, flags: &[&str], unit: Option<u16>) -> Props {
    let mut props = vec![
        ("UUID", word(uuid)),
        ("Service", at(service)),
        ("Flags", list(flags)),
    ];
    props.extend(unit.map(|unit| ("MTU", unit.into())));
    props
}

/// 只有一块已上电的网卡。
fn bare() -> Tree {
    Tree::default().with(HCI0, ADAPTER, adapter(true))
}

/// 另有一台已连接的设备，服务是否解析完成由 `resolved` 给出。
fn linked(resolved: bool) -> Tree {
    bare().with(PHONE, DEVICE, device(&[SERVICE_TEXT], None, true, resolved))
}

/// 设备的服务已解析完成：所查找的服务之下有一条可订阅的特征与一条可写入的特征，传输单元为 `unit`。
fn resolved(unit: Option<u16>) -> Tree {
    linked(true)
        .with(OFFERED, GATT_SERVICE, vec![("UUID", word(SERVICE_TEXT))])
        .with(
            NOTIFYING,
            GATT_CHARACTERISTIC,
            characteristic(NOTIFY_TEXT, OFFERED, &["notify"], unit),
        )
        .with(
            WRITABLE,
            GATT_CHARACTERISTIC,
            characteristic(WRITE_TEXT, OFFERED, &["write"], unit),
        )
}

/// 上述两条特征。
fn both() -> Vec<Characteristic> {
    vec![
        Characteristic {
            uuid: NOTIFY,
            notifies: true,
            writes: false,
        },
        Characteristic {
            uuid: WRITE,
            notifies: false,
            writes: true,
        },
    ]
}

/// 值中的各个字符串。
fn strings(value: &OwnedVariant) -> Vec<String> {
    match &**value {
        Variant::Array(items) => items
            .inner()
            .iter()
            .map(|item| match item {
                Variant::Str(text) => text.to_string(),
                other => panic!("不是字符串：{other:?}"),
            })
            .collect(),
        Variant::Str(text) => vec![text.to_string()],
        other => panic!("不是字符串或字符串数组：{other:?}"),
    }
}

/// 一个后端，连同用例掌握的环境。
struct Rig {
    backend: Bluez<Env>,
    world: Rc<RefCell<World>>,
}

impl Rig {
    /// 尚未要求连接的后端。
    fn new() -> Rig {
        let world = Rc::new(RefCell::new(World {
            now: Instant::now(),
            bus: None,
            connects: 0,
            unreachable: false,
            recalled: None,
        }));
        Rig {
            backend: Bluez::new(Env(world.clone())),
            world,
        }
    }

    /// 询问后端一次。
    fn poll(&mut self) -> Option<Event> {
        self.world.borrow_mut().recalled = None;
        self.backend.poll()
    }

    /// 后端此刻没有事可报。
    fn quiet(&mut self) {
        assert_eq!(self.poll(), None);
    }

    /// 时间过去 `time`。
    fn pass(&mut self, time: Duration) {
        self.world.borrow_mut().now += time;
    }

    /// 后端在最近一次被询问时要求再次询问的时刻，以距此刻的时长计。
    fn recalled(&self) -> Option<Duration> {
        let world = self.world.borrow();
        world.recalled.map(|at| at.duration_since(world.now))
    }

    /// 后端要求与总线建立连接的次数。
    fn connects(&self) -> usize {
        self.world.borrow().connects
    }

    /// 在总线一端行事。
    fn bus<T>(&self, act: impl FnOnce(&mut Bus) -> T) -> T {
        let mut world = self.world.borrow_mut();
        act(world.bus.as_mut().expect("后端应当已与总线建立连接"))
    }

    /// 总线一端关闭连接。
    fn hangs_up(&mut self) {
        self.world.borrow_mut().bus = None;
    }

    /// 后端接下来发出的调用是对 `path` 处对象的 `interface` 接口的 `member`。
    fn expects(&mut self, path: &str, interface: &str, member: &str) -> Message {
        let call = self.bus(Bus::receives);
        let expected = (path.to_string(), interface.to_string(), member.to_string());
        assert_eq!(target(&call), expected);
        call
    }

    /// 后端此刻没有发出调用。
    fn silent(&mut self) {
        self.bus(Bus::hears_nothing);
    }

    /// 应答 `call`。
    fn returns<B: serde::Serialize + DynamicType>(&mut self, call: &Message, body: &B) {
        self.bus(|bus| bus.returns(call, body));
    }

    /// 以出错应答答复 `call`。
    fn refuses(&mut self, call: &Message, name: &str, text: &str) {
        self.bus(|bus| bus.refuses(call, name, text));
    }

    /// 一台设备出现。
    fn appears(&mut self, path: &str, props: Props) {
        let interfaces = HashMap::from([(DEVICE.to_string(), table(props))]);
        let body = (owned(path), interfaces);
        self.bus(|bus| bus.emits("/", MANAGER, "InterfacesAdded", &body));
    }

    /// `path` 处对象的若干接口不复存在。
    fn vanishes(&mut self, path: &str, interfaces: &[&str]) {
        let body = (owned(path), interfaces.to_vec());
        self.bus(|bus| bus.emits("/", MANAGER, "InterfacesRemoved", &body));
    }

    /// `path` 处对象的 `interface` 接口的属性有变化。
    fn changes(&mut self, path: &str, interface: &str, props: Props) {
        let body = (interface, table(props), Vec::<String>::new());
        self.bus(|bus| bus.emits(path, PROPERTIES, "PropertiesChanged", &body));
    }

    /// 总线告知名称 `name` 的持有者由 `old` 变为 `new`。
    fn owner(&mut self, name: &str, old: &str, new: &str) {
        let (path, interface) = ("/org/freedesktop/DBus", "org.freedesktop.DBus");
        self.bus(|bus| bus.emits(path, interface, "NameOwnerChanged", &(name, old, new)));
    }

    /// 完成握手，答复对信号的两项订阅；返回列出对象的调用。
    fn opens(&mut self) -> Message {
        self.bus(|bus| {
            bus.hears(b"\0AUTH EXTERNAL\r\n");
            bus.says(format!("OK {GUID}\r\n").as_bytes());
        });
        self.quiet();
        let hello = self.bus(|bus| {
            bus.hears(b"BEGIN\r\n");
            bus.receives()
        });
        self.returns(&hello, &":1.9");
        for rule in [SIGNALS, OWNER] {
            let (path, interface) = ("/org/freedesktop/DBus", "org.freedesktop.DBus");
            let call = self.expects(path, interface, "AddMatch");
            let asked: String = call.body().deserialize().expect("规则是一个字符串");
            assert_eq!(asked, rule);
            self.returns(&call, &());
        }
        self.expects("/", MANAGER, "GetManagedObjects")
    }

    /// 后端设定查找的条件并开始查找；返回这两条调用。
    fn starts(&mut self) -> (Message, Message) {
        let filter = self.expects(HCI0, ADAPTER, "SetDiscoveryFilter");
        let start = self.expects(HCI0, ADAPTER, "StartDiscovery");
        self.silent();
        (filter, start)
    }

    /// 已要求连接、对象已列出（只有一块网卡）、已发出开始查找的调用而尚未得到应答的后端。
    fn started() -> (Rig, Message, Message) {
        let mut rig = Rig::new();
        rig.backend.connect(SERVICE);
        let listing = rig.opens();
        rig.returns(&listing, &bare().0);
        rig.quiet();
        let (filter, start) = rig.starts();
        (rig, filter, start)
    }

    /// 正在查找的后端。
    fn scanning() -> Rig {
        let (mut rig, filter, start) = Rig::started();
        rig.returns(&filter, &());
        rig.returns(&start, &());
        rig.quiet();
        rig
    }

    /// 后端停止查找，并经低功耗与 `device` 建立连接；返回建立连接的调用。
    fn links(&mut self, device: &str) -> Message {
        self.expects(HCI0, ADAPTER, "StopDiscovery");
        let connect = self.expects(device, BEARER, "Connect");
        self.silent();
        connect
    }

    /// 正在与设备建立连接的后端，连同建立连接的调用。
    fn linking() -> (Rig, Message) {
        let mut rig = Rig::scanning();
        rig.appears(PHONE, advertising());
        rig.quiet();
        let connect = rig.links(PHONE);
        (rig, connect)
    }

    /// 连接已建立、已要求列出对象的后端，连同该调用。
    fn enumerating() -> (Rig, Message) {
        let (mut rig, connect) = Rig::linking();
        rig.returns(&connect, &());
        rig.quiet();
        let listing = rig.expects("/", MANAGER, "GetManagedObjects");
        rig.silent();
        (rig, listing)
    }

    /// 已连接的后端：传输单元为 185 字节。
    fn connected() -> Rig {
        let (mut rig, listing) = Rig::enumerating();
        rig.returns(&listing, &resolved(Some(185)).0);
        assert_eq!(
            rig.poll(),
            Some(Event::Connected {
                characteristics: both(),
                limit: 182,
            })
        );
        rig.quiet();
        rig.silent();
        rig
    }

    /// 本次尝试已被放弃而没有上报：间隔之后，后端在同一条连接上重新列出对象。返回该调用。
    fn retries(&mut self) -> Message {
        self.quiet();
        self.silent();
        assert_eq!(self.recalled(), Some(REST));
        let connects = self.connects();
        self.pass(REST - Duration::from_millis(1));
        self.quiet();
        self.silent();
        self.pass(Duration::from_millis(1));
        self.quiet();
        assert_eq!(self.connects(), connects);
        let listing = self.expects("/", MANAGER, "GetManagedObjects");
        self.silent();
        listing
    }

    /// 连接已结束：后端要求断开设备，此后没有事可报。
    fn ends(&mut self, ending: Ending) {
        assert_eq!(self.poll(), Some(Event::Ended(ending)));
        self.expects(PHONE, DEVICE, "Disconnect");
        self.quiet();
        self.silent();
    }
}

#[test]
fn finding_lists_the_objects_scans_for_the_service_links_and_reports_the_characteristics() {
    let mut rig = Rig::new();
    // 要求连接之前不与总线往来。
    rig.quiet();
    assert_eq!(rig.connects(), 0);
    assert_eq!(rig.recalled(), None);

    rig.backend.connect(SERVICE);
    assert_eq!(rig.connects(), 1);
    let listing = rig.opens();
    rig.silent();
    rig.quiet();
    assert_eq!(rig.recalled(), Some(REPLY));

    rig.returns(&listing, &bare().0);
    rig.quiet();
    let (filter, start) = rig.starts();
    let conditions: HashMap<String, OwnedVariant> =
        filter.body().deserialize().expect("条件是一张表");
    assert_eq!(conditions.len(), 2);
    assert_eq!(strings(&conditions["UUIDs"]), [SERVICE_TEXT]);
    assert_eq!(strings(&conditions["Transport"]), ["le"]);
    rig.returns(&filter, &());
    rig.returns(&start, &());
    rig.quiet();
    rig.silent();
    // 查找没有时限，只在持续一段时间之后重新开始。
    assert_eq!(rig.recalled(), Some(RESCAN));

    rig.appears(PHONE, advertising());
    rig.quiet();
    let connect = rig.links(PHONE);
    assert_eq!(rig.recalled(), Some(LINK));

    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.silent();
    assert_eq!(rig.recalled(), Some(REPLY));

    rig.returns(&listing, &resolved(Some(185)).0);
    assert_eq!(
        rig.poll(),
        Some(Event::Connected {
            characteristics: both(),
            limit: 182,
        })
    );
    rig.quiet();
    rig.silent();
    // 已连接而没有进行中的调用时，没有时限。
    assert_eq!(rig.recalled(), None);
    assert_eq!(rig.connects(), 1);
}

#[test]
fn the_characteristics_are_reported_once_the_services_are_resolved() {
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &linked(false).0);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(RESOLVE));

    // 与解析无关的变化不引起列出对象。
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-50i16).into())]);
    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", false.into())]);
    rig.quiet();
    rig.silent();

    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", true.into())]);
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &resolved(None).0);
    assert_eq!(
        rig.poll(),
        Some(Event::Connected {
            characteristics: both(),
            limit: 20,
        })
    );
}

#[test]
fn resolution_reported_before_the_link_is_answered_is_learned_from_the_listing() {
    let (mut rig, connect) = Rig::linking();
    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", true.into())]);
    rig.quiet();
    rig.silent();
    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &resolved(Some(185)).0);
    assert!(matches!(rig.poll(), Some(Event::Connected { .. })));
}

#[test]
fn the_limit_of_a_write_follows_the_transfer_unit() {
    for (unit, limit) in [
        (None, 20),
        (Some(23), 20),
        (Some(24), 21),
        (Some(185), 182),
        (Some(515), 512),
        (Some(517), 512),
        // 小于规范下限的传输单元不使上限低于默认值。
        (Some(2), 20),
    ] {
        let (mut rig, listing) = Rig::enumerating();
        rig.returns(&listing, &resolved(unit).0);
        let Some(Event::Connected {
            limit: reported, ..
        }) = rig.poll()
        else {
            panic!("应当报告已连接");
        };
        assert_eq!(reported, limit, "传输单元为 {unit:?}");
    }

    // 各条特征给出的传输单元不同时取最小的。
    let tree = resolved(Some(247)).with(
        WRITABLE,
        GATT_CHARACTERISTIC,
        characteristic(WRITE_TEXT, OFFERED, &["write"], Some(100)),
    );
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &tree.0);
    let Some(Event::Connected { limit, .. }) = rig.poll() else {
        panic!("应当报告已连接");
    };
    assert_eq!(limit, 97);
}

#[test]
fn only_the_characteristics_of_the_service_on_the_device_are_reported_with_what_each_allows() {
    // 路径排在所连接的设备之前的另一台设备。
    let elsewhere = "/org/bluez/hci0/dev_00_00_00_00_00_00";
    let tree = linked(true)
        .with(OFFERED, GATT_SERVICE, vec![("UUID", word(SERVICE_TEXT))])
        // 同一设备上的另一项服务及其特征。
        .with(
            &format!("{PHONE}/service0020"),
            GATT_SERVICE,
            vec![("UUID", word(OTHER_TEXT))],
        )
        .with(
            &format!("{PHONE}/service0020/char0021"),
            GATT_CHARACTERISTIC,
            characteristic(
                NOTIFY_TEXT,
                &format!("{PHONE}/service0020"),
                &["notify"],
                None,
            ),
        )
        // 另一台设备上的同一项服务及其特征。
        .with(
            &format!("{elsewhere}/service0010"),
            GATT_SERVICE,
            vec![("UUID", word(SERVICE_TEXT))],
        )
        .with(
            &format!("{elsewhere}/service0010/char0011"),
            GATT_CHARACTERISTIC,
            characteristic(
                NOTIFY_TEXT,
                &format!("{elsewhere}/service0010"),
                &["notify"],
                None,
            ),
        )
        // 所查找的服务之下：各种许可的特征，以及一条标识不合写法的。
        .with(
            &format!("{OFFERED}/char0011"),
            GATT_CHARACTERISTIC,
            characteristic(NOTIFY_TEXT, OFFERED, &["read", "indicate"], None),
        )
        .with(
            &format!("{OFFERED}/char0014"),
            GATT_CHARACTERISTIC,
            characteristic(WRITE_TEXT, OFFERED, &["write-without-response"], None),
        )
        .with(
            &format!("{OFFERED}/char0017"),
            GATT_CHARACTERISTIC,
            characteristic(OTHER_TEXT, OFFERED, &["read"], None),
        )
        .with(
            &format!("{OFFERED}/char001a"),
            GATT_CHARACTERISTIC,
            characteristic(SERVICE_TEXT, OFFERED, &["notify", "write"], None),
        )
        .with(
            &format!("{OFFERED}/char001d"),
            GATT_CHARACTERISTIC,
            characteristic("ffe9", OFFERED, &["notify"], None),
        );
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &tree.0);
    let allowed = |uuid, notifies, writes| Characteristic {
        uuid,
        notifies,
        writes,
    };
    assert_eq!(
        rig.poll(),
        Some(Event::Connected {
            characteristics: vec![
                allowed(NOTIFY, true, false),
                allowed(WRITE, false, true),
                allowed(
                    Uuid(0x0000_180f_0000_1000_8000_0080_5f9b_34fb),
                    false,
                    false
                ),
                allowed(SERVICE, true, true),
            ],
            limit: 20,
        })
    );
}

#[test]
fn a_device_present_when_the_objects_are_listed_is_linked_without_scanning() {
    let near = "/org/bluez/hci0/dev_22_22_22_22_22_22";
    let far = "/org/bluez/hci0/dev_33_33_33_33_33_33";
    let tied = "/org/bluez/hci0/dev_44_44_44_44_44_44";
    let cached = "/org/bluez/hci0/dev_55_55_55_55_55_55";
    let held = "/org/bluez/hci0/dev_66_66_66_66_66_66";
    let offering = |strength| device(&[SERVICE_TEXT], strength, false, false);
    let tree = || {
        bare()
            .with(far, DEVICE, offering(Some(-80)))
            .with(near, DEVICE, offering(Some(-50)))
            .with(tied, DEVICE, offering(Some(-50)))
            // 以往见过、此刻没有收到广播的设备。
            .with(cached, DEVICE, offering(None))
            // 信号更强而不提供所查找的服务的设备。
            .with(
                PHONE,
                DEVICE,
                device(&[OTHER_TEXT], Some(-20), false, false),
            )
    };

    // 取信号最强的；强度相同时取路径最小的。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(&listing, &tree().0);
    rig.quiet();
    rig.links(near);

    // 已连接的设备先于其余各台。
    let tree = tree().with(held, DEVICE, device(&[SERVICE_TEXT], None, true, true));
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(&listing, &tree.0);
    rig.quiet();
    rig.links(held);
}

#[test]
fn a_device_known_from_before_is_linked_only_once_it_is_heard() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let tree = bare().with(PHONE, DEVICE, device(&[SERVICE_TEXT], None, false, false));
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());

    // 与广播无关的变化不表示设备在场。
    rig.changes(PHONE, DEVICE, vec![("Trusted", true.into())]);
    rig.quiet();
    rig.silent();

    rig.changes(PHONE, DEVICE, vec![("RSSI", (-70i16).into())]);
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn a_device_is_linked_when_it_turns_out_to_offer_the_service() {
    let mut rig = Rig::scanning();
    rig.appears(PHONE, device(&[], Some(-60), false, false));
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-58i16).into())]);
    rig.changes(PHONE, DEVICE, vec![("UUIDs", list(&[OTHER_TEXT]))]);
    rig.quiet();
    rig.silent();

    rig.changes(
        PHONE,
        DEVICE,
        vec![("UUIDs", list(&[OTHER_TEXT, SERVICE_TEXT]))],
    );
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn a_device_that_no_longer_offers_the_service_is_not_linked() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let tree = bare().with(PHONE, DEVICE, device(&[SERVICE_TEXT], None, false, false));
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());

    rig.changes(PHONE, DEVICE, vec![("UUIDs", list(&[OTHER_TEXT]))]);
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-40i16).into())]);
    rig.quiet();
    rig.silent();

    // 再次提供该服务时与之连接。
    rig.changes(PHONE, DEVICE, vec![("UUIDs", list(&[SERVICE_TEXT]))]);
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn a_removed_device_is_forgotten() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let tree = bare().with(PHONE, DEVICE, device(&[SERVICE_TEXT], None, false, false));
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());

    rig.vanishes(PHONE, &[DEVICE]);
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-40i16).into())]);
    rig.quiet();
    rig.silent();
}

#[test]
fn devices_that_do_not_offer_the_service_or_belong_to_another_adapter_are_passed_over() {
    let mut rig = Rig::scanning();
    rig.appears(PHONE, device(&[OTHER_TEXT], Some(-30), false, false));
    rig.appears(
        "/org/bluez/hci1/dev_11_22_33_44_55_66",
        device(&[SERVICE_TEXT], Some(-30), false, false),
    );
    // 路径以网卡的路径开头而不在其下。
    rig.appears(
        "/org/bluez/hci01/dev_11_22_33_44_55_66",
        device(&[SERVICE_TEXT], Some(-30), false, false),
    );
    rig.quiet();
    rig.silent();
}

#[test]
fn the_identifier_of_a_service_is_read_in_either_case_and_only_in_the_standard_form() {
    let mut rig = Rig::scanning();
    for malformed in [
        "ffe0",
        "0000ffe0x0000-1000-8000-00805f9b34fb",
        "0000ffe0-0000-1000-8000-00805f9b34f",
        "0000ffe0-0000-1000-8000-00805f9b34fb0",
        "g000ffe0-0000-1000-8000-00805f9b34fb",
        "0000ffe00000-1000-8000-00805f9b34fb-",
        "",
    ] {
        rig.appears(PHONE, device(&[malformed], Some(-60), false, false));
        rig.quiet();
        rig.silent();
    }
    rig.appears(
        PHONE,
        device(
            &["0000FFE0-0000-1000-8000-00805F9B34FB"],
            Some(-60),
            false,
            false,
        ),
    );
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn no_more_devices_are_remembered_than_the_limit() {
    let mut tree = bare();
    let name = |index: usize| format!("/org/bluez/hci0/dev_00_00_00_00_00_{index:02}");
    for index in 0..33 {
        tree = tree.with(
            &name(index),
            DEVICE,
            device(&[SERVICE_TEXT], None, false, false),
        );
    }
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());

    // 按路径排列的前三十二台被记下，第三十三台没有。
    rig.changes(&name(32), DEVICE, vec![("RSSI", (-40i16).into())]);
    rig.quiet();
    rig.silent();
    // 记满之后，新得知提供服务的设备同样不被记下。
    rig.changes(&name(32), DEVICE, vec![("UUIDs", list(&[SERVICE_TEXT]))]);
    rig.quiet();
    rig.silent();
    rig.changes(&name(31), DEVICE, vec![("RSSI", (-40i16).into())]);
    rig.quiet();
    rig.links(&name(31));
}

#[test]
fn an_adapter_that_is_off_is_turned_on_before_scanning() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let tree = Tree::default()
        .with(HCI0, ADAPTER, adapter(false))
        // 网卡未上电时，此前记下的信号强度不作数。
        .with(PHONE, DEVICE, advertising());
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let power = rig.expects(HCI0, PROPERTIES, "Set");
    rig.silent();
    let (interface, name, value): (String, String, OwnedVariant) =
        power.body().deserialize().expect("接口、属性与值");
    assert_eq!((interface.as_str(), name.as_str()), (ADAPTER, "Powered"));
    assert!(matches!(&*value, Variant::Bool(true)));
    assert_eq!(rig.recalled(), Some(REPLY));

    rig.returns(&power, &());
    rig.quiet();
    rig.starts();

    // 无法上电时稍后再试。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(
        &listing,
        &Tree::default().with(HCI0, ADAPTER, adapter(false)).0,
    );
    rig.quiet();
    let power = rig.expects(HCI0, PROPERTIES, "Set");
    rig.refuses(&power, "org.bluez.Error.Failed", "rfkill");
    rig.retries();
}

#[test]
fn with_several_adapters_the_one_with_the_least_path_is_used() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let tree = Tree::default()
        .with("/org/bluez/hci1", ADAPTER, adapter(true))
        .with(HCI0, ADAPTER, adapter(true))
        .with(
            "/org/bluez/hci1/dev_11_22_33_44_55_66",
            DEVICE,
            advertising(),
        );
    rig.returns(&listing, &tree.0);
    rig.quiet();
    rig.starts();
}

#[test]
fn subscribing_starts_the_notifications_and_each_change_of_the_value_is_a_notification() {
    let mut rig = Rig::connected();
    // 订阅之前的值变化不上报。
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![9u8].into())],
    );
    rig.quiet();

    rig.backend.subscribe(NOTIFY);
    let start = rig.expects(NOTIFYING, GATT_CHARACTERISTIC, "StartNotify");
    rig.silent();
    rig.quiet();
    assert_eq!(rig.recalled(), Some(GATT));
    rig.returns(&start, &());
    assert_eq!(rig.poll(), Some(Event::Subscribed));
    rig.quiet();
    assert_eq!(rig.recalled(), None);

    let notified = |value: &[u8]| {
        Some(Event::Notified {
            characteristic: NOTIFY,
            value: BytesMut::from(value),
        })
    };
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![1u8, 2, 3].into())],
    );
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![0u8; MAX_VALUE].into())],
    );
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", Vec::<u8>::new().into())],
    );
    // 每次询问交出一件。
    assert_eq!(rig.poll(), notified(&[1, 2, 3]));
    assert_eq!(rig.poll(), notified(&[0; MAX_VALUE]));
    assert_eq!(rig.poll(), notified(&[]));
    rig.quiet();

    // 不是值的变化、不是字节的值、超过上限的值，以及没有订阅的特征的值变化，均不上报。
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Notifying", true.into())],
    );
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", word("文字"))],
    );
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", list(&["文字"]))],
    );
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![0u8; MAX_VALUE + 1].into())],
    );
    rig.changes(
        WRITABLE,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![7u8].into())],
    );
    rig.changes(NOTIFYING, DEVICE, vec![("Value", vec![7u8].into())]);
    rig.quiet();
    rig.silent();
}

#[test]
fn writing_sends_the_value_and_the_answer_is_the_receipt() {
    let mut rig = Rig::connected();
    rig.backend.write(WRITE, Bytes::from_static(b"hello"));
    let write = rig.expects(WRITABLE, GATT_CHARACTERISTIC, "WriteValue");
    rig.silent();
    let (value, options): (Vec<u8>, HashMap<String, OwnedVariant>) =
        write.body().deserialize().expect("值与选项");
    assert_eq!(value, b"hello");
    assert_eq!(options.len(), 1);
    // 特征允许由外设应答的写入时，以这种方式写入。
    assert_eq!(strings(&options["type"]), ["request"]);
    rig.quiet();
    assert_eq!(rig.recalled(), Some(GATT));

    rig.returns(&write, &());
    assert_eq!(rig.poll(), Some(Event::Written));
    rig.quiet();
    assert_eq!(rig.recalled(), None);
}

#[test]
fn a_characteristic_that_only_takes_unanswered_writes_is_written_that_way() {
    let tree = resolved(None).with(
        WRITABLE,
        GATT_CHARACTERISTIC,
        characteristic(WRITE_TEXT, OFFERED, &["write-without-response"], None),
    );
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &tree.0);
    assert!(matches!(rig.poll(), Some(Event::Connected { .. })));

    rig.backend.write(WRITE, Bytes::from_static(&[1, 2]));
    let write = rig.expects(WRITABLE, GATT_CHARACTERISTIC, "WriteValue");
    let (value, options): (Vec<u8>, HashMap<String, OwnedVariant>) =
        write.body().deserialize().expect("值与选项");
    assert_eq!(value, [1, 2]);
    assert_eq!(strings(&options["type"]), ["command"]);
    rig.returns(&write, &());
    assert_eq!(rig.poll(), Some(Event::Written));
}

#[test]
fn an_operation_the_characteristic_does_not_allow_ends_the_connection() {
    let unknown = Uuid(1);
    let attempts: [fn(&mut Rig, Uuid); 2] = [
        |rig, uuid| rig.backend.subscribe(uuid),
        |rig, uuid| rig.backend.write(uuid, Bytes::from_static(b"x")),
    ];
    // 没有这条特征；这条特征不可订阅；这条特征不可写入。
    for (attempt, uuid) in [
        (attempts[0], unknown),
        (attempts[1], unknown),
        (attempts[0], WRITE),
        (attempts[1], NOTIFY),
    ] {
        let mut rig = Rig::connected();
        attempt(&mut rig, uuid);
        rig.ends(Ending::Lost);
    }
}

#[test]
fn a_refused_operation_ends_the_connection_and_tells_whether_pairing_was_wanting() {
    for (name, text, ending) in [
        (
            "org.bluez.Error.Failed",
            "Operation failed with ATT error: 0x0e",
            Ending::Lost,
        ),
        (
            "org.bluez.Error.NotPermitted",
            "Write not permitted",
            Ending::Lost,
        ),
        ("org.bluez.Error.NotSupported", "", Ending::Lost),
        ("org.freedesktop.DBus.Error.UnknownObject", "", Ending::Lost),
        (
            "org.bluez.Error.NotPermitted",
            "Not paired",
            Ending::Unpaired,
        ),
        ("org.bluez.Error.NotAuthorized", "", Ending::Unpaired),
        ("org.bluez.Error.AuthenticationFailed", "", Ending::Unpaired),
        (
            "org.bluez.Error.AuthenticationCanceled",
            "",
            Ending::Unpaired,
        ),
        (
            "org.bluez.Error.AuthenticationRejected",
            "",
            Ending::Unpaired,
        ),
        (
            "org.bluez.Error.AuthenticationTimeout",
            "",
            Ending::Unpaired,
        ),
    ] {
        let mut rig = Rig::connected();
        rig.backend.subscribe(NOTIFY);
        let start = rig.expects(NOTIFYING, GATT_CHARACTERISTIC, "StartNotify");
        rig.refuses(&start, name, text);
        rig.ends(ending);

        let mut rig = Rig::connected();
        rig.backend.write(WRITE, Bytes::from_static(b"x"));
        let write = rig.expects(WRITABLE, GATT_CHARACTERISTIC, "WriteValue");
        rig.refuses(&write, name, text);
        rig.ends(ending);
    }
}

#[test]
fn an_operation_left_unanswered_ends_the_connection() {
    let mut rig = Rig::connected();
    rig.backend.subscribe(NOTIFY);
    rig.expects(NOTIFYING, GATT_CHARACTERISTIC, "StartNotify");
    rig.pass(GATT - Duration::from_millis(1));
    rig.quiet();
    assert_eq!(rig.recalled(), Some(Duration::from_millis(1)));
    rig.pass(Duration::from_millis(1));
    rig.ends(Ending::Lost);

    // 两项操作并行时，以先到的时限为准。
    let mut rig = Rig::connected();
    rig.backend.subscribe(NOTIFY);
    let start = rig.expects(NOTIFYING, GATT_CHARACTERISTIC, "StartNotify");
    rig.pass(Duration::from_secs(4));
    rig.backend.write(WRITE, Bytes::from_static(b"x"));
    rig.expects(WRITABLE, GATT_CHARACTERISTIC, "WriteValue");
    rig.quiet();
    assert_eq!(rig.recalled(), Some(GATT - Duration::from_secs(4)));
    // 先发出的一项得到应答之后，余下的是后一项的时限。
    rig.returns(&start, &());
    assert_eq!(rig.poll(), Some(Event::Subscribed));
    rig.quiet();
    assert_eq!(rig.recalled(), Some(GATT));
    rig.pass(GATT);
    rig.ends(Ending::Lost);
}

#[test]
fn the_loss_of_the_device_of_bluetoothd_or_of_the_bus_ends_the_connection() {
    // 设备断开。
    let mut rig = Rig::connected();
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.ends(Ending::Lost);

    // 设备不复存在。
    let mut rig = Rig::connected();
    rig.vanishes(PHONE, &[GATT_SERVICE, DEVICE]);
    rig.ends(Ending::Lost);

    // `bluetoothd` 退出。
    let mut rig = Rig::connected();
    rig.owner("org.bluez", ":1.5", "");
    rig.ends(Ending::Lost);

    // 总线关闭连接：无从要求断开设备，也没有连接可保留。
    let mut rig = Rig::connected();
    rig.hangs_up();
    assert_eq!(rig.poll(), Some(Event::Ended(Ending::Lost)));
    rig.quiet();
    assert_eq!(rig.recalled(), None);

    // 调用无法发出。
    let mut rig = Rig::connected();
    rig.hangs_up();
    rig.backend.subscribe(NOTIFY);
    assert_eq!(rig.poll(), Some(Event::Ended(Ending::Lost)));
    rig.quiet();

    // 要求断开时断开设备的调用无法发出：没有连接可保留。
    let mut rig = Rig::connected();
    rig.hangs_up();
    rig.backend.disconnect();
    rig.quiet();
    assert_eq!(rig.recalled(), None);
}

#[test]
fn what_does_not_concern_the_connection_does_not_end_it() {
    let mut rig = Rig::connected();
    let other = "/org/bluez/hci0/dev_AA_AA_AA_AA_AA_AA";
    rig.changes(other, DEVICE, vec![("Connected", false.into())]);
    rig.changes(PHONE, DEVICE, vec![("Connected", true.into())]);
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-60i16).into())]);
    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", false.into())]);
    rig.changes(HCI0, ADAPTER, vec![("Discovering", false.into())]);
    rig.changes(HCI0, ADAPTER, vec![("Powered", false.into())]);
    rig.appears(other, advertising());
    rig.vanishes(other, &[DEVICE]);
    rig.vanishes(PHONE, &[GATT_SERVICE]);
    rig.owner("org.bluez", "", ":1.6");
    rig.owner("org.example", ":1.7", "");
    rig.quiet();
    rig.silent();

    rig.backend.write(WRITE, Bytes::from_static(b"x"));
    let write = rig.expects(WRITABLE, GATT_CHARACTERISTIC, "WriteValue");
    rig.returns(&write, &());
    assert_eq!(rig.poll(), Some(Event::Written));
}

#[test]
fn messages_that_are_not_understood_are_passed_over() {
    let mut rig = Rig::scanning();
    rig.bus(|bus| {
        // 发给后端的调用，没有应答对象的应答，其他接口的信号。
        let call = Message::method_call("/", "Ping")
            .interface("org.freedesktop.DBus.Peer")
            .build(&())
            .expect("可以构造调用");
        bus.sends(&call);
        bus.returns(&call, &());
        bus.emits("/", "org.example.Thing", "Happened", &"x");
        bus.emits("/", MANAGER, "Unknown", &"x");
        // 内容与信号不符。
        bus.emits("/", MANAGER, "InterfacesAdded", &"x");
        bus.emits("/", MANAGER, "InterfacesRemoved", &7u32);
        bus.emits(PHONE, PROPERTIES, "PropertiesChanged", &("x", "y"));
        let (path, interface) = ("/org/freedesktop/DBus", "org.freedesktop.DBus");
        bus.emits(path, interface, "NameOwnerChanged", &"org.bluez");
        // 其他接口的属性变化；出现的对象不是设备。
        let other = (
            "org.bluez.Battery1",
            table(vec![("Percentage", 50u8.into())]),
            Vec::<String>::new(),
        );
        bus.emits(PHONE, PROPERTIES, "PropertiesChanged", &other);
        let media = HashMap::from([("org.bluez.MediaPlayer1".to_string(), Table::new())]);
        bus.emits("/", MANAGER, "InterfacesAdded", &(owned(PHONE), media));
    });
    rig.quiet();
    rig.silent();

    rig.appears(PHONE, advertising());
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn subscribing_and_writing_do_nothing_unless_connected() {
    let mut rig = Rig::new();
    rig.backend.subscribe(NOTIFY);
    rig.backend.write(WRITE, Bytes::from_static(b"x"));
    rig.backend.disconnect();
    rig.quiet();
    assert_eq!(rig.connects(), 0);

    let mut rig = Rig::scanning();
    rig.backend.subscribe(NOTIFY);
    rig.backend.write(WRITE, Bytes::from_static(b"x"));
    rig.quiet();
    rig.silent();
}

#[test]
fn a_bus_that_cannot_be_reached_is_tried_again_after_a_rest() {
    let mut rig = Rig::new();
    rig.world.borrow_mut().unreachable = true;
    rig.backend.connect(SERVICE);
    assert_eq!(rig.connects(), 1);
    rig.quiet();
    assert_eq!(rig.recalled(), Some(REST));

    rig.pass(REST - Duration::from_millis(1));
    rig.quiet();
    assert_eq!(rig.connects(), 1);
    rig.pass(Duration::from_millis(1));
    rig.quiet();
    assert_eq!(rig.connects(), 2);
    assert_eq!(rig.recalled(), Some(REST));

    rig.world.borrow_mut().unreachable = false;
    rig.pass(REST);
    rig.quiet();
    assert_eq!(rig.connects(), 3);
    let listing = rig.opens();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn a_bus_that_refuses_or_closes_is_replaced_by_a_new_connection_after_a_rest() {
    // 认证被拒绝。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    rig.bus(|bus| bus.says(b"REJECTED EXTERNAL\r\n"));
    rig.quiet();
    assert_eq!(rig.recalled(), Some(REST));
    rig.pass(REST);
    rig.quiet();
    assert_eq!(rig.connects(), 2);
    rig.opens();

    // 查找期间总线关闭连接。
    let mut rig = Rig::scanning();
    rig.hangs_up();
    rig.quiet();
    assert_eq!(rig.recalled(), Some(REST));
    rig.pass(REST);
    rig.quiet();
    assert_eq!(rig.connects(), 2);
    let listing = rig.opens();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();

    // 等待下一次尝试期间总线关闭连接：到时建立新的连接。
    let (mut rig, connect) = Rig::linking();
    rig.refuses(&connect, "org.bluez.Error.Failed", "");
    rig.quiet();
    rig.hangs_up();
    rig.quiet();
    assert_eq!(rig.recalled(), Some(REST));
    rig.pass(REST);
    rig.quiet();
    assert_eq!(rig.connects(), 2);
    rig.opens();
}

#[test]
fn a_listing_that_is_refused_malformed_or_without_an_adapter_is_asked_for_again() {
    // `bluetoothd` 没有运行。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    let unknown = "org.freedesktop.DBus.Error.ServiceUnknown";
    rig.refuses(&listing, unknown, "The name org.bluez was not provided");
    let listing = rig.retries();

    // 应答不是对象的列表。
    rig.returns(&listing, &"不是对象的列表");
    let listing = rig.retries();

    // 没有网卡。
    let tree = Tree::default().with(PHONE, DEVICE, advertising());
    rig.returns(&listing, &tree.0);
    let listing = rig.retries();

    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn a_call_left_unanswered_while_finding_is_given_up_and_the_attempt_is_made_again() {
    // 列出对象。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    rig.opens();
    rig.pass(REPLY - Duration::from_millis(1));
    rig.quiet();
    rig.pass(Duration::from_millis(1));
    rig.retries();

    // 对信号的订阅。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    rig.bus(|bus| {
        bus.hears(b"\0AUTH EXTERNAL\r\n");
        bus.says(format!("OK {GUID}\r\n").as_bytes());
    });
    rig.quiet();
    let hello = rig.bus(|bus| {
        bus.hears(b"BEGIN\r\n");
        bus.receives()
    });
    rig.returns(&hello, &":1.9");
    let rule = rig.expects("/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch");
    rig.expects("/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch");
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
    rig.refuses(&rule, "org.freedesktop.DBus.Error.LimitsExceeded", "");
    rig.quiet();
    rig.expects(HCI0, ADAPTER, "StopDiscovery");
    rig.retries();

    // 开始查找。
    let (mut rig, filter, _start) = Rig::started();
    rig.returns(&filter, &());
    rig.pass(REPLY);
    rig.quiet();
    rig.expects(HCI0, ADAPTER, "StopDiscovery");
    rig.retries();

    // 连接建立之后列出对象。
    let (mut rig, _listing) = Rig::enumerating();
    rig.pass(REPLY);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();
}

#[test]
fn a_scan_that_cannot_be_started_is_given_up_and_one_already_running_is_used() {
    for refused in [0, 1] {
        let (mut rig, filter, start) = Rig::started();
        let calls = [&filter, &start];
        rig.refuses(calls[refused], "org.bluez.Error.NotReady", "");
        rig.quiet();
        rig.expects(HCI0, ADAPTER, "StopDiscovery");
        let listing = rig.retries();
        // 被放弃的一次尝试中其余调用的应答不再处理。
        rig.refuses(calls[1 - refused], "org.bluez.Error.NotReady", "");
        rig.quiet();
        rig.silent();
        rig.returns(&listing, &bare().0);
        rig.quiet();
        rig.starts();
    }

    // 已在查找：与成功相同。
    let (mut rig, filter, start) = Rig::started();
    rig.returns(&filter, &());
    rig.refuses(&start, "org.bluez.Error.InProgress", "");
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(RESCAN));
    rig.appears(PHONE, advertising());
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn a_scan_refused_after_the_device_was_found_does_not_disturb_the_link() {
    let (mut rig, filter, start) = Rig::started();
    rig.appears(PHONE, advertising());
    rig.quiet();
    let connect = rig.links(PHONE);
    rig.refuses(&filter, "org.bluez.Error.NotReady", "");
    rig.refuses(&start, "org.bluez.Error.NotReady", "");
    // 查找的停止同样不再相干。
    rig.changes(HCI0, ADAPTER, vec![("Discovering", false.into())]);
    rig.quiet();
    rig.silent();
    rig.returns(&connect, &());
    rig.quiet();
    rig.expects("/", MANAGER, "GetManagedObjects");
}

#[test]
fn a_link_that_fails_is_released_and_the_attempt_is_made_again() {
    // 被拒绝。
    let (mut rig, connect) = Rig::linking();
    rig.refuses(
        &connect,
        "org.bluez.Error.Failed",
        "le-connection-abort-by-local",
    );
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.retries();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();

    // 在时限之内没有应答。
    let (mut rig, _connect) = Rig::linking();
    rig.pass(LINK - Duration::from_millis(1));
    rig.quiet();
    rig.silent();
    rig.pass(Duration::from_millis(1));
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();

    // 建立期间设备断开，或不复存在。
    let (mut rig, _connect) = Rig::linking();
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();

    let (mut rig, _connect) = Rig::linking();
    rig.vanishes(PHONE, &[DEVICE]);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();
}

#[test]
fn a_link_reported_as_already_made_is_used() {
    let (mut rig, connect) = Rig::linking();
    rig.refuses(&connect, "org.bluez.Error.AlreadyConnected", "");
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &resolved(Some(185)).0);
    assert!(matches!(rig.poll(), Some(Event::Connected { .. })));
}

#[test]
fn a_device_whose_services_do_not_resolve_or_lack_the_service_is_released() {
    // 服务在时限之内没有解析完成。
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &linked(false).0);
    rig.quiet();
    rig.pass(RESOLVE - Duration::from_millis(1));
    rig.quiet();
    rig.silent();
    rig.pass(Duration::from_millis(1));
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();

    // 等待解析期间设备断开。
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &linked(false).0);
    rig.quiet();
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();

    // 解析完成而没有所查找的服务。
    let (mut rig, listing) = Rig::enumerating();
    let tree = linked(true).with(OFFERED, GATT_SERVICE, vec![("UUID", word(OTHER_TEXT))]);
    rig.returns(&listing, &tree.0);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();

    // 列出的对象中已没有该设备，或它不是一台设备。
    for tree in [bare(), bare().with(PHONE, "org.bluez.Battery1", vec![])] {
        let (mut rig, listing) = Rig::enumerating();
        rig.returns(&listing, &tree.0);
        rig.quiet();
        rig.expects(PHONE, DEVICE, "Disconnect");
        rig.retries();
    }

    // 应答不是对象的列表。
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &7u32);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();
}

#[test]
fn losing_the_adapter_the_scan_or_bluetoothd_while_scanning_starts_the_attempt_again() {
    let causes: [fn(&mut Rig); 4] = [
        |rig| rig.vanishes(HCI0, &[ADAPTER]),
        |rig| rig.changes(HCI0, ADAPTER, vec![("Powered", false.into())]),
        |rig| rig.changes(HCI0, ADAPTER, vec![("Discovering", false.into())]),
        |rig| rig.owner("org.bluez", ":1.5", ""),
    ];
    for cause in causes {
        let mut rig = Rig::scanning();
        cause(&mut rig);
        rig.quiet();
        rig.expects(HCI0, ADAPTER, "StopDiscovery");
        let listing = rig.retries();
        rig.returns(&listing, &bare().0);
        rig.quiet();
        rig.starts();
    }
}

#[test]
fn changes_of_the_adapter_that_do_not_stop_the_scan_are_passed_over() {
    // 开始查找的调用得到应答之前，查找的停止来自此前的释放。
    let (mut rig, filter, start) = Rig::started();
    rig.changes(HCI0, ADAPTER, vec![("Discovering", false.into())]);
    rig.quiet();
    rig.silent();
    rig.returns(&filter, &());
    rig.returns(&start, &());

    rig.changes(HCI0, ADAPTER, vec![("Discovering", true.into())]);
    rig.changes(HCI0, ADAPTER, vec![("Powered", true.into())]);
    rig.changes("/org/bluez/hci1", ADAPTER, vec![("Powered", false.into())]);
    rig.vanishes("/org/bluez/hci1", &[ADAPTER]);
    rig.vanishes(HCI0, &["org.bluez.Media1"]);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(RESCAN));
}

#[test]
fn a_scan_without_result_is_started_again_after_a_while() {
    let mut rig = Rig::scanning();
    rig.pass(RESCAN - Duration::from_millis(1));
    rig.quiet();
    rig.silent();
    rig.pass(Duration::from_millis(1));
    rig.quiet();
    rig.expects(HCI0, ADAPTER, "StopDiscovery");
    let listing = rig.retries();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn disconnecting_releases_what_was_under_way_and_nothing_more_is_reported() {
    // 查找期间。
    let mut rig = Rig::scanning();
    rig.backend.disconnect();
    rig.expects(HCI0, ADAPTER, "StopDiscovery");
    rig.appears(PHONE, advertising());
    rig.quiet();
    rig.silent();

    // 建立连接期间：迟到的应答不再处理。
    let (mut rig, connect) = Rig::linking();
    rig.backend.disconnect();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.returns(&connect, &());
    rig.quiet();
    rig.silent();

    // 已连接：此后的通知与断开不再上报。
    let mut rig = Rig::connected();
    rig.backend.subscribe(NOTIFY);
    let start = rig.expects(NOTIFYING, GATT_CHARACTERISTIC, "StartNotify");
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![1u8].into())],
    );
    assert!(matches!(rig.poll(), Some(Event::Notified { .. })));
    rig.changes(
        NOTIFYING,
        GATT_CHARACTERISTIC,
        vec![("Value", vec![2u8].into())],
    );
    rig.backend.disconnect();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.returns(&start, &());
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.quiet();
    rig.silent();

    // 等待下一次尝试期间：到时不再尝试。
    let (mut rig, connect) = Rig::linking();
    rig.refuses(&connect, "org.bluez.Error.Failed", "");
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.backend.disconnect();
    rig.pass(REST);
    rig.quiet();
    rig.silent();
}

#[test]
fn the_connection_to_the_bus_is_kept_for_a_while_after_disconnecting_and_then_closed() {
    let mut rig = Rig::connected();
    rig.backend.disconnect();
    rig.quiet();
    assert_eq!(rig.recalled(), Some(LINGER));
    rig.pass(LINGER - Duration::from_millis(1));
    rig.quiet();
    assert!(!rig.bus(Bus::closed));

    rig.pass(Duration::from_millis(1));
    rig.quiet();
    assert!(rig.bus(Bus::closed));
    assert_eq!(rig.recalled(), None);
    rig.pass(LINGER);
    rig.quiet();
    assert_eq!(rig.recalled(), None);

    // 此后再次要求连接时建立新的连接。
    rig.backend.connect(SERVICE);
    assert_eq!(rig.connects(), 2);
    let listing = rig.opens();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn connecting_again_soon_after_an_ending_uses_the_connection_to_the_bus_that_is_still_open() {
    let mut rig = Rig::connected();
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.ends(Ending::Lost);
    assert_eq!(rig.recalled(), Some(LINGER));

    rig.pass(LINGER - Duration::from_millis(1));
    rig.backend.connect(SERVICE);
    assert_eq!(rig.connects(), 1);
    // 对信号的订阅仍然有效，不再重复。
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.silent();
    rig.pass(LINGER);
    rig.quiet();
    assert!(!rig.bus(Bus::closed));
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn the_bus_closing_while_idle_is_not_an_event() {
    let mut rig = Rig::connected();
    rig.backend.disconnect();
    rig.hangs_up();
    rig.quiet();
    rig.pass(LINGER);
    rig.quiet();
    assert_eq!(rig.recalled(), None);
}

#[test]
fn connecting_while_connected_releases_the_device_and_finds_anew() {
    let other = Uuid(0x0000_180f_0000_1000_8000_0080_5f9b_34fb);
    let mut rig = Rig::connected();
    rig.backend.connect(other);
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    assert_eq!(rig.connects(), 1);
    rig.returns(&listing, &bare().0);
    rig.quiet();
    let (filter, _start) = rig.starts();
    let conditions: HashMap<String, OwnedVariant> =
        filter.body().deserialize().expect("条件是一张表");
    assert_eq!(strings(&conditions["UUIDs"]), [OTHER_TEXT]);

    // 此前的设备的变化与新的查找无关。
    rig.changes(PHONE, DEVICE, vec![("Connected", false.into())]);
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-40i16).into())]);
    rig.quiet();
    rig.silent();
}

#[test]
fn answers_to_the_calls_of_an_attempt_that_was_given_up_are_passed_over() {
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let stale = rig.opens();
    rig.backend.connect(SERVICE);
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    // 此前一次列出的应答：其中没有网卡，被处理时会使本次尝试被放弃。
    rig.returns(&stale, &Tree::default().0);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(REPLY));
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();
}

#[test]
fn signals_that_arrive_while_idle_are_passed_over() {
    let mut rig = Rig::connected();
    rig.backend.disconnect();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.owner("org.bluez", ":1.5", "");
    rig.vanishes(PHONE, &[DEVICE]);
    rig.vanishes(HCI0, &[ADAPTER]);
    rig.changes(HCI0, ADAPTER, vec![("Powered", false.into())]);
    rig.appears(PHONE, advertising());
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(LINGER));
}

#[test]
fn a_property_of_an_unexpected_type_is_taken_as_absent() {
    let mistyped = "/org/bluez/hci0/dev_77_77_77_77_77_77";
    let numbered = "/org/bluez/hci0/dev_88_88_88_88_88_88";
    let listing_with = |powered: Variant<'static>| {
        Tree::default()
            .with(HCI0, ADAPTER, vec![("Powered", powered)])
            // 服务列表不是数组，或其中各项不是字符串：不视为提供该服务。
            .with(
                mistyped,
                DEVICE,
                vec![("UUIDs", word(SERVICE_TEXT)), ("RSSI", (-40i16).into())],
            )
            .with(
                numbered,
                DEVICE,
                vec![("UUIDs", vec![1u8, 2].into()), ("RSSI", (-40i16).into())],
            )
            // 信号强度不是整数，是否已连接不是布尔值：不视为在场。
            .with(
                PHONE,
                DEVICE,
                vec![
                    ("UUIDs", list(&[SERVICE_TEXT])),
                    ("RSSI", word("强")),
                    ("Connected", word("是")),
                ],
            )
    };

    // 是否上电不是布尔值：按未上电处理。
    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(&listing, &listing_with(word("是")).0);
    rig.quiet();
    rig.expects(HCI0, PROPERTIES, "Set");

    let mut rig = Rig::new();
    rig.backend.connect(SERVICE);
    let listing = rig.opens();
    rig.returns(&listing, &listing_with(true.into()).0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());
    // 变化中类型不符的属性同样不作数。
    rig.changes(mistyped, DEVICE, vec![("UUIDs", 7u32.into())]);
    rig.changes(HCI0, ADAPTER, vec![("Powered", word("否"))]);
    rig.changes(HCI0, ADAPTER, vec![("Discovering", 0u8.into())]);
    rig.quiet();
    rig.silent();
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-60i16).into())]);
    rig.quiet();
    let connect = rig.links(PHONE);
    rig.changes(PHONE, DEVICE, vec![("Connected", word("否"))]);
    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");

    // 服务是否解析完成不是布尔值：按尚未完成处理。
    let unresolved = bare().with(PHONE, DEVICE, vec![("ServicesResolved", word("是"))]);
    rig.returns(&listing, &unresolved.0);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(RESOLVE));
    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", word("是"))]);
    rig.quiet();
    rig.silent();
    rig.changes(PHONE, DEVICE, vec![("ServicesResolved", true.into())]);
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");

    let tree = linked(true)
        .with(OFFERED, GATT_SERVICE, vec![("UUID", word(SERVICE_TEXT))])
        // 标识不是字符串的服务不是所查找的服务。
        .with(
            &format!("{PHONE}/service0001"),
            GATT_SERVICE,
            vec![("UUID", 7u32.into())],
        )
        // 传输单元不是整数：按没有给出处理。
        .with(
            NOTIFYING,
            GATT_CHARACTERISTIC,
            vec![
                ("UUID", word(NOTIFY_TEXT)),
                ("Service", at(OFFERED)),
                ("Flags", list(&["notify"])),
                ("MTU", word("大")),
            ],
        )
        // 标识不是字符串、所属的服务不是对象路径的特征不计入。
        .with(
            WRITABLE,
            GATT_CHARACTERISTIC,
            vec![
                ("UUID", 7u32.into()),
                ("Service", at(OFFERED)),
                ("Flags", list(&["write"])),
            ],
        )
        .with(
            &format!("{OFFERED}/char0017"),
            GATT_CHARACTERISTIC,
            vec![
                ("UUID", word(WRITE_TEXT)),
                ("Service", word(OFFERED)),
                ("Flags", list(&["write"])),
            ],
        )
        // 许可不是字符串数组：不许可任何操作。
        .with(
            &format!("{OFFERED}/char001a"),
            GATT_CHARACTERISTIC,
            vec![
                ("UUID", word(WRITE_TEXT)),
                ("Service", at(OFFERED)),
                ("Flags", word("write")),
            ],
        );
    rig.returns(&listing, &tree.0);
    assert_eq!(
        rig.poll(),
        Some(Event::Connected {
            characteristics: vec![
                Characteristic {
                    uuid: NOTIFY,
                    notifies: true,
                    writes: false,
                },
                Characteristic {
                    uuid: WRITE,
                    notifies: false,
                    writes: false,
                },
            ],
            limit: 20,
        })
    );
}

#[test]
fn calls_of_the_scan_left_unanswered_do_not_disturb_the_link() {
    let (mut rig, _filter, _start) = Rig::started();
    rig.appears(PHONE, advertising());
    rig.quiet();
    let connect = rig.links(PHONE);
    // 查找的调用的时限已过，建立连接的时限未到。
    rig.pass(REPLY);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), Some(LINK - REPLY));

    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &resolved(Some(185)).0);
    assert!(matches!(rig.poll(), Some(Event::Connected { .. })));
    rig.pass(LINK);
    rig.quiet();
    rig.silent();
    assert_eq!(rig.recalled(), None);
}

#[test]
fn another_device_heard_while_linking_is_left_alone() {
    let other = "/org/bluez/hci0/dev_AA_AA_AA_AA_AA_AA";
    let (mut rig, connect) = Rig::linking();
    rig.appears(other, advertising());
    rig.changes(other, DEVICE, vec![("RSSI", (-30i16).into())]);
    rig.quiet();
    rig.silent();

    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.changes(other, DEVICE, vec![("RSSI", (-31i16).into())]);
    rig.quiet();
    rig.silent();
    rig.returns(&listing, &linked(false).0);
    rig.changes(other, DEVICE, vec![("RSSI", (-32i16).into())]);
    rig.quiet();
    rig.silent();
}

#[test]
fn an_ending_not_yet_taken_is_dropped_by_connecting_again_or_disconnecting() {
    // 不被许可的操作使连接结束；上层尚未取走这次结束即再次要求连接。
    let mut rig = Rig::connected();
    rig.backend.subscribe(Uuid(1));
    rig.backend.connect(SERVICE);
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.quiet();
    rig.returns(&listing, &bare().0);
    rig.quiet();
    rig.starts();

    // 尚未取走即要求断开：此后不再有报告。
    let mut rig = Rig::connected();
    rig.backend.subscribe(Uuid(1));
    rig.backend.disconnect();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.quiet();
    rig.silent();
}

#[test]
fn a_daemon_without_the_low_energy_link_is_asked_for_a_plain_one() {
    for unknown in [
        UNKNOWN_METHOD,
        "org.freedesktop.DBus.Error.UnknownInterface",
    ] {
        let (mut rig, connect) = Rig::linking();
        rig.refuses(&connect, unknown, "");
        rig.quiet();
        let plain = rig.expects(PHONE, DEVICE, "Connect");
        rig.silent();
        assert_eq!(rig.recalled(), Some(LINK));
        rig.returns(&plain, &());
        rig.quiet();
        let listing = rig.expects("/", MANAGER, "GetManagedObjects");
        rig.returns(&listing, &resolved(Some(185)).0);
        assert!(matches!(rig.poll(), Some(Event::Connected { .. })));
    }

    // 已经连接的设备：两种连接方式都按成功处理。
    let (mut rig, connect) = Rig::linking();
    rig.refuses(&connect, UNKNOWN_METHOD, "");
    rig.quiet();
    let plain = rig.expects(PHONE, DEVICE, "Connect");
    rig.refuses(&plain, "org.bluez.Error.AlreadyConnected", "");
    rig.quiet();
    rig.expects("/", MANAGER, "GetManagedObjects");

    // 不指定哪一路的连接同样没有，或被拒绝、没有应答：放弃本次尝试。
    for refusal in [UNKNOWN_METHOD, "org.bluez.Error.Failed"] {
        let (mut rig, connect) = Rig::linking();
        rig.refuses(&connect, UNKNOWN_METHOD, "");
        rig.quiet();
        let plain = rig.expects(PHONE, DEVICE, "Connect");
        rig.refuses(&plain, refusal, "");
        rig.quiet();
        rig.expects(PHONE, DEVICE, "Disconnect");
        rig.retries();
    }
    let (mut rig, connect) = Rig::linking();
    rig.refuses(&connect, UNKNOWN_METHOD, "");
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Connect");
    rig.pass(LINK);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    rig.retries();
}

#[test]
fn a_device_found_to_lack_the_service_is_left_alone_for_a_while() {
    let other = "/org/bluez/hci0/dev_AA_AA_AA_AA_AA_AA";
    let present = |strength| device(&[SERVICE_TEXT], Some(strength), false, false);
    let lacking = linked(true).with(OFFERED, GATT_SERVICE, vec![("UUID", word(OTHER_TEXT))]);

    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &lacking.0);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.retries();

    // 列出对象时它在场、信号最强，仍不与之连接；与在场的另一台连接。
    let tree = bare()
        .with(PHONE, DEVICE, present(-40))
        .with(other, DEVICE, present(-80));
    rig.returns(&listing, &tree.0);
    rig.quiet();
    let connect = rig.links(other);
    rig.refuses(&connect, "org.bluez.Error.Failed", "");
    rig.quiet();
    rig.expects(other, DEVICE, "Disconnect");
    let listing = rig.retries();

    // 只有它在场时改为查找；查找期间收到它的广播也不连接。
    rig.returns(&listing, &bare().with(PHONE, DEVICE, present(-40)).0);
    rig.quiet();
    let (filter, start) = rig.starts();
    rig.returns(&filter, &());
    rig.returns(&start, &());
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-41i16).into())]);
    rig.quiet();
    rig.silent();

    // 时长将满而未满时仍不连接。两次尝试之间各隔了一段间隔。
    rig.pass(SHUN - REST - REST - Duration::from_millis(1));
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-42i16).into())]);
    rig.quiet();
    rig.silent();

    // 时长已满：再次收到它的广播时与之连接。
    rig.pass(Duration::from_millis(1));
    rig.changes(PHONE, DEVICE, vec![("RSSI", (-43i16).into())]);
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn asking_to_connect_anew_forgets_which_devices_were_left_alone() {
    let lacking = linked(true).with(OFFERED, GATT_SERVICE, vec![("UUID", word(OTHER_TEXT))]);
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &lacking.0);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");

    rig.backend.connect(SERVICE);
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &bare().with(PHONE, DEVICE, advertising()).0);
    rig.quiet();
    rig.links(PHONE);
}

#[test]
fn a_device_left_alone_twice_is_left_alone_from_the_later_time() {
    let lacking = || linked(true).with(OFFERED, GATT_SERVICE, vec![("UUID", word(OTHER_TEXT))]);
    let (mut rig, listing) = Rig::enumerating();
    rig.returns(&listing, &lacking().0);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.retries();

    // 时长已满之后再次连接，仍没有所查找的服务。
    rig.pass(SHUN);
    rig.returns(&listing, &bare().with(PHONE, DEVICE, advertising()).0);
    rig.quiet();
    let connect = rig.links(PHONE);
    rig.returns(&connect, &());
    rig.quiet();
    let listing = rig.expects("/", MANAGER, "GetManagedObjects");
    rig.returns(&listing, &lacking().0);
    rig.quiet();
    rig.expects(PHONE, DEVICE, "Disconnect");
    let listing = rig.retries();

    // 自后一次起算：其间不连接。
    rig.pass(SHUN - REST - Duration::from_millis(1));
    rig.returns(&listing, &bare().with(PHONE, DEVICE, advertising()).0);
    rig.quiet();
    rig.starts();
}
