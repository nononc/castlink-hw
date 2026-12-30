//! CarPlay 接入、CarLife 接出的转接盒在仿真中面对虚拟 iPhone 与虚拟 CarLife 车机，通过成对端点的一致性场景；
//! 车机要求认证、要求内容加密、属于每个关键帧均须带有参数集的一类，或经 USB 线缆上的复用通道接入时同样如此；
//! 虚拟 iPhone 放映的一段码流连同声音送达车机；通话时两个方向的声音各自到达对方；
//! 车机失去声音的焦点、切换到其他界面时，手机被告知；投屏期间核对整台状态机不分配内存；
//! 车机经 Wi‑Fi 接入时由转接盒发出的数据报找到转接盒，每一次投屏结束之后自行重新接入。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_conformance::model::audio::{Format, Lane};
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_conformance::model::status::EndReason;
use box_conformance::model::video::Size;
use box_conformance::suite::{self, Joined};
use box_conformance::tone::{is_tone, tone};
use box_runtime::browser::{self, sharing, Shared};
use box_runtime::cable;
use box_runtime::carlife;
use box_runtime::carplay::{direct, Direct};
use box_runtime::carplay_carlife::{converter, wired, wireless, Converter, Wired};
use box_runtime::facing::Facing;
use box_runtime::journal::NoticedOf;
use box_runtime::presenter::{Presenter, Soundtrack};
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event, Origin, Side};
use box_runtime::supervisor::{self, supervise, Phase, Policy, Supervised};
use box_sim::{Cable, Full, Node, Roster, Shelf, Signer, Sim, Step};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{self, Streams};
use box_types::{Beside, Either, Instant, Machine, Output, Passthrough, Stack, Strict};
use bytes::Bytes;
use link_lockdown::host::Host as Preflight;
use link_usbmux::host::Host;
use proto_carlife::beacon;
use proto_carlife::head_unit::{Awaiting, HeadUnit, Manner};
use proto_carlife::message::Version;
use proto_carlife::sink::Medium;
use proto_carplay::pairing::{Identity, Phones};
use proto_carplay::phone::{self, Phone};
use proto_carplay::receiver::{self, Records};
use proto_carplay::timing::Stamp;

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

fn manner() -> phone::Manner {
    phone::Manner {
        identity: owner(),
        accessory: Some(accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0x70),
        epoch: EPOCH,
    }
}

/// 已与转接盒配对的虚拟 iPhone，使用各协议的虚拟对端共用的命令与事件。
fn phone(boxed: IpAddr) -> Stack<Phone, phone::Interpreter> {
    Stack::new(Phone::new(boxed, manner()), phone::Interpreter::new())
}

/// 已与转接盒配对、只采用未压缩格式的虚拟 iPhone：成对端点的一致性场景逐字节核对两个方向的声音。
fn plain_phone(boxed: IpAddr) -> Stack<Phone, phone::Interpreter> {
    let interpreter = phone::Interpreter::uncompressed();
    Stack::new(Phone::new(boxed, manner()), interpreter)
}

/// 虚拟 CarLife 车机。
fn car(boxed: IpAddr) -> HeadUnit {
    HeadUnit::new(boxed, Manner::default())
}

/// 接收端下方属于配件自身的两处：配对记录的存放处，以及配件身份。
type Shelved = Beside<Shelf<Records>, Signer>;

fn shelved() -> Shelved {
    Beside::new(Shelf::new(), Signer::new())
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处与配件身份、朝车机的字节流。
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

/// 转接盒对车机扮演手机时的设定。
fn carlife() -> carlife::Settings {
    carlife::Settings::new(counting(0x33))
}

fn boxed(_phone: IpAddr, _car: IpAddr) -> Stack<Ports, Converter> {
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Passthrough::new(),
    );
    Stack::new(ports, converter(carplay(), paired(), carlife()))
}

