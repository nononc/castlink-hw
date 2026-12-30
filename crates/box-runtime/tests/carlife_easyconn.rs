//! CarLife 接入、亿连接出的转接盒在仿真中面对虚拟 CarLife 手机与虚拟亿连车机，通过成对端点的一致性场景；
//! 虚拟手机放映的一段码流连同声音送达车机；手机答复的画面与要求的不同时投屏无法进行，运行日志说明二者；
//! 投屏期间核对整台状态机不分配内存；两侧来去多次之后没有留下内存。

use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

use box_conformance::model::audio::{Format, Lane};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_conformance::model::status::EndReason;
use box_conformance::model::video::Size;
use box_conformance::suite::{self, Joined};
use box_runtime::carlife_easyconn::{converter, inviting, Converter};
use box_runtime::carlife_host::{self, Private, Source};
use box_runtime::easyconn::Invited;
use box_runtime::journal::NoticedOf;
use box_runtime::presenter::{Presenter, Soundtrack};
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event, Origin, Side};
use box_runtime::supervisor::{supervise, Policy, Supervised};
use box_sim::{Node, Sim};
use box_types::datagram::Datagrams;
use box_types::stream::Streams;
use box_types::{Beside, Machine, Passthrough, Stack};
use proto_carlife::phone::{Manner, Phone};
use proto_easyconn::capture::Config;
use proto_easyconn::head_unit::{self, Car};
use proto_easyconn::sink;

/// 车机要求的码流尺寸，也是画面的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

/// 内容加密所用的私钥：生成一次，各个用例共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::from_seed([0x51; 32]).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

/// 虚拟 CarLife 手机，使用各协议的虚拟对端共用的命令与事件。
fn phone(boxed: IpAddr) -> Phone {
    Phone::new(boxed, Manner::default())
}

/// 转接盒对手机扮演车机时的设定。
fn settings() -> carlife_host::Settings {
    carlife_host::settings("前排的屏")
}

/// 虚拟亿连车机，使用各协议的虚拟对端共用的命令与事件：它的屏区是 1280×720。
fn car(boxed: IpAddr) -> Stack<Car, head_unit::Interpreter> {
    let manner = head_unit::Manner {
        capture: Config::h264(u32::from(SIZE.width), u32::from(SIZE.height)),
        ..head_unit::Manner::default()
    };
    let interpreter = head_unit::Interpreter::new(&manner);
    Stack::new(Car::new(boxed, manner), interpreter)
}

/// 转接盒对车机扮演手机时的设定。场景逐字节核对到达车机的声音，起播时垫入的静音另有用例覆盖，此处不垫入。
fn easyconn() -> sink::Settings {
    sink::Settings {
        cushion: None,
        ..sink::Settings::default()
    }
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、朝车机的字节流。
type Ports = Beside<Beside<Passthrough<Streams>, Passthrough<Datagrams>>, Passthrough<Streams>>;

fn ports() -> Ports {
    Beside::new(
        Beside::new(Passthrough::new(), Passthrough::new()),
        Passthrough::new(),
    )
}

fn boxed_with(settings: carlife_host::Settings) -> Stack<Ports, Converter> {
    Stack::new(ports(), converter(settings, Some(private()), easyconn()))
}

fn boxed(_phone: IpAddr, _car: IpAddr) -> Stack<Ports, Converter> {
    boxed_with(settings())
}

/// 手机的一路声音到达车机时的格式：亿连的车机每条音轨首选 48 千赫、双声道。
const SOUND: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};

/// 画面取车机要求的码流尺寸；手机在 `lane` 上的声音到达车机；车机的麦克风提供手机接受的格式，麦克风因此可用。
fn joined(lane: Lane) -> Joined {
    Joined {
        size: SIZE,
        sound: Some((lane, SOUND)),
        microphone: true,
    }
}

#[test]
fn a_phone_and_a_car_are_joined_through_the_box() {
    assert_eq!(suite::pair(phone, car, boxed), joined(Lane::Media));
}

