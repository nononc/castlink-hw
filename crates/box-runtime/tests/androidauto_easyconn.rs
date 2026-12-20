//! Android Auto 接入、亿连接出的转接盒在仿真中面对虚拟的 Android 手机与虚拟亿连车机：车机要求的码流尺寸
//! 是协议规定的几种大小之一时，通过成对端点的一致性场景；不在其列时，两侧就画面无法达成一致。

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_conformance::model::audio::{Format, Lane};
use box_conformance::model::peer::{CarCommand, PhoneCommand, PhoneEvent};
use box_conformance::model::status::EndReason;
use box_conformance::model::video::Size;
use box_conformance::suite::{self, Joined};
use box_runtime::androidauto::{self, Identity};
use box_runtime::androidauto_easyconn::{converter, Converter};
use box_runtime::session::{Command, Event, Origin};
use box_sim::Sim;
use box_types::stream::Streams;
use box_types::{Beside, Passthrough, Stack};
use proto_androidauto::message::Unit;
use proto_androidauto::phone::{self, Phone};
use proto_androidauto::secure::forged::Forged;
use proto_androidauto::source::PORT;
use proto_easyconn::capture::Config;
use proto_easyconn::head_unit::{self, Car};
use proto_easyconn::sink;

/// 从 `from` 起逐一递增的 32 个字节。
fn counting(from: u8) -> [u8; 32] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

/// 现生成的身份：私钥是可用的最短的 1024 位。
fn forged(slot: &'static OnceLock<Identity>, seed: u8, organization: &str) -> Identity {
    let forge = || {
        let forged = Forged::new([seed; 32], 1024, organization).expect("生成身份");
        forged.identity().expect("身份可用")
    };
    slot.get_or_init(forge).clone()
}

/// 虚拟的 Android 手机，使用各协议的虚拟对端共用的命令与事件。
fn phone(boxed: IpAddr) -> Phone {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    Phone::new(phone::Settings {
        seed: counting(0x70),
        identity: forged(&IDENTITY, 0xA1, "phone"),
        suites: Vec::new(),
        name: "虚拟手机".to_string(),
        to: SocketAddr::new(boxed, PORT),
    })
}

/// 转接盒对手机扮演车机时的设定。
fn settings() -> androidauto::Settings {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    androidauto::Settings {
        seed: counting(0x05),
        identity: forged(&IDENTITY, 0xC1, "box"),
        suites: Vec::new(),
        name: "前排的屏".to_string(),
        unit: Unit::default(),
        width_mm: 0,
        right_hand_drive: false,
        parked: false,
        dial: None,
    }
}

/// 虚拟亿连车机，使用各协议的虚拟对端共用的命令与事件：它的屏区是 `width`×`height`。
fn car_of(width: u32, height: u32, boxed: IpAddr) -> Stack<Car, head_unit::Interpreter> {
    let manner = head_unit::Manner {
        capture: Config::h264(width, height),
        ..head_unit::Manner::default()
    };
    let interpreter = head_unit::Interpreter::new(&manner);
    Stack::new(Car::new(boxed, manner), interpreter)
}

/// 屏区为 1280×720 的车机：它要求的码流尺寸是协议规定的几种大小之一。
fn car(boxed: IpAddr) -> Stack<Car, head_unit::Interpreter> {
    car_of(1280, 720, boxed)
}

/// 转接盒对车机扮演手机时的设定。场景逐字节核对到达车机的声音，起播时垫入的静音另有用例覆盖，此处不垫入。
fn easyconn() -> sink::Settings {
    sink::Settings {
        cushion: None,
        ..sink::Settings::default()
    }
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流、朝车机的字节流。
type Ports = Beside<Passthrough<Streams>, Passthrough<Streams>>;

fn boxed(_phone: IpAddr, _car: IpAddr) -> Stack<Ports, Converter> {
    let ports = Beside::new(Passthrough::new(), Passthrough::new());
    Stack::new(ports, converter(settings(), easyconn()))
}

#[test]
fn a_phone_and_a_car_are_joined_through_the_box() {
    // 画面取车机要求的码流尺寸；手机的媒体声音到达车机；车机的麦克风提供手机接受的格式，麦克风因此可用。
    let joined = Joined {
        size: Size {
            width: 1280,
            height: 720,
        },
        sound: Some((
            Lane::Media,
            Format {
                sample_rate: 48_000,
                channels: 2,
            },
        )),
        microphone: true,
    };
    assert_eq!(suite::pair(phone, car, boxed), joined);
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections() {
    suite::disturbed(phone, car, boxed);
}

#[test]
fn a_car_that_asks_for_a_size_the_phone_cannot_give_gets_no_projection() {
    let mut sim = Sim::new(5);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
    // 屏区为 1908×672：码流尺寸是 1904×672，不在协议规定的几种大小之列。
    let car = sim.add_node("car", car_of(1908, 672, at));
    let phone = sim.add_node("phone", phone(at));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_secs(3));

    let events = suite::session_events(&mut sim, boxed);
    let failed = Event::Ended {
        reason: EndReason::NegotiationFailed,
        origin: Origin::Session,
    };
    assert_eq!(events, [failed], "两侧到齐之后应当以协商失败结束");
    // 手机没有得到画面。
    let told = sim.take_events(phone);
    let planned = |event: &PhoneEvent| matches!(event, PhoneEvent::Planned { .. });
    assert!(!told.iter().any(planned), "{told:?}");
}