/// 车机的显示区域为 1280×720：画面取同样的大小；手机的媒体声音到达车机；
/// 通话一路与车机的麦克风采用同一种格式，麦克风因此可用。
const JOINED: Joined = Joined {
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

#[test]
fn a_phone_and_a_car_are_joined_through_the_box() {
    assert_eq!(suite::pair(plain_phone, car, boxed), JOINED);
}

#[test]
fn cars_that_differ_in_what_they_ask_of_the_phone_are_joined_the_same() {
    let manners = [
        Manner {
            challenge: Some("2.0;q1w2e3".into()),
            ..Manner::default()
        },
        Manner {
            encrypts: true,
            ..Manner::default()
        },
        Manner {
            version: Version { major: 4, minor: 0 },
            ..Manner::default()
        },
        Manner {
            contacts: true,
            ..Manner::default()
        },
    ];
    for manner in manners {
        let car = |boxed| HeadUnit::new(boxed, manner.clone());
        assert_eq!(suite::pair(plain_phone, car, boxed), JOINED, "{manner:?}");
    }
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections() {
    suite::disturbed(phone, car, boxed);
}

/// USB 线缆在仿真中占用的端口。
const CABLE: u16 = 9;
/// 生成设备的公钥所用的字节。
const MATERIAL: [u8; cable::KEY] = [0x6B; cable::KEY];

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处与配件身份、通向车机的 USB 线缆。
type WiredPorts = Beside<Beside<Passthrough<Full>, Shelved>, Cable>;

/// CarPlay 接入、CarLife 经 USB 线缆接出的转接盒。
fn cabled(_phone: IpAddr, _car: IpAddr) -> Stack<WiredPorts, Wired> {
    let ports = Beside::new(
        Beside::new(Passthrough::new(), shelved()),
        Cable::new(CABLE),
    );
    Stack::new(ports, wired(carplay(), paired(), MATERIAL, carlife()))
}

/// 车机在 USB 线缆的主机一端：虚拟主机经线缆连接转接盒，先在配对服务的端口上预检；
/// 预检通过之后，虚拟 CarLife 车机才经它连接转接盒上的端口。
fn plugged(boxed: IpAddr) -> Stack<Stack<Host, Preflight>, HeadUnit> {
    let manner = Manner {
        medium: Medium::Multiplexed,
        ..Manner::default()
    };
    let host = Host::new(SocketAddr::new(boxed, CABLE));
    Stack::new(
        Stack::new(host, Preflight::new()),
        HeadUnit::new(boxed, manner),
    )
}

#[test]
fn a_phone_and_a_car_on_a_usb_cable_are_joined_through_the_box() {
    // 协商的结果与车机经网络接入时相同：传输方式不改变两侧的能力。
    assert_eq!(suite::pair(plain_phone, plugged, cabled), JOINED);
}

#[test]
fn the_box_recovers_after_damaged_data_and_cut_connections_on_the_usb_cable() {
    suite::disturbed(phone, plugged, cabled);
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

/// 车机的显示区域的大小，也是画面的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};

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
    phone: Node<Stack<Phone, phone::Interpreter>>,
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

    /// 手机送出参数集与一个关键帧，车机收到第一帧画面。
    fn show(&mut self) {
        let sets = PhoneCommand::Configure(stream(&[SPS, PPS]));
        self.sim.command(self.phone, sets);
        self.picture(true, KEY);
        self.sim.run_for(Duration::from_millis(200));
        let seen = self.sim.take_events(self.car);
        assert_eq!(pictures(&seen), [(true, &stream(&[SPS, PPS, KEY])[..])]);
    }

    /// 手机送出一帧画面。
    fn picture(&mut self, keyframe: bool, unit: &[u8]) {
        let data = stream(&[unit]);
        self.sim
            .command(self.phone, PhoneCommand::Picture { keyframe, data });
    }
}

#[test]
fn on_a_call_the_voices_pass_both_ways_between_the_phone_in_opus_and_the_car() {
    let mut scene = Projecting::begin(37);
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

    // 车机：通话的声音在语音通道上按通话一路的格式开始出声一次，收到的是手机送出的声音。
    let seen = scene.sim.take_events(scene.car);
    let started = CarEvent::SoundStarted {
        lane: Lane::Voice,
        format: speech,
    };
    assert_eq!(seen.first(), Some(&started));
    let mut far = Vec::new();
    for event in &seen[1..] {
        let CarEvent::Sound {
            lane: Lane::Voice,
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
        seen.contains(&CarEvent::SoundStopped { lane: Lane::Voice }),
        "{seen:?}"
    );
    assert!(seen.contains(&CarEvent::Listening(false)), "{seen:?}");
    assert_eq!(suite::session_events(&mut scene.sim, scene.boxed), []);
}

#[test]
fn a_car_that_loses_the_audio_focus_has_the_phone_told_that_its_music_cannot_play() {
    let mut scene = Projecting::begin(41);
    scene.sim.take_events(scene.phone);
    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    let busy = |busy| CarCommand::Busy {
        lane: Lane::Media,
        busy,
    };

    scene.sim.command(scene.car, busy(true));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(scene.sim.take_events(scene.phone), [output(false)]);

    scene.sim.command(scene.car, busy(false));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(scene.sim.take_events(scene.phone), [output(true)]);
    assert_eq!(suite::session_events(&mut scene.sim, scene.boxed), []);
}

#[test]
fn a_car_that_turns_to_another_screen_and_back_gets_the_picture_again_from_a_keyframe() {
    let mut scene = Projecting::begin(43);
    scene.show();
    scene.sim.take_events(scene.phone);

    // 车机切换到其他界面：CarPlay 不把画面是否显示告知手机，其间送出的帧不到达车机。
    scene.sim.command(scene.car, CarCommand::Hide(true));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(scene.sim.take_events(scene.phone), []);
    scene.picture(false, SECOND);
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(pictures(&scene.sim.take_events(scene.car)), []);

    // 返回：手机被请求一个关键帧，与上一个关键帧相隔不足一秒的请求推迟到满一秒时发出；
    // 该关键帧之前的帧不到达车机。
    scene.sim.command(scene.car, CarCommand::Hide(false));
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        scene.sim.take_events(scene.phone),
        [PhoneEvent::KeyframeAsked]
    );
    scene.picture(false, THIRD);
    scene.picture(true, KEY);
    scene.picture(false, SECOND);
    scene.sim.run_for(Duration::from_millis(200));
    // 车机在本次连接之内已得到参数集：关键帧自片起发送，由车机补上保存的参数集。
    assert_eq!(
        pictures(&scene.sim.take_events(scene.car)),
        [
            (true, &stream(&[SPS, PPS, KEY])[..]),
            (false, &stream(&[SECOND])[..])
        ]
    );
    assert_eq!(suite::session_events(&mut scene.sim, scene.boxed), []);
}

/// 受监督的转接盒：何时投屏由监督器决定。
type Unattended = Supervised<receiver::Receiver, carlife::Sink>;

/// 仿真中受监督的转接盒、车机与手机。
struct Attended {
    sim: Sim,
    boxed: Node<Stack<Ports, Unattended>>,
    car: Node<HeadUnit>,
    phone: Node<Stack<Phone, phone::Interpreter>>,
}

impl Attended {
    /// 手机与车机接入受监督的转接盒；没有任何命令，投屏即开始。
    fn begin(seed: u64) -> Self {
        let mut sim = Sim::new(seed);
        let at = Sim::nth_address(0);
        let ports = Beside::new(
            Beside::new(Passthrough::new(), shelved()),
            Passthrough::new(),
        );
        let converting = converter(carplay(), paired(), carlife());
        let supervised = supervise(converting, Policy::default());
        let boxed = sim.add_node("box", Stack::new(ports, supervised));
        let car = sim.add_node("car", car(at));
        let phone = sim.add_node("phone", phone(at));
        let mut scene = Attended {
            sim,
            boxed,
            car,
            phone,
        };
        scene.arrive(true);
        scene
    }

    /// 车机接入，`joining` 为真时手机也接入：没有任何命令，投屏即开始，车机得知画面的大小。
    fn arrive(&mut self, joining: bool) {
        self.sim.command(self.car, CarCommand::Arrive);
        if joining {
            self.sim.command(self.phone, PhoneCommand::Join);
        }
        self.sim.run_for(Duration::from_millis(500));
        assert_eq!(self.phases().last(), Some(&Phase::Projecting));
        let began = CarEvent::Began { size: SIZE };
        assert_eq!(self.sim.take_events(self.car), [began]);
    }

    /// 自上次取走以来监督器先后所处的各个阶段。
    fn phases(&mut self) -> Vec<Phase> {
        let events = self.sim.take_events(self.boxed);
        let statuses = events.iter().filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status.phase),
            supervisor::Event::Session(_) => None,
        });
        statuses.collect()
    }

    /// 手机送出参数集 `sps` 与一个关键帧；返回车机随后观察到的各项事件。
    fn show(&mut self, sps: &[u8]) -> Vec<CarEvent> {
        let sets = PhoneCommand::Configure(stream(&[sps, PPS]));
        self.sim.command(self.phone, sets);
        let (keyframe, data) = (true, stream(&[KEY]));
        self.sim
            .command(self.phone, PhoneCommand::Picture { keyframe, data });
        self.sim.run_for(Duration::from_millis(200));
        self.sim.take_events(self.car)
    }
}

