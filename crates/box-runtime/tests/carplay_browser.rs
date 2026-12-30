//! CarPlay 接入的转接盒另设浏览器接收端时，在仿真中面对虚拟 iPhone、虚拟的浏览器与虚拟亿连车机：
//! 没有车机时，虚拟 iPhone 放映的码流送达浏览器，画面的大小取自浏览器的窗口，浏览器上的触控送达手机；
//! 浏览器离开之后投屏结束，再来时重新开始；车机在场时投屏按车机的要求进行，浏览器观看同一路画面，
//! 它的去留不影响车机；浏览器独自接收期间车机到来、车机离开时，投屏结束并按另一方重新开始；
//! 没有浏览器时浏览器接收端不占用任何连接。

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_conformance::model::capability::Plan;
use box_conformance::model::input::Phase as Touching;
use box_conformance::model::peer::{CarCommand, CarEvent, PhoneEvent};
use box_conformance::model::status::EndReason;
use box_conformance::model::video::Size;
use box_conformance::suite;
use box_runtime::browser::{sharing, Settings, Shared, Sharing};
use box_runtime::carplay::{direct, Direct};
use box_runtime::easyconn::{invited, Invited};
use box_runtime::presenter::Presenter;
use box_runtime::radio::hushed;
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event, Origin, Side};
use box_runtime::supervisor::{self, supervise, Phase, Policy, Supervised};
use box_sim::{sweep, Full, Node, Quietable, Shelf, Signer, Sim};
use box_types::radio::Request;
use box_types::stream::Streams;
use box_types::{Beside, Both, Passthrough, Stack};
use browser_receiver::viewer::{self, Manner, Viewer};
use browser_receiver::wire::Decoder;
use proto_carplay::pairing::{Identity, Phones};
use proto_carplay::phone::{self, Phone};
use proto_carplay::receiver::{self, Records};
use proto_carplay::timing::Stamp;
use proto_easyconn::head_unit::{self, Car};
use proto_easyconn::sink;

const EPOCH: Stamp = Stamp(3_975_000_000 << 32 | 0x4000_0000);
const PIN: &str = "3939";
/// 浏览器接收端的端口。
const PAGE: u16 = 8080;

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 没有车机的场景中码流的大小，也是浏览器报告的窗口的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
};
/// 车机的屏区为 1908×672 时亿连采用的码流尺寸。
const FOR_CAR: Size = Size {
    width: 1904,
    height: 672,
};

fn counting(from: u8) -> [u8; 32] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

fn accessory() -> Identity {
    Identity::new(b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33", counting(0x20))
}

fn owner() -> Identity {
    Identity::new(b"9A6F1C0E-7B2D-4F3A-8E15-0D4C6B7A2E91", counting(0x60))
}

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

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

fn paired() -> Phones {
    let mut phones = Phones::new();
    phones.remember(owner().id(), owner().public());
    phones
}

/// 仿真中接在转接盒下方的各个端口，自左至右：朝手机的字节流与数据报、配对记录的存放处与配件身份、
/// 朝车机的字节流与邀请所用的字节流、浏览器接收端的字节流。
type Ports = Beside<
    Beside<Passthrough<Full>, Beside<Shelf<Records>, Signer>>,
    Beside<Passthrough<Both<Streams, Streams>>, Passthrough<Streams>>,
>;

type Boxed = Stack<Ports, Sharing<Direct, Invited>>;
/// 已配对的虚拟 iPhone，接入之后放映一段码流。
type Showing = Stack<Stack<Phone, phone::Interpreter>, Presenter>;

/// 虚拟亿连车机，使用各协议的虚拟对端共用的命令与事件。
type Driving = Stack<Car, head_unit::Interpreter>;

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    phone: Node<Showing>,
    /// 车机；场景中没有车机时没有。
    car: Option<Node<Driving>>,
    box_at: IpAddr,
}

/// 场景中的车机。
#[derive(Clone, Copy, PartialEq)]
enum Seat {
    /// 没有车机。
    Empty,
    /// 车机自始在场，应邀接入。
    Taken,
    /// 车机起初无法接入，相当于尚未上电（见 [`Scene::car_arrives`]）。
    Away,
}

/// 转接盒与放映码流的虚拟 iPhone；浏览器尚未出现，没有车机。码流的大小是 [`SIZE`]。会话已被要求开始。
fn scene(seed: u64) -> Scene {
    scene_in(Sim::new(seed), Seat::Empty, SIZE)
}

/// 同 [`scene`]，另有一台虚拟亿连车机；码流的大小是车机要求的 [`FOR_CAR`]。
fn scene_with_car(seed: u64, seat: Seat) -> Scene {
    scene_in(Sim::new(seed), seat, FOR_CAR)
}

/// 一个没有节点的地址。
fn nowhere() -> IpAddr {
    Sim::nth_address(200)
}

/// 虚拟亿连车机：应邀之后连接 `reaching` 处的转接盒。
fn driving(reaching: IpAddr) -> Driving {
    let manner = head_unit::Manner::default();
    let interpreter = head_unit::Interpreter::new(&manner);
    Stack::new(Car::new(reaching, manner), interpreter)
}

fn ports() -> Ports {
    Beside::new(
        Beside::new(Passthrough::new(), Beside::new(Shelf::new(), Signer::new())),
        Beside::new(Passthrough::new(), Passthrough::new()),
    )
}

/// 手机自行接入、邀请 `car_at` 处的车机、另设浏览器接收端的转接盒。
fn converting(car_at: IpAddr) -> Sharing<Direct, Invited> {
    converting_with(car_at, Settings::on(Some(PAGE), "前排的屏"))
}

