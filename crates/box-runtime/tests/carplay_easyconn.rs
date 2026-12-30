//! CarPlay 接入、亿连接出的转接盒在仿真中面对虚拟 iPhone 与虚拟亿连车机，通过成对端点的一致性场景；
//! 车机须经邀请才会接入时，由虚拟 iPhone 放映的一段码流连同声音送达车机；
//! 投屏期间断电后重新上电，凭此前交给存放处的配对记录重新投屏；
//! 手机先在网络上找到转接盒，再按找到的地址与端口接入；
//! 手机须经配件通道邀请才发起连接时，在配件通道上被邀请之后接入并投屏，转接盒断电后重新上电时再次被邀请；
//! 邀请失效之后才来的手机留在门外，配件通道再次发出邀请之后才被接纳；
//! 车机经 USB 线缆上的复用通道接入时，同样通过成对端点的一致性场景：车机一侧的主机先与转接盒配对，
//! 此后车机才连接转接盒上的端口；
//! 转接盒与车机尚不在同一网络时，先经低功耗蓝牙向车机请求热点并加入，再邀请车机；
//! 两侧均经邀请、车机的网络经蓝牙商定时，不论链路的状况如何，投屏无需任何命令即开始；
//! 手机打开的每一路声音为运行日志说明一次，不论它打开多少次。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_conformance::model::audio::{Format, Lane};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_conformance::model::video::Size;
use box_conformance::suite::{self, Joined};
use box_conformance::tone::{is_tone, tone};
use box_runtime::cable;
use box_runtime::carplay::{self, service, Wireless, IDENTITY, PHONES};
use box_runtime::carplay_easyconn::{converter, hosting, inviting, seeking, Converter, Radios};
use box_runtime::discovery::{self, discoverable, Discoverable, Responder};
use box_runtime::easyconn;
use box_runtime::hotspot::{self, Unusable};
use box_runtime::invitee::Invitee;
use box_runtime::journal::{Noticed, NoticedOf, Watched};
use box_runtime::presenter::{Presenter, Soundtrack};
use box_runtime::replay::Clip;
use box_runtime::session::{assemble, Command, Event};
use box_runtime::supervisor::{self, supervise, Phase, Policy, Supervised};
use box_sim::{
    sweep, Advertiser, Cable, End, Full, Hostable, Hotspot, Hotspots, Rng, Roster, Scanner, Shelf,
    Signer, Sim,
};
use box_types::datagram::Datagrams;
use box_types::lookup;
use box_types::stream::Streams;
use box_types::{Beside, Both, Either, Machine, Nothing, Passthrough, Stack};
use link_iap2::accessory::Wifi;
use link_iap2::phone as channel;
use link_lockdown::host::{Exit, Host as Preflight};
use link_mdns::browser::Browser;
use link_usbmux::host::Host;
use proto_carplay::info;
use proto_carplay::pairing::{Identity, Phones};
use proto_carplay::phone::{self, Phone};
use proto_carplay::receiver::{self, Records};
use proto_carplay::timing::Stamp;
use proto_easyconn::ble::car as radio;
use proto_easyconn::ble::message::{
    status, AccessPoint, CarNetwork, FromPhone, Password, MODE_DIRECT,
};
use proto_easyconn::ble::negotiator;
use proto_easyconn::business::Packet;
use proto_easyconn::head_unit::{self, Car};
use proto_easyconn::sink;

/// 单调时刻的起点对应的时刻：1900 年起的秒数与不足一秒的部分。手机与转接盒的时钟一致。
const EPOCH: Stamp = Stamp(3_975_000_000 << 32 | 0x4000_0000);
const PIN: &str = "3939";

/// 从 `from` 起逐一递增的 32 个字节。
fn counting(from: u8) -> [u8; 32] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

/// 转接盒作为配件的长期身份。
fn accessory() -> Identity {
    Identity::new(b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33", counting(0x20))
}

/// 车主的手机，已与转接盒配对。
fn owner() -> Identity {
    Identity::new(b"9A6F1C0E-7B2D-4F3A-8E15-0D4C6B7A2E91", counting(0x60))
}

/// 乘客的手机，同样已与转接盒配对。
fn passenger() -> Identity {
    Identity::new(b"3C8E5D1A-6F4B-4A2C-9D70-1E5B8A3F6C24", counting(0xA0))
}

/// 虚拟 iPhone，使用各协议的虚拟对端共用的命令与事件。`paired` 为假时它尚未与转接盒配对，接入时先按口令配对。
fn phone_that(paired: bool, boxed: IpAddr) -> Stack<Phone, phone::Interpreter> {
    Stack::new(Phone::new(boxed, manner(paired)), phone::Interpreter::new())
}

/// 车主的手机的身份，以及它是否已与转接盒配对。
fn manner(paired: bool) -> phone::Manner {
    phone::Manner {
        identity: owner(),
        accessory: paired.then(|| accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0x70),
        epoch: EPOCH,
    }
}

/// 已与转接盒配对的虚拟 iPhone。
fn phone(boxed: IpAddr) -> Stack<Phone, phone::Interpreter> {
    phone_that(true, boxed)
}

/// 已与转接盒配对、只采用未压缩格式的虚拟 iPhone：成对端点的一致性场景逐字节核对两个方向的声音。
fn plain_phone(boxed: IpAddr) -> Stack<Phone, phone::Interpreter> {
    let interpreter = phone::Interpreter::uncompressed();
    Stack::new(Phone::new(boxed, manner(true)), interpreter)
}

/// 虚拟亿连车机，使用各协议的虚拟对端共用的命令与事件。
fn car(boxed: IpAddr) -> Stack<Car, head_unit::Interpreter> {
    let manner = head_unit::Manner::default();
    let interpreter = head_unit::Interpreter::new(&manner);
    Stack::new(Car::new(boxed, manner), interpreter)
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处、朝车机的字节流。
/// 接收端下方属于配件自身的两处：配对记录的存放处，以及配件身份。
type Shelved = Beside<Shelf<Records>, Signer>;

fn shelved() -> Shelved {
    Beside::new(Shelf::new(), Signer::new())
}

type Ports = Beside<Beside<Passthrough<Full>, Shelved>, Passthrough<Streams>>;

/// 转接盒对手机扮演车机时的设定。
fn carplay() -> receiver::Settings {
    receiver::Settings {
        name: "前排的屏".to_string(),
        device_id: "02:00:5E:10:00:01".to_string(),
        identity: accessory(),
        pin: PIN.to_string(),
        seed: counting(0x05),
        width_mm: 180,
        right_hand_drive: false,
        epoch: EPOCH,
    }
}

/// 已与车主的手机配对的记录。
fn paired() -> Phones {
    let mut phones = Phones::new();
    phones.remember(owner().id(), owner().public());
    phones
}

/// 转接盒对车机扮演手机时的设定。场景逐字节核对到达车机的声音，起播时垫入的静音另有用例覆盖，此处不垫入。
fn easyconn() -> sink::Settings {
    sink::Settings {
        cushion: None,
        ..sink::Settings::default()
    }
}

fn boxed(_phone: IpAddr, _car: IpAddr) -> Stack<Ports, Converter> {
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Passthrough::new(),
    );
    Stack::new(ports, converter(carplay(), paired(), easyconn()))
}

#[test]
fn a_phone_and_a_car_are_joined_through_the_box() {
    let joined = suite::pair(plain_phone, car, boxed);

    // 车机的屏区为 1908×672，亿连采用按宏块对齐的码流尺寸；手机的媒体声音到达车机；
    // 通话一路与车机的麦克风采用同一种格式，麦克风因此可用。
    assert_eq!(
        joined,
        Joined {
            size: Size {
                width: 1904,
                height: 672,
            },
            sound: Some((
                Lane::Media,
                Format {
                    sample_rate: 48_000,
                    channels: 2,
                }
            )),
            microphone: true,
        }
    );
}

#[test]
fn a_second_paired_phone_that_keeps_coming_does_not_disturb_the_projection() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    // 两部手机放映的码流各有一帧是对方没有的。
    let clip = |units: &[&[u8]]| Clip::new(size, 25, &stream(units)).expect("码流可用");
    let (owned, ridden) = (
        clip(&[SPS, PPS, KEY, SECOND]),
        clip(&[SPS, PPS, KEY, THIRD]),
    );
    let mut sim = Sim::new(47);
    let at = Sim::nth_address(0);
    let mut phones = paired();
    phones.remember(passenger().id(), passenger().public());
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Passthrough::new(),
    );
    let converter = converter(carplay(), phones, easyconn());
    let boxed = sim.add_node("box", Stack::new(ports, converter));
    let car = sim.add_node("car", car(at));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);

    // 车主的手机放映一段码流。
    let showing = Stack::new(phone(at), Presenter::new(owned, None));
    sim.add_node("owner", showing);
    sim.run_for(Duration::from_secs(5));
    assert!(pictures(&sim.take_events(car)) > 50);
    suite::session_events(&mut sim, boxed);

    // 乘客的手机随后接入：它的连接被关闭之后，每隔一秒再来。
    let riding = phone::Manner {
        identity: passenger(),
        accessory: Some(accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0xB0),
        epoch: EPOCH,
    };
    let riding = Stack::new(Phone::new(at, riding), phone::Interpreter::new());
    sim.add_node(
        "passenger",
        Stack::new(riding, Presenter::new(ridden, None)),
    );
    sim.run_for(Duration::from_secs(60));

    assert_eq!(
        suite::session_events(&mut sim, boxed),
        [],
        "投屏没有中断，也没有重新开始"
    );
    let shown = shown(sim.take_events(car));
    assert!(
        shown.len() > 25 * 55,
        "车机在一分钟之内收到 {} 帧",
        shown.len()
    );
    let from_the_passenger = shown.iter().filter(|data| data.ends_with(THIRD)).count();
    assert_eq!(from_the_passenger, 0, "车机收到的画面全部来自车主的手机");
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections() {
    suite::disturbed(phone, car, boxed);
}

#[test]
fn what_outlasts_a_power_cycle_is_kept_under_these_names_and_read_back_whole() {
    // 名称与版本一经采用即不可更改：此前保存的内容按它们读回。
    assert_eq!((IDENTITY.name, IDENTITY.version), ("carplay-identity", 1));
    assert_eq!((PHONES.name, PHONES.version), ("carplay-phones", 1));

    let identity = accessory();
    let kept =
        (IDENTITY.decode)(IDENTITY.version, &(IDENTITY.encode)(&identity)).expect("可以读回");
    assert_eq!(
        (kept.id(), kept.public()),
        (identity.id(), identity.public())
    );

    let phones = paired();
    let kept = (PHONES.decode)(PHONES.version, &(PHONES.encode)(&phones));
    assert_eq!(kept, Some(phones));
}

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 仿真中的转接盒、车机与手机：两侧均已到齐，投屏已开始。
struct Projecting {
    sim: Sim,
    boxed: box_sim::Node<Stack<Ports, Converter>>,
    car: box_sim::Node<Stack<Car, head_unit::Interpreter>>,
    phone: box_sim::Node<Stack<Phone, phone::Interpreter>>,
}

impl Projecting {
    /// 手机与车机接入转接盒并开始投屏。`holding` 为真时车机暂不请求画面。
    fn begin(seed: u64, holding: bool) -> Self {
        let mut sim = Sim::new(seed);
        let at = Sim::nth_address(0);
        let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
        let car = sim.add_node("car", car(at));
        let phone = sim.add_node("phone", phone(at));
        sim.command(boxed, Command::Start);
        sim.command(car, CarCommand::Arrive);
        sim.command(car, CarCommand::Hold(holding));
        sim.command(phone, PhoneCommand::Join);
        sim.run_for(Duration::from_millis(500));
        let started = suite::session_events(&mut sim, boxed);
        assert!(
            matches!(started.as_slice(), [Event::Started(_)]),
            "{started:?}"
        );
        Projecting {
            sim,
            boxed,
            car,
            phone,
        }
    }

    /// 手机送出一帧画面。
    fn picture(&mut self, keyframe: bool, unit: &[u8]) {
        let data = stream(&[unit]);
        self.sim
            .command(self.phone, PhoneCommand::Picture { keyframe, data });
    }

    /// 自上次取走以来车机收到的各帧画面。
    fn shown(&mut self) -> Vec<Vec<u8>> {
        shown(self.sim.take_events(self.car))
    }
}

/// 车机收到的各帧画面。
fn shown(events: Vec<CarEvent>) -> Vec<Vec<u8>> {
    let picture = |event| match event {
        CarEvent::Picture { data, .. } => Some(data),
        _ => None,
    };
    events.into_iter().filter_map(picture).collect()
}

#[test]
fn a_keyframe_waiting_in_the_box_reaches_the_car_with_the_parameter_sets_it_came_with() {
    let mut scene = Projecting::begin(19, true);
    // 手机先后送出两组参数集与各自的关键帧；车机尚未请求画面，两帧均留在转接盒中。
    let later_sps: &[u8] = &[0x67, 0x64, 0x00, 0x20, 0xAC];
    let later_key: &[u8] = &[0x65, 0x88, 0x85];
    for (sps, key) in [(SPS, KEY), (later_sps, later_key)] {
        let sets = PhoneCommand::Configure(stream(&[sps, PPS]));
        scene.sim.command(scene.phone, sets);
        scene.picture(true, key);
        scene.sim.run_for(Duration::from_millis(100));
    }

    scene.sim.command(scene.car, CarCommand::Hold(false));
    scene.sim.run_for(Duration::from_millis(200));

    // 每一帧以它到达转接盒时的参数集开头：后到的参数集不配给先到的关键帧。
    let earlier = stream(&[SPS, PPS, KEY]);
    let later = stream(&[later_sps, PPS, later_key]);
    assert_eq!(scene.shown(), [earlier, later]);
    // 参数集没有变化时，其后的关键帧沿用同一组。
    scene.picture(true, KEY);
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(scene.shown(), [stream(&[later_sps, PPS, KEY])]);
}

