//! 虚拟的浏览器与浏览器接收端经仿真的网络往来：升级、就绪、接收画面与声音、回传触控；
//! 两种解码途径；转接盒停止投屏、连接中断、对端不是浏览器接收端时虚拟浏览器的表现。

use std::net::SocketAddr;
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, PerLane};
use box_model::capability::{Plan, VideoPlan};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Phase};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::{Node, Sim};
use box_types::Instant;
use browser_receiver::fmp4::Track;
use browser_receiver::page;
use browser_receiver::sink::{Browser, Settings, SILENCE};
use browser_receiver::viewer::{Command, Event, Manner, Viewer, PING};
use browser_receiver::wire::Decoder;
use bytes::Bytes;
use link_http::server::Server;

const PORT: u16 = 8080;
const SETS: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac, 0xb2, 0x00, 0xa0, 0x0b, 0x76, 0x02, 0x20, 0x00, 0x00,
    0x03, 0x00, 0x20, 0x00, 0x00, 0x07, 0x81, 0xe3, 0x06, 0x49, 0, 0, 0, 1, 0x68, 0xeb, 0xc3, 0xcb,
    0x22, 0xc0,
];
const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xA0];
const DELTA: &[u8] = &[0, 0, 0, 1, 0x41, 0x9A, 0x38, 0x11];
const SETTLE: Duration = Duration::from_millis(500);

fn plan(size: Size) -> Plan {
    let stereo = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size,
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(stereo),
            ..PerLane::default()
        },
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            keys: false,
            rotary: false,
        },
    }
}

struct Scene {
    sim: Sim,
    boxed: Node<Browser>,
    viewer: Node<Viewer>,
    to: SocketAddr,
}

/// 浏览器接收端与一个虚拟的浏览器；后者尚未连接。
fn scene(manner: Manner) -> Scene {
    let mut sim = Sim::new(41);
    let boxed = sim.add_node("box", Browser::new(Settings::on(Some(PORT), "盒")));
    let to = SocketAddr::new(sim.address(boxed.id()), PORT);
    let viewer = sim.add_node("viewer", Viewer::new(manner));
    Scene {
        sim,
        boxed,
        viewer,
        to,
    }
}

impl Scene {
    fn content(&mut self, content: Content) {
        self.sim.command(self.boxed, SinkRequest::Content(content));
    }

    fn frame(&mut self, keyframe: bool) {
        let data = if keyframe { IDR } else { DELTA };
        let received = self.sim.now();
        self.content(Content::Video(VideoFrame {
            data: Bytes::from_static(data),
            keyframe,
            received,
        }));
    }

    /// 虚拟浏览器连接并就绪；会话按接收端报告的画面大小下达计划与配置。给出该大小。
    fn joined(&mut self) -> Size {
        self.sim.command(self.viewer, Command::Open { to: self.to });
        self.sim.run_for(SETTLE);
        let offered = self.sim.take_events(self.boxed);
        let [SinkNotice::Offer(offer)] = offered.as_slice() else {
            panic!("应当恰好报告一次能力：{offered:?}");
        };
        let size = offer.video.as_ref().expect("有画面").sizes[0];
        self.sim.command(self.boxed, SinkRequest::Start(plan(size)));
        self.content(Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: Bytes::from_static(SETS),
        }));
        self.sim.run_for(SETTLE);
        size
    }
}

#[test]
fn a_viewer_decoding_frames_joins_watches_and_touches() {
    let view = Size {
        width: 1000,
        height: 600,
    };
    let mut scene = scene(Manner {
        decoder: Decoder::Frames,
        view: Some(view),
    });

    let size = scene.joined();

    // 画面的大小取自它报告的窗口。
    assert_eq!(size, view);
    assert_eq!(
        scene.sim.take_events(scene.viewer),
        [
            Event::Greeted {
                page: page::version()
            },
            Event::Format {
                decoder: "webcodecs".to_string(),
                codec: "avc1".to_string(),
                size: view,
            },
        ]
    );

    // 画面与声音。
    scene.frame(true);
    scene.frame(false);
    scene.content(Content::AudioStart {
        lane: Lane::Media,
        format: Format {
            sample_rate: 48_000,
            channels: 2,
        },
    });
    scene.content(Content::Audio(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from_static(&[1, 2, 3, 4]),
        received: Instant::ORIGIN,
    }));
    scene.sim.run_for(SETTLE);
    assert_eq!(
        scene.sim.take_events(scene.viewer),
        [
            Event::Picture {
                keyframe: true,
                data: Bytes::from([SETS, IDR].concat()),
            },
            Event::Picture {
                keyframe: false,
                data: Bytes::from_static(DELTA),
            },
            Event::Sound {
                sample_rate: 48_000,
                channels: 2,
                stream: 0,
                data: Bytes::from_static(&[1, 2, 3, 4]),
            },
        ]
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );

    // 触控与关键帧的请求送达接收端的上层。
    let touch = Command::Touch(vec![(1, 0.5, 0.5)]);
    scene.sim.command(scene.viewer, touch);
    scene.sim.command(scene.viewer, Command::Touch(Vec::new()));
    scene.sim.command(scene.viewer, Command::Refresh);
    scene.sim.run_for(SETTLE);
    let reported = scene.sim.take_events(scene.boxed);
    let phases: Vec<Option<Phase>> = reported
        .iter()
        .map(|notice| match notice {
            SinkNotice::Feedback(Feedback::Input(Entered::Touch(touch))) => Some(touch.phase),
            SinkNotice::Feedback(Feedback::KeyframeNeeded) => None,
            other => panic!("不应有其他报告：{other:?}"),
        })
        .collect();
    assert_eq!(phases, [Some(Phase::Began), Some(Phase::Ended), None]);
}