/// 另一份序列参数集。
const LATER_SPS: &[u8] = &[0x67, 0x64, 0x00, 0x20, 0xAC];

/// 车机收到的一个关键帧：以序列参数集 `sps` 开头。
fn keyframe(sps: &[u8]) -> CarEvent {
    CarEvent::Picture {
        keyframe: true,
        data: stream(&[sps, PPS, KEY]),
    }
}

#[test]
fn every_projection_takes_a_connection_of_its_own_so_the_next_may_bring_other_parameter_sets() {
    let mut scene = Attended::begin(53);
    assert_eq!(scene.show(SPS), [keyframe(SPS)]);

    // 手机离开：车机被告知手机退出，随即断开。画面送达不足规定的时长即结束，监督器暂缓之后再次等待两侧。
    scene.sim.command(scene.phone, PhoneCommand::Leave);
    scene
        .sim
        .run_for(Policy::default().rest + Duration::from_millis(500));
    assert_eq!(
        scene.sim.take_events(scene.car),
        [CarEvent::Ended, CarEvent::Gone]
    );
    assert_eq!(scene.phases().last(), Some(&Phase::Waiting));

    // 车机重新接入，手机返回：没有任何命令，投屏再次开始。新的连接上，车机接受另一份参数集。
    scene.arrive(true);
    assert_eq!(scene.show(LATER_SPS), [keyframe(LATER_SPS)]);
}