#[test]
fn a_phone_that_joins_after_the_car_went_dark_learns_of_it_when_the_projection_starts() {
    let mut sim = Sim::new(31);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
    let car = sim.add_node("car", car(at));
    let phone = sim.add_node("phone", phone(at));
    sim.command(boxed, Command::Start);
    // 车机先到，并在手机接入之前切换到夜间的样式：此时没有投屏，这一报告无从送达手机。
    sim.command(car, CarCommand::Arrive);
    sim.run_for(Duration::from_millis(300));
    sim.command(car, CarCommand::Dark(true));
    sim.run_for(Duration::from_millis(300));

    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_millis(500));

    // 投屏开始时，车机此前报告的明暗送达手机。
    let told = sim.take_events(phone);
    assert!(told.contains(&PhoneEvent::Night(true)), "{told:?}");

    // 车机离开之后，另一台没有报告过明暗的车机接入：手机一侧按日间对待，不沿用此前的夜间。
    sim.command(car, CarCommand::Leave);
    sim.run_for(Duration::from_millis(500));
    sim.take_events(phone);
    sim.command(boxed, Command::Start);
    sim.command(phone, PhoneCommand::Join);
    sim.command(car, CarCommand::Arrive);
    sim.run_for(Duration::from_secs(1));
    let told = sim.take_events(phone);
    let planned = |event: &PhoneEvent| matches!(event, PhoneEvent::Planned { .. });
    assert!(told.iter().any(planned), "{told:?}");
    assert!(!told.contains(&PhoneEvent::Night(true)), "{told:?}");
}

#[test]
fn on_a_call_the_voices_pass_both_ways_between_the_phone_in_opus_and_the_car() {
    let mut scene = Projecting::begin(37, false);
    let speech = Format {
        sample_rate: 16_000,
        channels: 1,
    };

    scene.sim.take_events(scene.car);

    // 手机以通话的用途打开主声音流并请求麦克风：格式是 Opus。车机随即被要求打开麦克风。
    scene.sim.command(scene.phone, PhoneCommand::Listen(true));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(
        scene.sim.take_events(scene.car),
        [CarEvent::Listening(true)]
    );
    scene.sim.take_events(scene.phone);

    // 两个方向各持续一秒：手机每 20 毫秒送出一段对方的声音，车机的麦克风每 10 毫秒送出一段。
    for index in 0..50 {
        let far = PhoneCommand::Sound(tone(16_000, 1, index * 320, 320));
        scene.sim.command(scene.phone, far);
        for half in 0..2 {
            let near = tone(16_000, 1, (2 * index + half) * 160, 160);
            scene.sim.command(scene.car, CarCommand::Speak(near));
            scene.sim.run_for(Duration::from_millis(10));
        }
    }
    scene.sim.run_for(Duration::from_millis(200));

    // 车机：通话的声音按通话一路的格式开始出声一次（亿连的车机在播放音乐的通道上播放它），
    // 收到的是手机送出的声音。
    let seen = scene.sim.take_events(scene.car);
    let started = CarEvent::SoundStarted {
        lane: Lane::Media,
        format: speech,
    };
    assert_eq!(seen.first(), Some(&started));
    let mut far = Vec::new();
    for event in &seen[1..] {
        let CarEvent::Sound {
            lane: Lane::Media,
            data,
        } = event
        else {
            panic!("不是通话的声音：{event:?}");
        };
        far.extend_from_slice(data);
    }
    assert_eq!(far.len(), 50 * 640, "五十包，每包 20 毫秒");
    assert!(is_tone(&far, 16_000, 1));

    // 手机：收到的是车机麦克风的声音，每包 20 毫秒。
    let mut near = Vec::new();
    for event in scene.sim.take_events(scene.phone) {
        let PhoneEvent::Voice(data) = event else {
            panic!("不是麦克风的声音：{event:?}");
        };
        assert_eq!(data.len(), 640);
        near.extend(data);
    }
    assert_eq!(near.len(), 50 * 640);
    assert!(is_tone(&near, 16_000, 1));

    // 通话结束：该路声音停止，车机被要求关闭麦克风。
    scene.sim.command(scene.phone, PhoneCommand::Listen(false));
    scene.sim.run_for(Duration::from_millis(200));
    let seen = scene.sim.take_events(scene.car);
    assert!(
        seen.contains(&CarEvent::SoundStopped { lane: Lane::Media }),
        "{seen:?}"
    );
    assert!(seen.contains(&CarEvent::Listening(false)), "{seen:?}");
    assert_eq!(suite::session_events(&mut scene.sim, scene.boxed), []);
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

#[test]
fn checking_the_whole_box_while_it_projects_allocates_nothing() {
    let mut scene = Projecting::begin(29, false);
    // 画面与声音均在进行。
    let sets = PhoneCommand::Configure(stream(&[SPS, PPS]));
    scene.sim.command(scene.phone, sets);
    scene.picture(true, KEY);
    scene.sim.command(scene.phone, PhoneCommand::SoundStart);
    scene
        .sim
        .command(scene.phone, PhoneCommand::Sound(vec![0x11; 3_840]));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(scene.shown().len(), 1);
    let boxed = scene.sim.machine(scene.boxed);

    // 驱动在每次调用之后核对整台状态机内部的条件：投屏期间每秒调用数百次。
    let ((), usage) = box_budget::measure(|| {
        for _ in 0..1000 {
            assert_eq!(boxed.check(), Ok(()));
        }
    });

    assert_eq!(usage.allocations, 0);
}

/// 车机在握手中报告自身所用的命令：投屏期间再次发送时，车机的能力随之更新。
const CLIENT_INFO: u32 = 0x0001_0010;

#[test]
fn when_the_car_only_withdraws_touch_the_sound_goes_on_and_no_picture_is_lost() {
    let mut sim = Sim::new(23);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
    // 直接操作亿连的虚拟车机：由用例决定何时请求画面、何时再次报告自身。
    let car = sim.add_node("car", Car::new(at, head_unit::Manner::default()));
    let phone = sim.add_node("phone", phone(at));
    sim.command(boxed, Command::Start);
    sim.command(car, head_unit::Command::Dial);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_millis(500));
    let settle = |sim: &mut Sim| sim.run_for(Duration::from_millis(100));
    let picture = |sim: &mut Sim, keyframe: bool, unit: &[u8]| {
        let data = stream(&[unit]);
        sim.command(phone, PhoneCommand::Picture { keyframe, data });
        sim.run_for(Duration::from_millis(40));
    };

    // 媒体开始出声；关键帧被车机取走，其后的两帧留在转接盒中等待车机请求。
    sim.command(phone, PhoneCommand::SoundStart);
    sim.command(phone, PhoneCommand::Sound(vec![0x11; 3_840]));
    sim.command(phone, PhoneCommand::Configure(stream(&[SPS, PPS])));
    sim.command(car, head_unit::Command::Pull);
    picture(&mut sim, true, KEY);
    picture(&mut sim, false, SECOND);
    picture(&mut sim, false, THIRD);
    suite::session_events(&mut sim, boxed);

    // 车机再次报告自身，只有触控由有变无。
    let body = br#"{"HUID":"HU-TEST","supportScreenTouch":false}"#;
    let again = Packet::new(CLIENT_INFO, bytes::Bytes::from_static(body));
    sim.command(car, head_unit::Command::Ask(again));
    settle(&mut sim);
    let replanned = suite::session_events(&mut sim, boxed);
    assert!(
        matches!(replanned.as_slice(), [Event::Replanned(plan)] if !plan.inputs.touch),
        "{replanned:?}"
    );

    // 此后的声音与画面接着此前的送达。
    sim.command(phone, PhoneCommand::Sound(vec![0x22; 3_840]));
    let fourth: &[u8] = &[0x41, 0x9A, 0x03];
    picture(&mut sim, false, fourth);
    for _ in 0..3 {
        sim.command(car, head_unit::Command::Pull);
    }
    settle(&mut sim);

    let seen = sim.take_events(car);
    let heard: Vec<u8> = seen
        .iter()
        .filter_map(|event| match event {
            head_unit::Event::Sound { data, .. } => Some(data.to_vec()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(heard, [vec![0x11; 3_840], vec![0x22; 3_840]].concat());
    let stopped = |event: &head_unit::Event| matches!(event, head_unit::Event::SoundStopped(_));
    assert!(!seen.iter().any(stopped), "声音没有被要求停止");
    let started = |event: &&head_unit::Event| matches!(event, head_unit::Event::SoundStarted(_));
    assert_eq!(seen.iter().filter(started).count(), 1, "声音只开始一次");
    // 画面按到达转接盒的次序逐帧送达，没有跳过依赖的帧，也没有另行请求关键帧。
    let pictures: Vec<Vec<u8>> = seen
        .iter()
        .filter_map(|event| match event {
            head_unit::Event::Picture(data) => Some(data.to_vec()),
            _ => None,
        })
        .collect();
    let expected = [
        stream(&[SPS, PPS, KEY]),
        stream(&[SECOND]),
        stream(&[THIRD]),
        stream(&[fourth]),
    ];
    assert_eq!(pictures, expected);
    let asked = sim.take_events(phone);
    assert!(!asked.contains(&PhoneEvent::KeyframeAsked), "{asked:?}");
}

#[test]
fn a_clip_presented_by_the_phone_reaches_the_invited_car_with_its_sound() {
    // 车机的屏区为 1908×672 时亿连采用的码流尺寸。
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    // 媒体一路为 48 千赫、双声道、16 位：每 20 毫秒一段，两段的内容不同。
    let pieces: Vec<Vec<u8>> = [0x11, 0x22].map(|fill| vec![fill; 3_840]).to_vec();
    let soundtrack = Soundtrack {
        pieces: pieces.clone(),
        interval: Duration::from_millis(20),
    };

    let mut sim = Sim::new(11);
    let (box_at, car_at) = (Sim::nth_address(1), Sim::nth_address(2));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, Some(soundtrack)));
    let phone = sim.add_node("phone", presenting);
    // 朝车机的一侧多一道邀请所用的字节流。
    let ports = Beside::new(
        Beside::new(Passthrough::<Full>::new(), shelved()),
        Passthrough::<Both<Streams, Streams>>::new(),
    );
    let converting = inviting(carplay(), paired(), easyconn(), car_at, "org.example.box");
    let boxed = sim.add_node("box", Stack::new(ports, converting));
    let car = sim.add_node("car", car(box_at));

    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_secs(4));

    // 手机与车机先后到齐之后开始一次投屏，此后没有结束。
    let events = suite::session_events(&mut sim, boxed);
    let [Event::Started(plan)] = events.as_slice() else {
        panic!("应当恰好开始一次投屏：{events:?}");
    };
    assert_eq!(plan.video.as_ref().map(|video| video.size), Some(size));

    // 手机得知的画面即码流的大小，放映由此开始。
    let told = sim.take_events(phone);
    let planned = PhoneEvent::Planned {
        size,
        frame_rate: 30,
    };
    assert!(told.contains(&planned), "{told:?}");

    let seen = sim.take_events(car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size }));
    // 画面：自关键帧起，按码流中的次序循环；关键帧以参数集开头。
    let pictures: Vec<(bool, &[u8])> = seen
        .iter()
        .filter_map(|event| match event {
            CarEvent::Picture { keyframe, data } => Some((*keyframe, &data[..])),
            _ => None,
        })
        .collect();
    assert!(pictures.len() >= 30, "只有 {} 帧", pictures.len());
    let with_sets = stream(&[SPS, PPS, KEY]);
    let cycle = [
        (true, &with_sets[..]),
        (false, &stream(&[SECOND])[..]),
        (false, &stream(&[THIRD])[..]),
    ];
    for (index, picture) in pictures.iter().enumerate() {
        assert_eq!(*picture, cycle[index % 3], "第 {index} 帧");
    }
    // 声音：媒体一路开始出声，此后两段交替到达，逐字节相同。
    let started = CarEvent::SoundStarted {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    };
    assert_eq!(seen.iter().filter(|event| **event == started).count(), 1);
    let heard: Vec<u8> = seen
        .iter()
        .filter_map(|event| match event {
            CarEvent::Sound {
                lane: Lane::Media,
                data,
            } => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert!(heard.len() >= 50 * 3_840, "只有 {} 个字节", heard.len());
    let (whole, _) = heard.as_chunks::<3_840>();
    for (index, piece) in whole.iter().enumerate() {
        assert_eq!(piece[..], pieces[index % 2], "第 {index} 段");
    }
}

/// 仿真中接在邀请车机的转接盒下方的各个端口：朝车机的一侧多一道邀请所用的字节流。
type InvitingPorts =
    Beside<Beside<Passthrough<Full>, Shelved>, Passthrough<Both<Streams, Streams>>>;

/// 一次上电：其上叠有监督器、邀请车机的转接盒，已配对的手机取自 `phones`。
fn powered(
    phones: Phones,
    car: IpAddr,
) -> Stack<InvitingPorts, supervisor::Supervised<receiver::Receiver, box_runtime::easyconn::Invited>>
{
    let ports = Beside::new(
        Beside::new(Passthrough::<Full>::new(), shelved()),
        Passthrough::<Both<Streams, Streams>>::new(),
    );
    let converting = inviting(carplay(), phones, easyconn(), car, "org.example.box");
    Stack::new(ports, supervise(converting, Policy::default()))
}

/// 监督器上报的各次状态所处的阶段。
fn phases(events: &[supervisor::Event]) -> Vec<Phase> {
    let statuses = events.iter().filter_map(|event| match event {
        supervisor::Event::Status(status) => Some(status.phase),
        supervisor::Event::Session(_) => None,
    });
    statuses.collect()
}

/// 车机在这些事件中收到的画面的帧数。
fn pictures(events: &[CarEvent]) -> usize {
    let shown = |event: &&CarEvent| matches!(event, CarEvent::Picture { .. });
    events.iter().filter(shown).count()
}

#[test]
fn a_box_that_loses_power_while_projecting_projects_again_with_the_pairing_it_had_kept() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = || Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");

    // `restored` 为真时，重新上电的转接盒读回断电之前交给存放处的配对记录；为假时配对记录已经失去。
    let after_power_loss = |restored: bool| {
        let mut sim = Sim::new(13);
        let (box_at, car_at) = (Sim::nth_address(1), Sim::nth_address(2));
        // 手机尚未配对：第一次接入时按口令配对，此后只需验证。
        let presenting = Stack::new(phone_that(false, box_at), Presenter::new(clip(), None));
        let phone = sim.add_node("phone", presenting);
        let boxed = sim.add_node("box", powered(Phones::new(), car_at));
        let car = sim.add_node("car", car(box_at));

        // 没有任何命令：手机配对并接入，车机被邀请，投屏开始。
        sim.run_for(Duration::from_secs(6));
        assert_eq!(
            phases(&sim.take_events(boxed)).last(),
            Some(&Phase::Projecting)
        );
        assert!(pictures(&sim.take_events(car)) > 50);
        sim.take_events(phone);
        // 配对完成时，整份配对记录已交给存放处。
        let shelf = sim.machine(boxed).lower().left().right().left();
        let kept = shelf.kept().cloned().expect("配对记录已交来保存");
        assert_eq!(kept.iter().count(), 1);

        // 投屏期间断电，随即重新上电。
        let phones = if restored { kept } else { Phones::new() };
        sim.power_cycle(boxed, powered(phones, car_at));
        sim.run_for(Duration::from_secs(8));
        let seen = (
            phases(&sim.take_events(boxed)),
            sim.take_events(phone),
            sim.take_events(car),
        );
        // 手机再次接入时只作验证，不再配对：没有新的配对记录交给存放处。
        let shelf = sim.machine(boxed).lower().left().right().left();
        assert_eq!(shelf.kept(), None);
        seen
    };

    // 配对记录读回：两侧得知连接断开，各自返回，投屏重新开始，画面继续到达车机。
    let (boxed, phone, car) = after_power_loss(true);
    assert_eq!(boxed.first(), Some(&Phase::Waiting));
    assert_eq!(boxed.last(), Some(&Phase::Projecting));
    assert_eq!(phone[..2], [PhoneEvent::Stopped, PhoneEvent::Gone]);
    let planned = PhoneEvent::Planned {
        size,
        frame_rate: 30,
    };
    assert!(phone.contains(&planned), "{phone:?}");
    assert_eq!(car.first(), Some(&CarEvent::Gone));
    assert!(car.contains(&CarEvent::Began { size }));
    assert!(pictures(&car) > 50, "只有 {} 帧", pictures(&car));

    // 配对记录失去：手机凭它记下的配件公钥验证，转接盒已没有它的记录，投屏无法重新开始。
    let (boxed, phone, car) = after_power_loss(false);
    assert!(!boxed.contains(&Phase::Projecting), "{boxed:?}");
    assert!(!phone.contains(&planned));
    assert_eq!(pictures(&car), 0);
}

