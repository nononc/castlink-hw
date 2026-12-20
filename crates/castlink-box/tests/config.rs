//! 配置文件：各项的名称、默认值，无法采用时给出的原因，以及由配置得出的设定。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use box_runtime::carplay::{epoch, Identity};
use box_runtime::hotspot::Hotspot;
use castlink_box::config::{Bluetooth, CarProtocol, BUS, HOST, PACKAGE};
use castlink_box::{settings, Config};

/// 必须给出的各项，以及车机的地址。
const NEEDED: &str = "\
name = 前排的屏
device-id = 02:00:5E:10:00:01
pin = 3939
data = /var/lib/castlink
car = 192.168.43.1
";

fn reason(text: &str) -> String {
    Config::parse(text).expect_err("应当无法采用")
}

/// 在必须给出的各项之外再给出若干行。
fn with(more: &str) -> Result<Config, String> {
    Config::parse(&format!("{NEEDED}{more}"))
}

/// 必须给出的各项，其中名为 `name` 的一行除外。
fn without(name: &str) -> String {
    let kept = NEEDED.lines().filter(|line| !line.starts_with(name));
    kept.map(|line| format!("{line}\n")).collect()
}

#[test]
fn the_items_that_must_be_given_are_enough_and_the_rest_have_defaults() {
    let config = Config::parse(NEEDED).expect("可以采用");

    assert_eq!(
        config,
        Config {
            name: "前排的屏".to_string(),
            device_id: "02:00:5E:10:00:01".to_string(),
            pin: "3939".to_string(),
            data: PathBuf::from("/var/lib/castlink"),
            car_protocol: CarProtocol::EasyConn,
            car: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1))),
            neighbours: None,
            package: PACKAGE.to_string(),
            width_mm: 0,
            right_hand_drive: false,
            host: HOST.to_string(),
            announce: None,
            multicast: None,
            page: None,
            browser: None,
            identity: None,
            bluetooth: None,
        }
    );
    assert_eq!((PACKAGE, HOST), ("org.castlink.box", "castlink"));
}

#[test]
fn every_item_can_be_given_in_any_order_among_comments_and_blank_lines() {
    let text = "
        # 转接盒的配置
        announce = 192.168.50.1
        multicast = 192.168.50.1
        page = 80
        browser = 8080
        host=box

          right-hand-drive = yes
        screen-width-mm = 310
        package = org.example.box
        neighbours = /proc/net/arp
        car = 2001:db8::7
        data = kept here
        pin = 48 26
        device-id = 02:00:5e:10:00:02
        name = Rear Screen = 2
        identity = /etc/castlink/identity
    ";

    let config = Config::parse(text).expect("可以采用");

    assert_eq!(
        config,
        Config {
            // 取值中的等号与空格保留，两端的空白不计。
            name: "Rear Screen = 2".to_string(),
            device_id: "02:00:5e:10:00:02".to_string(),
            pin: "48 26".to_string(),
            data: PathBuf::from("kept here"),
            car_protocol: CarProtocol::EasyConn,
            car: Some("2001:db8::7".parse().expect("是地址")),
            neighbours: Some(PathBuf::from("/proc/net/arp")),
            package: "org.example.box".to_string(),
            width_mm: 310,
            right_hand_drive: true,
            host: "box".to_string(),
            announce: Some(Ipv4Addr::new(192, 168, 50, 1)),
            multicast: Some(Ipv4Addr::new(192, 168, 50, 1)),
            page: Some(80),
            browser: Some(8080),
            identity: Some(PathBuf::from("/etc/castlink/identity")),
            bluetooth: None,
        }
    );
    let explicit = with("right-hand-drive = no\nbluetooth = no").expect("可以采用");
    assert!(!explicit.right_hand_drive);
    assert_eq!(explicit.bluetooth, None);
}

#[test]
fn an_item_that_must_be_given_and_is_missing_or_empty_is_named() {
    for name in ["name", "device-id", "pin", "data"] {
        assert_eq!(reason(&without(name)), format!("缺少 {name}"));
        let emptied = format!("{}{name} =\n", without(name));
        assert_eq!(reason(&emptied), format!("{name} 不能为空"));
    }
}

#[test]
fn without_the_address_of_the_car_the_car_is_to_be_sought_on_the_network() {
    let sought = Config::parse(&without("car")).expect("可以采用");

    assert_eq!(sought.car, None);
    // 给出而没有取值时不视为没有给出。
    let emptied = format!("{}car =\n", without("car"));
    assert_eq!(reason(&emptied), "car 应当是一个 IP 地址");
    // 邻居表同样如此。
    assert_eq!(sought.neighbours, None);
    let emptied = format!("{NEEDED}neighbours =\n");
    assert_eq!(reason(&emptied), "neighbours 应当是一个文件的路径");
    // 配件身份所在的目录同样如此。
    let emptied = format!("{NEEDED}identity =\n");
    assert_eq!(reason(&emptied), "identity 应当是一个目录的路径");
}

