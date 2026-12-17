//! 同一个扮演手机的状态机面对各不相同的车机。
//!
//! 各台车机的屏幕、帧率、触控、麦克风、判定掉线的时限均不相同，这些差别只出现在车机的报告之中。
//! 此处列出若干台虚构的车机，每一台都通过各端点共用的一致性场景，协商出的计划与该车机的报告相符。

use std::time::Duration;

use box_conformance::suite;
use box_model::audio::Format;
use box_model::endpoint::SinkNotice;
use box_model::status::EndReason;
use box_model::video::Size;
use box_sim::{sweep, Node, Rng, Sim};
use box_types::{Stack, Strict};
use bytes::Bytes;
use proto_easyconn::audio::Routing;
use proto_easyconn::business::Packet;
use proto_easyconn::capture::Config;
use proto_easyconn::command::c2p;
use proto_easyconn::head_unit::{Car, Command, Event, Interpreter, Manner};
use proto_easyconn::microphone;
use proto_easyconn::sink::{Settings, Sink};
use proto_easyconn::status::{run_body, Run};

/// 一台虚构的车机，以及与它协商出的计划中应有的内容。
struct Fitted {
    name: &'static str,
    manner: Manner,
    size: (u16, u16),
    frame_rate: u8,
    touch: bool,
    microphone: bool,
}

fn json(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

/// 握手中的报告与一台车机实际发送的内容相同（取值是虚构的）：声明可以触控，不提供麦克风。
const FULL_REPORT: &str = r#"{"HUID":"HU-0001","HUName":"HeadUnit-0001","bluetoothPolicy":0,
    "carBrand":"demo-brand","carMicSupportFeature":0,"carModel":"demo-model","channel":"70000",
    "currentHUTime":1700000000000,"disableVR":true,"dpi":0,"enableDPI":false,"flavor":1,
    "mirrorMode":0,"productType":0,"pxcVersion":"1.0.2","screenType":1,"sdkVersion":"1.2.3",
    "socketTimeoutPeriod":null,"socketTimeoutPeriodWifi":9,"supportBTCall":true,
    "supportConnect":768,"supportFunction":8320,"supportHID":true,"supportMic":false,
    "supportMirrorReconnect":true,"supportScreenTouch":true,"supportSyncCorrectTime":true,
    "transportType":6,"uuid":"u-0001","version_code":"0","version_name":"9.9.9"}"#;