/// 每隔 10 毫秒查看一次转接盒，持续 `millis` 毫秒，如同运行它的每一轮：其间为运行日志新给出的各行。
fn noting<P, M>(
    sim: &mut Sim,
    boxed: box_sim::Node<Stack<P, M>>,
    noticed: &mut NoticedOf<M>,
    millis: u64,
) -> Vec<String>
where
    P: Machine,
    M: Machine<Down = P::Up> + Watched,
    Stack<P, M>: Hostable,
{
    let mut told = Vec::new();
    for _ in 0..millis / 10 {
        sim.run_for(Duration::from_millis(10));
        told.extend(noticed.notice(sim.machine(boxed).upper()));
    }
    told
}

/// 各行中说明手机的声音的几行。
fn about_sound(told: &[String]) -> Vec<&str> {
    let lines = told.iter().map(String::as_str);
    lines
        .filter(|line| line.starts_with("手机打开声音：") || line.starts_with("手机的声音"))
        .collect()
}

const MEDIA_OPENED: &str = "手机打开声音：媒体（流 100），未压缩 48000 Hz 双声道";
const MEDIA_ARRIVED: &str = "手机的声音开始到达并交给车机：媒体（流 100）";
const VOICE_RETURNED: &str = "车机麦克风的声音开始送回手机：通话（流 100）";

fn owned(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| line.to_string()).collect()
}

#[test]
fn a_sound_the_phone_opens_is_told_for_the_run_log_once_however_often_it_is_opened() {
    let mut sim = Sim::new(29);
    let (box_at, car_at) = (Sim::nth_address(1), Sim::nth_address(2));
    let phone = sim.add_node("phone", phone(box_at));
    let boxed = sim.add_node("box", powered(paired(), car_at));
    let car = sim.add_node("car", car(box_at));
    sim.command(phone, PhoneCommand::Join);
    let mut noticed = Noticed::default();

    // 投屏开始，手机尚未打开任何一路声音：各行说明的只是车机。
    let told = noting(&mut sim, boxed, &mut noticed, 4_000);
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    assert!(
        told.iter().any(|line| line.starts_with("结论：")),
        "{told:?}"
    );
    assert_eq!(about_sound(&told), [] as [&str; 0]);

    // 手机以媒体的用途打开主声音流：打开时说明，关闭时没有说明。改以通话的用途打开并请求麦克风：
    // 手机采用 Opus，另说明向车机索取的麦克风的格式。此后以同样的格式再次打开的各路不再说明。
    let call = "手机打开声音：通话（流 100），Opus 16000 Hz 单声道，解码为 16000 Hz 单声道；\
                麦克风 16000 Hz 单声道，编码之后送回";
    let steps = [
        (PhoneCommand::SoundStart, 1, &[MEDIA_OPENED][..]),
        (PhoneCommand::SoundStop, 0, &[]),
        (PhoneCommand::Listen(true), 1, &[call]),
        (PhoneCommand::Listen(false), 0, &[]),
        (PhoneCommand::SoundStart, 1, &[]),
        (PhoneCommand::SoundStop, 0, &[]),
        (PhoneCommand::Listen(true), 1, &[]),
        (PhoneCommand::Listen(false), 0, &[]),
    ];
    for (step, (command, open, lines)) in steps.into_iter().enumerate() {
        sim.command(phone, command);
        let told = noting(&mut sim, boxed, &mut noticed, 200);
        // 手机已打开的声音的路数：再次打开的各路确实打开过。
        let receiver = sim.machine(boxed).upper().lower().lower().left();
        assert_eq!(
            (told, receiver.sounds().count()),
            (owned(lines), open),
            "第 {step} 步"
        );
    }
    // 通话期间车机麦克风的声音开始送回手机时说明一次，此后的各段不再说明。
    sim.command(phone, PhoneCommand::Listen(true));
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), [] as [&str; 0]);
    for told in [&[VOICE_RETURNED][..], &[]] {
        sim.command(car, CarCommand::Speak(tone(16_000, 1, 0, 320)));
        assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), owned(told));
    }
    sim.command(phone, PhoneCommand::Listen(false));
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), [] as [&str; 0]);
    // 该路上的第一段声音到达并交给车机时说明一次，此后的各段不再说明。
    sim.command(phone, PhoneCommand::SoundStart);
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), [] as [&str; 0]);
    sim.command(phone, PhoneCommand::Sound(vec![0x11; 3_840]));
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), [MEDIA_ARRIVED]);
    sim.command(phone, PhoneCommand::Sound(vec![0x22; 3_840]));
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 200), [] as [&str; 0]);
    // 一路声音已打开而没有变化时，每一轮的查看没有任何一行，也不分配内存。
    let watched = sim.machine(boxed).upper();
    assert_eq!(watched.lower().lower().left().sounds().count(), 1);
    let (lines, usage) = box_budget::measure(|| {
        let looks = (0..1000).map(|_| noticed.notice(watched).len());
        looks.sum::<usize>()
    });
    assert_eq!((lines, usage.allocations), (0, 0));
    // 此前未曾查看时：第一次查看给出关于车机的各行，并得知投屏已经开始；已打开的各路声音自下一次查看起
    // 给出，其时投屏开始的一行已经写出。
    let mut fresh = Noticed::default();
    let first = fresh.notice(watched);
    assert!(
        first.last().is_some_and(|line| line.starts_with("结论：")),
        "{first:?}"
    );
    assert_eq!(fresh.notice(watched), [MEDIA_OPENED, MEDIA_ARRIVED]);
    assert_eq!(fresh.notice(watched), [] as [&str; 0]);
    // 其间投屏没有结束。
    assert_eq!(phases(&sim.take_events(boxed)), []);

    // 手机离开之后再来，投屏重新开始：关于车机的各行不再给出；此前说明过的各路声音在新的一次投屏之内
    // 重新说明，仍然各一次。
    sim.command(phone, PhoneCommand::Leave);
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 500), [] as [&str; 0]);
    sim.command(phone, PhoneCommand::Join);
    assert_eq!(
        noting(&mut sim, boxed, &mut noticed, 4_000),
        [] as [&str; 0]
    );
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    let again = [
        (PhoneCommand::SoundStart, &[MEDIA_OPENED][..]),
        (PhoneCommand::Sound(vec![0x11; 3_840]), &[MEDIA_ARRIVED]),
        (PhoneCommand::SoundStop, &[]),
        (PhoneCommand::SoundStart, &[]),
        (PhoneCommand::Sound(vec![0x22; 3_840]), &[]),
    ];
    for (step, (command, lines)) in again.into_iter().enumerate() {
        sim.command(phone, command);
        let told = noting(&mut sim, boxed, &mut noticed, 200);
        assert_eq!(told, owned(lines), "第 {step} 步");
    }
    // 上一次投屏期间查看过、此后未曾查看的一方：此刻已打开的各路声音与它上一次查看时相同，
    // 其间投屏重新开始过，各行同样重新给出。
    let watched = sim.machine(boxed).upper();
    assert_eq!(fresh.notice(watched), [] as [&str; 0]);
    assert_eq!(fresh.notice(watched), [MEDIA_OPENED, MEDIA_ARRIVED]);
}

#[test]
fn what_is_learned_of_the_car_and_of_the_sounds_between_two_looks_is_told_together() {
    let mut sim = Sim::new(31);
    let (box_at, car_at) = (Sim::nth_address(1), Sim::nth_address(2));
    let phone = sim.add_node("phone", phone(box_at));
    let boxed = sim.add_node("box", powered(paired(), car_at));
    // 直接操作亿连的虚拟车机：由用例决定它何时再次报告自身。
    let car = sim.add_node("car", Car::new(box_at, head_unit::Manner::default()));
    sim.command(phone, PhoneCommand::Join);
    let mut noticed = Noticed::default();
    noting(&mut sim, boxed, &mut noticed, 4_000);
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );

    // 两次查看之间，车机再次报告自身（触控由有变无），手机打开一路声音：一次查看给出二者，车机在前。
    let body = br#"{"HUID":"HU-TEST","supportScreenTouch":false}"#;
    let again = Packet::new(CLIENT_INFO, bytes::Bytes::from_static(body));
    sim.command(car, head_unit::Command::Ask(again));
    sim.command(phone, PhoneCommand::SoundStart);
    sim.run_for(Duration::from_millis(200));
    let told = noticed.notice(sim.machine(boxed).upper());

    let untouched = |line: &String| line.starts_with("结论：") && line.contains("触控无");
    assert_eq!(
        told.iter().filter(|line| untouched(line)).count(),
        1,
        "{told:?}"
    );
    assert_eq!(about_sound(&told), [MEDIA_OPENED]);
    assert_eq!(told.last().map(String::as_str), Some(MEDIA_OPENED));
}

#[test]
fn a_phone_finds_the_box_on_the_network_and_joins_at_the_address_and_port_it_found() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");

    let mut sim = Sim::new(17);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let IpAddr::V4(address) = box_at else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    // 转接盒的各个端口之后多一个公布服务所用的数据报端口。
    let ports = Beside::new(
        Beside::new(
            Beside::new(Passthrough::<Full>::new(), shelved()),
            Passthrough::<Both<Streams, Streams>>::new(),
        ),
        Passthrough::<Datagrams>::new(),
    );
    let converting = inviting(carplay(), paired(), easyconn(), car_at, "org.example.box");
    let found_by_phones = discoverable(supervise(converting, Policy::default()), 5);
    let boxed = sim.add_node("box", Stack::new(ports, found_by_phones));
    let car = sim.add_node("car", car(box_at));
    let publish = discovery::Command::Publish {
        host: discovery::Host {
            name: "castlink".to_string(),
            address,
        },
        service: service(&carplay()),
    };
    sim.command(boxed, Either::Right(publish));

    // 手机先在网络上按服务的类型查找。
    let looking = looking_for(&mut sim, info::SERVICE);
    sim.run_for(Duration::from_secs(2));
    let found = sim.take_events(looking);
    let [lookup::Notice::Found(found)] = found.as_slice() else {
        panic!("应当恰好找到一个实例：{found:?}");
    };
    assert_eq!(
        (found.name.as_str(), found.host.as_str(), found.port),
        ("前排的屏", "castlink.local", receiver::CONTROL)
    );
    // 附加说明即 CarPlay 的各项：其中有配件的设备标识、配对所用的标识与长期公钥。
    let notes = info::notes("02:00:5E:10:00:01", &accessory());
    let notes: Vec<(String, String)> = notes
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    assert_eq!(found.txt, notes);

    // 手机按找到的地址接入并放映：无需任何命令，投屏开始，画面到达车机。
    assert_eq!(found.address, address);
    let presenting = Stack::new(phone(IpAddr::V4(found.address)), Presenter::new(clip, None));
    sim.add_node("phone", presenting);
    sim.run_for(Duration::from_secs(4));

    // 转接盒上报的事以左侧标记；公布服务的状态机没有上报任何事。
    let reported = sim.take_events(boxed).into_iter().map(|event| match event {
        Either::Left(event) => event,
        Either::Right(event) => panic!("服务应当可以公布：{event:?}"),
    });
    let reported: Vec<supervisor::Event> = reported.collect();
    assert_eq!(phases(&reported).last(), Some(&Phase::Projecting));
    assert!(pictures(&sim.take_events(car)) > 50);
}

/// 配件通道上等待手机接入的端口。
const CHANNEL: u16 = 3_000;

