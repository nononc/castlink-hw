//! Android Auto 接入、CarLife 接出的转接盒在仿真中面对虚拟的 Android 手机与虚拟 CarLife 车机，
//! 通过成对端点的一致性场景；虚拟手机放映的一段码流连同声音送达车机；运行日志说明对手机的了解；
//! 投屏期间核对整台状态机不分配内存；两侧来去多次之后没有留下内存。

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_conformance::model::audio::{Format, Lane};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_conformance::model::video::Size;
use box_conformance::suite::{self, Joined};
use box_runtime::androidauto::{self, Identity, Source};
use box_runtime::androidauto_carlife::{converter, wireless, Converter};
use box_runtime::carlife;
use box_runtime::journal::NoticedOf;
use box_runtime::presenter::{Presenter, Soundtrack};
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event};
use box_runtime::supervisor::{supervise, Policy, Supervised};
use box_sim::{Node, Roster, Sim};
use box_types::datagram::Datagrams;
use box_types::stream::Streams;
use box_types::{Beside, Machine, Passthrough, Stack};
use proto_androidauto::message::Unit;
use proto_androidauto::phone::{self, Phone};
use proto_androidauto::secure::forged::Forged;
use proto_androidauto::source::PORT;
use proto_carlife::head_unit::{Awaiting, HeadUnit, Manner};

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