/// 设备具备蓝牙时须一并给出的各项。
const WIRELESS: &str = "\
bluetooth = yes
identity = /etc/castlink/identity
announce = 192.168.50.1
hotspot-name = CastLink 前排
hotspot-password = box-secret-1
hotspot-channel = 36
";

/// 设备具备蓝牙时须一并给出的各项，其中名为 `name` 的一行除外。
fn wireless_without(name: &str) -> String {
    let kept = WIRELESS.lines().filter(|line| !line.starts_with(name));
    kept.map(|line| format!("{line}\n")).collect()
}

#[test]
fn a_device_with_bluetooth_is_given_its_identity_its_address_and_its_hotspot() {
    let config = with(WIRELESS).expect("可以采用");

    let address = Ipv4Addr::new(192, 168, 50, 1);
    let hotspot = Hotspot::new("CastLink 前排", "box-secret-1", 36, address).expect("热点可用");
    assert_eq!(
        config.bluetooth,
        Some(Bluetooth {
            bus: PathBuf::from(BUS),
            hotspot,
        })
    );
    assert_eq!(
        config.identity,
        Some(PathBuf::from("/etc/castlink/identity"))
    );
    assert_eq!(config.announce, Some(address));
    assert_eq!(BUS, "/run/dbus/system_bus_socket");

    // 系统总线的套接字可以另行给出。
    let elsewhere = with(&format!("{WIRELESS}bus = /tmp/bus\n")).expect("可以采用");
    let bus = elsewhere.bluetooth.map(|bluetooth| bluetooth.bus);
    assert_eq!(bus, Some(PathBuf::from("/tmp/bus")));
}

#[test]
fn a_device_with_bluetooth_that_lacks_one_of_these_items_is_told_which() {
    for name in [
        "identity",
        "announce",
        "hotspot-name",
        "hotspot-password",
        "hotspot-channel",
    ] {
        assert_eq!(
            with(&wireless_without(name)).expect_err("应当无法采用"),
            format!("bluetooth 为 yes 时须给出 {name}"),
        );
    }
    let said = |line: &str, name: &str| {
        let text = format!("{}{line}\n", wireless_without(name));
        with(&text).expect_err("应当无法采用")
    };
    assert_eq!(
        said("hotspot-channel = five", "hotspot-channel"),
        "hotspot-channel 应当是 0 至 255 的整数"
    );
    assert_eq!(
        said("hotspot-channel = 197", "hotspot-channel"),
        "热点无法使用：热点的信道不超过 196"
    );
    assert_eq!(
        said("hotspot-password = short", "hotspot-password"),
        "热点无法使用：热点的密码须为空，或为 8 到 63 个字节且不含零"
    );
    assert_eq!(
        said("hotspot-password =", "hotspot-password"),
        "热点无法使用：热点须设有密码"
    );
    assert_eq!(
        said("hotspot-name =", "hotspot-name"),
        "热点无法使用：热点的名称须为 1 到 32 个字节且不含零"
    );
    assert_eq!(said("bus =", "bus"), "bus 应当是一个套接字的路径");
    assert_eq!(
        with("bluetooth = maybe").expect_err("应当无法采用"),
        "bluetooth 应当是 yes 或 no"
    );
}

#[test]
fn the_items_used_only_with_bluetooth_are_refused_without_it() {
    for line in [
        "bus = /tmp/bus",
        "hotspot-name = CastLink",
        "hotspot-password = box-secret-1",
        "hotspot-channel = 36",
    ] {
        let name = line.split(' ').next().expect("有名称");
        let said = format!("{name} 只在 bluetooth 为 yes 时使用");
        assert_eq!(with(line).expect_err("应当无法采用"), said);
        let explicit = format!("bluetooth = no\n{line}");
        assert_eq!(with(&explicit).expect_err("应当无法采用"), said);
    }
}

#[test]
fn a_line_that_cannot_be_read_is_pointed_out_by_its_number() {
    assert_eq!(
        reason("name = x\n\n# 注释\npin 3939\n"),
        "第 4 行：应当形如「名称 = 取值」"
    );
    assert_eq!(
        reason("name = x\ncolour = red\n"),
        "第 2 行：无法识别的名称 colour"
    );
    assert_eq!(
        reason("name = x\npin = 1\nname = y\n"),
        "第 3 行：name 已在此前给出"
    );
    // 名称区分大小写。
    assert_eq!(reason("Name = x\n"), "第 1 行：无法识别的名称 Name");
}