/// 仿真中接在转接盒下方的各个端口，自左至右：朝手机的字节流与数据报、配对记录的存放处、配件通道的字节流、
/// 配件身份、朝车机的字节流与邀请所用的字节流、公布服务所用的数据报。
type WirelessPorts = Beside<
    Beside<
        Beside<Beside<Passthrough<Full>, Shelved>, Beside<Passthrough<Streams>, Signer>>,
        Passthrough<Both<Streams, Streams>>,
    >,
    Passthrough<Datagrams>,
>;

/// 两侧的对端均须经邀请才会接入的转接盒：其上叠有监督器，旁有公布服务的状态机。
type WirelessBox = Discoverable<Supervised<carplay::Invited, easyconn::Invited>>;

/// 一次上电：手机经配件通道邀请，车机经邀请接入；已配对的手机取自 `phones`。
fn wireless(phones: Phones, boxed: IpAddr, car: IpAddr) -> Stack<WirelessPorts, WirelessBox> {
    let ports = Beside::new(
        Beside::new(
            Beside::new(
                Beside::new(Passthrough::new(), shelved()),
                Beside::new(Passthrough::new(), Signer::new()),
            ),
            Passthrough::new(),
        ),
        Passthrough::new(),
    );
    let wireless = Wireless {
        channel: CHANNEL,
        address: boxed,
        hotspot: Some(Wifi::new("Box-AP", "password123", 36).expect("热点符合要求")),
    };
    let source = carplay::invited(carplay(), phones, wireless).expect("设备标识是硬件地址");
    let sink = easyconn::invited(car, "org.example.box", easyconn());
    let supervised = supervise(assemble(source, sink), Policy::default());
    Stack::new(ports, discoverable(supervised, 5))
}

/// 受邀的虚拟 iPhone：配件通道上的虚拟手机与尚未配对的虚拟 iPhone 并排，得到邀请之后才接入，接入之后放映。
type Courted =
    Stack<Stack<Beside<channel::Phone, Stack<Phone, phone::Interpreter>>, Invitee>, Presenter>;

fn courted(boxed: IpAddr, clip: Clip) -> Courted {
    courted_with(boxed, clip, None)
}

/// 同 [`courted`]，放映时另循环播放 `sound`。
fn courted_with(boxed: IpAddr, clip: Clip, sound: Option<Soundtrack>) -> Courted {
    let dialing = channel::Phone::new(SocketAddr::new(boxed, CHANNEL), channel::Manner::default());
    let phones = Beside::new(dialing, phone_that(false, boxed));
    Stack::new(
        Stack::new(phones, Invitee::new()),
        Presenter::new(clip, sound),
    )
}

/// 在网络上按类型查找服务的一个节点。
fn looking_for(sim: &mut Sim, kind: &str) -> box_sim::Node<Browser> {
    let looking = sim.add_node("looking", Browser::new());
    let kind = kind.to_string();
    sim.command(looking, lookup::Request::Seek { kind });
    looking
}

/// 监督器（并排时以左侧标记）上报的各次状态所处的阶段。
fn wireless_phases(
    sim: &mut Sim,
    boxed: box_sim::Node<Stack<WirelessPorts, WirelessBox>>,
) -> Vec<Phase> {
    let reported = sim.take_events(boxed).into_iter().map(|event| match event {
        Either::Left(event) => event,
        Either::Right(event) => panic!("服务应当可以公布：{event:?}"),
    });
    phases(&reported.collect::<Vec<supervisor::Event>>())
}

#[test]
fn a_phone_invited_over_the_accessory_channel_joins_and_is_invited_again_after_a_power_cycle() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(19);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let IpAddr::V4(address) = box_at else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    let publish = || {
        Either::Right(discovery::Command::Publish {
            host: discovery::Host {
                name: "castlink".to_string(),
                address,
            },
            service: service(&carplay()),
        })
    };
    let boxed = sim.add_node("box", wireless(Phones::new(), box_at, car_at));
    sim.command(boxed, publish());
    let car = sim.add_node("car", car(box_at));
    let phone = sim.add_node("phone", courted(box_at, clip));

    // 没有任何命令：手机在配件通道上被邀请，按口令配对并接入；车机被邀请；投屏开始。
    sim.run_for(Duration::from_secs(6));
    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
    // 邀请的内容：转接盒的地址、控制连接的端口、设备标识，以及要求手机先连接的热点。
    // 手机接入之后配件不再邀请，因此至此只有一次。
    let invited = channel::Invited {
        address: box_at.to_string(),
        port: receiver::CONTROL,
        device: "02:00:5E:10:00:01".to_string(),
        hotspot: Some(("Box-AP".to_string(), "password123".to_string(), 36, 2)),
    };
    let invitations = |sim: &Sim| sim.machine(phone).lower().upper().invitations().to_vec();
    assert_eq!(invitations(&sim), std::slice::from_ref(&invited));

    // 网络上公布的服务带有同一个设备标识：手机凭它认出邀请中的配件。
    let looking = looking_for(&mut sim, info::SERVICE);
    sim.run_for(Duration::from_secs(2));
    let found = sim.take_events(looking);
    let [lookup::Notice::Found(found)] = found.as_slice() else {
        panic!("应当恰好找到一个实例：{found:?}");
    };
    let identifier = ("deviceid".to_string(), invited.device.clone());
    assert!(found.txt.contains(&identifier), "{:?}", found.txt);
    assert_eq!((found.address, found.port), (address, invited.port));

    // 转接盒断电后重新上电，读回此前交给存放处的配对记录：配件通道随之断开，手机重新连接，
    // 再次被邀请，只作验证即接入，投屏重新开始。
    let shelf = sim
        .machine(boxed)
        .lower()
        .left()
        .left()
        .left()
        .right()
        .left();
    let kept = shelf.kept().cloned().expect("配对记录已交来保存");
    sim.take_events(car);
    sim.power_cycle(boxed, wireless(kept, box_at, car_at));
    sim.command(boxed, publish());
    sim.run_for(Duration::from_secs(8));

    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
    assert_eq!(invitations(&sim), [invited.clone(), invited]);
}

#[test]
fn a_sound_opened_by_a_phone_invited_over_the_accessory_channel_is_told_for_the_run_log() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    // 媒体一路为 48 千赫、双声道、16 位：每 20 毫秒一段。
    let soundtrack = Soundtrack {
        pieces: vec![vec![0x11; 3_840]],
        interval: Duration::from_millis(20),
    };
    let mut sim = Sim::new(23);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", wireless(Phones::new(), box_at, car_at));
    sim.add_node("car", car(box_at));
    sim.add_node("phone", courted_with(box_at, clip, Some(soundtrack)));
    let mut noticed = Noticed::default();

    // 手机在配件通道上被邀请，配对并接入，投屏开始之后放映：它打开的一路声音、该路上声音的到达各说明一次。
    let told = noting(&mut sim, boxed, &mut noticed, 6_000);

    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert_eq!(about_sound(&told), [MEDIA_OPENED, MEDIA_ARRIVED]);
}

#[test]
fn a_phone_that_comes_before_it_is_invited_waits_until_the_accessory_channel_invites_it() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(29);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", wireless(paired(), box_at, car_at));
    let car = sim.add_node("car", car(box_at));
    // 按先前的一次邀请前来的手机：配件通道此刻并未建立。
    let early = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", early);

    sim.run_for(Duration::from_secs(5));

    // 车机已到齐，手机留在门外：会话没有得知手机，投屏没有开始，手机的连接也没有被关闭。
    assert_eq!(wireless_phases(&mut sim, boxed), [Phase::Waiting; 2]);
    assert_eq!(pictures(&sim.take_events(car)), 0);

    // 配件通道建立，邀请发出：门外的手机随即被接纳，投屏开始；手机既已接入，配件不再邀请。
    let target = SocketAddr::new(box_at, CHANNEL);
    let dialing = channel::Phone::new(target, channel::Manner::default());
    let dialing = sim.add_node("channel", dialing);
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(20));

    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
    let invited = |event: &channel::Event| matches!(event, channel::Event::Invited(_));
    let invitations = sim.take_events(dialing).into_iter().filter(invited).count();
    assert_eq!(invitations, 1);
}

#[test]
fn a_phone_that_comes_after_the_accessory_channel_ended_waits_for_the_next_invitation() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(31);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", wireless(paired(), box_at, car_at));
    let car = sim.add_node("car", car(box_at));
    let target = SocketAddr::new(box_at, CHANNEL);
    let dialing = channel::Phone::new(target, channel::Manner::default());
    let dialing = sim.add_node("channel", dialing);

    // 邀请发出之后，手机前来之前，配件通道断开：已发出的邀请由此失效。
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(1));
    let invited = |event: &channel::Event| matches!(event, channel::Event::Invited(_));
    assert!(sim.take_events(dialing).iter().any(invited));
    sim.command(dialing, channel::Command::HangUp);
    sim.run_for(Duration::from_secs(1));
    let early = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", early);
    sim.run_for(Duration::from_secs(5));

    assert_eq!(wireless_phases(&mut sim, boxed), [Phase::Waiting; 2]);
    assert_eq!(pictures(&sim.take_events(car)), 0);

    // 配件通道重新建立，再次邀请：手机被接纳，投屏开始。
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(20));

    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
}

#[test]
fn a_phone_that_returns_on_an_invitation_already_used_waits_for_the_next_one() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(37);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", wireless(paired(), box_at, car_at));
    let car = sim.add_node("car", car(box_at));
    let target = SocketAddr::new(box_at, CHANNEL);
    let dialing = channel::Phone::new(target, channel::Manner::default());
    let dialing = sim.add_node("channel", dialing);
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(1));
    // 不待邀请即发起连接的一部手机：第一次前来时邀请有效，被接纳，投屏开始。
    let eager = || Stack::new(phone(box_at), Presenter::new(clip.clone(), None));
    let phone = sim.add_node("phone", eager());
    sim.run_for(Duration::from_secs(5));
    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    let invited = |event: &channel::Event| matches!(event, channel::Event::Invited(_));
    let invitations = |sim: &mut Sim| sim.take_events(dialing).into_iter().filter(invited).count();
    assert_eq!(invitations(&mut sim), 1);

    // 它的连接全部中断，它随即再来：所应的邀请已经用尽，配件通道并未断开，它留在门外。
    // 配件得知手机离开，一秒之后再次邀请；邀请发出之后再经过约定的时长，门外的手机才被接纳。
    sim.power_cycle(phone, eager());
    sim.run_for(Duration::from_millis(1500));
    assert_eq!(invitations(&mut sim), 1, "配件再次邀请");
    assert_ne!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting),
        "邀请刚刚发出，手机仍在门外"
    );
    sim.take_events(car);

    sim.run_for(Duration::from_secs(6));
    assert_eq!(invitations(&mut sim), 0, "手机既已接入，不再邀请");
    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
}

#[test]
fn while_the_phone_projects_the_accessory_channel_is_not_kept_open_for_it() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(41);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", wireless(paired(), box_at, car_at));
    let car = sim.add_node("car", car(box_at));
    let target = SocketAddr::new(box_at, CHANNEL);
    let dialing = channel::Phone::new(target, channel::Manner::default());
    let dialing = sim.add_node("channel", dialing);
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(1));
    let eager = || Stack::new(phone(box_at), Presenter::new(clip.clone(), None));
    let phone = sim.add_node("phone", eager());
    sim.run_for(Duration::from_secs(5));
    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    sim.take_events(dialing);
    sim.take_events(car);

    // 投屏开始之后，手机断开配件通道上的连接：转接盒不再监听配件通道，手机再次连接时无法建立。
    // 投屏不受影响。
    sim.command(dialing, channel::Command::HangUp);
    sim.run_for(Duration::from_secs(1));
    sim.take_events(dialing);
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(5));
    assert_eq!(sim.take_events(dialing), [channel::Event::Unreachable]);
    assert_eq!(wireless_phases(&mut sim, boxed), []);
    assert!(pictures(&sim.take_events(car)) > 50);

    // 手机的连接全部中断：转接盒重新监听配件通道，手机在其上再次得到邀请，随后接入并投屏。
    sim.power_cycle(phone, eager());
    sim.run_for(Duration::from_secs(1));
    sim.command(dialing, channel::Command::Dial);
    sim.run_for(Duration::from_secs(8));
    let invited = |event: &channel::Event| matches!(event, channel::Event::Invited(_));
    assert!(sim.take_events(dialing).iter().any(invited));
    assert_eq!(
        wireless_phases(&mut sim, boxed).last(),
        Some(&Phase::Projecting)
    );
    assert!(pictures(&sim.take_events(car)) > 50);
}

#[test]
fn on_the_accessory_channel_the_box_goes_by_its_carplay_name_and_invites_until_the_phone_joins() {
    let mut sim = Sim::new(23);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    sim.add_node("box", wireless(Phones::new(), box_at, car_at));
    // 只在配件通道上接入、此后并不发起连接的一部手机。
    let target = SocketAddr::new(box_at, CHANNEL);
    let phone = sim.add_node(
        "phone",
        channel::Phone::new(target, channel::Manner::default()),
    );
    sim.command(phone, channel::Command::Dial);

    sim.run_for(Duration::from_secs(1));

    // 证书与签名取自配件身份；名称是在手机上显示的名称；随即发出邀请。
    let invited = channel::Event::Invited(channel::Invited {
        address: box_at.to_string(),
        port: receiver::CONTROL,
        device: "02:00:5E:10:00:01".to_string(),
        hotspot: Some(("Box-AP".to_string(), "password123".to_string(), 36, 2)),
    });
    assert_eq!(
        sim.take_events(phone),
        [
            channel::Event::Linked,
            channel::Event::Certificate(Signer::CERTIFICATE.to_vec()),
            channel::Event::Verified(true),
            channel::Event::Named("前排的屏".to_string()),
            invited.clone(),
        ]
    );
    // 手机迟迟不接入：配件再邀请三次，此后不再邀请。
    sim.run_for(Duration::from_secs(60));
    assert_eq!(
        sim.take_events(phone),
        [invited.clone(), invited.clone(), invited]
    );
}