/// 同 [`converting`]，浏览器接收端的设定是 `watched`。
fn converting_with(car_at: IpAddr, watched: Settings) -> Sharing<Direct, Invited> {
    let toward_car = sink::Settings {
        cushion: None,
        ..sink::Settings::default()
    };
    let package = "org.example.box";
    let source = direct(carplay(), paired());
    sharing(source, invited(car_at, package, toward_car), watched)
}

/// 在给定的仿真中：转接盒、按 `seat` 设置的车机，以及放映大小为 `clip` 的码流的虚拟 iPhone。
fn scene_in(mut sim: Sim, seat: Seat, clip: Size) -> Scene {
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let boxed = sim.add_node("box", Stack::new(ports(), converting(car_at)));
    // 车机的地址属于第二个节点：没有车机的场景中由一个不做任何事的节点占用。
    // 尚未上电的车机应答邀请之后连接的是一个没有节点的地址，无法接入。
    let car = match seat {
        Seat::Taken => Some(sim.add_node("car", driving(box_at))),
        Seat::Away => Some(sim.add_node("car", driving(nowhere()))),
        Seat::Empty => {
            sim.add_node("nobody", Viewer::new(idle()));
            None
        }
    };
    let phone = sim.add_node("phone", showing(box_at, clip));
    sim.command(boxed, Command::Start);
    Scene {
        sim,
        boxed,
        phone,
        car,
        box_at,
    }
}

/// 已配对的虚拟 iPhone，接入 `boxed` 处的转接盒之后放映一段大小为 `size` 的码流。
fn showing(boxed: IpAddr, size: Size) -> Showing {
    let manner = phone::Manner {
        identity: owner(),
        accessory: Some(accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0x70),
        epoch: EPOCH,
    };
    let clip = Clip::new(size, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    Stack::new(
        Stack::new(Phone::new(boxed, manner), phone::Interpreter::new()),
        Presenter::new(clip, None),
    )
}

/// 不报告窗口、逐帧解码的做法。
fn idle() -> Manner {
    Manner {
        decoder: Decoder::Frames,
        view: None,
    }
}

impl Scene {
    /// 一个虚拟的浏览器打开接收页面的地址，窗口的大小是 [`SIZE`]。
    fn viewer(&mut self, name: &str, decoder: Decoder) -> Node<Viewer> {
        self.viewer_sized(name, decoder, SIZE)
    }

    /// 同 [`Scene::viewer`]，窗口的大小是 `view`。
    fn viewer_sized(&mut self, name: &str, decoder: Decoder, view: Size) -> Node<Viewer> {
        let manner = Manner {
            decoder,
            view: Some(view),
        };
        let viewer = self.sim.add_node(name, Viewer::new(manner));
        self.open(viewer);
        viewer
    }

    /// 浏览器连接接收页面的地址：页面在连接断开之后自行重新连接，虚拟的浏览器由用例代行。
    fn open(&mut self, viewer: Node<Viewer>) {
        let to = SocketAddr::new(self.box_at, PAGE);
        self.sim.command(viewer, viewer::Command::Open { to });
    }

    fn car(&self) -> Node<Driving> {
        self.car.expect("场景中有车机")
    }

    /// 车机上电：此后它应邀接入转接盒。
    fn car_arrives(&mut self) {
        self.sim.power_cycle(self.car(), driving(self.box_at));
    }

    /// 车机断电：它的各条连接随之断开，此后无法接入。
    fn car_departs(&mut self) {
        self.sim.power_cycle(self.car(), driving(nowhere()));
    }

    /// 浏览器接收端此刻办理的连接数。
    fn connections(&self) -> usize {
        let sink = self.sim.machine(self.boxed).upper().lower().right();
        sink.lower().right().connections()
    }

    fn session(&mut self) -> Vec<Event> {
        suite::session_events(&mut self.sim, self.boxed)
    }
}

/// 浏览器收到的各帧画面：是否为关键帧，以及其字节。
fn pictures(events: &[viewer::Event]) -> Vec<(bool, Vec<u8>)> {
    let picture = |event: &viewer::Event| match event {
        viewer::Event::Picture { keyframe, data } => Some((*keyframe, data.to_vec())),
        _ => None,
    };
    events.iter().filter_map(picture).collect()
}

fn started(events: &[Event]) -> usize {
    let started = |event: &&Event| matches!(event, Event::Started(_));
    events.iter().filter(started).count()
}

#[test]
fn a_clip_presented_by_the_phone_reaches_a_browser_sized_to_its_window() {
    let mut scene = scene(51);
    scene.sim.run_for(Duration::from_secs(2));
    // 手机已接入，没有接收端：投屏没有开始；浏览器接收端不占用任何连接。
    assert_eq!(started(&scene.session()), 0);
    assert_eq!(scene.connections(), 0);

    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(4));

    // 投屏开始：画面的大小是浏览器的窗口的大小。
    let events = scene.session();
    let plans: Vec<Option<Size>> = events
        .iter()
        .filter_map(|event| match event {
            Event::Started(plan) => Some(plan.video.as_ref().map(|video| video.size)),
            _ => None,
        })
        .collect();
    assert_eq!(plans, [Some(SIZE)]);
    let told = scene.sim.take_events(scene.phone);
    let planned = PhoneEvent::Planned {
        size: SIZE,
        frame_rate: 30,
    };
    assert!(told.contains(&planned), "{told:?}");

    // 浏览器：问候、格式，随后自关键帧起按码流中的次序循环；关键帧以参数集开头。
    let seen = scene.sim.take_events(viewer);
    assert!(matches!(seen[0], viewer::Event::Greeted { .. }), "{seen:?}");
    let format = viewer::Event::Format {
        decoder: "webcodecs".to_string(),
        codec: "avc1".to_string(),
        size: SIZE,
    };
    assert_eq!(seen[1], format);
    let pictures = pictures(&seen);
    assert!(pictures.len() >= 50, "只有 {} 帧", pictures.len());
    let cycle = [
        (true, stream(&[SPS, PPS, KEY])),
        (false, stream(&[SECOND])),
        (false, stream(&[THIRD])),
    ];
    for (index, picture) in pictures.iter().enumerate() {
        assert_eq!(*picture, cycle[index % 3], "第 {index} 帧");
    }

    // 浏览器上的一次按下与抬起送达手机。
    let press = viewer::Command::Touch(vec![(4, 1.0, 1.0)]);
    scene.sim.command(viewer, press);
    scene.sim.run_for(Duration::from_millis(200));
    scene
        .sim
        .command(viewer, viewer::Command::Touch(Vec::new()));
    scene.sim.run_for(Duration::from_millis(500));
    let touched: Vec<PhoneEvent> = scene
        .sim
        .take_events(scene.phone)
        .into_iter()
        .filter(|event| matches!(event, PhoneEvent::Touched { .. }))
        .collect();
    assert_eq!(touched.len(), 2, "{touched:?}");
}