#[test]
fn a_viewer_playing_segments_gets_the_init_segment_and_fragments() {
    let mut scene = scene(Manner {
        decoder: Decoder::Segments,
        view: None,
    });

    let size = scene.joined();

    // 没有报告窗口：取设定的大小。
    let largest = Size {
        width: 1920,
        height: 1080,
    };
    assert_eq!(size, largest);
    let track = Track::new(SETS, size).expect("参数集可用");
    assert_eq!(
        scene.sim.take_events(scene.viewer),
        [
            Event::Greeted {
                page: page::version()
            },
            Event::Format {
                decoder: "mse".to_string(),
                codec: "avc1.64001F".to_string(),
                size,
            },
            Event::Init(track.init()),
        ]
    );

    scene.frame(true);
    scene.frame(false);
    scene.sim.run_for(SETTLE);
    let fragments = scene.sim.take_events(scene.viewer);
    let keyframes: Vec<bool> = fragments
        .iter()
        .map(|event| match event {
            Event::Fragment { keyframe, data } => {
                assert_eq!(&data[4..8], b"moof");
                *keyframe
            }
            other => panic!("应当是片段：{other:?}"),
        })
        .collect();
    assert_eq!(keyframes, [true, false]);
}

#[test]
fn a_viewer_is_told_when_the_projection_stops_and_then_loses_the_connection() {
    let mut scene = scene(Manner {
        decoder: Decoder::Frames,
        view: None,
    });
    scene.joined();
    scene.frame(true);
    scene.sim.run_for(SETTLE);
    scene.sim.take_events(scene.viewer);

    scene
        .sim
        .command(scene.boxed, SinkRequest::Stop(EndReason::PeerClosed));
    scene.sim.run_for(SETTLE);

    assert_eq!(
        scene.sim.take_events(scene.viewer),
        [
            Event::Ended {
                code: "stopped".to_string()
            },
            Event::Gone
        ]
    );
    // 连接已不存在：此后的命令不产生任何效果。
    scene.sim.command(scene.viewer, Command::Refresh);
    scene.sim.command(scene.viewer, Command::Close);
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(scene.viewer), []);
}

#[test]
fn a_viewer_that_closes_is_gone_and_the_box_reports_the_end_after_a_while() {
    let mut scene = scene(Manner {
        decoder: Decoder::Frames,
        view: None,
    });
    scene.joined();
    scene.sim.take_events(scene.viewer);

    scene.sim.command(scene.viewer, Command::Close);
    scene.sim.run_for(Duration::from_secs(6));

    assert_eq!(scene.sim.take_events(scene.viewer), [Event::Gone]);
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Ended(EndReason::Requested)]
    );
    assert_eq!(scene.sim.machine(scene.boxed).connections(), 0);
}

#[test]
fn a_viewer_that_keeps_watching_asks_every_second_and_is_not_taken_for_gone() {
    let mut scene = scene(Manner {
        decoder: Decoder::Frames,
        view: None,
    });
    scene.joined();
    scene.sim.take_events(scene.viewer);
    scene.sim.take_events(scene.boxed);

    // 远长于转接盒容许观众没有消息的时长。
    scene.sim.run_for(SILENCE * 3);

    assert_eq!(scene.sim.take_events(scene.viewer), [], "连接没有被关闭");
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.machine(scene.boxed).viewers(), 1);
    assert_eq!(PING, Duration::from_secs(1));
}

#[test]
fn a_viewer_that_finds_nobody_or_something_else_gives_up() {
    // 该地址上没有监听的一方。
    let mut scene = scene(Manner {
        decoder: Decoder::Frames,
        view: None,
    });
    let nowhere = SocketAddr::new(scene.to.ip(), 9);
    scene
        .sim
        .command(scene.viewer, Command::Open { to: nowhere });
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(scene.viewer), [Event::Gone]);

    // 对端是另一种服务：它的应答不是同意升级。
    let mut sim = Sim::new(43);
    let other = sim.add_node("other", Server::new(Some(80)));
    let to = SocketAddr::new(sim.address(other.id()), 80);
    let viewer = sim.add_node(
        "viewer",
        Viewer::new(Manner {
            decoder: Decoder::Frames,
            view: None,
        }),
    );
    sim.command(viewer, Command::Open { to });
    sim.run_for(SETTLE);
    let asked = sim.take_events(other);
    assert_eq!(asked.len(), 1, "升级的请求作为普通的请求到达");
    let refusal = link_http::response::Response::bare(link_http::response::Status::NotFound);
    let exchange = asked[0].exchange;
    let answer = link_http::server::Answer {
        exchange,
        response: refusal,
    };
    sim.command(other, answer);
    sim.run_for(SETTLE);
    assert_eq!(sim.take_events(viewer), [Event::Gone]);
}
