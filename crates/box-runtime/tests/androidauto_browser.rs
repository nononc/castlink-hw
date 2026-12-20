//! Android Auto 接入的转接盒另设浏览器接收端，车机不在场时浏览器独自接收：Android Auto 的画面只有协议规定的
//! 几种大小，浏览器首先要求的是它的窗口的大小；二者在浏览器同样可以接收的一种常见大小上达成一致，
//! 虚拟的 Android 手机放映的码流送达浏览器，浏览器上的触控送达手机。

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_conformance::model::input::Phase;
use box_conformance::model::peer::PhoneEvent;
use box_conformance::model::video::Size;
use box_conformance::suite;
use box_runtime::androidauto::{self, Forged, Identity, Source};
use box_runtime::browser::{sharing, Settings, Sharing};
use box_runtime::carlife::{self, Sink};
use box_runtime::presenter::Presenter;
use box_runtime::replay::Clip;
use box_runtime::session::{Command, Event};
use box_sim::Sim;
use box_types::stream::Streams;
use box_types::{Beside, Passthrough, Stack};
use browser_receiver::viewer::{self, Manner, Viewer};
use browser_receiver::wire::Decoder;
use proto_androidauto::message::Unit;
use proto_androidauto::phone::{self, Phone};
use proto_androidauto::source::PORT;

/// 浏览器接收端的端口。
const PAGE: u16 = 8080;

const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x1F, 0xAC];
const PPS: &[u8] = &[0x68, 0xEE, 0x3C];
const KEY: &[u8] = &[0x65, 0x88, 0x84];
const SECOND: &[u8] = &[0x41, 0x9A, 0x01];
const THIRD: &[u8] = &[0x41, 0x9A, 0x02];

/// 浏览器的窗口：不是协议规定的几种大小之一。
const WINDOW: Size = Size {
    width: 1200,
    height: 600,
};
/// 协议规定的几种大小中，宽不小于该窗口的最小的一种。
const AGREED: Size = Size {
    width: 1280,
    height: 720,
};

/// 从 `from` 起逐一递增的 32 个字节。
fn counting(from: u8) -> [u8; 32] {
    core::array::from_fn(|at| from.wrapping_add(at as u8))
}

/// 以 4 字节起始码分隔的各个单元。
fn stream(units: &[&[u8]]) -> Vec<u8> {
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    framed.flatten().copied().collect()
}

/// 现生成的身份：私钥是可用的最短的 1024 位。
fn forged(slot: &'static OnceLock<Identity>, seed: u8, organization: &str) -> Identity {
    let forge = || {
        let forged = Forged::new([seed; 32], 1024, organization).expect("生成身份");
        forged.identity().expect("身份可用")
    };
    slot.get_or_init(forge).clone()
}

/// 虚拟的 Android 手机，接入 `boxed` 处的转接盒之后放映一段大小为 [`AGREED`] 的码流。
fn presenting(boxed: IpAddr) -> Stack<Phone, Presenter> {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    let phone = Phone::new(phone::Settings {
        seed: counting(0x70),
        identity: forged(&IDENTITY, 0xA1, "phone"),
        suites: Vec::new(),
        name: "虚拟手机".to_string(),
        to: SocketAddr::new(boxed, PORT),
    });
    let clip = Clip::new(AGREED, 25, &stream(&[SPS, PPS, KEY, SECOND, THIRD])).expect("码流可用");
    Stack::new(phone, Presenter::new(clip, None))
}

/// 仿真中接在转接盒下方的各个端口：朝手机的字节流、朝车机的字节流、浏览器接收端的字节流。
type Ports = Beside<Passthrough<Streams>, Beside<Passthrough<Streams>, Passthrough<Streams>>>;

/// Android Auto 接入、CarLife 接出、另设浏览器接收端的转接盒。场景中没有车机。
fn converting() -> Stack<Ports, Sharing<Source, Sink>> {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    let toward_phone = androidauto::Settings {
        seed: counting(0x05),
        identity: forged(&IDENTITY, 0xC1, "box"),
        suites: Vec::new(),
        name: "前排的屏".to_string(),
        unit: Unit::default(),
        width_mm: 0,
        right_hand_drive: false,
        parked: false,
        dial: None,
    };
    let toward_car = Sink::new(carlife::Settings::new(counting(0x33)));
    let watched = Settings::on(Some(PAGE), "前排的屏");
    let ports = Beside::new(
        Passthrough::new(),
        Beside::new(Passthrough::new(), Passthrough::new()),
    );
    Stack::new(
        ports,
        sharing(Source::new(toward_phone), toward_car, watched),
    )
}

#[test]
fn a_browser_alone_is_shown_what_an_android_phone_presents_in_a_size_both_can_do() {
    let mut sim = Sim::new(61);
    let (phone_at, box_at) = (Sim::nth_address(0), Sim::nth_address(1));
    assert_ne!(phone_at, box_at);
    let phone = sim.add_node("phone", presenting(box_at));
    let boxed = sim.add_node("box", converting());
    let manner = Manner {
        decoder: Decoder::Frames,
        view: Some(WINDOW),
    };
    let viewer = sim.add_node("viewer", Viewer::new(manner));
    sim.command(boxed, Command::Start);
    sim.run_for(Duration::from_secs(2));
    // 手机已接入，没有接收端：投屏没有开始。
    assert_eq!(suite::session_events(&mut sim, boxed), []);

    let to = SocketAddr::new(box_at, PAGE);
    sim.command(viewer, viewer::Command::Open { to });
    sim.run_for(Duration::from_secs(4));

    // 投屏开始一次：画面不是窗口的大小，而是协议规定的几种大小之一。
    let events = suite::session_events(&mut sim, boxed);
    let [Event::Started(plan)] = events.as_slice() else {
        panic!("应当恰好开始一次投屏：{events:?}");
    };
    assert_eq!(plan.video.as_ref().map(|video| video.size), Some(AGREED));
    let told = sim.take_events(phone);
    let planned =
        |event: &PhoneEvent| matches!(event, PhoneEvent::Planned { size, .. } if *size == AGREED);
    assert!(told.iter().any(planned), "{told:?}");

    // 浏览器被告知画面的大小，此后自关键帧起按码流中的次序收到各帧：页面把它缩放到窗口之内。
    let seen = sim.take_events(viewer);
    let format = viewer::Event::Format {
        decoder: "webcodecs".to_string(),
        codec: "avc1".to_string(),
        size: AGREED,
    };
    assert!(seen.contains(&format), "{seen:?}");
    let pictures: Vec<(bool, Vec<u8>)> = seen
        .iter()
        .filter_map(|event| match event {
            viewer::Event::Picture { keyframe, data } => Some((*keyframe, data.to_vec())),
            _ => None,
        })
        .collect();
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
    sim.command(viewer, viewer::Command::Touch(vec![(4, 0.5, 0.5)]));
    sim.run_for(Duration::from_millis(200));
    sim.command(viewer, viewer::Command::Touch(Vec::new()));
    sim.run_for(Duration::from_millis(500));
    let phases: Vec<Phase> = sim
        .take_events(phone)
        .into_iter()
        .filter_map(|event| match event {
            PhoneEvent::Touched { phase, .. } => Some(phase),
            _ => None,
        })
        .collect();
    assert_eq!(phases, [Phase::Began, Phase::Ended]);
}