#[test]
fn a_phone_that_is_not_asked_to_encrypt_is_joined_the_same() {
    let clear = |_phone: IpAddr, _car: IpAddr| {
        boxed_with(carlife_host::Settings {
            encrypts: false,
            ..settings()
        })
    };
    assert_eq!(suite::pair(phone, car, clear), joined(Lane::Media));
}

#[test]
fn a_phone_that_sounds_on_the_guidance_or_the_voice_channel_is_heard_on_the_track_of_that_lane() {
    // 亿连的车机有两条音轨：播报使用播报音轨，语音助手与媒体同用音乐音轨，虚拟车机把后者报告为媒体一路。
    for (lane, heard) in [(Lane::Guidance, Lane::Guidance), (Lane::Voice, Lane::Media)] {
        let manner = Manner {
            lane,
            ..Manner::default()
        };
        let phone = |boxed: IpAddr| Phone::new(boxed, manner.clone());
        assert_eq!(suite::pair(phone, car, boxed), joined(heard), "{lane:?}");
    }
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections() {
    suite::disturbed(phone, car, boxed);
}

/// 受监督的转接盒：运行日志查看的是它。车机经邀请接入。
type Watched = Supervised<Source, Invited>;

/// 仿真中车机经邀请接入时接在转接盒下方的各个端口：朝手机的字节流与数据报、朝车机的字节流、邀请所用的字节流。
type InvitingPorts = Beside<
    Beside<Passthrough<Streams>, Passthrough<Datagrams>>,
    Beside<Passthrough<Streams>, Passthrough<Streams>>,
>;

/// 仿真中的三个节点：受监督、车机经邀请接入的转接盒，虚拟手机，等待邀请的虚拟车机。
type Nodes = (
    Node<Stack<InvitingPorts, Watched>>,
    Node<Phone>,
    Node<Stack<Car, head_unit::Interpreter>>,
);

/// 仿真中受监督、车机经邀请接入的转接盒，连同虚拟手机（做法为 `manner`）与等待邀请的虚拟车机。
fn watched(sim: &mut Sim, manner: Manner) -> Nodes {
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let ports: InvitingPorts = Beside::new(
        Beside::new(Passthrough::new(), Passthrough::new()),
        Beside::new(Passthrough::new(), Passthrough::new()),
    );
    let converting = inviting(
        settings(),
        Some(private()),
        easyconn(),
        car_at,
        "net.example.car",
    );
    let supervised: Watched = supervise(converting, Policy::default());
    let boxed = sim.add_node("box", Stack::new(ports, supervised));
    let car = sim.add_node("car", car(box_at));
    let phone = sim.add_node("phone", Phone::new(box_at, manner));
    // 车机由转接盒邀请而来，无需命令。
    sim.command(phone, PhoneCommand::Join);
    (boxed, phone, car)
}

/// 转接盒给出了本次投屏的画面。
fn planned(event: &PhoneEvent) -> bool {
    matches!(event, PhoneEvent::Planned { .. })
}

#[test]
fn what_is_learned_of_the_phone_is_told_for_the_run_log_once() {
    let mut sim = Sim::new(73);
    let (boxed, phone, _car) = watched(&mut sim, Manner::default());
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

    // 关于手机的各行：设备信息、内容加密、手机输出的画面。
    let told = noting(&mut sim, 6_000);
    let of_the_phone: Vec<&str> = told
        .iter()
        .map(String::as_str)
        .filter(|line| line.contains("手机"))
        .collect();
    assert_eq!(
        of_the_phone,
        [
            "手机的设备信息：系统 Android 14，品牌 Example，制造商 Example，型号 Phone，投屏应用的版本 1.0",
            "与手机之间的内容加密已生效",
            "手机输出的画面：1280×720",
        ]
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

#[test]
fn a_phone_that_answers_another_size_gets_no_projection_and_the_run_log_says_both_sizes() {
    let mut sim = Sim::new(5);
    // 手机不按转接盒报告的显示区域输出：它只输出 800×480 的画面。
    let fixed = Manner {
        size: Some(Size {
            width: 800,
            height: 480,
        }),
        ..Manner::default()
    };
    let (boxed, phone, car) = watched(&mut sim, fixed);
    let mut noticed = NoticedOf::<Watched>::default();
    let mut told = Vec::new();
    for _ in 0..600 {
        sim.run_for(Duration::from_millis(10));
        told.extend(noticed.notice(sim.machine(boxed).upper()));
    }

    // 手机得知了要求的画面；它答复的大小不同，转接盒以协商失败结束本次投屏，车机没有收到画面。
    let seen = sim.take_events(phone);
    let asked = PhoneEvent::Planned {
        size: SIZE,
        frame_rate: 30,
    };
    assert!(seen.contains(&asked), "{seen:?}");
    let pictured = |event: &CarEvent| matches!(event, CarEvent::Picture { .. });
    assert!(!sim.take_events(car).iter().any(pictured));
    let differing = "手机输出的画面 800×480 与要求的 1280×720 不同：本次投屏无法进行";
    assert_eq!(
        told.iter().filter(|line| *line == differing).count(),
        1,
        "{told:?}"
    );
}

#[test]
fn the_session_ends_with_a_failed_negotiation_when_the_phone_answers_another_size() {
    let mut sim = Sim::new(5);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
    let car = sim.add_node("car", car(at));
    let fixed = Manner {
        size: Some(Size {
            width: 800,
            height: 480,
        }),
        ..Manner::default()
    };
    let phone = sim.add_node("phone", Phone::new(at, fixed));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_secs(1));

    let events = suite::session_events(&mut sim, boxed);
    let failed = Event::Ended {
        reason: EndReason::NegotiationFailed,
        origin: Origin::Side(Side::Source),
    };
    assert!(
        matches!(events.as_slice(), [Event::Started(_), ended] if *ended == failed),
        "计划下达之后应当以协商失败结束：{events:?}"
    );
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

    // 手机得知的画面即车机要求的码流尺寸，放映由此开始。
    let told = sim.take_events(phone);
    let planned = PhoneEvent::Planned {
        size: SIZE,
        frame_rate: 30,
    };
    assert!(told.contains(&planned), "{told:?}");

    let seen = sim.take_events(car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    // 画面：自关键帧起，按码流中的次序循环。手机只在第一个关键帧中给出参数集；车机收到的每个关键帧均带有。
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
        format: SOUND,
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
    car: Node<Stack<Car, head_unit::Interpreter>>,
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

#[test]
fn a_sound_in_a_format_of_the_phone_own_choosing_reaches_the_car_as_the_phone_declared_it() {
    // 该协议中声音的格式由手机决定：转接盒把手机声明的格式原样转给车机，不改变采样率与声道数。
    let mut sim = Sim::new(17);
    let at = Sim::nth_address(0);
    let boxed = sim.add_node("box", boxed(Sim::nth_address(2), Sim::nth_address(1)));
    let car = sim.add_node("car", car(at));
    let declared = Format {
        sample_rate: 44_100,
        channels: 1,
    };
    let manner = Manner {
        lane: Lane::Guidance,
        sound: declared,
        ..Manner::default()
    };
    let phone = sim.add_node("phone", Phone::new(at, manner));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_millis(800));
    sim.take_events(car);

    // 10 毫秒的声音：44.1 千赫、单声道、16 位。
    sim.command(phone, PhoneCommand::SoundStart);
    sim.command(phone, PhoneCommand::Sound(vec![7; 882]));
    sim.run_for(Duration::from_millis(300));
    let heard = sim.take_events(car);
    let started = CarEvent::SoundStarted {
        lane: Lane::Guidance,
        format: declared,
    };
    assert!(heard.contains(&started), "{heard:?}");
    let sound = heard.iter().filter_map(|event| match event {
        CarEvent::Sound {
            lane: Lane::Guidance,
            data,
        } => Some(data.as_slice()),
        _ => None,
    });
    let sound: Vec<u8> = sound.flatten().copied().collect();
    assert_eq!(sound, vec![7; 882]);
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