#[test]
fn a_phone_that_changes_its_parameter_sets_while_projecting_is_served_over_a_new_connection() {
    let mut scene = Attended::begin(59);
    assert_eq!(scene.show(SPS), [keyframe(SPS)]);
    scene.sim.take_events(scene.phone);
    scene.phases();

    // 保存参数集的车机在一次连接之内无法改用另一份：本次投屏结束，车机的连接断开，手机被告知停止。
    assert_eq!(scene.show(LATER_SPS), [CarEvent::Gone]);
    let events = scene.sim.take_events(scene.boxed);
    let ended = supervisor::Event::Session(Event::Ended {
        reason: EndReason::Internal,
        origin: Origin::Side(Side::Sink),
    });
    assert!(events.contains(&ended), "{events:?}");
    let told = scene.sim.take_events(scene.phone);
    assert!(told.contains(&PhoneEvent::Stopped), "{told:?}");

    // 画面送达不足规定的时长即结束，计为一次失败：暂缓之后，两侧重新接入即再次投屏，新的参数集送达车机。
    scene.sim.run_for(Policy::default().rest);
    scene.arrive(told.contains(&PhoneEvent::Gone));
    assert_eq!(scene.show(LATER_SPS), [keyframe(LATER_SPS)]);
}

/// 仿真中车机经 Wi‑Fi 接入时接在转接盒下方的各个端口：朝手机的字节流与数据报、配对记录的存放处与配件身份、
/// 朝车机的字节流、寻找车机所用的数据报与邻居表。
type WirelessPorts = Beside<
    Beside<Passthrough<Full>, Shelved>,
    Beside<Passthrough<Streams>, Beside<Passthrough<Datagrams>, Roster>>,
>;

/// 受监督的、车机经 Wi‑Fi 接入的转接盒。
type Calling = Supervised<receiver::Receiver, carlife::Wireless>;

/// 仿真中受监督的转接盒、等待数据报的车机与放映码流的手机。
struct Found {
    sim: Sim,
    boxed: Node<Stack<WirelessPorts, Calling>>,
    car: Node<Awaiting>,
}