#[test]
fn inviting_the_phone_takes_a_device_identifier_in_the_form_of_a_hardware_address() {
    let assembled = |device_id: &str| {
        let settings = receiver::Settings {
            device_id: device_id.to_string(),
            ..carplay()
        };
        let wireless = Wireless {
            channel: CHANNEL,
            address: Sim::nth_address(0),
            hotspot: None,
        };
        carplay::invited(settings, Phones::new(), wireless).is_some()
    };

    for usable in [
        "02:00:5E:10:00:01",
        "02:00:5e:10:00:01",
        "FF:FF:FF:FF:FF:FF",
    ] {
        assert!(assembled(usable), "{usable}");
    }
    for unusable in [
        "",
        "02:00:5E:10:00",
        "02:00:5E:10:00:01:02",
        "02:00:5E:10:00:0G",
        "2:00:5E:10:00:01",
        "002:00:5E:10:00:01",
        "+2:00:5E:10:00:01",
        "02-00-5E-10-00-01",
        "02005E100001",
    ] {
        assert!(!assembled(unusable), "{unusable}");
    }
}

/// USB 线缆在仿真中占用的端口。
const CABLE: u16 = 9;

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处、通向车机的 USB 线缆。
type WiredPorts = Beside<Beside<Passthrough<Full>, Shelved>, Cable>;

/// 生成设备的公钥所用的字节。
const MATERIAL: [u8; cable::KEY] = [0x6B; cable::KEY];

/// CarPlay 接入、亿连经 USB 线缆接出的转接盒。
type WiredBox =
    Stack<WiredPorts, box_runtime::session::Assembled<receiver::Receiver, easyconn::Wired>>;

fn wired(_phone: IpAddr, _car: IpAddr) -> WiredBox {
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Cable::new(CABLE),
    );
    let source = receiver::Receiver::new(carplay(), paired());
    Stack::new(
        ports,
        assemble(source, easyconn::wired(MATERIAL, easyconn())),
    )
}

/// 车机在 USB 线缆的主机一端：虚拟主机经线缆连接转接盒，先在配对服务的端口上预检；
/// 预检通过之后，虚拟亿连车机才经它连接转接盒上的端口。
type Plugged = Stack<Stack<Host, Preflight>, Stack<Car, head_unit::Interpreter>>;

fn plugged(boxed: IpAddr) -> Plugged {
    let host = Host::new(SocketAddr::new(boxed, CABLE));
    Stack::new(Stack::new(host, Preflight::new()), car(boxed))
}

/// 主机不做预检的车机：虚拟亿连车机经复用通道直接连接转接盒上的端口。
fn unchecked(boxed: IpAddr) -> Stack<Host, Stack<Car, head_unit::Interpreter>> {
    Stack::new(Host::new(SocketAddr::new(boxed, CABLE)), car(boxed))
}

#[test]
fn a_phone_and_a_car_on_a_usb_cable_are_joined_through_the_box() {
    let joined = suite::pair(plain_phone, plugged, wired);

    // 协商的结果与车机经网络接入时相同：传输方式不改变两侧的能力。
    assert_eq!(joined, suite::pair(plain_phone, car, boxed));
    assert_eq!(
        joined.size,
        Size {
            width: 1904,
            height: 672,
        }
    );
    // 主机不做预检时同样如此：配对服务不妨碍直接连接其余端口的主机。
    assert_eq!(joined, suite::pair(plain_phone, unchecked, wired));
}

#[test]
fn the_host_of_the_car_pairs_with_the_box_first_and_only_starts_a_session_when_it_returns() {
    let mut sim = Sim::new(23);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", wired(Sim::nth_address(2), Sim::nth_address(1)));
    let car = sim.add_node("car", plugged(at));
    let phone = sim.add_node("phone", phone(at));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_secs(2));

    // 投屏已开始：车机是在主机与转接盒配对之后接入的。
    let started = suite::session_events(&mut sim, boxed);
    assert!(
        matches!(started.as_slice(), [Event::Started(_)]),
        "{started:?}"
    );
    let preflight = sim.machine(car).lower().upper();
    assert_eq!(preflight.last(), Some(Ok(Exit::Paired)));
    assert_eq!(preflight.runs(), 1);

    // 线缆被拔出又接入：投屏结束，手机随之离开。两侧再次接入时，主机凭保存的配对记录只开始会话，
    // 车机随后接入，投屏重新开始。
    let cable = sim.links().into_iter().find(|link| link.port == CABLE);
    sim.reset_link(cable.expect("线缆已接通").id);
    sim.run_for(Duration::from_secs(1));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_secs(10));

    let preflight = sim.machine(car).lower().upper();
    assert_eq!(preflight.last(), Some(Ok(Exit::Session)));
    let events = suite::session_events(&mut sim, boxed);
    assert!(
        matches!(events.last(), Some(Event::Started(_))),
        "{events:?}"
    );
}

/// 各行中说明配对服务的几行。
fn about_pairing(told: &[String]) -> Vec<&str> {
    let lines = told.iter().map(String::as_str);
    lines
        .filter(|line| line.starts_with("配对服务："))
        .collect()
}

#[test]
fn how_far_the_host_of_the_car_has_come_is_told_for_the_run_log_once_each_time_it_attaches() {
    let mut sim = Sim::new(23);
    let at = Sim::nth_address(0);
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Cable::new(CABLE),
    );
    let source = receiver::Receiver::new(carplay(), paired());
    let converting = assemble(source, easyconn::wired(MATERIAL, easyconn()));
    let boxed: box_sim::Node<Stack<WiredPorts, _>> = sim.add_node(
        "box",
        Stack::new(ports, supervise(converting, Policy::default())),
    );
    let car = sim.add_node("car", plugged(at));
    let phone = sim.add_node("phone", phone(at));
    let mut noticed = Noticed::default();

    // 主机接入之前没有关于配对服务的行。
    assert_eq!(noting(&mut sim, boxed, &mut noticed, 100), [] as [&str; 0]);

    // 主机与转接盒配对：开始、查看时主机所在的各步、通过各说明一次。每隔 10 毫秒查看一次，
    // 两次查看之间经过的各步不逐一说明。
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    let told = noting(&mut sim, boxed, &mut noticed, 2_000);
    assert_eq!(
        about_pairing(&told),
        [
            "配对服务：车机一侧的主机开始核对转接盒",
            "配对服务：主机进行到「读取设备的公钥」",
            "配对服务：主机进行到「配对」",
            "配对服务：核对通过，转接盒接受了主机的配对或会话",
        ]
    );

    // 线缆被拔出又接入：主机凭保存的配对记录只开始会话，各行在该次接入之内重新说明。
    let cable = sim.links().into_iter().find(|link| link.port == CABLE);
    sim.reset_link(cable.expect("线缆已接通").id);
    noting(&mut sim, boxed, &mut noticed, 1_000);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    let told = noting(&mut sim, boxed, &mut noticed, 10_000);
    assert_eq!(
        about_pairing(&told),
        [
            "配对服务：车机一侧的主机开始核对转接盒",
            "配对服务：主机进行到「开始会话」",
            "配对服务：核对通过，转接盒接受了主机的配对或会话",
        ]
    );
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections_on_the_usb_cable() {
    suite::disturbed(phone, plugged, wired);
}

#[test]
fn toward_a_car_on_a_usb_cable_the_medium_is_wired_whatever_the_settings_say() {
    use box_runtime::facing::Facing;
    use proto_easyconn::car::Medium;
    let given = sink::Settings {
        medium: Medium::Wireless,
        max_frame_rate: 24,
        ..sink::Settings::default()
    };

    let facing = easyconn::wired(MATERIAL, given);

    // 判定车机掉线的时限等随介质而定；其余各项设定原样采用。
    let settings = facing.sink().settings();
    assert_eq!(settings.medium, Medium::Wired);
    assert_eq!(settings.max_frame_rate, 24);
}

/// 低功耗蓝牙在仿真中占用的端口。
const RADIO: u16 = 13;

/// 车机：低功耗蓝牙上的虚拟车机与虚拟亿连车机并排。
type RadioCar = Beside<Stack<Advertiser, radio::Car>, Stack<Car, head_unit::Interpreter>>;

/// 低功耗蓝牙上按 `manner` 对待手机的车机。
fn radio_car_that(manner: radio::Manner, boxed: IpAddr) -> RadioCar {
    let bluetooth = Stack::new(Advertiser::new(RADIO, 180), radio::Car::new(manner));
    Beside::new(bluetooth, car(boxed))
}

/// 低功耗蓝牙上给出热点 `CarAP-1234` 的车机。
fn radio_car(boxed: IpAddr) -> RadioCar {
    radio_car_that(radio::Manner::default(), boxed)
}

/// 转接盒自身的热点。
fn own_hotspot() -> AccessPoint {
    AccessPoint {
        ssid: "Box-AP".to_string(),
        password: Password("box-secret-1".to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: None,
    }
}

/// 查找车机所用的各个端口：多播 DNS 所用的数据报、试探邻居所用的字节流、邻居表。
type Finding = Beside<Passthrough<Datagrams>, Beside<Passthrough<Streams>, Roster>>;

/// 邀请所用的字节流，与查找车机所用的各个端口。
type Reaching = Beside<Passthrough<Streams>, Finding>;

/// 邻居表中是 `neighbours` 时的 [`Reaching`]。
fn reaching(neighbours: &[IpAddr]) -> Reaching {
    let listed = neighbours.iter().filter_map(|address| match address {
        IpAddr::V4(address) => Some(*address),
        IpAddr::V6(_) => None,
    });
    let finding = Beside::new(
        Passthrough::new(),
        Beside::new(Passthrough::new(), Roster::new(listed)),
    );
    Beside::new(Passthrough::new(), finding)
}

/// 朝车机的一侧在仿真中的各个端口：字节流、低功耗蓝牙、无线网络、邀请所用的字节流、查找车机所用的各个端口。
type TowardCar = Beside<Passthrough<Streams>, Beside<Scanner, Beside<Hotspots, Reaching>>>;

/// 朝车机的一侧在仿真中的各个端口：车机在低功耗蓝牙上位于 `car`，转接盒所处的环境中只有热点 `hotspot`。
fn toward_car(car: IpAddr, hotspot: Hotspot) -> TowardCar {
    // 邻居表是空的：车机只由低功耗蓝牙上的协商与多播 DNS 上的查找得知。
    Beside::new(
        Passthrough::new(),
        Beside::new(
            Scanner::new(SocketAddr::new(car, RADIO)),
            Beside::new(Hotspots::new(vec![hotspot]), reaching(&[])),
        ),
    )
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处、朝车机的一侧（见 [`TowardCar`]）。
type NegotiatedPorts = Beside<Beside<Passthrough<Full>, Shelved>, TowardCar>;

/// CarPlay 接入、亿连接出，与车机的网络经低功耗蓝牙商定的转接盒，其上叠有监督器。
type NegotiatedBox = Supervised<receiver::Receiver, easyconn::Negotiated>;

/// 车机位于 `car`；它的热点加入之后经过 `lasts` 即不再可用。
fn negotiated(car: IpAddr, lasts: Option<Duration>) -> Stack<NegotiatedPorts, NegotiatedBox> {
    negotiated_with(
        car,
        car_hotspot(car, "car-secret-1", lasts),
        Some(own_hotspot()),
    )
}

/// 车机在低功耗蓝牙上给出的热点 `CarAP-1234`：密码为 `password`，网关是车机的地址。
fn car_hotspot(car: IpAddr, password: &str, lasts: Option<Duration>) -> Hotspot {
    let IpAddr::V4(gateway) = car else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    Hotspot {
        ssid: "CarAP-1234".to_string(),
        password: Some(password.to_string()),
        gateway: Some(gateway),
        lasts,
    }
}

/// 车机位于 `car`；转接盒所处的环境中只有热点 `hotspot`，转接盒自身的热点是 `own`。
fn negotiated_with(
    car: IpAddr,
    hotspot: Hotspot,
    own: Option<AccessPoint>,
) -> Stack<NegotiatedPorts, NegotiatedBox> {
    let toward_car = toward_car(car, hotspot);
    let ports = Beside::new(Beside::new(Passthrough::new(), shelved()), toward_car);
    let negotiation = easyconn::Negotiation {
        identity: negotiator::Settings {
            phone_type: 1,
            phone_id: "box-0001".to_string(),
        },
        package: "org.example.box".to_string(),
        hotspot: own,
    };
    let source = receiver::Receiver::new(carplay(), paired());
    let sink = easyconn::negotiated(negotiation, easyconn());
    Stack::new(ports, supervise(assemble(source, sink), Policy::default()))
}

/// 转接盒至今加入热点的次数。
fn joins(sim: &Sim, boxed: box_sim::Node<Stack<NegotiatedPorts, NegotiatedBox>>) -> usize {
    sim.machine(boxed)
        .lower()
        .right()
        .right()
        .right()
        .left()
        .joins()
}

/// 车机一侧的事件按来源分开：低功耗蓝牙上的，与亿连的。
fn sorted(events: Vec<Either<radio::Event, CarEvent>>) -> (Vec<radio::Event>, Vec<CarEvent>) {
    let (mut bluetooth, mut projected) = (Vec::new(), Vec::new());
    for event in events {
        match event {
            Either::Left(event) => bluetooth.push(event),
            Either::Right(event) => projected.push(event),
        }
    }
    (bluetooth, projected)
}

#[test]
fn the_box_asks_the_car_for_its_hotspot_over_bluetooth_joins_it_and_invites_the_car() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(29);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", negotiated(car_at, None));
    let car = sim.add_node("car", radio_car(box_at));
    sim.add_node(
        "phone",
        Stack::new(phone(box_at), Presenter::new(clip, None)),
    );

    // 没有任何命令：转接盒在蓝牙上自报身份、请求热点，加入车机给出的热点，邀请网关上的车机，投屏开始。
    sim.run_for(Duration::from_secs(10));
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    assert_eq!(joins(&sim, boxed), 1);
    let (bluetooth, projected) = sorted(sim.take_events(car));
    assert!(pictures(&projected) > 50);
    let introduction = FromPhone::ClientInfo {
        phone_type: 1,
        phone_id: "box-0001".to_string(),
    };
    // 车机接入之后协商结束，蓝牙上的连接随后断开。
    assert_eq!(
        bluetooth,
        [
            radio::Event::Connected,
            radio::Event::Heard(introduction),
            radio::Event::Heard(FromPhone::BuildNet),
            radio::Event::Disconnected,
        ]
    );

    // 此后蓝牙上不再有往来，投屏继续。
    sim.run_for(Duration::from_secs(20));
    let (bluetooth, projected) = sorted(sim.take_events(car));
    assert_eq!(bluetooth, []);
    assert!(pictures(&projected) > 300);
    assert_eq!(joins(&sim, boxed), 1);
}

#[test]
fn when_the_hotspot_of_the_car_is_lost_the_box_asks_for_it_and_joins_it_again() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(31);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    // 热点加入 15 秒之后不再可用。仿真中的网络并不随之断开：投屏不受影响。
    let lasts = Some(Duration::from_secs(15));
    let boxed = sim.add_node("box", negotiated(car_at, lasts));
    let car = sim.add_node("car", radio_car(box_at));
    sim.add_node(
        "phone",
        Stack::new(phone(box_at), Presenter::new(clip, None)),
    );

    sim.run_for(Duration::from_secs(10));
    assert_eq!(joins(&sim, boxed), 1);
    sim.take_events(car);

    // 热点不再可用之后，转接盒在蓝牙上再次请求热点并加入。
    sim.run_for(Duration::from_secs(20));
    assert_eq!(joins(&sim, boxed), 2);
    let (bluetooth, projected) = sorted(sim.take_events(car));
    let asked = |event: &&radio::Event| **event == radio::Event::Heard(FromPhone::BuildNet);
    assert_eq!(bluetooth.iter().filter(asked).count(), 1, "{bluetooth:?}");
    // 其间投屏没有结束。
    assert!(pictures(&projected) > 300);
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
}