#[test]
fn a_value_of_the_wrong_form_is_refused_with_what_it_should_be() {
    let needed = [
        (
            "device-id = 02:00:5E:10:00\n",
            "device-id 应当是以冒号分隔的六个字节，例如 02:00:5E:10:00:01",
        ),
        ("car = head-unit.local\n", "car 应当是一个 IP 地址"),
    ];
    for (line, said) in needed {
        let name = line.split(' ').next().expect("有名称");
        assert_eq!(reason(&format!("{}{line}", without(name))), said);
    }
    let width = "screen-width-mm 应当是 0 至 65535 的整数";
    let optional = [
        ("screen-width-mm = wide", width),
        ("screen-width-mm = 65536", width),
        (
            "right-hand-drive = maybe",
            "right-hand-drive 应当是 yes 或 no",
        ),
        ("announce = 2001:db8::1", "announce 应当是一个 IPv4 地址"),
        ("announce = box.local", "announce 应当是一个 IPv4 地址"),
        ("multicast = wlan0", "multicast 应当是一个 IPv4 地址"),
        ("page = 0", "page 应当是 1 至 65535 的整数"),
        ("page = 65536", "page 应当是 1 至 65535 的整数"),
        ("page = http", "page 应当是 1 至 65535 的整数"),
        ("page =", "page 应当是 1 至 65535 的整数"),
        ("browser = 0", "browser 应当是 1 至 65535 的整数"),
        ("browser = 65536", "browser 应当是 1 至 65535 的整数"),
        ("browser = on", "browser 应当是 1 至 65535 的整数"),
        (
            "page = 8080\nbrowser = 8080",
            "page 与 browser 不能是同一个端口",
        ),
    ];
    assert_eq!(
        with("page = 65535").map(|config| config.page),
        Ok(Some(65535))
    );
    assert_eq!(with("page = 1").map(|config| config.page), Ok(Some(1)));
    assert_eq!(
        with("browser = 65535").map(|config| config.browser),
        Ok(Some(65535))
    );
    // 两项均没有给出时不视为同一个端口；给出不同的端口时各自采用。
    assert_eq!(
        with("page = 80\nbrowser = 81").map(|config| (config.page, config.browser)),
        Ok((Some(80), Some(81)))
    );
    for (line, said) in optional {
        assert_eq!(with(line).expect_err("应当无法采用"), said, "{line}");
    }
}

#[test]
fn the_protocol_toward_the_car_is_one_of_two_and_each_takes_its_own_items() {
    let protocol = |more: &str| with(more).map(|config| config.car_protocol);

    // 没有给出时是亿连；两种协议各有名称，其他取值不被采用。
    assert_eq!(protocol(""), Ok(CarProtocol::EasyConn));
    assert_eq!(
        protocol("car-protocol = easyconn"),
        Ok(CarProtocol::EasyConn)
    );
    assert_eq!(protocol("car-protocol = carlife"), Ok(CarProtocol::CarLife));
    for unknown in [
        "car-protocol = CarLife",
        "car-protocol = hicar",
        "car-protocol =",
    ] {
        assert_eq!(
            protocol(unknown),
            Err("car-protocol 应当是 easyconn 或 carlife".to_string()),
            "{unknown}"
        );
    }

    // 应用包名只用于亿连的邀请。
    assert_eq!(
        protocol("car-protocol = carlife\npackage = org.example.box"),
        Err("package 只在 car-protocol 为 easyconn 时使用".to_string())
    );
    // CarLife 的车机由转接盒发出的数据报找到转接盒：须得知车机的地址，或有邻居表。
    let carlife = |more: &str| {
        let text = format!("{}car-protocol = carlife\n{more}", without("car"));
        Config::parse(&text).map(|config| (config.car.is_some(), config.neighbours.is_some()))
    };
    assert_eq!(
        carlife(""),
        Err("car-protocol 为 carlife 时须给出 car 或 neighbours".to_string())
    );
    assert_eq!(carlife("car = 192.168.43.1"), Ok((true, false)));
    assert_eq!(carlife("neighbours = /proc/net/arp"), Ok((false, true)));
    assert_eq!(
        carlife("car = 192.168.43.1\nneighbours = /proc/net/arp"),
        Ok((true, true))
    );
    // 亿连没有这一要求：二者均没有给出时在所处的网络上查找车机。
    assert!(Config::parse(&without("car")).is_ok());
}

#[test]
fn what_the_phone_is_told_about_the_accessory_comes_from_the_configuration() {
    let text = format!("{NEEDED}screen-width-mm = 310\nright-hand-drive = yes\n");
    let config = Config::parse(&text).expect("可以采用");
    let identity = Identity::generate([7; 16], [9; 32]);
    let public = identity.public();
    let started = UNIX_EPOCH + Duration::from_secs(1_800_000_000);

    let told = settings(&config, identity, [5; 32], started);

    assert_eq!(told.name, "前排的屏");
    assert_eq!(told.device_id, "02:00:5E:10:00:01");
    assert_eq!(told.pin, "3939");
    assert_eq!((told.width_mm, told.right_hand_drive), (310, true));
    assert_eq!(told.identity.public(), public);
    assert_eq!(told.seed, [5; 32]);
    assert_eq!(told.epoch, epoch(started));
}