#[test]
fn a_browser_playing_segments_gets_fragments_and_keyframes_keep_coming() {
    let mut scene = scene(53);
    let viewer = scene.viewer("viewer", Decoder::Segments);

    scene.sim.run_for(Duration::from_secs(12));

    let seen = scene.sim.take_events(viewer);
    let inits = seen
        .iter()
        .filter(|event| matches!(event, viewer::Event::Init(_)));
    assert!(inits.count() >= 1);
    let fragments: Vec<bool> = seen
        .iter()
        .filter_map(|event| match event {
            viewer::Event::Fragment { keyframe, .. } => Some(*keyframe),
            _ => None,
        })
        .collect();
    assert!(fragments.len() >= 200, "只有 {} 个片段", fragments.len());
    assert_eq!(fragments.first(), Some(&true));
    // 码流每三帧一个关键帧；接收端另行请求的关键帧使手机从第一帧重新开始，不打乱关键帧的间隔上限。
    let longest_run = fragments
        .split(|keyframe| *keyframe)
        .map(<[bool]>::len)
        .max();
    assert!(longest_run <= Some(2), "{longest_run:?}");
}

#[test]
fn when_the_browser_leaves_the_projection_ends_and_starts_again_when_it_returns() {
    let mut scene = scene(55);
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(started(&scene.session()), 1);

    // 页面关闭：经过一段时间，投屏以接收端的对端要求停止而结束，监督器不把它计为失败；此后不占用任何连接。
    scene.sim.command(viewer, viewer::Command::Close);
    scene.sim.run_for(Duration::from_secs(7));
    let events = scene.session();
    let ended = |event: &&Event| matches!(event, Event::Ended { .. });
    let ended: Vec<&Event> = events.iter().filter(ended).collect();
    let by_the_viewer = Event::Ended {
        reason: EndReason::Requested,
        origin: Origin::Side(Side::Sink),
    };
    assert_eq!(ended, [&by_the_viewer], "{events:?}");
    assert_eq!(scene.connections(), 0);

    // 再次打开：手机重新接入之后投屏重新开始，画面自关键帧起。
    scene.sim.command(scene.boxed, Command::Start);
    let again = scene.viewer("again", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(started(&scene.session()), 1);
    let pictures = pictures(&scene.sim.take_events(again));
    assert!(pictures.len() >= 30, "只有 {} 帧", pictures.len());
    assert_eq!(pictures[0], (true, stream(&[SPS, PPS, KEY])));
}

#[test]
fn further_browsers_share_the_picture_and_the_projection_lasts_while_any_remains() {
    let mut scene = scene(57);
    let first = scene.viewer("first", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(started(&scene.session()), 1);

    // 第二个浏览器沿用已定的画面：不重新开始投屏，自下一个关键帧起接收。
    let second = scene.viewer("second", Decoder::Segments);
    scene.sim.run_for(Duration::from_secs(2));
    assert_eq!(started(&scene.session()), 0);
    let seen = scene.sim.take_events(second);
    let fragments = seen
        .iter()
        .filter(|event| matches!(event, viewer::Event::Fragment { .. }));
    assert!(fragments.count() >= 20);

    // 第一个离开：仍有观众，投屏继续。
    scene.sim.command(first, viewer::Command::Close);
    scene.sim.run_for(Duration::from_secs(7));
    let events = scene.session();
    let ended = |event: &Event| matches!(event, Event::Ended { .. });
    assert!(!events.iter().any(ended), "{events:?}");
}

/// 各次投屏开始时计划中画面的大小。
fn sizes(events: &[Event]) -> Vec<Size> {
    let size = |event: &Event| match event {
        Event::Started(plan) => plan.video.as_ref().map(|video| video.size),
        _ => None,
    };
    events.iter().filter_map(size).collect()
}

/// 车机收到的各帧画面：是否为关键帧，以及其字节。
fn shown(events: &[CarEvent]) -> Vec<(bool, Vec<u8>)> {
    let picture = |event: &CarEvent| match event {
        CarEvent::Picture { keyframe, data } => Some((*keyframe, data.clone())),
        _ => None,
    };
    events.iter().filter_map(picture).collect()
}

/// 各次投屏开始时的计划。
fn plans(events: &[Event]) -> Vec<&Plan> {
    fn plan(event: &Event) -> Option<&Plan> {
        match event {
            Event::Started(plan) => Some(plan),
            _ => None,
        }
    }
    events.iter().filter_map(plan).collect()
}

/// 其中投屏结束的各项。
fn endings(events: &[Event]) -> Vec<&Event> {
    let ended = |event: &&Event| matches!(event, Event::Ended { .. });
    events.iter().filter(ended).collect()
}

/// 计划是否按车机的要求确定：车机有按键，浏览器没有。
fn for_the_car(plan: &Plan) -> bool {
    plan.inputs.keys
}

/// 码流中的各帧依次循环；关键帧以参数集开头。
fn cycle() -> [(bool, Vec<u8>); 3] {
    [
        (true, stream(&[SPS, PPS, KEY])),
        (false, stream(&[SECOND])),
        (false, stream(&[THIRD])),
    ]
}

/// 浏览器得到的格式：逐帧解码，画面的大小是 `size`。
fn format(size: Size) -> viewer::Event {
    viewer::Event::Format {
        decoder: "webcodecs".to_string(),
        codec: "avc1".to_string(),
        size,
    }
}

const NONE: [&Event; 0] = [];

/// 投屏以接收端一侧的 `reason` 结束。
fn ended_by_the_sink(reason: EndReason) -> Event {
    Event::Ended {
        reason,
        origin: Origin::Side(Side::Sink),
    }
}

#[test]
fn a_browser_that_opens_the_page_during_projection_watches_what_the_car_is_shown() {
    let mut scene = scene_with_car(59, Seat::Taken);
    let car = scene.car();

    // 车机应邀接入，手机接入：投屏按车机的要求进行，画面送达车机。
    scene.sim.run_for(Duration::from_secs(4));
    let events = scene.session();
    assert_eq!(sizes(&events), [FOR_CAR]);
    assert!(plans(&events).into_iter().all(for_the_car));
    let before = shown(&scene.sim.take_events(car));
    assert!(before.len() >= 20, "只有 {} 帧", before.len());
    scene.sim.take_events(scene.phone);

    // 浏览器打开页面，它的窗口与车机的画面大小不同：投屏既不结束也不改变；浏览器得到的是车机的画面，
    // 自关键帧起按码流中的次序到达。
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(scene.session(), []);
    let seen = scene.sim.take_events(viewer);
    assert!(matches!(seen[0], viewer::Event::Greeted { .. }), "{seen:?}");
    assert_eq!(seen[1], format(FOR_CAR));
    let watched = pictures(&seen);
    assert!(watched.len() >= 50, "只有 {} 帧", watched.len());
    for (index, picture) in watched.iter().enumerate() {
        assert_eq!(*picture, cycle()[index % 3], "第 {index} 帧");
    }
    // 其间车机仍然收到画面。
    let meanwhile = shown(&scene.sim.take_events(car));
    assert!(meanwhile.len() >= 50, "只有 {} 帧", meanwhile.len());

    // 浏览器上的一次按下与抬起送达手机。
    scene.sim.take_events(scene.phone);
    let press = viewer::Command::Touch(vec![(4, 0.5, 0.5)]);
    scene.sim.command(viewer, press);
    scene.sim.run_for(Duration::from_millis(200));
    scene
        .sim
        .command(viewer, viewer::Command::Touch(Vec::new()));
    scene.sim.run_for(Duration::from_millis(500));
    let touched: Vec<PhoneEvent> = scene
        .sim
        .take_events(scene.phone)
        .into_iter()
        .filter(|event| matches!(event, PhoneEvent::Touched { .. }))
        .collect();
    assert_eq!(touched.len(), 2, "{touched:?}");

    // 浏览器关闭页面：投屏不受影响，车机仍然收到画面；此后浏览器接收端不占用任何连接。
    scene.sim.take_events(car);
    scene.sim.command(viewer, viewer::Command::Close);
    scene.sim.run_for(Duration::from_secs(7));
    assert_eq!(scene.session(), []);
    let after = shown(&scene.sim.take_events(car));
    assert!(after.len() >= 120, "只有 {} 帧", after.len());
    assert_eq!(scene.connections(), 0);
}

#[test]
fn the_touch_of_the_car_comes_before_the_touch_of_a_watching_browser() {
    let mut scene = scene_with_car(79, Seat::Taken);
    let car = scene.car();
    scene.sim.run_for(Duration::from_secs(4));
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.phone);
    // 手机看到的各次触控：所处的阶段，以及横向的位置是否在画面的右半边。
    let touched = |scene: &mut Scene| {
        scene.sim.run_for(Duration::from_millis(300));
        let events = scene.sim.take_events(scene.phone);
        let touch = |event: PhoneEvent| match event {
            PhoneEvent::Touched { phase, x, .. } => Some((phase, x > u16::MAX / 2)),
            _ => None,
        };
        events.into_iter().filter_map(touch).collect::<Vec<_>>()
    };
    // 车机上的手指位于画面的左上角，浏览器上的手指位于画面的右下部。
    let on_the_car = |phase: Touching| CarCommand::Tap {
        pointer: 0,
        phase,
        x: 40,
        y: 40,
    };
    let on_the_page = || viewer::Command::Touch(vec![(4, 0.9, 0.9)]);
    let lifted = || viewer::Command::Touch(Vec::new());

    // 浏览器上的手指尚未抬起时车机上有手指按下：手机先看到前者抬起，再看到后者按下。
    scene.sim.command(viewer, on_the_page());
    assert_eq!(touched(&mut scene), [(Touching::Began, true)]);
    scene.sim.command(car, on_the_car(Touching::Began));
    assert_eq!(
        touched(&mut scene),
        [(Touching::Ended, true), (Touching::Began, false)]
    );
    // 浏览器上的手指此后的抬起、车机上的手指抬起之前浏览器上新的按下与抬起，手机均看不到。
    scene.sim.command(viewer, lifted());
    assert_eq!(touched(&mut scene), []);
    scene.sim.command(viewer, on_the_page());
    scene.sim.command(viewer, lifted());
    assert_eq!(touched(&mut scene), []);

    // 车机上的手指抬起之后，浏览器上的触控重新送达手机。
    scene.sim.command(car, on_the_car(Touching::Ended));
    assert_eq!(touched(&mut scene), [(Touching::Ended, false)]);
    scene.sim.command(viewer, on_the_page());
    assert_eq!(touched(&mut scene), [(Touching::Began, true)]);
    scene.sim.command(viewer, lifted());
    assert_eq!(touched(&mut scene), [(Touching::Ended, true)]);
}

#[test]
fn a_picture_larger_than_the_browser_is_set_to_show_is_not_given_to_it() {
    // 浏览器接收端的画面至多与 `SIZE` 同样大小，车机要求的画面比它宽。
    let mut sim = Sim::new(77);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let watched = Settings {
        size: SIZE,
        ..Settings::on(Some(PAGE), "前排的屏")
    };
    let boxed: Node<Boxed> =
        sim.add_node("box", Stack::new(ports(), converting_with(car_at, watched)));
    let car = sim.add_node("car", driving(box_at));
    sim.add_node("phone", showing(box_at, FOR_CAR));
    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_secs(4));
    assert_eq!(sizes(&suite::session_events(&mut sim, boxed)), [FOR_CAR]);
    sim.take_events(car);

    let manner = Manner {
        decoder: Decoder::Frames,
        view: Some(SIZE),
    };
    let viewer = sim.add_node("viewer", Viewer::new(manner));
    let to = SocketAddr::new(box_at, PAGE);
    sim.command(viewer, viewer::Command::Open { to });
    sim.run_for(Duration::from_secs(3));

    // 浏览器只得到问候；车机上的投屏不受影响。
    let seen = sim.take_events(viewer);
    assert!(
        matches!(seen.as_slice(), [viewer::Event::Greeted { .. }]),
        "{seen:?}"
    );
    assert_eq!(suite::session_events(&mut sim, boxed), []);
    let meanwhile = shown(&sim.take_events(car));
    assert!(meanwhile.len() >= 50, "只有 {} 帧", meanwhile.len());
}