impl Found {
    /// `known` 为真时转接盒得知车机的地址，邻居表中没有车机；否则在邻居中寻找，邻居表中除车机之外另有手机与
    /// 一台并不存在的主机。车机尚未开始等待数据报，手机接入之后放映一段码流。
    fn begin(seed: u64, known: bool) -> Self {
        let mut sim = Sim::new(seed);
        let (box_at, phone_at, car_at) = (
            Sim::nth_address(0),
            Sim::nth_address(1),
            Sim::nth_address(2),
        );
        let v4 = |address: IpAddr| match address {
            IpAddr::V4(address) => address,
            IpAddr::V6(_) => panic!("仿真中的地址是 IPv4"),
        };
        let listed = [ABSENT, v4(phone_at), v4(car_at)];
        let listed = listed.into_iter().take(if known { 2 } else { 3 });
        let ports = Beside::new(
            Beside::new(Passthrough::new(), shelved()),
            Beside::new(
                Passthrough::new(),
                Beside::new(Passthrough::new(), Roster::new(listed)),
            ),
        );
        let car = known.then_some(car_at);
        let converting = wireless(carplay(), paired(), carlife(), car);
        let supervised = supervise(converting, Policy::default());
        let boxed = sim.add_node("box", Stack::new(ports, supervised));
        let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
        sim.add_node(
            "phone",
            Stack::new(phone(box_at), Presenter::new(clip, None)),
        );
        let car = sim.add_node("car", Awaiting::new(Manner::default()));
        Found { sim, boxed, car }
    }

    /// 转接盒至今为寻找车机发出的各个数据报：发出的时刻（自起点起的整秒数）与目的地址。
    fn calls(&self) -> Vec<(u64, IpAddr)> {
        let sent = self.sim.trace().of(self.boxed.id());
        let calls = sent.filter_map(|entry| match entry.step {
            Step::DatagramSent { port, to, .. } if port == beacon::LOCAL => {
                assert_eq!(to.port(), beacon::PORT);
                Some((entry.at.since_origin().as_secs(), to.ip()))
            }
            _ => None,
        });
        calls.collect()
    }

    /// 自上次取走以来监督器先后所处的各个阶段。
    fn phases(&mut self) -> Vec<Phase> {
        let events = self.sim.take_events(self.boxed);
        let statuses = events.iter().filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status.phase),
            supervisor::Event::Session(_) => None,
        });
        statuses.collect()
    }
}

/// 邻居表中一台并不存在的主机。
const ABSENT: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 200);

#[test]
fn a_car_that_waits_to_be_found_is_found_and_projection_begins_with_no_command() {
    for known in [true, false] {
        let mut scene = Found::begin(61, known);
        scene.sim.command(scene.car, CarCommand::Arrive);

        scene.sim.run_for(Duration::from_secs(6));

        assert_eq!(scene.phases().last(), Some(&Phase::Projecting), "{known}");
        let seen = scene.sim.take_events(scene.car);
        assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
        assert!(
            pictures(&seen).len() > 50,
            "只有 {} 帧",
            pictures(&seen).len()
        );
        assert!(!seen.contains(&CarEvent::Gone), "{seen:?}");
        // 车机的地址已知时只发往该地址，未知时发往每一台邻居。转接盒上电时车机尚未开始等待，
        // 第一轮没有着落；第二轮使车机接入，此后不再发出。
        let car_at = scene.sim.address(scene.car.id());
        let round = match known {
            true => vec![car_at],
            false => vec![IpAddr::V4(ABSENT), Sim::nth_address(1), car_at],
        };
        let rounds = [0, 2].map(|at| round.iter().map(move |to| (at, *to)));
        let called: Vec<(u64, IpAddr)> = rounds.into_iter().flatten().collect();
        assert_eq!(scene.calls(), called, "{known}");
    }
}

#[test]
fn the_car_is_called_every_two_seconds_for_as_long_as_it_is_away_and_not_while_it_is_there() {
    let mut scene = Found::begin(71, true);
    let car_at = scene.sim.address(scene.car.id());

    // 车机尚未开始等待：每隔两秒发出一个数据报。
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(scene.calls(), [(0, car_at), (2, car_at), (4, car_at)]);

    // 车机开始等待：下一个数据报使它接入，此后不再发出。
    scene.sim.command(scene.car, CarCommand::Arrive);
    scene.sim.run_for(Duration::from_secs(25));
    assert_eq!(scene.phases().last(), Some(&Phase::Projecting));
    assert_eq!(scene.calls().len(), 4);
    assert_eq!(scene.calls().last(), Some(&(6, car_at)));

    // 使用者要求停止：车机被告知手机退出并断开，稍后再次被寻找；它重新接入之后不再发出。
    scene.sim.command(scene.boxed, supervisor::Command::Hold);
    scene.sim.run_for(Duration::from_secs(20));
    assert_eq!(scene.calls().len(), 5);
    assert_eq!(scene.calls().last(), Some(&(30, car_at)));
    assert_eq!(
        scene.sim.take_events(scene.car).last(),
        Some(&CarEvent::Gone),
        "车机重新接入之后等待下一次投屏"
    );
}

