//! CarPlay 接入的转接盒另设浏览器接收端时，在仿真中面对虚拟 iPhone、虚拟的浏览器与虚拟亿连车机：
//! 没有车机时，虚拟 iPhone 放映的码流送达浏览器，画面的大小取自浏览器的窗口，浏览器上的触控送达手机；
//! 浏览器离开之后投屏结束，再来时重新开始；车机与浏览器之中先有对端的一方接收投屏，另一方等到它结束；
//! 没有浏览器时浏览器接收端不占用任何连接。

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use box_conformance::model::peer::{CarCommand, PhoneEvent};
use box_conformance::model::status::EndReason;
use box_conformance::model::video::Size;
use box_conformance::suite;
use box_runtime::browser::Settings;
use box_runtime::carplay::{direct, Direct};
use box_runtime::carplay_easyconn::{inviting_shared, InvitingShared};
use box_runtime::presenter::Presenter;
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event, Origin, Side};
use box_sim::{sweep, Full, Node, Shelf, Signer, Sim};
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

/// 码流的大小，也是浏览器报告的窗口的大小。
const SIZE: Size = Size {
    width: 1280,
    height: 720,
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

type Boxed = Stack<Ports, InvitingShared<Direct>>;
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

/// 转接盒与放映码流的虚拟 iPhone；浏览器尚未出现。`with_car` 为真时另有一台虚拟亿连车机，它应邀接入。
/// 会话已被要求开始。
fn scene(seed: u64, with_car: bool) -> Scene {
    scene_in(Sim::new(seed), with_car)
}

/// 同 [`scene`]，在给定的仿真中。
fn scene_in(mut sim: Sim, with_car: bool) -> Scene {
    let (box_at, car_at) = (Sim::nth_address(0), Sim::nth_address(1));
    let ports = Beside::new(
        Beside::new(Passthrough::new(), Beside::new(Shelf::new(), Signer::new())),
        Beside::new(Passthrough::new(), Passthrough::new()),
    );
    let toward_car = sink::Settings {
        cushion: None,
        ..sink::Settings::default()
    };
    let watched = Settings::on(Some(PAGE), "前排的屏");
    let package = "org.example.box";
    let source = direct(carplay(), paired());
    let converting = inviting_shared(source, toward_car, car_at, package, watched);
    let boxed = sim.add_node("box", Stack::new(ports, converting));
    // 车机的地址属于第二个节点：没有车机的场景中由一个不做任何事的节点占用。
    let car = if with_car {
        let manner = head_unit::Manner::default();
        let interpreter = head_unit::Interpreter::new(&manner);
        let driving = Stack::new(Car::new(box_at, manner), interpreter);
        Some(sim.add_node("car", driving))
    } else {
        sim.add_node("nobody", Viewer::new(idle()));
        None
    };
    let phone = sim.add_node("phone", showing(box_at));
    sim.command(boxed, Command::Start);
    Scene {
        sim,
        boxed,
        phone,
        car,
        box_at,
    }
}

/// 已配对的虚拟 iPhone，接入 `boxed` 处的转接盒之后放映一段码流。
fn showing(boxed: IpAddr) -> Showing {
    let manner = phone::Manner {
        identity: owner(),
        accessory: Some(accessory().public()),
        pin: PIN.to_string(),
        seed: counting(0x70),
        epoch: EPOCH,
    };
    let clip = Clip::new(SIZE, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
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
    /// 一个虚拟的浏览器打开接收页面的地址。
    fn viewer(&mut self, name: &str, decoder: Decoder) -> Node<Viewer> {
        let manner = Manner {
            decoder,
            view: Some(SIZE),
        };
        let viewer = self.sim.add_node(name, Viewer::new(manner));
        let to = SocketAddr::new(self.box_at, PAGE);
        self.sim.command(viewer, viewer::Command::Open { to });
        viewer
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
    let mut scene = scene(51, false);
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
    let mut scene = scene(53, false);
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
    let mut scene = scene(55, false);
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
    let mut scene = scene(57, false);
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

#[test]
fn of_the_car_and_a_browser_the_one_that_comes_first_takes_the_projection() {
    let mut scene = scene(59, true);
    let car = scene.car.expect("场景中有车机");
    // 车机的屏区为 1908×672 时亿连采用的码流尺寸。
    let for_car = Size {
        width: 1904,
        height: 672,
    };

    // 车机应邀接入，手机接入：投屏由车机接收，画面按车机的要求。
    scene.sim.run_for(Duration::from_secs(3));
    // 码流的大小与之不同，手机不送出画面；此处只核对投屏由哪一方接收。
    assert_eq!(sizes(&scene.session()), [for_car]);

    // 此时打开页面的浏览器只得到问候：投屏仍由车机接收。
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(2));
    assert_eq!(scene.session(), []);
    let waiting = scene.sim.take_events(viewer);
    assert!(
        matches!(waiting.as_slice(), [viewer::Event::Greeted { .. }]),
        "{waiting:?}"
    );

    // 车机离开：投屏结束，随后由等待的浏览器接收，画面改按它的窗口。
    scene.sim.command(car, CarCommand::Leave);
    scene.sim.run_for(Duration::from_millis(500));
    scene.sim.command(scene.boxed, Command::Start);
    scene.sim.run_for(Duration::from_secs(5));
    let events = scene.session();
    let ended = |event: &&Event| matches!(event, Event::Ended { .. });
    assert_eq!(events.iter().filter(ended).count(), 1, "{events:?}");
    assert_eq!(sizes(&events), [SIZE]);
    let pictures = pictures(&scene.sim.take_events(viewer));
    assert!(pictures.len() >= 30, "只有 {} 帧", pictures.len());

    // 车机再次应邀接入时投屏仍由浏览器接收；浏览器离开之后轮到车机。
    scene.sim.command(viewer, viewer::Command::Close);
    scene.sim.run_for(Duration::from_secs(7));
    scene.sim.command(scene.boxed, Command::Start);
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(sizes(&scene.session()), [for_car]);
}

#[test]
fn a_projection_that_starts_over_stays_with_the_sink_that_had_it() {
    let mut scene = scene(61, true);
    let for_car = Size {
        width: 1904,
        height: 672,
    };
    // 投屏由车机接收；浏览器打开页面，等待。
    scene.sim.run_for(Duration::from_secs(3));
    assert_eq!(sizes(&scene.session()), [for_car]);
    let viewer = scene.viewer("viewer", Decoder::Frames);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(viewer);

    // 手机重新启动：投屏结束。重新开始之后仍由车机接收，等待的浏览器没有接替。
    scene.sim.power_cycle(scene.phone, showing(scene.box_at));
    scene.sim.run_for(Duration::from_millis(500));
    scene.sim.command(scene.boxed, Command::Start);
    scene.sim.run_for(Duration::from_secs(8));

    let events = scene.session();
    let ended = |event: &&Event| matches!(event, Event::Ended { .. });
    assert_eq!(events.iter().filter(ended).count(), 1, "{events:?}");
    assert_eq!(sizes(&events), [for_car]);
    assert_eq!(pictures(&scene.sim.take_events(viewer)), []);
}

#[test]
fn whatever_the_links_are_like_a_browser_is_shown_the_clip_and_can_leave_and_return() {
    sweep(0..3, |seed| {
        // 每条链路的时延、块长与窗口，各节点的时钟，计算的时延与数据报的丢失、重复，均随种子而定。
        let mut scene = scene_in(Sim::harsh(seed), false);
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
        let mut scene = scene(71, false);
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