#[test]
fn a_browser_playing_segments_watches_the_car_s_picture_too() {
    let mut scene = scene_with_car(67, Seat::Taken);
    let car = scene.car();
    scene.sim.run_for(Duration::from_secs(4));
    scene.sim.take_events(car);

    let viewer = scene.viewer("viewer", Decoder::Segments);
    scene.sim.run_for(Duration::from_secs(6));

    assert_eq!(scene.session().len(), 1, "只有投屏开始的一项");
    let seen = scene.sim.take_events(viewer);
    let fragments: Vec<bool> = seen
        .iter()
        .filter_map(|event| match event {
            viewer::Event::Fragment { keyframe, .. } => Some(*keyframe),
            _ => None,
        })
        .collect();
    assert!(fragments.len() >= 100, "只有 {} 个片段", fragments.len());
    assert_eq!(fragments.first(), Some(&true));
    let meanwhile = shown(&scene.sim.take_events(car));
    assert!(meanwhile.len() >= 100, "只有 {} 帧", meanwhile.len());
}

#[test]
fn a_car_that_comes_while_a_browser_watches_alone_takes_the_projection_over() {
    // 车机尚未上电；浏览器的窗口恰为车机的画面大小，码流因此在车机到来前后均可放映。
    let mut scene = scene_with_car(61, Seat::Away);
    let car = scene.car();
    let viewer = scene.viewer_sized("viewer", Decoder::Frames, FOR_CAR);
    scene.sim.run_for(Duration::from_secs(4));

    // 浏览器独自接收：计划按它的能力确定。
    let events = scene.session();
    assert_eq!(sizes(&events), [FOR_CAR]);
    assert!(!plans(&events).into_iter().any(for_the_car));
    let alone = pictures(&scene.sim.take_events(viewer));
    assert!(alone.len() >= 30, "只有 {} 帧", alone.len());
    assert_eq!(shown(&scene.sim.take_events(car)), []);

    // 车机上电并应邀接入：先前的投屏以接收的一方更换而结束，浏览器被告知本次投屏结束。
    scene.car_arrives();
    scene.sim.run_for(Duration::from_secs(3));
    let events = scene.session();
    assert_eq!(
        endings(&events),
        [&ended_by_the_sink(EndReason::Superseded)]
    );
    let told = scene.sim.take_events(viewer);
    let stopped = viewer::Event::Ended {
        code: "stopped".to_string(),
    };
    assert!(told.contains(&stopped), "{told:?}");
    assert_eq!(told.last(), Some(&viewer::Event::Gone));

    // 页面重新连接，会话重新开始：投屏按车机的要求进行，车机与浏览器均收到画面，各自自关键帧起。
    scene.sim.command(scene.boxed, Command::Start);
    scene.open(viewer);
    scene.sim.run_for(Duration::from_secs(6));
    let events = scene.session();
    assert_eq!(sizes(&events), [FOR_CAR]);
    assert!(plans(&events).into_iter().all(for_the_car));
    assert_eq!(endings(&events), NONE, "{events:?}");
    let on_the_car = shown(&scene.sim.take_events(car));
    assert!(on_the_car.len() >= 50, "只有 {} 帧", on_the_car.len());
    assert_eq!(on_the_car[0], cycle()[0]);
    let seen = scene.sim.take_events(viewer);
    assert!(seen.contains(&format(FOR_CAR)), "{seen:?}");
    let watched = pictures(&seen);
    assert!(watched.len() >= 50, "只有 {} 帧", watched.len());
    assert_eq!(watched[0], cycle()[0]);
}