/// 虚拟 CarLife 车机。
fn car(boxed: IpAddr) -> HeadUnit {
    HeadUnit::new(boxed, Manner::default())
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

/// 转接盒对车机扮演手机时的设定。
fn carlife() -> carlife::Settings {
    carlife::Settings::new(counting(0x33))
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流、朝车机的字节流。
type Ports = Beside<Passthrough<Streams>, Passthrough<Streams>>;

fn ports() -> Ports {
    Beside::new(Passthrough::new(), Passthrough::new())
}

fn boxed(_phone: IpAddr, _car: IpAddr) -> Stack<Ports, Converter> {
    Stack::new(ports(), converter(settings(), carlife()))
}

/// 车机的显示区域的大小，也是画面的大小：协议规定的几种大小之一。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

#[test]
fn a_phone_and_a_car_are_joined_through_the_box() {
    // 手机的媒体声音到达车机；车机的麦克风提供手机接受的格式，麦克风因此可用。
    let joined = Joined {
        size: SIZE,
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

/// 车机在这些事件中收到的各帧画面：是否为关键帧，以及内容。
fn pictures(events: &[CarEvent]) -> Vec<(bool, &[u8])> {
    let pictures = events.iter().filter_map(|event| match event {
        CarEvent::Picture { keyframe, data } => Some((*keyframe, &data[..])),
        _ => None,
    });
    pictures.collect()
}

#[test]
fn a_clip_presented_by_the_phone_reaches_the_car_with_its_sound() {
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    // 媒体一路为 48 千赫、双声道、16 位：每 20 毫秒一段，两段的内容不同。
    let pieces: Vec<Vec<u8>> = [0x11, 0x22].map(|fill| vec![fill; 3_840]).to_vec();
    let soundtrack = Soundtrack {
        pieces: pieces.clone(),
        interval: Duration::from_millis(20),
    };

    let mut sim = Sim::new(11);
    let (phone_at, box_at, car_at) = (
        Sim::nth_address(0),
        Sim::nth_address(1),
        Sim::nth_address(2),
    );
    let presenting = Stack::new(phone(box_at), Presenter::new(clip, Some(soundtrack)));
    let phone = sim.add_node("phone", presenting);
    let boxed = sim.add_node("box", boxed(phone_at, car_at));
    let car = sim.add_node("car", car(box_at));

    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.run_for(Duration::from_secs(4));

    // 手机与车机先后到齐之后开始一次投屏，此后没有结束。
    let events = suite::session_events(&mut sim, boxed);
    let [Event::Started(plan)] = events.as_slice() else {
        panic!("应当恰好开始一次投屏：{events:?}");
    };
    assert_eq!(plan.video.as_ref().map(|video| video.size), Some(SIZE));

    // 手机得知的画面即车机的显示区域的大小，放映由此开始。
    let told = sim.take_events(phone);
    let planned = PhoneEvent::Planned {
        size: SIZE,
        frame_rate: 30,
    };
    assert!(told.contains(&planned), "{told:?}");

    let seen = sim.take_events(car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    // 画面：自关键帧起，按码流中的次序循环。车机只在第一个关键帧中得到参数集，此后的关键帧由它自行补上。
    let pictures = pictures(&seen);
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

/// 仿真中的转接盒、车机与手机：两侧均已到齐，投屏已开始。
struct Projecting {
    sim: Sim,
    boxed: Node<Stack<Ports, Converter>>,
    car: Node<HeadUnit>,
    phone: Node<Phone>,
}

impl Projecting {
    /// 手机与车机接入转接盒并开始投屏。
    fn begin(seed: u64) -> Self {
        let mut sim = Sim::new(seed);
        let at = Sim::nth_address(0);
        let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
        let car = sim.add_node("car", car(at));
        let phone = sim.add_node("phone", phone(at));
        sim.command(boxed, Command::Start);
        sim.command(car, CarCommand::Arrive);
        sim.command(phone, PhoneCommand::Join);
        sim.run_for(Duration::from_millis(800));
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

    /// 手机送出参数集与一个关键帧，车机收到第一帧画面。
    fn show(&mut self) {
        let sets = PhoneCommand::Configure(stream(&[SPS, PPS]));
        self.sim.command(self.phone, sets);
        let data = stream(&[KEY]);
        let picture = PhoneCommand::Picture {
            keyframe: true,
            data,
        };
        self.sim.command(self.phone, picture);
        self.sim.run_for(Duration::from_millis(200));
        let seen = self.sim.take_events(self.car);
        assert_eq!(pictures(&seen), [(true, &stream(&[SPS, PPS, KEY])[..])]);
    }
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

#[test]
fn checking_the_whole_box_while_it_projects_allocates_nothing() {
    let mut scene = Projecting::begin(29);
    // 画面与声音均在进行。
    scene.show();
    scene.sim.command(scene.phone, PhoneCommand::SoundStart);
    scene
        .sim
        .command(scene.phone, PhoneCommand::Sound(vec![0x11; 3_840]));
    scene.sim.run_for(Duration::from_millis(200));
    let boxed = scene.sim.machine(scene.boxed);

    // 驱动在每次调用之后核对整台状态机内部的条件：投屏期间每秒调用数百次。
    let ((), usage) = box_budget::measure(|| {
        for _ in 0..1000 {
            assert_eq!(boxed.check(), Ok(()));
        }
    });

    assert_eq!(usage.allocations, 0);
}

/// 仿真中车机经 Wi‑Fi 接入时接在转接盒下方的各个端口：朝手机的字节流、朝车机的字节流、
/// 寻找车机所用的数据报与邻居表。
type WirelessPorts = Beside<
    Passthrough<Streams>,
    Beside<Passthrough<Streams>, Beside<Passthrough<Datagrams>, Roster>>,
>;

/// 受监督的、车机经 Wi‑Fi 接入的转接盒：运行日志查看的是它。
type Watched = Supervised<Source, carlife::Wireless>;

#[test]
fn what_is_learned_of_the_phone_is_told_for_the_run_log_once() {
    let mut sim = Sim::new(73);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let ports: WirelessPorts = Beside::new(
        Passthrough::new(),
        Beside::new(
            Passthrough::new(),
            Beside::new(Passthrough::new(), Roster::new([])),
        ),
    );
    let converting = wireless(settings(), carlife(), Some(car_at));
    let supervised: Watched = supervise(converting, Policy::default());
    let boxed = sim.add_node("box", Stack::new(ports, supervised));
    let car = sim.add_node("car", Awaiting::new(Manner::default()));
    let phone = sim.add_node("phone", phone(box_at));
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    let mut noticed = NoticedOf::<Watched>::default();
    // 每隔 10 毫秒查看一次转接盒，如同运行它的每一轮。
    let mut noting = |sim: &mut Sim, millis: u64| {
        let mut told = Vec::new();
        for _ in 0..millis / 10 {
            sim.run_for(Duration::from_millis(10));
            told.extend(noticed.notice(sim.machine(boxed).upper()));
        }
        told
    };

    // 关于手机的各行：协议的版本、握手商定的加密方式、手机的名称。关于车机的各行与其他组合中相同。
    let told = noting(&mut sim, 6_000);
    let of_the_phone: Vec<&str> = told
        .iter()
        .map(String::as_str)
        .filter(|line| line.contains("手机"))
        .collect();
    assert_eq!(
        of_the_phone,
        [
            "手机：协议的版本 1.6",
            "与手机的握手完成：此后的内容以 ChaCha20-Poly1305 加密",
            "手机的名称：虚拟手机",
        ]
    );
    assert!(
        told.iter().any(|line| line.starts_with("车机：")),
        "{told:?}"
    );
    assert!(
        sim.take_events(phone).iter().any(planned),
        "手机应当已得知画面"
    );

    // 手机离开之后再来，了解没有变化：不再说明。没有变化时查看不分配内存。
    sim.command(phone, PhoneCommand::Leave);
    noting(&mut sim, 8_000);
    sim.command(phone, PhoneCommand::Join);
    let told = noting(&mut sim, 8_000);
    let of_the_phone = told.iter().filter(|line| line.contains("手机"));
    assert_eq!(of_the_phone.count(), 0, "{told:?}");
    assert!(
        sim.take_events(phone).iter().any(planned),
        "投屏应当再次开始"
    );
    let watched = sim.machine(boxed).upper();
    let (lines, usage) = box_budget::measure(|| noticed.notice(watched).len());
    assert_eq!((lines, usage.allocations), (0, 0));
}

/// 转接盒给出了本次投屏的画面。
fn planned(event: &PhoneEvent) -> bool {
    matches!(event, PhoneEvent::Planned { .. })
}

/// 同一件事反复进行若干次之后，在用的内存与此前相差的字节数的上限。各次开始与结束时尚在途中的数据不尽相同，
/// 相差的字节数因此不恰为零；每进行一次即多占用若干字节时，反复若干次之后超出该上限。
const MOST_RETAINED: usize = 2048;

#[test]
fn peers_that_come_and_go_leave_nothing_behind() {
    // 每一次由手机先离开，或每一次由车机先离开。
    for phone_leaves in [true, false] {
        let mut sim = Sim::new(31);
        // 仿真记下的经过不计入其中。
        sim.set_trace_limit(0);
        let at = Sim::nth_address(0);
        let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
        let car = sim.add_node("car", car(at));
        let phone = sim.add_node("phone", phone(at));
        // 一次投屏：两侧接入，手机送出一帧画面，投屏持续 11 秒，一侧离开，投屏结束，另一侧随之离开。
        let round = |sim: &mut Sim| {
            sim.command(boxed, Command::Start);
            sim.command(phone, PhoneCommand::Join);
            sim.command(car, CarCommand::Arrive);
            sim.run_for(Duration::from_secs(2));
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
            sim.command(phone, PhoneCommand::Leave);
            sim.command(car, CarCommand::Leave);
            sim.run_for(Duration::from_secs(3));
            let events = suite::session_events(sim, boxed);
            assert!(
                matches!(events.as_slice(), [Event::Started(_), Event::Ended { .. }]),
                "{events:?}"
            );
            assert_eq!(pictures(&sim.take_events(car)).len(), 1);
            sim.take_events(phone);
        };
        for _ in 0..5 {
            round(&mut sim);
        }

        let rounds = 60;
        let ((), usage) = box_budget::measure(|| (0..rounds).for_each(|_| round(&mut sim)));

        assert!(
            usage.retained_bytes.unsigned_abs() < MOST_RETAINED,
            "手机先离开为 {phone_leaves}：{rounds} 次投屏之后在用的内存相差 {} 字节",
            usage.retained_bytes
        );
    }
}