#[test]
fn a_car_that_wants_a_hotspot_is_given_the_one_of_the_box_and_invited_where_it_says_it_is() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(37);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let IpAddr::V4(address) = car_at else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    // 车机要求连接手机的热点；得到热点之后推送它在该网络上的地址。
    let manner = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        address: Some(address),
        ..radio::Manner::default()
    };
    let boxed = sim.add_node("box", negotiated(car_at, None));
    let car = sim.add_node("car", radio_car_that(manner, box_at));
    sim.add_node(
        "phone",
        Stack::new(phone(box_at), Presenter::new(clip, None)),
    );

    sim.run_for(Duration::from_secs(10));

    // 转接盒把自身的热点交给车机，并未加入任何热点；车机推送地址之后被邀请，投屏开始。
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    assert_eq!(joins(&sim, boxed), 0);
    let (bluetooth, projected) = sorted(sim.take_events(car));
    assert!(pictures(&projected) > 50);
    let given = radio::Event::Heard(FromPhone::AccessPoint(own_hotspot()));
    assert!(bluetooth.contains(&given), "{bluetooth:?}");
}

#[test]
fn the_invitation_after_a_negotiation_names_the_package_the_box_was_given() {
    let mut sim = Sim::new(41);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    sim.add_node("box", negotiated(car_at, None));
    // 亿连的车机不经转换，直接上报它自身的事件。
    let bluetooth = Stack::new(
        Advertiser::new(RADIO, 180),
        radio::Car::new(radio::Manner::default()),
    );
    let projecting = Car::new(box_at, head_unit::Manner::default());
    let car = sim.add_node("car", Beside::new(bluetooth, projecting));

    sim.run_for(Duration::from_secs(10));

    let invited = head_unit::Event::Invited {
        comes: true,
        package: Some("org.example.box".to_string()),
    };
    let seen = sim.take_events(car);
    assert!(seen.contains(&Either::Right(invited)), "{seen:?}");
}

/// 仿真中接在整机下方的各个端口：朝手机的字节流与数据报、配对记录的存放处、配件通道的字节流、配件身份、
/// 朝车机的一侧（见 [`TowardCar`]）、公布服务所用的数据报。
type WholePorts = Beside<
    Beside<
        Beside<Beside<Passthrough<Full>, Shelved>, Beside<Passthrough<Streams>, Signer>>,
        TowardCar,
    >,
    Passthrough<Datagrams>,
>;

/// 整机：手机经配件通道邀请，车机的网络经低功耗蓝牙商定；其上叠有监督器，旁有公布服务的状态机。
type Whole = Discoverable<Supervised<carplay::Invited, easyconn::Negotiated>>;

fn whole(boxed: IpAddr, car: IpAddr, phones: Phones) -> Stack<WholePorts, Whole> {
    whole_where(boxed, car, phones, None)
}

/// 同 [`whole`]；车机的热点每次加入之后经过 `lasts` 即不再可用。
fn whole_where(
    boxed: IpAddr,
    car: IpAddr,
    phones: Phones,
    lasts: Option<Duration>,
) -> Stack<WholePorts, Whole> {
    let toward_car = toward_car(car, car_hotspot(car, "car-secret-1", lasts));
    let toward_phone = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Beside::new(Passthrough::new(), Signer::new()),
    );
    let ports = Beside::new(Beside::new(toward_phone, toward_car), Passthrough::new());
    let radios = Radios {
        hotspot: hosted(boxed),
        channel: CHANNEL,
        identity: negotiator::Settings {
            phone_type: 1,
            phone_id: "box-0001".to_string(),
        },
        package: "org.example.box".to_string(),
    };
    let hosting = hosting(carplay(), phones, easyconn(), radios).expect("设备标识是硬件地址");
    Stack::new(
        ports,
        discoverable(supervise(hosting, Policy::default()), 5),
    )
}

/// 转接盒自身提供的热点；转接盒在其上的地址是 `boxed`。
fn hosted(boxed: IpAddr) -> hotspot::Hotspot {
    let IpAddr::V4(address) = boxed else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    hotspot::Hotspot::new("Box-AP", "box-secret-1", 36, address).expect("热点符合要求")
}

/// 公布自身服务的车机：低功耗蓝牙上的虚拟车机与虚拟亿连车机之外，并排有公布服务的状态机。
type Announcing = Beside<RadioCar, Responder>;

/// 车机公布它的服务：它位于 `car`，在惯用的端口上等待邀请。
fn announce(car: IpAddr) -> discovery::Command {
    let IpAddr::V4(address) = car else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    let port = proto_easyconn::invite::PORT;
    let notes = [("port", port.to_string()), ("huid", "0f1e2d3c".to_string())];
    discovery::Command::Publish {
        host: discovery::Host {
            name: "car".to_string(),
            address,
        },
        service: discovery::Service {
            instance: "EasyConn".to_string(),
            kind: proto_easyconn::discovery::SERVICE.to_string(),
            port,
            txt: notes.map(|(key, value)| (key.to_string(), value)).into(),
        },
    }
}

/// 车机的三种做法随种子轮换：给出自身的热点；要求连接手机的热点，得到之后推送自身的地址；
/// 要求连接手机的热点而不推送地址，只在网络上公布它的服务。后者是此前连接过转接盒的热点的车机：
/// 它自行连接该热点，不经蓝牙告知地址。返回它在蓝牙上的做法，以及它是否公布服务。
fn ways_of(seed: u64, car: IpAddr) -> (radio::Manner, bool) {
    let wanting = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        address: None,
        ..radio::Manner::default()
    };
    match seed % 3 {
        2 => (wanting, true),
        _ => (manner_of(seed, car), false),
    }
}

/// 在仿真中加入位于 `car` 的车机，或使已加入的车机 `restarted` 重新启动：它的做法随种子而定（见 [`ways_of`]）。
fn vehicle(
    sim: &mut Sim,
    seed: u64,
    (car, boxed): (IpAddr, IpAddr),
    restarted: Option<box_sim::Node<Announcing>>,
) -> box_sim::Node<Announcing> {
    let (manner, publishes) = ways_of(seed, car);
    let machine = Beside::new(radio_car_that(manner, boxed), Responder::new(seed));
    let node = match restarted {
        Some(node) => {
            sim.power_cycle(node, machine);
            node
        }
        None => sim.add_node("car", machine),
    };
    if publishes {
        sim.command(node, Either::Right(announce(car)));
    }
    node
}

/// 公布自身服务的车机上报的事件中，蓝牙上的与亿连的。
fn of_the_car(
    events: Vec<Either<Either<radio::Event, CarEvent>, discovery::Event>>,
) -> (Vec<radio::Event>, Vec<CarEvent>) {
    let events = events.into_iter().map(|event| match event {
        Either::Left(event) => event,
        Either::Right(event) => panic!("服务应当可以公布：{event:?}"),
    });
    sorted(events.collect())
}

/// 车机在蓝牙上的两种做法随种子交替：给出自身的热点，或要求连接手机的热点并在得到之后推送自身的地址。
fn manner_of(seed: u64, car: IpAddr) -> radio::Manner {
    let IpAddr::V4(address) = car else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    if seed.is_multiple_of(2) {
        radio::Manner::default()
    } else {
        radio::Manner {
            statuses: vec![status::USES_PHONE_ACCESS_POINT],
            address: Some(address),
            ..radio::Manner::default()
        }
    }
}

#[test]
fn whatever_the_links_are_like_both_peers_are_brought_in_and_projection_begins() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    sweep(0..3, |seed| {
        // 每条链路的时延、块长与窗口，各节点的时钟，计算的时延与数据报的丢失、重复，均随种子而定。
        let mut sim = Sim::harsh(seed);
        let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
        let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
        let boxed = sim.add_node("box", whole(box_at, car_at, Phones::new()));
        let car = vehicle(&mut sim, seed, (car_at, box_at), None);
        sim.add_node("phone", courted(box_at, clip));

        // 没有任何命令：手机经配件通道被邀请并配对；转接盒在网络上找到车机，或经蓝牙与车机商定网络，
        // 随后邀请车机；投屏开始。
        sim.run_for(Duration::from_secs(30));
        let reported = sim.take_events(boxed).into_iter().map(|event| match event {
            Either::Left(event) => event,
            Either::Right(event) => panic!("没有要求公布服务：{event:?}"),
        });
        let reported: Vec<supervisor::Event> = reported.collect();
        assert_eq!(phases(&reported).last(), Some(&Phase::Projecting));
        sim.take_events(car);

        // 此后画面持续到达车机。
        sim.run_for(Duration::from_secs(10));
        let (_, projected) = of_the_car(sim.take_events(car));
        // 车机每请求一次得到一帧：链路的时延最长时，每秒仍有数帧。
        let shown = pictures(&projected);
        assert!(shown > 40, "只有 {shown} 帧");
    });
}

#[test]
fn whatever_is_cut_stalled_garbled_or_restarted_projection_comes_back_by_itself() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    // 每秒 5 帧：恢复与否不取决于帧率，帧率低时仿真中往来的数据少。
    let clip = || Clip::new(size, 5, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    sweep(0..3, |seed| {
        let mut sim = Sim::harsh(seed);
        let mut dice = Rng::new(seed);
        let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
        // 车机的热点每次加入之后 97 秒即不再可用：其间转接盒重新向车机请求热点并加入，投屏不因此中断。
        let lasts = Some(Duration::from_secs(97));
        let powered = |phones: Phones| whole_where(box_at, car_at, phones, lasts);
        let boxed = sim.add_node("box", powered(Phones::new()));
        let car = vehicle(&mut sim, seed, (car_at, box_at), None);
        let phone = sim.add_node("phone", courted(box_at, clip()));
        sim.run_for(Duration::from_secs(30));
        // 须保留到下一次上电的配对记录：转接盒每次交给存放处的一份。
        let mut kept = Phones::new();

        // 七种状况各出现一次，先后随种子而定；每一次选中的连接同样随种子而定。
        let first = dice.below(7);
        for round in 0..7 {
            let links = sim.links();
            assert!(
                !links.is_empty(),
                "种子 {seed} 第 {round} 轮：投屏期间应当有连接"
            );
            let one = links[dice.below(links.len() as u64) as usize].id;
            let trouble = (first + round) % 7;
            match trouble {
                // 切断一条连接。
                0 => sim.reset_link(one),
                // 切断每一条连接。
                1 => {
                    for link in links {
                        if sim.links().iter().any(|open| open.id == link.id) {
                            sim.reset_link(link.id);
                        }
                    }
                }
                // 一条连接在两个方向上停滞 20 秒：数据既不到达，连接也不关闭。
                2 => {
                    for toward in [End::Initiator, End::Acceptor] {
                        sim.stall(one, toward);
                    }
                    sim.run_for(Duration::from_secs(20));
                    if sim.links().iter().any(|open| open.id == one) {
                        for toward in [End::Initiator, End::Acceptor] {
                            sim.resume(one, toward);
                        }
                    }
                }
                // 3 秒之内，各条连接上的数据均可能被改坏。
                3 => {
                    for link in &links {
                        for toward in [End::Initiator, End::Acceptor] {
                            sim.garble(link.id, toward, 200);
                        }
                    }
                    sim.run_for(Duration::from_secs(3));
                    for link in sim.links() {
                        for toward in [End::Initiator, End::Acceptor] {
                            sim.garble(link.id, toward, 0);
                        }
                    }
                }
                // 转接盒断电后重新上电，读回此前交给存放处的配对记录。
                4 => {
                    let shelf = sim
                        .machine(boxed)
                        .lower()
                        .left()
                        .left()
                        .left()
                        .right()
                        .left();
                    kept = shelf.kept().cloned().unwrap_or(kept);
                    sim.power_cycle(boxed, powered(kept.clone()));
                }
                // 车机重新启动：它在蓝牙上与网络上均从头开始。
                5 => {
                    vehicle(&mut sim, seed, (car_at, box_at), Some(car));
                }
                // 手机重新启动：它不再记得此前的配对，重新接入时按口令配对。
                _ => sim.power_cycle(phone, courted(box_at, clip())),
            }

            // 没有任何命令：一段时间之后投屏已经恢复，画面持续到达车机。
            sim.run_for(Duration::from_secs(60));
            sim.take_events(car);
            sim.run_for(Duration::from_secs(10));
            let (_, projected) = of_the_car(sim.take_events(car));
            let shown = pictures(&projected);
            assert!(
                shown > 30,
                "种子 {seed} 第 {round} 轮（第 {trouble} 种状况）之后只有 {shown} 帧"
            );
            sim.take_events(boxed);
        }
    });
}