#[test]
fn when_the_car_leaves_a_browser_that_was_watching_is_shown_the_next_projection_alone() {
    // 投屏按车机的要求进行，浏览器在此期间打开页面观看。
    let mut scene = scene_with_car(65, Seat::Taken);
    scene.sim.run_for(Duration::from_secs(4));
    let events = scene.session();
    assert!(plans(&events).into_iter().all(for_the_car));
    assert_eq!(started(&events), 1);
    let viewer = scene.viewer_sized("viewer", Decoder::Frames, FOR_CAR);
    scene.sim.run_for(Duration::from_secs(3));
    let watched = pictures(&scene.sim.take_events(viewer));
    assert!(watched.len() >= 20, "只有 {} 帧", watched.len());

    // 车机断电：投屏以车机断开连接而结束，浏览器被告知本次投屏结束。
    scene.car_departs();
    scene.sim.run_for(Duration::from_millis(500));
    let events = scene.session();
    assert!(
        events.contains(&ended_by_the_sink(EndReason::PeerClosed)),
        "{events:?}"
    );
    let told = scene.sim.take_events(viewer);
    assert_eq!(told.last(), Some(&viewer::Event::Gone), "{told:?}");

    // 页面重新连接，会话重新开始：投屏按浏览器的能力进行，画面自关键帧起。
    scene.sim.command(scene.boxed, Command::Start);
    scene.open(viewer);
    scene.sim.run_for(Duration::from_secs(6));
    let events = scene.session();
    assert_eq!(started(&events), 1, "{events:?}");
    assert!(!plans(&events).into_iter().any(for_the_car));
    let alone = pictures(&scene.sim.take_events(viewer));
    assert!(alone.len() >= 50, "只有 {} 帧", alone.len());
    assert_eq!(alone[0], cycle()[0]);
}

