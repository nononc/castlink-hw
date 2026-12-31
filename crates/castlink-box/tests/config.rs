//! 配置文件：各项的名称、默认值，无法采用时给出的原因，以及由配置得出的设定。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use ble_bluez::radio::Interval;
use box_runtime::carplay::Preferences;
use box_runtime::carplay::{epoch, Identity};
use box_runtime::hotspot::Hotspot;
use castlink_box::config::{
    AndroidAuto, Bluetooth, Button, CarLife, CarPlay, CarProtocol, Casting, Common, Panel, Phone,
    Usb, BUS, BUTTON_KEY, HOST, MOST_KEY, PACKAGE,
};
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

/// 配置中只为 CarPlay 所用的各项：手机一侧的协议须是 CarPlay。
fn carplay(config: Config) -> CarPlay {
    match config.phone {
        Phone::CarPlay(carplay) => *carplay,
        Phone::AndroidAuto(_) | Phone::CarLife(_) => panic!("手机一侧的协议应当是 CarPlay"),
    }
}

/// 配置中只为 Android Auto 所用的各项；手机一侧是其他协议时没有。
fn android_auto(config: Config) -> Option<AndroidAuto> {
    match config.phone {
        Phone::AndroidAuto(android) => Some(android),
        Phone::CarPlay(_) | Phone::CarLife(_) => None,
    }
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
            phone: Phone::CarPlay(Box::new(CarPlay {
                device_id: "02:00:5E:10:00:01".to_string(),
                pin: "3939".to_string(),
                announce: None,
                identity: None,
                bluetooth: None,
            })),
            common: Common {
                name: "前排的屏".to_string(),
                data: PathBuf::from("/var/lib/castlink"),
                car_protocol: CarProtocol::EasyConn,
                car: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1))),
                neighbours: None,
                usb: None,
                package: PACKAGE.to_string(),
                width_mm: 0,
                right_hand_drive: false,
                host: HOST.to_string(),
                multicast: None,
                page: None,
                browser: None,
            },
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
        pin = 48260000
        device-id = 02:00:5e:10:00:02
        name = Rear Screen = 2
        identity = /etc/castlink/identity
    ";

    let config = Config::parse(text).expect("可以采用");

    assert_eq!(
        config,
        Config {
            phone: Phone::CarPlay(Box::new(CarPlay {
                device_id: "02:00:5e:10:00:02".to_string(),
                pin: "48260000".to_string(),
                announce: Some(Ipv4Addr::new(192, 168, 50, 1)),
                identity: Some(PathBuf::from("/etc/castlink/identity")),
                bluetooth: None,
            })),
            common: Common {
                // 取值中的等号与空格保留，两端的空白不计。
                name: "Rear Screen = 2".to_string(),
                data: PathBuf::from("kept here"),
                car_protocol: CarProtocol::EasyConn,
                car: Some("2001:db8::7".parse().expect("是地址")),
                neighbours: Some(PathBuf::from("/proc/net/arp")),
                usb: None,
                package: "org.example.box".to_string(),
                width_mm: 310,
                right_hand_drive: true,
                host: "box".to_string(),
                multicast: Some(Ipv4Addr::new(192, 168, 50, 1)),
                page: Some(80),
                browser: Some(8080),
            },
        }
    );
    let explicit = with("right-hand-drive = no\nbluetooth = no").expect("可以采用");
    assert!(!explicit.common.right_hand_drive);
    assert_eq!(carplay(explicit).bluetooth, None);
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

    assert_eq!(sought.common.car, None);
    // 给出而没有取值时不视为没有给出。
    let emptied = format!("{}car =\n", without("car"));
    assert_eq!(reason(&emptied), "car 应当是一个 IP 地址");
    // 邻居表同样如此。
    assert_eq!(sought.common.neighbours, None);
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
    let config = carplay(with(WIRELESS).expect("可以采用"));

    let address = Ipv4Addr::new(192, 168, 50, 1);
    let hotspot = Hotspot::new("CastLink 前排", "box-secret-1", 36, address).expect("热点可用");
    assert_eq!(
        config.bluetooth,
        Some(Bluetooth {
            bus: PathBuf::from(BUS),
            hotspot: Some(hotspot),
            casting: Casting::Quiet(Interval::default()),
            window: Duration::from_secs(180),
            panel: Panel::default(),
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
    let bus = carplay(elsewhere).bluetooth.map(|bluetooth| bluetooth.bus);
    assert_eq!(bus, Some(PathBuf::from("/tmp/bus")));
}

#[test]
fn a_device_with_bluetooth_that_lacks_one_of_these_items_is_told_which() {
    // 给出了配件身份：手机经配件通道被邀请，邀请中的地址与热点须齐全。
    for name in [
        "announce",
        "hotspot-name",
        "hotspot-password",
        "hotspot-channel",
    ] {
        assert_eq!(
            with(&wireless_without(name)).expect_err("应当无法采用"),
            format!("bluetooth 为 yes 且给出了 identity 时须给出 {name}"),
        );
    }
    // 热点的三项一概没有给出时同样如此。
    let bare = "bluetooth = yes\nidentity = /etc/castlink/identity\nannounce = 192.168.50.1\n";
    assert_eq!(
        with(bare).expect_err("应当无法采用"),
        "bluetooth 为 yes 且给出了 identity 时须给出 hotspot-name"
    );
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
fn a_device_with_bluetooth_and_no_identity_needs_no_hotspot_and_a_hotspot_given_is_complete() {
    // 没有配件身份：手机不被邀请，热点的三项与地址均可不给出。
    let bare = carplay(with("bluetooth = yes\n").expect("可以采用"));
    assert_eq!(
        bare.bluetooth,
        Some(Bluetooth {
            bus: PathBuf::from(BUS),
            hotspot: None,
            casting: Casting::Quiet(Interval::default()),
            window: Duration::from_secs(180),
            panel: Panel::default(),
        })
    );
    assert_eq!((bare.identity, bare.announce), (None, None));
    // 其余各项仍然可以给出。
    let kept = with("bluetooth = yes\nbus = /tmp/bus\nbluetooth-while-casting = keep\n");
    let kept = carplay(kept.expect("可以采用"))
        .bluetooth
        .expect("具备蓝牙");
    assert_eq!(
        (kept.bus, kept.casting),
        (PathBuf::from("/tmp/bus"), Casting::Keep)
    );

    // 热点齐全时予以采用：此后给出配件身份即可邀请手机。
    let complete = wireless_without("identity");
    let address = Ipv4Addr::new(192, 168, 50, 1);
    let hotspot = Hotspot::new("CastLink 前排", "box-secret-1", 36, address).expect("热点可用");
    let given = carplay(with(&complete).expect("可以采用"));
    assert_eq!(given.identity, None);
    assert_eq!(given.bluetooth.and_then(|it| it.hotspot), Some(hotspot));

    // 给出了热点的任何一项时，三项与地址须齐全，并按同样的规则核对。
    let lines: Vec<&str> = complete.lines().skip(1).collect();
    for (missing, line) in lines.iter().enumerate() {
        let name = line.split(' ').next().expect("有名称");
        for kept in (0..lines.len()).filter(|kept| *kept != missing) {
            // 只给出地址时没有热点，地址另有用处。
            if lines[kept].starts_with("announce") {
                continue;
            }
            let text = format!("bluetooth = yes\n{}\n", lines[kept]);
            let said = with(&text).expect_err("应当无法采用");
            assert!(
                said.starts_with("热点的三项与 announce 须一并给出：缺少 "),
                "{said}"
            );
        }
        let rest: String = (0..lines.len())
            .filter(|kept| *kept != missing)
            .map(|kept| format!("{}\n", lines[kept]))
            .collect();
        assert_eq!(
            with(&format!("bluetooth = yes\n{rest}")).expect_err("应当无法采用"),
            format!("热点的三项与 announce 须一并给出：缺少 {name}"),
        );
    }
    let short = complete.replace("box-secret-1", "short");
    assert_eq!(
        with(&short).expect_err("应当无法采用"),
        "热点无法使用：热点的密码须为空，或为 8 到 63 个字节且不含零"
    );
    // 只给出地址：在网络上公布服务，没有热点。
    let announced = carplay(with("bluetooth = yes\nannounce = 192.168.50.1\n").expect("可以采用"));
    assert_eq!(announced.announce, Some(address));
    assert_eq!(announced.bluetooth.and_then(|it| it.hotspot), None);
}

#[test]
fn bluetooth_is_quiet_while_casting_unless_the_configuration_keeps_it() {
    let casting = |lines: &str| {
        let config = with(&format!("{WIRELESS}{lines}")).map(carplay);
        config.map(|config| config.bluetooth.expect("设备具备蓝牙").casting)
    };
    let quiet = |millis: u16| Casting::Quiet(Interval::from_millis(millis).expect("在范围之内"));
    // 没有给出时安静，间隔 500 毫秒。
    assert_eq!(casting(""), Ok(quiet(500)));
    assert_eq!(Interval::default().millis(), 500);
    assert_eq!(casting("bluetooth-while-casting = quiet\n"), Ok(quiet(500)));
    assert_eq!(
        casting("bluetooth-while-casting = keep\n"),
        Ok(Casting::Keep)
    );
    assert_eq!(casting("bluetooth-sniff-interval = 100\n"), Ok(quiet(100)));
    let both = "bluetooth-while-casting = quiet\nbluetooth-sniff-interval = 1280\n";
    assert_eq!(casting(both), Ok(quiet(1280)));

    let range = "bluetooth-sniff-interval 应当是 100 至 1280 的整数";
    for value in ["99", "1281", "0", "-500", "500ms", "", "65536"] {
        let line = format!("bluetooth-sniff-interval = {value}\n");
        assert_eq!(casting(&line), Err(range.to_string()), "{value}");
    }
    for value in ["", "off", "Quiet", "yes"] {
        let line = format!("bluetooth-while-casting = {value}\n");
        let said = "bluetooth-while-casting 应当是 quiet 或 keep";
        assert_eq!(casting(&line), Err(said.to_string()), "{value}");
    }
    // 不改变蓝牙时间隔没有用处。
    let unused = "bluetooth-while-casting = keep\nbluetooth-sniff-interval = 500\n";
    let said = "bluetooth-sniff-interval 只在 bluetooth-while-casting 为 quiet 时使用";
    assert_eq!(casting(unused), Err(said.to_string()));
}

#[test]
fn the_pairing_window_lasts_one_to_three_minutes_and_three_unless_given() {
    let window = |lines: &str| {
        let config = with(&format!("bluetooth = yes\n{lines}")).map(carplay);
        config.map(|config| config.bluetooth.expect("设备具备蓝牙").window)
    };
    let seconds = |seconds: u64| Ok(Duration::from_secs(seconds));
    assert_eq!(window(""), seconds(180));
    for given in [60, 61, 120, 179, 180] {
        let line = format!("pairing-window = {given}\n");
        assert_eq!(window(&line), seconds(given));
    }
    let range = "pairing-window 应当是 60 至 180 的整数";
    for value in [
        "59",
        "181",
        "0",
        "-60",
        "3m",
        "",
        "120.5",
        "99999999999999999999",
    ] {
        let line = format!("pairing-window = {value}\n");
        assert_eq!(window(&line), Err(range.to_string()), "{value}");
    }
    // 有配件身份时同样采用。
    let identified = with(&format!("{WIRELESS}pairing-window = 90\n")).map(carplay);
    let identified = identified
        .expect("可以采用")
        .bluetooth
        .expect("设备具备蓝牙");
    assert_eq!(identified.window, Duration::from_secs(90));
}

#[test]
fn the_panel_is_a_button_on_an_input_device_and_a_light_each_of_which_may_be_absent() {
    let panel = |lines: &str| {
        let config = with(&format!("bluetooth = yes\n{lines}")).map(carplay);
        config.map(|config| config.bluetooth.expect("设备具备蓝牙").panel)
    };
    let button = |device: &str, key: u16| {
        Some(Button {
            device: PathBuf::from(device),
            key,
        })
    };
    assert_eq!(panel(""), Ok(Panel::default()));
    assert_eq!(
        Panel::default(),
        Panel {
            button: None,
            light: None
        }
    );

    // 按键与指示灯各自给出；键码没有给出时是重启键的键码。
    let (device, light) = ("/dev/input/event1", "/sys/class/leds/blue:wan");
    assert_eq!(BUTTON_KEY, 408);
    assert_eq!(
        panel(&format!("pairing-button = {device}\n")),
        Ok(Panel {
            button: button(device, 408),
            light: None,
        })
    );
    assert_eq!(
        panel(&format!("pairing-light = {light}\n")),
        Ok(Panel {
            button: None,
            light: Some(PathBuf::from(light)),
        })
    );
    for key in [1, 116, 767] {
        let lines = format!(
            "pairing-light = {light}\npairing-button-key = {key}\npairing-button = {device}\n"
        );
        assert_eq!(
            panel(&lines),
            Ok(Panel {
                button: button(device, key),
                light: Some(PathBuf::from(light)),
            })
        );
    }

    let range = "pairing-button-key 应当是 1 至 767 的整数";
    assert_eq!(MOST_KEY, 767);
    for value in ["0", "768", "-1", "KEY_RESTART", "", "0x198", "65536"] {
        let lines = format!("pairing-button = {device}\npairing-button-key = {value}\n");
        assert_eq!(panel(&lines), Err(range.to_string()), "{value}");
    }
    assert_eq!(
        panel("pairing-button-key = 408\n"),
        Err("pairing-button-key 只与 pairing-button 一并给出".to_string())
    );
    assert_eq!(
        panel("pairing-button =\n"),
        Err("pairing-button 应当是一个路径".to_string())
    );
    assert_eq!(
        panel("pairing-light =\n"),
        Err("pairing-light 应当是一个路径".to_string())
    );
    // 键码只在设备具备蓝牙时使用，与其余各项相同。
    assert_eq!(
        with("pairing-button-key = 408").expect_err("应当无法采用"),
        "pairing-button-key 只在 bluetooth 为 yes 时使用"
    );
}

#[test]
fn the_items_used_only_with_bluetooth_are_refused_without_it() {
    for line in [
        "bus = /tmp/bus",
        "hotspot-name = CastLink",
        "hotspot-password = box-secret-1",
        "hotspot-channel = 36",
        "bluetooth-while-casting = keep",
        "bluetooth-sniff-interval = 500",
        "pairing-window = 120",
        "pairing-button = /dev/input/event1",
        "pairing-light = /sys/class/leds/blue:wan",
    ] {
        let name = line.split(' ').next().expect("有名称");
        let said = format!("{name} 只在 bluetooth 为 yes 时使用");
        assert_eq!(with(line).expect_err("应当无法采用"), said);
        let explicit = format!("bluetooth = no\n{line}");
        assert_eq!(with(&explicit).expect_err("应当无法采用"), said);
    }
}

#[test]
fn the_name_and_the_pin_follow_the_rules_of_the_page_and_the_host_and_package_are_not_empty() {
    let replaced = |name: &str, value: &str| format!("{}{name} = {value}\n", without(name));
    // 名称至多 63 字节，不含控制字符。
    let longest = "屏".repeat(21);
    let kept = Config::parse(&replaced("name", &longest)).expect("可以采用");
    assert_eq!(kept.common.name, longest);
    let said = "name 至多 63 个字节，不含控制字符";
    assert_eq!(reason(&replaced("name", &format!("{longest}x"))), said);
    assert_eq!(reason(&replaced("name", "前\u{7}排")), said);
    // 配对口令是 4 至 8 位数字。
    for pin in ["1234", "12345678"] {
        assert!(Config::parse(&replaced("pin", pin)).is_ok(), "{pin}");
    }
    for pin in ["123", "123456789", "48 26", "abcd", "１２３４"] {
        let said = "pin 应当是 4 至 8 位数字";
        assert_eq!(reason(&replaced("pin", pin)), said, "{pin}");
    }
    // 主机名与应用包名给出时不能为空；主机名至多 63 字节。
    assert_eq!(
        with("host =").expect_err("应当无法采用"),
        "host 不能为空，至多 63 个字节"
    );
    let long = format!("host = {}", "h".repeat(64));
    assert_eq!(
        with(&long).expect_err("应当无法采用"),
        "host 不能为空，至多 63 个字节"
    );
    let fits = with(&format!("host = {}", "h".repeat(63))).expect("可以采用");
    assert_eq!(fits.common.host.len(), 63);
    assert_eq!(
        with("package =").expect_err("应当无法采用"),
        "package 不能为空"
    );
}

#[test]
fn multicast_goes_through_the_announced_address_unless_given_otherwise() {
    let multicast = |more: &str| with(more).expect("可以采用").common.multicast;
    let announced = Ipv4Addr::new(192, 168, 50, 1);
    assert_eq!(multicast(""), None);
    assert_eq!(multicast("announce = 192.168.50.1\n"), Some(announced));
    let both = "announce = 192.168.50.1\nmulticast = 10.0.0.1\n";
    assert_eq!(multicast(both), Some(Ipv4Addr::new(10, 0, 0, 1)));
    assert_eq!(
        multicast("multicast = 10.0.0.1\n"),
        Some(Ipv4Addr::new(10, 0, 0, 1))
    );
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
        with("page = 65535").map(|config| config.common.page),
        Ok(Some(65535))
    );
    assert_eq!(
        with("page = 1").map(|config| config.common.page),
        Ok(Some(1))
    );
    assert_eq!(
        with("browser = 65535").map(|config| config.common.browser),
        Ok(Some(65535))
    );
    // 两项均没有给出时不视为同一个端口；给出不同的端口时各自采用。
    assert_eq!(
        with("page = 80\nbrowser = 81").map(|config| (config.common.page, config.common.browser)),
        Ok((Some(80), Some(81)))
    );
    for (line, said) in optional {
        assert_eq!(with(line).expect_err("应当无法采用"), said, "{line}");
    }
}

#[test]
fn the_protocol_toward_the_car_is_one_of_two_and_each_takes_its_own_items() {
    let protocol = |more: &str| with(more).map(|config| config.common.car_protocol);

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
        let config = Config::parse(&text).map(|config| config.common);
        config.map(|common| (common.car.is_some(), common.neighbours.is_some()))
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

/// 手机一侧的协议是 Android Auto 时必须给出的各项，以及车机的地址。
const ANDROID: &str = "\
name = 前排的屏
phone-protocol = androidauto
androidauto-identity = /etc/castlink/androidauto
data = /var/lib/castlink
car = 192.168.43.1
";

#[test]
fn the_protocol_toward_the_phone_is_one_of_three_and_each_takes_its_own_items() {
    // 没有给出时是 CarPlay；三种协议各有名称，其他取值不被采用。
    let android = |more: &str| with(more).map(android_auto);
    assert_eq!(android(""), Ok(None));
    assert_eq!(android("phone-protocol = carplay"), Ok(None));
    for unknown in ["phone-protocol = AndroidAuto", "phone-protocol ="] {
        let expected = "phone-protocol 应当是 carplay、androidauto 或 carlife".to_string();
        assert_eq!(android(unknown), Err(expected), "{unknown}");
    }

    // Android Auto：握手所出示的证书与私钥所在的目录必须给出；默认等待手机连接，报告行驶期间的各项限制。
    let config = Config::parse(ANDROID).expect("可以采用");
    let expected = AndroidAuto {
        identity: PathBuf::from("/etc/castlink/androidauto"),
        phone: None,
        parked: false,
    };
    assert_eq!(config.phone, Phone::AndroidAuto(expected));
    assert_eq!(config.common.name, "前排的屏");
    let with = |more: &str| {
        let config = Config::parse(&format!("{ANDROID}{more}"));
        config.map(|config| android_auto(config).expect("是 Android Auto"))
    };
    let given = with("androidauto-phone = 127.0.0.1:5277\nandroidauto-parked = yes");
    let given = given.expect("可以采用");
    let phone = "127.0.0.1:5277".parse().expect("是地址与端口");
    assert_eq!((given.phone, given.parked), (Some(phone), true));
    assert_eq!(
        with("androidauto-parked = no").map(|given| given.parked),
        Ok(false)
    );
    assert_eq!(
        with("androidauto-phone = 127.0.0.1"),
        Err("androidauto-phone 应当是地址与端口，例如 192.0.2.7:5277".to_string())
    );
    assert_eq!(
        with("androidauto-parked = maybe"),
        Err("androidauto-parked 应当是 yes 或 no".to_string())
    );
    let unidentified = ANDROID.replace("androidauto-identity = /etc/castlink/androidauto\n", "");
    assert_eq!(reason(&unidentified), "缺少 androidauto-identity");
    let emptied = format!("{unidentified}androidauto-identity =\n");
    assert_eq!(reason(&emptied), "androidauto-identity 不能为空");

    // 只为 CarPlay 所用的各项此时不得给出。
    let carplay = [
        "device-id = 02:00:5E:10:00:01",
        "pin = 3939",
        "announce = 192.168.43.9",
        "identity = /etc/castlink/mfi",
        "bluetooth = no",
    ];
    for line in carplay {
        let name = line.split(' ').next().expect("有名称");
        let expected = format!("{name} 只在 phone-protocol 为 carplay 时使用");
        assert_eq!(with(line), Err(expected));
    }
    // 只为 Android Auto 所用的各项在协议是 CarPlay 时不得给出。
    let android_auto = [
        "androidauto-identity = /etc/castlink/androidauto",
        "androidauto-phone = 127.0.0.1:5277",
        "androidauto-parked = yes",
    ];
    for line in android_auto {
        let name = line.split(' ').next().expect("有名称");
        let expected = format!("{name} 只在 phone-protocol 为 androidauto 时使用");
        assert_eq!(android(line), Err(expected));
    }
    // 其余各项各种协议通用。
    let common = "car-protocol = carlife\nright-hand-drive = yes\npage = 80\nbrowser = 8080\n\
                  screen-width-mm = 310\n";
    let config = Config::parse(&format!("{ANDROID}{common}")).expect("可以采用");
    let common = config.common;
    assert_eq!(common.car_protocol, CarProtocol::CarLife);
    assert!(common.right_hand_drive);
    assert_eq!((common.page, common.browser), (Some(80), Some(8080)));
    assert_eq!(common.width_mm, 310);
}

/// 手机一侧的协议是 CarLife 时必须给出的各项，以及车机的地址。
const CARLIFE: &str = "\
name = 前排的屏
phone-protocol = carlife
data = /var/lib/castlink
car = 192.168.43.1
";

#[test]
fn a_phone_on_carlife_needs_no_items_of_its_own_and_may_be_spared_the_encryption() {
    // 没有只为它所用的必须给出的项；默认要求手机加密内容。
    let config = Config::parse(CARLIFE).expect("可以采用");
    assert_eq!(config.phone, Phone::CarLife(CarLife { encrypts: true }));
    assert_eq!(config.common.name, "前排的屏");
    assert_eq!(config.common.car_protocol, CarProtocol::EasyConn);
    let with = |more: &str| Config::parse(&format!("{CARLIFE}{more}")).map(|config| config.phone);
    let encrypting = |encrypts| Ok(Phone::CarLife(CarLife { encrypts }));
    assert_eq!(with("carlife-encryption = yes"), encrypting(true));
    assert_eq!(with("carlife-encryption = no"), encrypting(false));
    assert_eq!(
        with("carlife-encryption = maybe"),
        Err("carlife-encryption 应当是 yes 或 no".to_string())
    );

    // 只为其他协议所用的各项此时不得给出。
    let others = [
        ("device-id = 02:00:5E:10:00:01", "carplay"),
        ("pin = 3939", "carplay"),
        ("announce = 192.168.43.9", "carplay"),
        ("identity = /etc/castlink/mfi", "carplay"),
        ("bluetooth = no", "carplay"),
        (
            "androidauto-identity = /etc/castlink/androidauto",
            "androidauto",
        ),
        ("androidauto-phone = 127.0.0.1:5277", "androidauto"),
        ("androidauto-parked = yes", "androidauto"),
    ];
    for (line, protocol) in others {
        let name = line.split(' ').next().expect("有名称");
        let expected = format!("{name} 只在 phone-protocol 为 {protocol} 时使用");
        assert_eq!(with(line), Err(expected));
    }
    // 只为它所用的一项在其他协议之下不得给出。
    let expected = "carlife-encryption 只在 phone-protocol 为 carlife 时使用".to_string();
    let line = "carlife-encryption = no";
    assert_eq!(
        Config::parse(&format!("{NEEDED}{line}")),
        Err(expected.clone())
    );
    assert_eq!(Config::parse(&format!("{ANDROID}{line}")), Err(expected));

    // 车机一侧的两种协议均可搭配。
    let config = Config::parse(&format!("{CARLIFE}car-protocol = carlife\n")).expect("可以采用");
    assert_eq!(config.common.car_protocol, CarProtocol::CarLife);
}

#[test]
fn what_the_phone_is_told_about_the_accessory_comes_from_the_configuration() {
    let text = format!("{NEEDED}screen-width-mm = 310\nright-hand-drive = yes\n");
    let config = Config::parse(&text).expect("可以采用");
    let identity = Identity::generate([7; 16], [9; 32]);
    let public = identity.public();
    let started = UNIX_EPOCH + Duration::from_secs(1_800_000_000);

    let told = settings(
        &config.common,
        &carplay(config.clone()),
        identity,
        [5; 32],
        started,
    );

    assert_eq!(told.name, "前排的屏");
    assert_eq!(told.device_id, "02:00:5E:10:00:01");
    assert_eq!(told.pin, "3939");
    assert_eq!((told.width_mm, told.right_hand_drive), (310, true));
    assert_eq!(told.identity.public(), public);
    assert_eq!(told.seed, [5; 32]);
    assert_eq!(told.epoch, epoch(started));
}

#[test]
fn what_the_user_changed_on_the_page_takes_the_place_of_what_the_file_gives() {
    let config = Config::parse(NEEDED).expect("可以采用");
    let (common, phone) = (config.common.clone(), carplay(config));
    // 没有更改过时即是配置给出的取值。
    let untouched = Preferences::default();
    assert_eq!(common.chosen(&untouched), common);
    assert_eq!(phone.chosen(&untouched), phone);
    // 更改过的名称与配对口令各自采用，其余各项不变。
    let changed = Preferences {
        name: Some("后排的屏".to_string()),
        pin: Some("4826".to_string()),
    };
    let renamed = Common {
        name: "后排的屏".to_string(),
        ..common.clone()
    };
    assert_eq!(common.chosen(&changed), renamed);
    let repinned = CarPlay {
        pin: "4826".to_string(),
        ..phone.clone()
    };
    assert_eq!(phone.chosen(&changed), repinned);
}

#[test]
fn a_car_on_a_usb_cable_is_given_by_the_function_directory_and_the_controller() {
    let cabled = |more: &str| {
        let text = format!("{}{more}", without("car"));
        Config::parse(&text).map(|config| config.common.usb)
    };
    let usb = Usb {
        functions: "/dev/usb-ffs/car".into(),
        attachment: "/sys/kernel/config/usb_gadget/g/UDC".into(),
        controller: "musb-hdrc.0".into(),
    };
    let directory = "car-usb = /dev/usb-ffs/car\n";
    let attachment = "car-usb-attachment = /sys/kernel/config/usb_gadget/g/UDC\n";
    let controller = "car-usb-controller = musb-hdrc.0\n";
    let all = format!("{directory}{attachment}{controller}");
    let reason = |text: String| cabled(&text).expect_err("不应采用");

    assert_eq!(cabled(""), Ok(None));
    assert_eq!(cabled(&all), Ok(Some(usb)));
    assert_eq!(
        reason(format!("{directory}{controller}")),
        "car-usb 给出时须给出 car-usb-attachment"
    );
    assert_eq!(
        reason(format!("{directory}{attachment}")),
        "car-usb 给出时须给出 car-usb-controller"
    );
    assert_eq!(
        reason(attachment.to_string()),
        "car-usb-attachment 只与 car-usb 一并给出"
    );
    assert_eq!(
        reason(controller.to_string()),
        "car-usb-controller 只与 car-usb 一并给出"
    );
    assert_eq!(
        reason(format!("car-usb =\n{attachment}{controller}")),
        "car-usb 应当是一个目录的路径"
    );
    assert_eq!(
        reason(format!("{directory}car-usb-attachment =\n{controller}")),
        "car-usb-attachment 不能为空"
    );
    assert_eq!(
        reason(format!("{directory}{attachment}car-usb-controller =\n")),
        "car-usb-controller 不能为空"
    );
    // 车机经线缆接入时不经网络寻找它，线缆上只有亿连。
    assert_eq!(
        reason(format!("{all}car = 192.168.43.1\n")),
        "car-usb 给出时不得给出 car 与 neighbours"
    );
    assert_eq!(
        reason(format!("{all}neighbours = /proc/net/arp\n")),
        "car-usb 给出时不得给出 car 与 neighbours"
    );
    assert_eq!(
        reason(format!("{all}car-protocol = carlife\n")),
        "car-usb 只在 car-protocol 为 easyconn 时使用"
    );
}