#[test]
fn a_car_found_by_the_box_comes_again_by_itself_after_every_projection() {
    let mut scene = Found::begin(67, false);
    scene.sim.command(scene.car, CarCommand::Arrive);
    scene.sim.run_for(Duration::from_secs(6));
    assert_eq!(scene.phases().last(), Some(&Phase::Projecting));
    scene.sim.take_events(scene.car);

    // 使用者要求停止：车机被告知手机退出并断开；它随即再次被找到、重新接入，等待下一次投屏。
    scene.sim.command(scene.boxed, supervisor::Command::Hold);
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(scene.phases().last(), Some(&Phase::Held));
    assert_eq!(
        scene.sim.take_events(scene.car),
        [CarEvent::Ended, CarEvent::Gone]
    );
    let status = |events: Vec<supervisor::Event>| {
        let mut statuses = events.into_iter().filter_map(|event| match event {
            supervisor::Event::Status(status) => Some(status),
            supervisor::Event::Session(_) => None,
        });
        statuses.next_back()
    };

    // 使用者撤回：没有任何其他命令，投屏再次开始。
    scene.sim.command(scene.boxed, supervisor::Command::Release);
    scene.sim.run_for(Duration::from_secs(6));
    let events = scene.sim.take_events(scene.boxed);
    let last = status(events).expect("状态有变化");
    assert_eq!((last.phase, last.sink), (Phase::Projecting, true));
    let seen = scene.sim.take_events(scene.car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    assert!(
        pictures(&seen).len() > 50,
        "只有 {} 帧",
        pictures(&seen).len()
    );
}

/// 浏览器接收端的端口。
const PAGE: u16 = 8080;

/// 受监督的、车机经 Wi‑Fi 接入、另设浏览器接收端的转接盒：装到设备上的可执行文件所用的组装。
type Watched = Supervised<Direct, Shared<carlife::Wireless>>;

#[test]
fn with_a_browser_receiver_beside_it_the_car_is_found_and_served_and_told_of_all_the_same() {
    let mut sim = Sim::new(79);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(2));
    // 朝车机的各个端口之后是浏览器接收端的字节流。
    let toward_car = Beside::new(
        Passthrough::<Streams>::new(),
        Beside::new(Passthrough::<Datagrams>::new(), Roster::new([])),
    );
    let ports = Beside::new(
        Beside::new(Passthrough::<Full>::new(), shelved()),
        Beside::new(toward_car, Passthrough::<Streams>::new()),
    );
    let watched = browser::Settings::on(Some(PAGE), "前排的屏");
    let source = direct(carplay(), paired());
    let converting = sharing(source, carlife::wireless(Some(car_at), carlife()), watched);
    let supervised: Watched = supervise(converting, Policy::default());
    let boxed = sim.add_node("box", Stack::new(ports, supervised));
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    sim.add_node(
        "phone",
        Stack::new(phone(box_at), Presenter::new(clip, None)),
    );
    let car = sim.add_node("car", Awaiting::new(Manner::default()));
    sim.command(car, CarCommand::Arrive);
    let mut noticed = NoticedOf::<Watched>::default();

    // 没有浏览器打开页面：投屏按车机的要求进行，画面送达车机；关于车机的各行取自朝车机的一侧。
    let mut told = Vec::new();
    for _ in 0..600 {
        sim.run_for(Duration::from_millis(10));
        told.extend(noticed.notice(sim.machine(boxed).upper()));
    }
    let seen = sim.take_events(car);
    assert_eq!(seen.first(), Some(&CarEvent::Began { size: SIZE }));
    assert!(
        pictures(&seen).len() > 50,
        "只有 {} 帧",
        pictures(&seen).len()
    );
    assert_eq!(
        told.first().map(String::as_str),
        Some("车机：协议的版本 1.0")
    );
    assert!(
        told.last().is_some_and(|line| line.starts_with("结论：")),
        "{told:?}"
    );
}

/// 每隔 10 毫秒查看一次转接盒，持续 `millis` 毫秒，如同运行它的每一轮：其间为运行日志新给出的各行。
fn noting(scene: &mut Found, noticed: &mut NoticedOf<Calling>, millis: u64) -> Vec<String> {
    let mut told = Vec::new();
    for _ in 0..millis / 10 {
        scene.sim.run_for(Duration::from_millis(10));
        told.extend(noticed.notice(scene.sim.machine(scene.boxed).upper()));
    }
    told
}