#[test]
fn a_projection_that_starts_over_is_again_decided_by_the_car_and_watched_by_the_browser() {
    // 投屏按车机的要求进行，浏览器在此期间打开页面观看。
    let mut scene = scene_with_car(69, Seat::Taken);
    let car = scene.car();
    scene.sim.run_for(Duration::from_secs(4));
    assert_eq!(started(&scene.session()), 1);
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(3));
    let watched = pictures(&scene.sim.take_events(viewer));
    assert!(watched.len() >= 20, "只有 {} 帧", watched.len());

    // 手机重新启动：投屏结束，车机与浏览器均被告知。页面随即重新连接，先于车机再次接入。
    scene
        .sim
        .power_cycle(scene.phone, showing(scene.box_at, FOR_CAR));
    scene.sim.run_for(Duration::from_millis(300));
    let told = scene.sim.take_events(viewer);
    assert_eq!(told.last(), Some(&viewer::Event::Gone), "{told:?}");
    scene.sim.command(scene.boxed, Command::Start);
    scene.open(viewer);
    scene.sim.take_events(car);
    scene.sim.run_for(Duration::from_secs(10));

    // 重新开始的投屏仍按车机的要求进行，只开始一次；二者均收到画面。
    let events = scene.session();
    assert_eq!(started(&events), 1, "{events:?}");
    assert!(plans(&events).into_iter().all(for_the_car));
    let on_the_car = shown(&scene.sim.take_events(car));
    assert!(on_the_car.len() >= 50, "只有 {} 帧", on_the_car.len());
    let seen = scene.sim.take_events(viewer);
    assert!(seen.contains(&format(FOR_CAR)), "{seen:?}");
    assert!(pictures(&seen).len() >= 50);
}

/// 运行 `time`，给出其间 `to` 处的页面交给浏览器 `viewer` 的画面；页面在连接断开之后自行重新连接，
/// 此处由用例代行。
fn watching(
    sim: &mut Sim,
    viewer: Node<Viewer>,
    to: SocketAddr,
    time: Duration,
) -> Vec<(bool, Vec<u8>)> {
    let mut watched = Vec::new();
    for _ in 0..time.as_millis() / 100 {
        sim.run_for(Duration::from_millis(100));
        let seen = sim.take_events(viewer);
        if seen.contains(&viewer::Event::Gone) {
            sim.command(viewer, viewer::Command::Open { to });
        }
        watched.extend(pictures(&seen));
    }
    watched
}

/// 同 [`Boxed`]，其上是监督器：何时投屏由它决定。
type Supervising = Stack<Ports, Supervised<Direct, Shared<Invited>>>;