/// 只在低功耗蓝牙上出现的车机：它的邀请端口无人监听。
fn radio_only(manner: radio::Manner) -> Stack<Advertiser, radio::Car> {
    Stack::new(Advertiser::new(RADIO, 180), radio::Car::new(manner))
}

/// 车机在这些事件中收到的建网请求的次数。
fn asked_for_a_network(events: &[radio::Event]) -> usize {
    let asked = |event: &&radio::Event| **event == radio::Event::Heard(FromPhone::BuildNet);
    events.iter().filter(asked).count()
}

#[test]
fn a_hotspot_that_cannot_be_joined_is_asked_for_again() {
    let mut sim = Sim::new(43);
    let car_at = Sim::nth_address(1);
    // 转接盒所处的环境中，该热点的密码与车机给出的不同：无法加入。
    let elsewhere = car_hotspot(car_at, "another-secret", None);
    let boxed = sim.add_node("box", negotiated_with(car_at, elsewhere, None));
    let car = sim.add_node("car", radio_only(radio::Manner::default()));

    sim.run_for(Duration::from_secs(40));

    // 请求热点的状态机在得到热点之后仍保留与车机的连接；转接盒要求它结束并重新开始，
    // 它断开、间隔一段时间之后重新连接并再次请求。
    assert_eq!(joins(&sim, boxed), 0);
    let asked = asked_for_a_network(&sim.take_events(car));
    assert!((3..=6).contains(&asked), "请求了 {asked} 次");
}

#[test]
fn a_car_that_wants_a_hotspot_the_box_does_not_have_is_asked_again() {
    let mut sim = Sim::new(47);
    let car_at = Sim::nth_address(1);
    let manner = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        ..radio::Manner::default()
    };
    let hotspot = car_hotspot(car_at, "car-secret-1", None);
    let boxed = sim.add_node("box", negotiated_with(car_at, hotspot, None));
    let car = sim.add_node("car", radio_only(manner));

    sim.run_for(Duration::from_secs(40));

    assert_eq!(joins(&sim, boxed), 0);
    let heard = sim.take_events(car);
    let asked = asked_for_a_network(&heard);
    assert!((3..=6).contains(&asked), "请求了 {asked} 次");
    // 转接盒没有可以交给车机的热点。
    let given =
        |event: &radio::Event| matches!(event, radio::Event::Heard(FromPhone::AccessPoint(_)));
    assert!(!heard.iter().any(given), "{heard:?}");
}

#[test]
fn a_car_that_cannot_be_reached_at_the_gateway_is_asked_for_its_network_again() {
    let mut sim = Sim::new(53);
    let car_at = Sim::nth_address(1);
    // 热点可以加入，但网关上的邀请端口无人监听。
    let hotspot = car_hotspot(car_at, "car-secret-1", None);
    let boxed = sim.add_node("box", negotiated_with(car_at, hotspot, None));
    let car = sim.add_node("car", radio_only(radio::Manner::default()));

    sim.run_for(Duration::from_secs(60));

    // 邀请连续无法连接之后，转接盒离开该热点、重新请求，再次加入。两次请求之间至少相隔
    // 请求热点的状态机自身的各段间隔，60 秒之内因此不超过 8 次。
    let asked = asked_for_a_network(&sim.take_events(car));
    assert!((2..=8).contains(&asked), "请求了 {asked} 次");
    let joined = joins(&sim, boxed);
    assert!(joined == asked || joined + 1 == asked, "加入了 {joined} 次");
}

#[test]
fn the_phone_and_the_car_are_given_one_and_the_same_hotspot() {
    let mut sim = Sim::new(59);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let IpAddr::V4(address) = car_at else {
        panic!("仿真中的地址是 IPv4 地址");
    };
    // 车机要求连接手机的热点。
    let manner = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        address: Some(address),
        ..radio::Manner::default()
    };
    sim.add_node("box", whole(box_at, car_at, Phones::new()));
    // 亿连的车机不经转换，直接上报它自身的事件。
    let bluetooth = Stack::new(Advertiser::new(RADIO, 180), radio::Car::new(manner));
    let projecting = Car::new(box_at, head_unit::Manner::default());
    let car = sim.add_node("car", Beside::new(bluetooth, projecting));
    // 只在配件通道上接入的一部手机。
    let target = SocketAddr::new(box_at, CHANNEL);
    let dialing = channel::Phone::new(target, channel::Manner::default());
    let phone = sim.add_node("phone", dialing);
    sim.command(phone, channel::Command::Dial);

    sim.run_for(Duration::from_secs(8));

    // 手机经配件通道得到的热点：名称、密码、信道，加密方式为 2（设有密码），以及转接盒在其上的地址。
    let invited = sim
        .take_events(phone)
        .into_iter()
        .find_map(|event| match event {
            channel::Event::Invited(invited) => Some(invited),
            _ => None,
        });
    let invited = invited.expect("手机应当被邀请");
    let hotspot = ("Box-AP".to_string(), "box-secret-1".to_string(), 36, 2);
    assert_eq!(invited.hotspot, Some(hotspot));
    assert_eq!(invited.address, box_at.to_string());
    // 车机经低功耗蓝牙得到的是同一个热点。
    let seen = sim.take_events(car);
    let given = seen.iter().find_map(|event| match event {
        Either::Left(radio::Event::Heard(FromPhone::AccessPoint(point))) => Some(point),
        _ => None,
    });
    let expected = AccessPoint {
        ssid: "Box-AP".to_string(),
        password: Password("box-secret-1".to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: Some(box_at.to_string()),
    };
    assert_eq!(given, Some(&expected));
    // 车机推送自身的地址之后被邀请，邀请中是交给转接盒的包名。
    let invited = head_unit::Event::Invited {
        comes: true,
        package: Some("org.example.box".to_string()),
    };
    assert!(seen.contains(&Either::Right(invited)), "{seen:?}");
}

#[test]
fn a_hotspot_of_the_box_must_be_well_formed_and_have_a_password() {
    let address = "192.0.2.1".parse().expect("是地址");
    let usable =
        hotspot::Hotspot::new("Box-AP", "box-secret-1", 36, address).expect("热点符合要求");
    assert_eq!(usable.address(), address);

    // 没有密码的热点不予采用：转接盒在其上等待手机与车机接入。
    let open = hotspot::Hotspot::new("Box-AP", "", 36, address);
    assert_eq!(open, Err(Unusable::Open));
    assert_eq!(Unusable::Open.to_string(), "热点须设有密码");
    // 名称、密码、信道不符合要求。
    for (ssid, password, channel) in [
        ("", "box-secret-1", 36),
        ("Box-AP", "short", 36),
        ("Box-AP", "box-secret-1", 197),
    ] {
        let Err(Unusable::Malformed(reason)) =
            hotspot::Hotspot::new(ssid, password, channel, address)
        else {
            panic!("应当不符合要求：{ssid:?} {password:?} {channel}");
        };
        assert_eq!(Unusable::Malformed(reason).to_string(), reason.to_string());
    }
}

#[test]
fn hosting_takes_a_device_identifier_in_the_form_of_a_hardware_address() {
    let assembled = |device_id: &str| {
        let settings = receiver::Settings {
            device_id: device_id.to_string(),
            ..carplay()
        };
        let radios = Radios {
            hotspot: hosted(Sim::nth_address(0)),
            channel: CHANNEL,
            identity: negotiator::Settings {
                phone_type: 1,
                phone_id: "box-0001".to_string(),
            },
            package: "org.example.box".to_string(),
        };
        hosting(settings, Phones::new(), easyconn(), radios).is_some()
    };

    assert!(assembled("02:00:5E:10:00:01"));
    assert!(!assembled("not an address"));
}

#[test]
fn a_car_that_never_says_where_it_is_is_asked_for_its_network_again() {
    // 车机得到转接盒的热点之后没有推送地址；车机声明网络已经连通，同样没有推送地址。
    let silent = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        address: None,
        ..radio::Manner::default()
    };
    let up = radio::Manner {
        statuses: vec![status::SUCCEEDED],
        ..radio::Manner::default()
    };
    for manner in [silent, up] {
        let mut sim = Sim::new(61);
        let car_at = Sim::nth_address(1);
        let boxed = sim.add_node("box", negotiated(car_at, None));
        let car = sim.add_node("car", radio_only(manner.clone()));

        sim.run_for(Duration::from_secs(180));

        // 蓝牙上的连接在得到结果之后保留，协商并未结束；转接盒等待一分钟仍不知道车机的地址，
        // 重新开始协商。180 秒之内因此请求两到三次。
        assert_eq!(joins(&sim, boxed), 0);
        let asked = asked_for_a_network(&sim.take_events(car));
        assert!((2..=3).contains(&asked), "{manner:?}：请求了 {asked} 次");
    }
}

/// 从 `choices` 中随 `dice` 取一项。
fn one_of<T: Clone>(dice: &mut Rng, choices: &[T]) -> T {
    let nth = usize::try_from(dice.below(choices.len() as u64)).expect("不超出个数");
    choices[nth].clone()
}

/// 低功耗蓝牙上随意对待手机的车机：特征的布局、每段的长度、是否应答、先后应答的状态、给出的热点及其各项、
/// 推送的地址，均随 `dice` 而定。`car` 是车机的地址。
fn erratic(dice: &mut Rng, car: Ipv4Addr) -> radio::Manner {
    // 四次中一次没有该项，一次是另一个值，其余是与转接盒所处的环境相符的值。
    fn text(dice: &mut Rng, right: &str, wrong: &str) -> Option<String> {
        one_of(dice, &[None, Some(wrong), Some(right), Some(right)]).map(str::to_string)
    }
    let layouts = [
        radio::Layout::Single,
        radio::Layout::Split,
        radio::Layout::Shared,
    ];
    // 最后一个是没有定义的数值。
    let answers = [
        status::SUCCEEDED,
        status::NEEDS_PHONE_TO_JOIN,
        status::USES_PHONE_ACCESS_POINT,
        status::AUTH_PENDING,
        status::AUTH_FAILED,
        7,
    ];
    let statuses = (0..dice.below(4)).map(|_| one_of(dice, &answers)).collect();
    let network = (dice.below(4) > 0).then(|| CarNetwork {
        ssid: text(dice, "CarAP-1234", "CarAP-0000"),
        password: text(dice, "car-secret-1", "another-secret").map(Password),
        auth: text(dice, "WPA2", "WEP"),
        mac: None,
        name: None,
        mode: one_of(dice, &[None, Some(1), Some(MODE_DIRECT)]),
    });
    // 无人使用的地址。
    let nowhere = Ipv4Addr::new(192, 0, 2, 200);
    radio::Manner {
        layout: one_of(dice, &layouts),
        notify_chunk: 1 + usize::try_from(dice.below(180)).expect("不超出 180"),
        binds_after: (dice.below(3) > 0).then(|| Duration::from_millis(100 + dice.below(3000))),
        acknowledges: dice.below(2) == 0,
        support_function: one_of(dice, &[None, Some(0), Some(3)]),
        statuses,
        network,
        address: one_of(dice, &[None, Some(nowhere), Some(car), Some(car)]),
    }
}

#[test]
fn whatever_cars_come_and_go_the_box_keeps_trying_and_projects_once_one_behaves() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = || Clip::new(size, 5, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    sweep(0..24, |seed| {
        let mut sim = Sim::harsh(seed);
        let mut dice = Rng::new(seed);
        let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
        let IpAddr::V4(address) = car_at else {
            panic!("仿真中的地址是 IPv4 地址");
        };
        let lasts = Some(Duration::from_secs(97));
        let boxed = sim.add_node("box", negotiated(car_at, lasts));
        let mut manner = erratic(&mut dice, address);
        let car = sim.add_node("car", radio_car_that(manner.clone(), box_at));
        let presenting = Stack::new(phone(box_at), Presenter::new(clip(), None));
        sim.add_node("phone", presenting);

        // 先后三台随意对待手机的车机，各自停留一段随种子而定的时间：有的不足以完成一次协商，
        // 有的长于转接盒在任何一种情形下重新开始协商之前等待的时间。
        let mut phase = None;
        for round in 0..3 {
            let long = dice.below(2) == 0;
            let stay = if long {
                150 + dice.below(30)
            } else {
                1 + dice.below(20)
            };
            sim.run_for(Duration::from_secs(stay));
            phase = phases(&sim.take_events(boxed)).last().copied().or(phase);
            let (bluetooth, _) = sorted(sim.take_events(car));
            let connected = |event: &&radio::Event| **event == radio::Event::Connected;
            let connected = bluetooth.iter().filter(connected).count();
            // 只要没有在投屏，转接盒就不会停留在同一次协商上：其间它至少两次与车机建立连接。
            if long {
                assert!(
                    phase == Some(Phase::Projecting) || connected >= 2,
                    "种子 {seed} 第 {round} 台：{stay} 秒之内只建立了 {connected} 次连接，{manner:?}"
                );
            }
            // 最后换上的一台按常规的做法对待手机。
            manner = if round < 2 {
                erratic(&mut dice, address)
            } else {
                manner_of(seed, car_at)
            };
            sim.power_cycle(car, radio_car_that(manner.clone(), box_at));
        }

        // 不论此前各台车机留下的是何种局面，半分钟之内投屏开始，画面持续到达车机。
        sim.run_for(Duration::from_secs(30));
        let reported = phases(&sim.take_events(boxed));
        assert_eq!(reported.last(), Some(&Phase::Projecting), "种子 {seed}");
        sim.take_events(car);
        sim.run_for(Duration::from_secs(10));
        let (_, projected) = sorted(sim.take_events(car));
        let shown = pictures(&projected);
        assert!(shown > 30, "种子 {seed}：只有 {shown} 帧");
    });
}