fn fleet() -> Vec<Fitted> {
    let routing = Routing {
        prompt: Some(false),
        recognition: Some(true),
        talkie: Some(true),
        music: Some(true),
        to_bluetooth: Some(false),
    };
    vec![
        Fitted {
            name: "宽屏，报告齐全，声明不提供麦克风",
            manner: Manner {
                capture: Config::h264(1908, 672),
                capability: json(FULL_REPORT),
                routing: Some(routing),
                ..Manner::default()
            },
            size: (1904, 672),
            frame_rate: 30,
            touch: true,
            microphone: false,
        },
        Fitted {
            name: "竖屏，提供麦克风",
            manner: Manner {
                capture: Config {
                    orientation: 2,
                    ..Config::h264(1080, 1920)
                },
                capability: json(r#"{"screenType":1,"supportScreenTouch":true,"supportMic":true}"#),
                ..Manner::default()
            },
            size: (1072, 1920),
            frame_rate: 30,
            touch: true,
            microphone: true,
        },
        Fitted {
            name: "小屏，限定每秒二十帧",
            manner: Manner {
                capture: Config {
                    fps: 20,
                    bit_rate: 1_000_000,
                    ..Config::h264(800, 480)
                },
                capability: json(r#"{"supportScreenTouch":true}"#),
                ..Manner::default()
            },
            size: (800, 480),
            frame_rate: 20,
            touch: true,
            microphone: true,
        },
        Fitted {
            name: "显示在仪表上，不可触控",
            manner: Manner {
                capture: Config::h264(1280, 480),
                capability: json(
                    r#"{"productType":3,"supportScreenTouch":false,"supportMic":false}"#,
                ),
                ..Manner::default()
            },
            size: (1280, 480),
            frame_rate: 30,
            touch: false,
            microphone: false,
        },
        Fitted {
            name: "提供麦克风并自行消除回声，要求的帧率高于转接盒的上限",
            manner: Manner {
                capture: Config {
                    fps: 60,
                    ..Config::h264(1920, 720)
                },
                capability: json(r#"{"supportMic":true,"carMicSupportFeature":1}"#),
                ..Manner::default()
            },
            size: (1920, 720),
            frame_rate: 30,
            touch: true,
            microphone: true,
        },
        Fitted {
            name: "超宽的屏幕，边长超过码流的上限",
            manner: Manner {
                capture: Config::h264(5760, 1080),
                capability: json(r#"{"supportScreenTouch":true,"supportMic":false}"#),
                ..Manner::default()
            },
            size: (3840, 720),
            frame_rate: 30,
            touch: true,
            microphone: false,
        },
        Fitted {
            name: "心跳稀疏，声明较长的时限",
            manner: Manner {
                capability: json(r#"{"socketTimeoutPeriodWifi":30}"#),
                beat: Duration::from_secs(12),
                ..Manner::default()
            },
            size: (1904, 672),
            frame_rate: 30,
            touch: true,
            microphone: true,
        },
        Fitted {
            name: "握手中不声明任何内容",
            manner: Manner {
                capability: json("{}"),
                ..Manner::default()
            },
            size: (1904, 672),
            frame_rate: 30,
            touch: true,
            microphone: true,
        },
        Fitted {
            name: "报告中有未列出的键与没有名称的位",
            manner: Manner {
                capability: json(
                    r#"{"supportFunction":4611686018427387904,"supportConnect":65536,
                        "supportHologram":true,"seats":{"rows":3},"supportMic":"maybe"}"#,
                ),
                ..Manner::default()
            },
            size: (1904, 672),
            frame_rate: 30,
            touch: true,
            microphone: true,
        },
    ]
}

fn settings() -> Settings {
    // 场景逐字节核对到达车机的声音，起播时垫入的静音另有用例覆盖，此处不垫入。
    Settings {
        cushion: None,
        ..Settings::default()
    }
}

#[test]
fn every_car_of_the_fleet_passes_the_scenes_with_a_plan_that_follows_its_own_report() {
    for fitted in fleet() {
        let manner = &fitted.manner;
        let plan = suite::sink(
            |boxed| Stack::new(Car::new(boxed, manner.clone()), Interpreter::new(manner)),
            |_car| Sink::new(settings()),
        );

        let name = fitted.name;
        let video = plan.video.expect("每一台车机都有屏幕");
        let (width, height) = fitted.size;
        assert_eq!(video.size, Size { width, height }, "{name}");
        assert_eq!(video.frame_rate, fitted.frame_rate, "{name}");
        assert_eq!(plan.inputs.touch, fitted.touch, "{name}");
        assert!(plan.inputs.keys, "{name}");
        let heard: Vec<Format> = if fitted.microphone {
            microphone::formats()
        } else {
            Vec::new()
        };
        assert_eq!(plan.microphone, heard, "{name}");
        assert!(plan.audio.media.is_some(), "{name}");
    }
}

type Boxed = Strict<Sink>;
type Vehicle = Strict<Car>;

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    car: Node<Vehicle>,
}

fn scene(mut sim: Sim, manner: Manner) -> Scene {
    let boxed = sim.add_node("box", Strict::new(Sink::new(settings())));
    let address = sim.address(boxed.id());
    let car = sim.add_node("car", Strict::new(Car::new(address, manner)));
    Scene { sim, boxed, car }
}

/// 一台每十三秒发送一次心跳的车机接入之后切换到其他界面，此后只有业务端口上的心跳。
/// 经过两分钟，返回其间接收端报告的结束。
fn away_for_two_minutes(capability: &'static str) -> Vec<EndReason> {
    let manner = Manner {
        capability: json(capability),
        beat: Duration::from_secs(13),
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(1), manner);
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    let background = Packet {
        command: c2p::CAR_STATUS,
        body: run_body(Run::Background),
        extra: 0,
    };
    scene.sim.command(scene.car, Command::Leave);
    scene.sim.command(scene.car, Command::Ask(background));

    scene.sim.run_for(Duration::from_secs(120));

    scene
        .sim
        .take_events(scene.boxed)
        .into_iter()
        .filter_map(|notice| match notice {
            SinkNotice::Ended(reason) => Some(reason),
            _ => None,
        })
        .collect()
}

#[test]
fn a_car_with_sparse_heartbeats_is_kept_only_as_long_as_the_limit_it_declares() {
    assert_eq!(
        away_for_two_minutes(r#"{"socketTimeoutPeriodWifi":30}"#),
        []
    );
    // 同一台车机没有声明时限时，按缺省的时限判定：心跳的间隔已超过该时限。
    assert_eq!(away_for_two_minutes("{}"), [EndReason::Timeout]);
}

#[test]
fn what_the_car_asks_about_its_tracks_is_answered_and_kept() {
    let routing = Routing {
        prompt: Some(false),
        music: Some(true),
        ..Routing::default()
    };
    let manner = Manner {
        routing: Some(routing),
        ..Manner::default()
    };
    let mut scene = scene(Sim::new(1), manner);
    scene.sim.command(scene.car, Command::Dial);

    scene.sim.run_for(Duration::from_secs(2));

    let events = scene.sim.take_events(scene.car);
    let answered: Vec<(u32, usize)> = events
        .iter()
        .filter_map(|event| match event {
            Event::Answered(packet) => Some((packet.command, packet.body.len())),
            _ => None,
        })
        .collect();
    assert_eq!(answered, [(c2p::AUDIO_CONFIG + 1, 0)]);
    assert!(events.contains(&Event::Linked));
    let known = scene.sim.machine(scene.boxed).inner().car().routing();
    assert_eq!(known, Some(routing));
}

/// 随机的一台车机：屏区、帧率与握手中的声明均随种子而定。
fn random(rng: &mut Rng) -> (Manner, Option<bool>, Option<bool>) {
    fn flag(rng: &mut Rng) -> Option<bool> {
        match rng.below(3) {
            0 => None,
            1 => Some(true),
            _ => Some(false),
        }
    }
    let (touch, heard) = (flag(rng), flag(rng));
    let mut report = Vec::new();
    if let Some(touch) = touch {
        report.push(format!(r#""supportScreenTouch":{touch}"#));
    }
    if let Some(heard) = heard {
        report.push(format!(r#""supportMic":{heard}"#));
    }
    let fps = match rng.below(3) {
        0 => 0,
        _ => 1 + rng.below(120) as u32,
    };
    let manner = Manner {
        capture: Config {
            fps,
            ..Config::h264(16 + rng.below(8000) as u32, 16 + rng.below(4000) as u32)
        },
        capability: Bytes::from(format!("{{{}}}", report.join(","))),
        ..Manner::default()
    };
    (manner, touch, heard)
}

#[test]
fn whatever_a_car_reports_the_offer_agrees_with_it_and_with_what_the_car_was_told() {
    sweep(0..64, |seed| {
        let mut rng = Rng::new(seed);
        let (manner, touch, heard) = random(&mut rng);
        let asked = manner.capture;
        let most = settings().max_frame_rate;
        let mut scene = scene(Sim::new(seed), manner);
        scene.sim.command(scene.car, Command::Dial);

        scene.sim.run_for(Duration::from_secs(2));

        let told = scene
            .sim
            .take_events(scene.car)
            .into_iter()
            .find_map(|event| match event {
                Event::Negotiated { width, height } => Some(Size { width, height }),
                _ => None,
            })
            .expect("车机收到了码流尺寸");
        let offers: Vec<_> = scene
            .sim
            .take_events(scene.boxed)
            .into_iter()
            .filter_map(|notice| match notice {
                SinkNotice::Offer(offer) => Some(offer),
                _ => None,
            })
            .collect();
        let [offer] = offers.as_slice() else {
            panic!("应当恰好报告一次能力：{offers:?}");
        };
        let video = offer.video.as_ref().expect("有画面");

        // 向会话报告的尺寸即为应答给车机的尺寸：按宏块对齐，不超过车机请求的尺寸与码流的上限。
        assert_eq!(video.sizes, [told]);
        assert_eq!((told.width % 16, told.height % 16), (0, 0));
        assert!(u32::from(told.width) <= asked.width.min(3840));
        assert!(u32::from(told.height) <= asked.height.min(3840));
        let limit = if asked.fps == 0 {
            u32::from(most)
        } else {
            asked.fps.min(u32::from(most))
        };
        assert_eq!(u32::from(video.max_frame_rate), limit);
        assert_eq!(offer.inputs.touch, touch != Some(false));
        assert_eq!(offer.microphone.is_empty(), heard == Some(false));
    });
}