#[test]
fn under_the_supervisor_a_car_taking_over_is_no_failure_and_the_projection_resumes_by_itself() {
    let mut sim = Sim::new(73);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let supervised = supervise(converting(car_at), Policy::default());
    let boxed: Node<Supervising> = sim.add_node("box", Stack::new(ports(), supervised));
    let car = sim.add_node("car", driving(nowhere()));
    let phone = sim.add_node("phone", showing(box_at, FOR_CAR));
    let manner = Manner {
        decoder: Decoder::Frames,
        view: Some(FOR_CAR),
    };
    let viewer = sim.add_node("viewer", Viewer::new(manner));
    let to = SocketAddr::new(box_at, PAGE);
    sim.command(viewer, viewer::Command::Open { to });
    let watch = |sim: &mut Sim, time: Duration| watching(sim, viewer, to, time);
    let statuses = |events: &[supervisor::Event]| {
        let status = |event: &supervisor::Event| match event {
            supervisor::Event::Status(status) => Some(*status),
            supervisor::Event::Session(_) => None,
        };
        events.iter().filter_map(status).collect::<Vec<_>>()
    };

    // 车机尚未上电：浏览器独自接收，画面在送达。
    let alone = watch(&mut sim, Duration::from_secs(5));
    assert!(alone.len() >= 30, "只有 {} 帧", alone.len());
    let before = statuses(&sim.take_events(boxed));
    let last = before.last().expect("状态有过变化");
    assert_eq!((last.phase, last.flowing), (Phase::Projecting, true));
    sim.take_events(phone);

    // 车机上电并应邀接入：画面送达尚不足监督器认定的时长，投屏即以接收的一方更换而结束。
    sim.power_cycle(car, driving(box_at));
    let watched = watch(&mut sim, Duration::from_secs(10));

    // 没有任何人下达命令：这次结束不计为失败，投屏随即按车机的要求重新开始，二者均收到画面。
    let events = sim.take_events(boxed);
    let told = |event: &supervisor::Event| match event {
        supervisor::Event::Session(event) => Some(event.clone()),
        supervisor::Event::Status(_) => None,
    };
    let told: Vec<Event> = events.iter().filter_map(told).collect();
    assert_eq!(endings(&told), [&ended_by_the_sink(EndReason::Superseded)]);
    assert_eq!(started(&told), 1, "{told:?}");
    assert!(plans(&told).into_iter().all(for_the_car));
    let after = statuses(&events);
    assert!(after.iter().all(|status| status.failures == 0), "{after:?}");
    let resting = |status: &supervisor::Status| matches!(status.phase, Phase::Resting(_));
    assert!(!after.iter().any(resting), "{after:?}");
    let last = after.last().expect("状态有过变化");
    assert_eq!((last.phase, last.flowing), (Phase::Projecting, true));
    let on_the_car = shown(&sim.take_events(car));
    assert!(on_the_car.len() >= 50, "只有 {} 帧", on_the_car.len());
    assert!(watched.len() >= 50, "只有 {} 帧", watched.len());
}

#[test]
fn a_car_taking_over_leaves_the_other_radio_quiet_without_restoring_it_in_between() {
    let mut sim = Sim::new(74);
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let supervised = supervise(converting(car_at), Policy::default());
    let supervised: Supervising = Stack::new(ports(), supervised);
    let boxed = sim.add_node("box", hushed(supervised, Quietable::new()));
    let car = sim.add_node("car", driving(nowhere()));
    sim.add_node("phone", showing(box_at, FOR_CAR));
    let manner = Manner {
        decoder: Decoder::Frames,
        view: Some(FOR_CAR),
    };
    let viewer = sim.add_node("viewer", Viewer::new(manner));
    let to = SocketAddr::new(box_at, PAGE);
    sim.command(viewer, viewer::Command::Open { to });

    // 车机尚未上电：浏览器独自接收，画面开始送达时要求安静。
    watching(&mut sim, viewer, to, Duration::from_secs(5));
    assert_eq!(sim.machine(boxed).lower().right().asked(), [Request::Quiet]);

    // 车机上电并应邀接入，投屏以接收的一方更换而结束，随即重新开始：其间不要求恢复，也不再次要求安静。
    sim.power_cycle(car, driving(box_at));
    watching(&mut sim, viewer, to, Duration::from_secs(10));

    let events = sim.take_events(boxed);
    let superseded = supervisor::Event::Session(ended_by_the_sink(EndReason::Superseded));
    assert!(events.contains(&superseded), "{events:?}");
    let on_the_car = shown(&sim.take_events(car));
    assert!(on_the_car.len() >= 50, "只有 {} 帧", on_the_car.len());
    assert_eq!(sim.machine(boxed).lower().right().asked(), [Request::Quiet]);
    assert!(sim.machine(boxed).upper().quiet());
}

#[test]
fn whatever_the_links_are_like_the_car_and_a_browser_are_both_shown_the_clip() {
    sweep(0..3, |seed| {
        let mut scene = scene_in(Sim::harsh(seed), Seat::Taken, FOR_CAR);
        let car = scene.car();
        let decoder = if seed % 2 == 0 {
            Decoder::Frames
        } else {
            Decoder::Segments
        };
        let frames = |events: &[viewer::Event]| {
            let frames = events.iter().filter_map(|event| match event {
                viewer::Event::Picture { keyframe, .. } => Some(*keyframe),
                viewer::Event::Fragment { keyframe, .. } => Some(*keyframe),
                _ => None,
            });
            frames.collect::<Vec<bool>>()
        };

        // 车机与手机先后接入，投屏开始；浏览器在投屏期间打开页面。
        scene.sim.run_for(Duration::from_secs(30));
        let events = scene.session();
        assert!(started(&events) >= 1, "{events:?}");
        scene.sim.take_events(car);
        let viewer = scene.viewer("viewer", decoder);
        scene.sim.run_for(Duration::from_secs(20));

        // 浏览器自关键帧起接收；车机其间仍然收到画面；投屏没有因浏览器而结束。
        let watched = frames(&scene.sim.take_events(viewer));
        assert_eq!(watched.first(), Some(&true), "自关键帧起");
        assert!(watched.len() > 100, "只有 {} 帧", watched.len());
        let meanwhile = shown(&scene.sim.take_events(car));
        assert!(meanwhile.len() > 100, "只有 {} 帧", meanwhile.len());
        let ended = |event: &Event| matches!(event, Event::Ended { .. });
        assert!(!scene.session().iter().any(ended));
    });
}