/// 随 `dice` 取一个小于 `bound` 的字节。
fn byte(dice: &mut Rng, bound: u64) -> u8 {
    u8::try_from(dice.below(bound)).expect("不超出一个字节")
}

/// 随意对待转接盒的手机：配件通道上的会话号、序号、认可的签名、是否接受识别报文，CarPlay 一侧的身份、
/// 记录的配件公钥与口令，均随 `dice` 而定。
fn wayward(dice: &mut Rng, boxed: IpAddr, clip: Clip) -> Courted {
    let usual = channel::Manner::default();
    let manner = channel::Manner {
        session: one_of(dice, &[usual.session, 1, 0xFF]),
        first_sequence: byte(dice, 256),
        signature: one_of(
            dice,
            &[usual.signature.clone(), usual.signature.clone(), vec![0xBA]],
        ),
        accepts_identification: dice.below(4) > 0,
        ..usual
    };
    let dialing = channel::Phone::new(SocketAddr::new(boxed, CHANNEL), manner);
    // 另一部手机。
    let stranger = Identity::new(b"5E0C7A1B-2D4F-4A6C-9E38-1B7D5F3A9C02", counting(0x90));
    let manner = phone::Manner {
        identity: one_of(dice, &[owner(), stranger]),
        // 没有配对过；与该转接盒配对过；与另一台配件配对过。
        accessory: one_of(
            dice,
            &[None, None, Some(accessory().public()), Some(counting(0xA0))],
        ),
        pin: one_of(dice, &[PIN, PIN, "0000"]).to_string(),
        seed: counting(byte(dice, 200)),
        epoch: EPOCH,
    };
    let carplay = Stack::new(Phone::new(boxed, manner), phone::Interpreter::new());
    let phones = Beside::new(dialing, carplay);
    Stack::new(
        Stack::new(phones, Invitee::new()),
        Presenter::new(clip, None),
    )
}

#[test]
fn whatever_phones_came_before_one_that_behaves_is_paired_and_projects() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = || Clip::new(size, 5, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    sweep(0..8, |seed| {
        let mut sim = Sim::harsh(seed);
        let mut dice = Rng::new(seed);
        let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
        let boxed = sim.add_node("box", whole(box_at, car_at, Phones::new()));
        let car = sim.add_node("car", radio_car_that(manner_of(seed, car_at), box_at));
        let phone = sim.add_node("phone", wayward(&mut dice, box_at, clip()));

        // 先后四部随意对待转接盒的手机，各自停留一段随种子而定的时间。
        for _ in 0..3 {
            sim.run_for(Duration::from_secs(1 + dice.below(40)));
            sim.power_cycle(phone, wayward(&mut dice, box_at, clip()));
        }
        sim.run_for(Duration::from_secs(1 + dice.below(40)));

        // 最后是一部尚未配对、口令相符的手机：不论此前各部手机留下的是何种局面，半分钟之内投屏开始。
        sim.power_cycle(phone, courted(box_at, clip()));
        sim.take_events(boxed);
        sim.run_for(Duration::from_secs(30));
        let reported = sim.take_events(boxed).into_iter().map(|event| match event {
            Either::Left(event) => event,
            Either::Right(event) => panic!("没有要求公布服务：{event:?}"),
        });
        let reported: Vec<supervisor::Event> = reported.collect();
        assert_eq!(
            phases(&reported).last(),
            Some(&Phase::Projecting),
            "种子 {seed}"
        );
        sim.take_events(car);
        sim.run_for(Duration::from_secs(10));
        let (_, projected) = sorted(sim.take_events(car));
        let shown = pictures(&projected);
        assert!(shown > 30, "种子 {seed}：只有 {shown} 帧");
    });
}

#[test]
fn a_car_already_on_the_network_is_found_there_and_invited_without_any_bluetooth() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(67);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", negotiated(car_at, None));
    // 车机不在低功耗蓝牙上出现：它已在转接盒所处的网络上，只公布它的服务。
    let announcing = Beside::new(car(box_at), Responder::new(1));
    let car = sim.add_node("car", announcing);
    sim.command(car, Either::Right(announce(car_at)));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", presenting);

    sim.run_for(Duration::from_secs(10));

    // 没有任何命令：转接盒在网络上找到车机并邀请它，投屏开始。它没有加入任何热点。
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    assert_eq!(joins(&sim, boxed), 0);
    let projected = sim
        .take_events(car)
        .into_iter()
        .filter_map(|event| match event {
            Either::Left(event) => Some(event),
            Either::Right(_) => None,
        });
    assert!(pictures(&projected.collect::<Vec<CarEvent>>()) > 50);
}

#[test]
fn a_car_found_on_the_network_is_not_asked_over_bluetooth_to_prepare_one() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(71);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", negotiated(car_at, None));
    // 车机在蓝牙上要求连接手机的热点，同时已在网络上公布它的服务。
    let wanting = radio::Manner {
        statuses: vec![status::USES_PHONE_ACCESS_POINT],
        ..radio::Manner::default()
    };
    let announcing = Beside::new(radio_car_that(wanting, box_at), Responder::new(1));
    let car = sim.add_node("car", announcing);
    sim.command(car, Either::Right(announce(car_at)));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", presenting);

    sim.run_for(Duration::from_secs(20));

    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    // 转接盒先在网络上找到车机，协商随即结束：它没有在蓝牙上向车机提出任何要求，也没有把热点交给车机。
    // 再次把热点交给已在该网络上的车机，会使它重新连接。
    let (bluetooth, projected) = of_the_car(sim.take_events(car));
    let said = |event: &radio::Event| matches!(event, radio::Event::Heard(_));
    assert!(!bluetooth.iter().any(said), "{bluetooth:?}");
    assert!(pictures(&projected) > 100);
}

/// 仿真中接在只靠查找得知车机的转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处、
/// 朝车机的字节流、两处没有边界（设备不具备的低功耗蓝牙与无线网络的客户端一侧）、邀请所用的字节流、
/// 查找车机所用的各个端口。
type SeekingPorts = Beside<
    Beside<Passthrough<Full>, Shelved>,
    Beside<
        Passthrough<Streams>,
        Beside<Passthrough<Nothing>, Beside<Passthrough<Nothing>, Reaching>>,
    >,
>;

/// 邻居表中是 `neighbours` 时的 [`SeekingPorts`]。
fn seeking_ports(neighbours: &[IpAddr]) -> SeekingPorts {
    let toward_car = Beside::new(
        Passthrough::new(),
        Beside::new(
            Passthrough::new(),
            Beside::new(Passthrough::new(), reaching(neighbours)),
        ),
    );
    Beside::new(Beside::new(Passthrough::new(), shelved()), toward_car)
}

#[test]
fn a_box_with_neither_bluetooth_nor_a_wifi_client_finds_the_car_on_its_network_and_projects() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(73);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    // 邻居表是空的：车机只由它公布的服务得知。
    let ports = seeking_ports(&[]);
    let seeking = seeking(carplay(), paired(), easyconn(), "org.example.box");
    let boxed = sim.add_node(
        "box",
        Stack::new(ports, supervise(seeking, Policy::default())),
    );
    // 车机已自行连接转接盒所处的网络，公布它的服务。亿连的车机不经转换，直接上报它自身的事件。
    let announcing = || {
        Beside::new(
            Car::new(box_at, head_unit::Manner::default()),
            Responder::new(1),
        )
    };
    let car = sim.add_node("car", announcing());
    sim.command(car, Either::Right(announce(car_at)));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", presenting);

    sim.run_for(Duration::from_secs(10));

    // 没有任何命令：转接盒在网络上找到车机并邀请它，邀请中是交给转接盒的包名；投屏开始。
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    let invited = head_unit::Event::Invited {
        comes: true,
        package: Some("org.example.box".to_string()),
    };
    let seen = sim.take_events(car);
    assert!(seen.contains(&Either::Left(invited)), "{seen:?}");

    // 车机重新启动、再次公布：转接盒仍知道它的地址，再次邀请，投屏恢复。
    sim.power_cycle(car, announcing());
    sim.command(car, Either::Right(announce(car_at)));
    sim.run_for(Duration::from_secs(20));
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
}

#[test]
fn a_car_that_announces_nothing_is_found_among_the_neighbours_and_projects() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(83);
    let (box_at, car_at, phone_at) = (
        Sim::nth_address(0),
        Sim::nth_address(1),
        Sim::nth_address(2),
    );
    // 邻居表中依次是：手机、一台已不在网络上的主机、车机。
    let ports = seeking_ports(&[phone_at, Sim::nth_address(9), car_at]);
    let seeking = seeking(carplay(), paired(), easyconn(), "org.example.box");
    let boxed = sim.add_node(
        "box",
        Stack::new(ports, supervise(seeking, Policy::default())),
    );
    // 车机已自行连接转接盒所处的网络，但不公布它的服务：它只是在邀请端口上等待。
    let car = sim.add_node("car", Car::new(box_at, head_unit::Manner::default()));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", presenting);

    sim.run_for(Duration::from_secs(10));

    // 没有任何命令：转接盒在邻居中找到车机并邀请它；投屏开始。
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    let invited = head_unit::Event::Invited {
        comes: true,
        package: Some("org.example.box".to_string()),
    };
    let seen = sim.take_events(car);
    assert!(seen.contains(&invited), "{seen:?}");

    // 车机重新启动：转接盒仍知道它的地址，再次邀请，投屏恢复。
    sim.power_cycle(car, Car::new(box_at, head_unit::Manner::default()));
    sim.run_for(Duration::from_secs(20));
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
}

#[test]
fn a_car_no_longer_where_it_was_found_is_sought_again_and_found_where_it_is_now() {
    let size = Size {
        width: 1904,
        height: 672,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    let mut sim = Sim::new(79);
    let (box_at, car_at, elsewhere) = (
        Sim::nth_address(0),
        Sim::nth_address(1),
        Sim::nth_address(2),
    );
    // 邻居表是空的：车机只由它公布的服务得知。
    let ports = seeking_ports(&[]);
    let seeking = seeking(carplay(), paired(), easyconn(), "org.example.box");
    let boxed = sim.add_node(
        "box",
        Stack::new(ports, supervise(seeking, Policy::default())),
    );
    // 车机公布的是它此前的地址：该地址上如今没有等待邀请的端口。
    let car = sim.add_node("car", Beside::new(car(box_at), Responder::new(1)));
    sim.command(car, Either::Right(announce(elsewhere)));
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, None));
    sim.add_node("phone", presenting);

    sim.run_for(Duration::from_secs(12));
    assert_ne!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );

    // 车机改为公布它如今的地址，而撤回与公布的报文均未送达：转接盒所知的仍是此前的地址。
    let usual = sim.datagram_profile();
    sim.set_datagram_profile(box_sim::DatagramProfile {
        loss: 1000,
        ..usual
    });
    sim.command(car, Either::Right(announce(car_at)));
    sim.run_for(Duration::from_secs(3));
    sim.set_datagram_profile(usual);

    // 转接盒已知该实例，此后的询问中带有它，车机因此不再应答。邀请连续无法连接之后，转接盒重新查找：
    // 此前得知的作废，车机应答它如今的地址，随即被邀请，投屏开始。
    sim.run_for(Duration::from_secs(30));
    assert_eq!(
        phases(&sim.take_events(boxed)).last(),
        Some(&Phase::Projecting)
    );
    let projected = sim
        .take_events(car)
        .into_iter()
        .filter_map(|event| match event {
            Either::Left(event) => Some(event),
            Either::Right(_) => None,
        });
    assert!(pictures(&projected.collect::<Vec<CarEvent>>()) > 50);
}

/// 同一件事反复进行若干次之后，在用的内存与此前相差的字节数的上限。各次开始与结束时尚在途中的数据不尽相同，
/// 相差的字节数因此不恰为零；每进行一次即多占用若干字节时，反复若干次之后超出该上限。
const MOST_RETAINED: usize = 2048;

#[test]
fn peers_that_come_and_go_leave_nothing_behind() {
    // 每一次由手机离开，或每一次由车机离开。
    for phone_leaves in [true, false] {
        let mut sim = Sim::new(31);
        // 仿真记下的经过不计入其中。
        sim.set_trace_limit(0);
        let at = Sim::nth_address(0);
        let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
        let car = sim.add_node("car", car(at));
        let phone = sim.add_node("phone", phone(at));
        sim.command(boxed, Command::Start);
        sim.command(car, CarCommand::Arrive);
        sim.command(phone, PhoneCommand::Join);
        sim.run_for(Duration::from_secs(2));
        // 一次投屏：手机送出一帧画面，投屏持续 11 秒，一侧离开，投屏结束，另一侧随之离开；然后两侧各自再来。
        let round = |sim: &mut Sim| {
            let data = stream(&[KEY]);
            sim.command(phone, PhoneCommand::Configure(stream(&[SPS, PPS])));
            sim.command(
                phone,
                PhoneCommand::Picture {
                    keyframe: true,
                    data,
                },
            );
            sim.run_for(Duration::from_secs(11));
            if phone_leaves {
                sim.command(phone, PhoneCommand::Leave);
            } else {
                sim.command(car, CarCommand::Leave);
            }
            sim.run_for(Duration::from_secs(1));
            let events = suite::session_events(sim, boxed);
            assert!(
                matches!(events.as_slice(), [Event::Started(_), Event::Ended { .. }]),
                "{events:?}"
            );
            assert_eq!(pictures(&sim.take_events(car)), 1);
            sim.take_events(phone);
            sim.command(boxed, Command::Start);
            sim.command(phone, PhoneCommand::Join);
            sim.command(car, CarCommand::Arrive);
            sim.run_for(Duration::from_secs(2));
        };
        for _ in 0..5 {
            round(&mut sim);
        }

        let rounds = 60;
        let ((), usage) = box_budget::measure(|| (0..rounds).for_each(|_| round(&mut sim)));

        assert!(
            usage.retained_bytes.unsigned_abs() < MOST_RETAINED,
            "手机离开为 {phone_leaves}：{rounds} 次投屏之后在用的内存相差 {} 字节",
            usage.retained_bytes
        );
    }
}