#[test]
fn what_is_learned_of_the_car_is_told_for_the_run_log_once_however_often_it_comes() {
    let mut scene = Found::begin(73, true);
    scene.sim.command(scene.car, CarCommand::Arrive);
    let mut noticed = NoticedOf::<Calling>::default();

    // 车机报告的各项各说明一行，最后是由此得出的结论。
    let told = noting(&mut scene, &mut noticed, 6_000);
    assert_eq!(scene.phases().last(), Some(&Phase::Projecting));
    assert_eq!(
        told,
        [
            "车机：协议的版本 1.0",
            "车机的设备信息：系统 Android 未报告，品牌 未报告，制造商 Example，型号 Head Unit",
            "车机的功能表：麦克风 0，声音的传送方式 0，媒体声音的采样率 0，内容加密 不要求",
            "车机的显示区域：1280×720，没有要求帧率",
            "结论：画面可选 1280×720、800×450、1920×1080、800×480，每秒至多 30 帧，\
             参数集只随第一个关键帧给出，声音经本连接播放，麦克风有，内容不加密",
        ]
    );

    // 每一次投屏各用一次连接：车机重新接入之后报告的内容相同，不再说明。没有变化时查看不分配内存。
    scene.sim.command(scene.boxed, supervisor::Command::Hold);
    noting(&mut scene, &mut noticed, 5_000);
    scene.sim.command(scene.boxed, supervisor::Command::Release);
    let told = noting(&mut scene, &mut noticed, 6_000);
    assert_eq!(scene.phases().last(), Some(&Phase::Projecting));
    assert_eq!(told, [] as [&str; 0]);
    let watched = scene.sim.machine(scene.boxed).upper();
    let (lines, usage) = box_budget::measure(|| noticed.notice(watched).len());
    assert_eq!((lines, usage.allocations), (0, 0));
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
        // 每一次结束时两侧均已离开：车机的各条连接上为拼接跨段的消息而取得的缓冲随连接释放，
        // 是否取得过视各段如何到达而定，两侧在场时在用的内存因此不宜比较。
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

#[test]
fn the_medium_toward_the_car_follows_how_it_is_reached_whatever_the_settings_say() {
    let told = |medium| carlife::Settings {
        medium,
        ..carlife()
    };

    let over_the_air = carlife::wireless(None, told(Medium::Multiplexed));
    assert_eq!(over_the_air.sink().settings().medium, Medium::Network);
    let on_the_cable = carlife::wired(MATERIAL, told(Medium::Network));
    assert_eq!(on_the_cable.sink().settings().medium, Medium::Multiplexed);
    // 其余各项取自给出的设定。
    let slow = carlife::Settings {
        max_frame_rate: 20,
        ..carlife()
    };
    assert_eq!(
        carlife::wireless(None, slow.clone()).sink().settings(),
        &slow
    );
    let cabled = carlife::Settings {
        medium: Medium::Multiplexed,
        ..slow
    };
    assert_eq!(
        carlife::wired(MATERIAL, cabled.clone()).sink().settings(),
        &cabled
    );
}

#[test]
fn the_six_ports_are_listened_on_before_the_car_is_first_called() {
    // 车机收到数据报之后随即连接六个端口；其中一条连接无法建立时它报告连接失败，须由使用者重试。
    let car: IpAddr = Ipv4Addr::new(192, 0, 2, 7).into();
    let mut facing = Strict::new(carlife::wireless(Some(car), carlife()));

    let outputs: Vec<_> = std::iter::from_fn(|| facing.poll_output(Instant::ORIGIN)).collect();

    let listen = |port| Output::Below(Either::Left(stream::Request::Listen { port }));
    let call = |request| Output::Below(Either::Right(Either::Left(request)));
    let expected = [
        listen(7240),
        listen(8240),
        listen(9240),
        listen(9241),
        listen(9242),
        listen(9340),
        call(datagram::Request::Bind {
            port: beacon::LOCAL,
        }),
        call(datagram::Request::Send {
            port: beacon::LOCAL,
            to: SocketAddr::new(car, beacon::PORT),
            payload: Bytes::from_static(&beacon::PAYLOAD),
        }),
    ];
    assert_eq!(outputs, expected);
}