#[test]
fn whatever_the_links_are_like_a_browser_is_shown_the_clip_and_can_leave_and_return() {
    sweep(0..3, |seed| {
        // 每条链路的时延、块长与窗口，各节点的时钟，计算的时延与数据报的丢失、重复，均随种子而定。
        let mut scene = scene_in(Sim::harsh(seed), Seat::Empty, SIZE);
        let decoder = if seed % 2 == 0 {
            Decoder::Frames
        } else {
            Decoder::Segments
        };
        let shown = |events: &[viewer::Event]| {
            let frames = events.iter().filter_map(|event| match event {
                viewer::Event::Picture { keyframe, .. } => Some(*keyframe),
                viewer::Event::Fragment { keyframe, .. } => Some(*keyframe),
                _ => None,
            });
            frames.collect::<Vec<bool>>()
        };

        // 浏览器打开页面：手机配对或验证之后投屏开始，画面持续到达，自关键帧起。
        let viewer = scene.viewer("viewer", decoder);
        scene.sim.run_for(Duration::from_secs(30));
        assert!(started(&scene.session()) >= 1);
        let first = shown(&scene.sim.take_events(viewer));
        assert_eq!(first.first(), Some(&true), "自关键帧起");
        scene.sim.run_for(Duration::from_secs(10));
        let steady = shown(&scene.sim.take_events(viewer));
        assert!(steady.len() > 40, "只有 {} 帧", steady.len());
        assert_eq!(scene.sim.take_events(viewer), [], "连接没有断开");

        // 页面关闭：投屏结束，不占用任何连接；再次打开时重新开始。
        scene.sim.command(viewer, viewer::Command::Close);
        scene.sim.run_for(Duration::from_secs(15));
        let ended = |event: &Event| matches!(event, Event::Ended { .. });
        assert!(scene.session().iter().any(ended));
        assert_eq!(scene.connections(), 0);
        scene.sim.command(scene.boxed, Command::Start);
        let again = scene.viewer("again", decoder);
        scene.sim.run_for(Duration::from_secs(30));
        assert!(started(&scene.session()) >= 1);
        let back = shown(&scene.sim.take_events(again));
        assert_eq!(back.first(), Some(&true));
        assert!(back.len() > 40, "只有 {} 帧", back.len());
    });
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

/// 同一件事反复进行若干次之后，在用的内存与此前相差的字节数的上限。各次开始与结束时尚在途中的数据不尽相同，
/// 相差的字节数因此不恰为零；每进行一次即多占用若干字节时，反复若干次之后超出该上限。
const MOST_RETAINED: usize = 2048;

#[test]
fn browsers_that_come_and_go_leave_nothing_behind() {
    for decoder in [Decoder::Frames, Decoder::Segments] {
        let mut scene = scene(71);
        // 仿真记下的经过不计入其中。
        scene.sim.set_trace_limit(0);
        let viewer = scene.viewer("viewer", decoder);
        let to = SocketAddr::new(scene.box_at, PAGE);
        // 一次观看：观看 3 秒，关闭页面，投屏随之结束；然后再次打开页面。给出其间浏览器得到的画面的帧数。
        let visit = |scene: &mut Scene| {
            scene.sim.run_for(Duration::from_secs(3));
            let seen = scene.sim.take_events(viewer);
            let shown = |event: &&viewer::Event| {
                matches!(
                    event,
                    viewer::Event::Picture { .. } | viewer::Event::Fragment { .. }
                )
            };
            let shown = seen.iter().filter(shown).count();
            scene.sim.command(viewer, viewer::Command::Close);
            scene.sim.run_for(Duration::from_secs(7));
            let events = scene.session();
            assert_eq!(started(&events), 1, "{events:?}");
            assert_eq!(scene.connections(), 0);
            scene.sim.take_events(viewer);
            scene.sim.take_events(scene.phone);
            scene.sim.command(scene.boxed, Command::Start);
            scene.sim.command(viewer, viewer::Command::Open { to });
            shown
        };
        for _ in 0..5 {
            visit(&mut scene);
        }

        let visits = 40;
        let (least, usage) = box_budget::measure(|| (0..visits).map(|_| visit(&mut scene)).min());

        assert!(least > Some(50), "{decoder:?}：有一次只有 {least:?} 帧");
        assert!(
            usage.retained_bytes.unsigned_abs() < MOST_RETAINED,
            "{decoder:?}：{visits} 次观看之后在用的内存相差 {} 字节",
            usage.retained_bytes
        );
    }
}

#[test]
fn browsers_that_watch_the_car_s_picture_and_go_leave_nothing_behind() {
    for decoder in [Decoder::Frames, Decoder::Segments] {
        let mut scene = scene_with_car(75, Seat::Taken);
        let car = scene.car();
        // 仿真记下的经过不计入其中。
        scene.sim.set_trace_limit(0);
        scene.sim.run_for(Duration::from_secs(4));
        assert_eq!(started(&scene.session()), 1);
        let viewer = scene.viewer("viewer", decoder);
        // 一次观看：观看 3 秒，关闭页面；车机上的投屏继续。然后再次打开页面。给出其间浏览器得到的画面的帧数。
        let visit = |scene: &mut Scene| {
            scene.sim.run_for(Duration::from_secs(3));
            let seen = scene.sim.take_events(viewer);
            let shown = |event: &&viewer::Event| {
                matches!(
                    event,
                    viewer::Event::Picture { .. } | viewer::Event::Fragment { .. }
                )
            };
            let shown = seen.iter().filter(shown).count();
            scene.sim.command(viewer, viewer::Command::Close);
            scene.sim.run_for(Duration::from_secs(7));
            assert_eq!(scene.session(), []);
            assert_eq!(scene.connections(), 0);
            scene.sim.take_events(viewer);
            scene.sim.take_events(scene.phone);
            scene.sim.take_events(car);
            scene.open(viewer);
            shown
        };
        for _ in 0..5 {
            visit(&mut scene);
        }

        let visits = 40;
        let (least, usage) = box_budget::measure(|| (0..visits).map(|_| visit(&mut scene)).min());

        assert!(least > Some(50), "{decoder:?}：有一次只有 {least:?} 帧");
        assert!(
            usage.retained_bytes.unsigned_abs() < MOST_RETAINED,
            "{decoder:?}：{visits} 次观看之后在用的内存相差 {} 字节",
            usage.retained_bytes
        );
    }
}
