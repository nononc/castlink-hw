//! 扮演手机的会话状态机与虚拟亿连车机在仿真中完成整个过程。

use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{Plan, VideoPlan};
use box_model::display::{Appearance, Presence};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{Input, InputKinds, Key, Phase, Point, Ratio, Touch};
use box_model::status::{EndReason, Progress};
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::{sweep, Node, Sim};
use box_types::{Machine, Strict};
use bytes::Bytes;
use proto_easyconn::audio::{Start, Track, FORMAT_S16LE};
use proto_easyconn::business::Packet;
use proto_easyconn::car::QUIET_WIRELESS;
use proto_easyconn::client_info::PhoneInfo;
use proto_easyconn::command::c2p;
use proto_easyconn::head_unit::{Car, Command, Event, Manner, EMPTY_BACKOFF};
use proto_easyconn::microphone::Recording;
use proto_easyconn::sink::{Settings, Sink, BACKLOG, PULL_HOLD};
use proto_easyconn::status::{focus_body, run_body, Focus, Run};
use proto_easyconn::touch;
use video_framing::annex_b::units;

type Boxed = Strict<Sink>;
type Vehicle = Strict<Car>;

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    car: Node<Vehicle>,
}

fn scene(mut sim: Sim, manner: Manner) -> Scene {
    // 起播时垫入的静音另有用例覆盖；此处不垫入，到达车机的声音即为交出的声音。
    let settings = Settings {
        cushion: None,
        ..Settings::default()
    };
    let boxed = sim.add_node("box", Strict::new(Sink::new(settings)));
    let address = sim.address(boxed.id());
    let car = sim.add_node("car", Strict::new(Car::new(address, manner)));
    Scene { sim, boxed, car }
}

fn plan() -> Plan {
    plan_at(30)
}

/// 画面为每秒 `frame_rate` 帧的计划。
fn plan_at(frame_rate: u8) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size {
                width: 1904,
                height: 672,
            },
            frame_rate,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            ..InputKinds::default()
        },
    }
}

/// 一个单元的 Annex-B 写法：起始码、一个字节的单元头、内容。
fn unit(header: u8, content: &[u8]) -> Bytes {
    Bytes::from([&[0, 0, 0, 1, header], content].concat())
}

/// 一组参数集，以 `content` 区分。
fn sets(content: &'static [u8]) -> Bytes {
    unit(0x67, content)
}

/// 一帧关键帧，只有一个切片单元，以 `data` 区分。
fn keyframe(data: &'static [u8], now: box_types::Instant) -> Content {
    Content::Video(VideoFrame {
        data: unit(0x65, data),
        keyframe: true,
        received: now,
    })
}

/// 车机收到的一帧，以其中各个单元的内容依次相连表示：用例以单元的内容区分各帧与参数集。
fn inner(frame: &Bytes) -> Bytes {
    let units = units(frame).map(|unit| unit.expect("帧体合乎结构"));
    let inner: Vec<u8> = units.flat_map(|unit| frame[unit][1..].to_vec()).collect();
    Bytes::from(inner)
}

#[test]
fn the_car_connects_through_every_stage_and_the_box_offers_its_capability() {
    let mut scene = scene(Sim::new(1), Manner::default());

    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));

    let car_events = scene.sim.take_events(scene.car);
    assert!(car_events.contains(&Event::Linked), "{car_events:?}");
    assert!(car_events.iter().any(|event| matches!(
        event,
        Event::Negotiated {
            width: 1904,
            height: 672
        }
    )));

    let box_events = scene.sim.take_events(scene.boxed);
    let offered = box_events.iter().find_map(|event| match event {
        SinkNotice::Offer(offer) => offer.video.clone(),
        _ => None,
    });
    assert_eq!(
        offered.map(|video| video.sizes),
        Some(vec![Size {
            width: 1904,
            height: 672
        }])
    );
    assert_eq!(scene.sim.census().links, 4, "四条连接均保持");
}

#[test]
fn pictures_flow_from_the_box_to_the_car_as_it_pulls() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.car);
    let now = scene.sim.now();

    scene.sim.command(scene.boxed, SinkRequest::Start(plan()));
    scene.sim.command(
        scene.boxed,
        SinkRequest::Content(Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: sets(b"PS"),
        })),
    );
    // 到达三帧；车机请求三次。
    scene
        .sim
        .command(scene.boxed, SinkRequest::Content(keyframe(b"one", now)));
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_millis(200));
    scene
        .sim
        .command(scene.boxed, SinkRequest::Content(keyframe(b"two", now)));
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_millis(200));
    scene
        .sim
        .command(scene.boxed, SinkRequest::Content(keyframe(b"three", now)));
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_secs(1));

    let pictures: Vec<Bytes> = scene
        .sim
        .take_events(scene.car)
        .into_iter()
        .filter_map(|event| match event {
            Event::Picture(frame) => Some(inner(&frame)),
            _ => None,
        })
        .collect();
    assert_eq!(
        pictures,
        vec![
            Bytes::from_static(b"PSone"),
            Bytes::from_static(b"PStwo"),
            Bytes::from_static(b"PSthree"),
        ],
        "每个关键帧均附带参数集"
    );
}

#[test]
fn the_car_hanging_up_ends_the_box_side() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.boxed);

    scene.sim.command(scene.car, Command::HangUp);
    scene.sim.run_for(Duration::from_secs(1));

    let ended = scene
        .sim
        .take_events(scene.boxed)
        .iter()
        .any(|event| matches!(event, SinkNotice::Ended(EndReason::PeerClosed)));
    assert!(ended, "车机断开，手机一侧结束");
    assert_eq!(scene.sim.census().links, 0);
}

/// 车机在请求通道上要求手机停止投屏。
fn asks_to_stop(scene: &mut Scene) {
    let stop = Packet::command(c2p::REQUEST_APP_STOP);
    scene.sim.command(scene.car, Command::Ask(stop));
}

#[test]
fn a_car_that_asks_to_stop_gets_its_answer_and_the_box_side_ends_as_asked_for() {
    let mut scene = projecting(Sim::new(1));

    asks_to_stop(&mut scene);
    scene.sim.run_for(Duration::from_secs(1));

    // 车机先得到应答，各条连接随后由转接盒关闭；车机并不主动关闭连接。
    assert_eq!(
        scene.sim.take_events(scene.car),
        [
            Event::Answered(Packet::command(c2p::REQUEST_APP_STOP + 1)),
            Event::Ended
        ]
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Ended(EndReason::Requested)]
    );
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn in_harsh_worlds_a_car_that_asks_to_stop_is_never_taken_to_have_dropped() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.take_events(scene.car);
        scene.sim.take_events(scene.boxed);

        asks_to_stop(&mut scene);
        scene.sim.run_for(Duration::from_secs(10));

        // 各条连接的快慢不同：其他连接的关闭先于应答到达时，车机已按断开处理，不再读取应答。
        let answer = Event::Answered(Packet::command(c2p::REQUEST_APP_STOP + 1));
        let seen = scene.sim.take_events(scene.car);
        assert!(
            seen == [answer, Event::Ended] || seen == [Event::Ended],
            "种子 {seed}：{seen:?}"
        );
        assert_eq!(
            scene.sim.take_events(scene.boxed),
            [SinkNotice::Ended(EndReason::Requested)],
            "种子 {seed}"
        );
    });
}

#[test]
fn the_whole_exchange_runs_in_harsh_worlds() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        let linked = scene.sim.take_events(scene.car).contains(&Event::Linked);
        assert!(linked, "种子 {seed}：握手未能完成");
        let now = scene.sim.now();

        scene.sim.command(scene.boxed, SinkRequest::Start(plan()));
        scene.sim.command(
            scene.boxed,
            SinkRequest::Content(Content::VideoConfig(VideoConfig {
                codec: Codec::H264,
                parameter_sets: sets(b"PS"),
            })),
        );
        for n in 0..20u8 {
            scene.sim.command(
                scene.boxed,
                SinkRequest::Content(Content::Video(VideoFrame {
                    data: unit(if n == 0 { 0x65 } else { 0x41 }, &[n + 1]),
                    keyframe: n == 0,
                    received: now,
                })),
            );
            scene.sim.command(scene.car, Command::Pull);
            scene.sim.run_for(Duration::from_millis(300));
        }
        scene.sim.run_for(Duration::from_secs(5));

        let pictures: Vec<Bytes> = scene
            .sim
            .take_events(scene.car)
            .into_iter()
            .filter_map(|event| match event {
                Event::Picture(frame) => Some(inner(&frame)),
                _ => None,
            })
            .collect();
        // 发出的内容：关键帧附带参数集（`PS` + 第 0 帧），其余为增量帧，各帧的内容是它的序号加一。
        // 只有第 0 帧是关键帧，因此一旦因接收不及时丢弃过一帧，此后的增量帧均无用，不再发送：
        // 收到的必是该序列的一个前缀，没有缺失、损坏或错序。
        let mut expected = vec![Bytes::from_static(b"PS\x01")];
        expected.extend((2..=20u8).map(|n| Bytes::copy_from_slice(&[n])));
        assert!(!pictures.is_empty(), "种子 {seed}：一帧也没有收到");
        assert_eq!(pictures, expected[..pictures.len()], "种子 {seed}");
    });
}

fn entered(events: Vec<SinkNotice>) -> Vec<Input> {
    events
        .into_iter()
        .filter_map(|event| match event {
            SinkNotice::Feedback(Feedback::Input(input)) => Some(input),
            _ => None,
        })
        .collect()
}

fn finger(phase: touch::Phase, x: i16, y: i16, slot: u16) -> Command {
    Command::Enter(touch::Event::Touch(touch::Touch { phase, x, y, slot }))
}

#[test]
fn what_is_touched_and_pressed_on_the_car_reaches_the_box_in_order() {
    // 屏区 1908×672：视图 1904×672，左右各留 2 像素。
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.boxed);

    scene
        .sim
        .command(scene.car, finger(touch::Phase::Down, 474, 166, 0));
    scene
        .sim
        .command(scene.car, finger(touch::Phase::Move, 480, 170, 0));
    scene
        .sim
        .command(scene.car, Command::Enter(touch::Event::Key(0x414)));
    scene
        .sim
        .command(scene.car, finger(touch::Phase::Up, 480, 170, 0));
    scene.sim.run_for(Duration::from_secs(1));

    let at = |x, y| Point {
        x: Ratio::of(x, 1904),
        y: Ratio::of(y, 672),
    };
    let touched = |phase, point| {
        Input::Touch(Touch {
            pointer: 0,
            phase,
            point,
        })
    };
    assert_eq!(
        entered(scene.sim.take_events(scene.boxed)),
        [
            touched(Phase::Began, at(476, 166)),
            touched(Phase::Moved, at(482, 170)),
            Input::Key {
                key: Key::Back,
                pressed: true
            },
            Input::Key {
                key: Key::Back,
                pressed: false
            },
            touched(Phase::Ended, at(482, 170)),
        ]
    );
}

#[test]
fn touches_stay_consistent_in_harsh_worlds() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.take_events(scene.boxed);

        for step in 0..30i16 {
            let slot = (step % 3) as u16;
            let phase = match step % 4 {
                0 => touch::Phase::Down,
                3 => touch::Phase::Up,
                _ => touch::Phase::Move,
            };
            scene
                .sim
                .command(scene.car, finger(phase, step * 7, step * 5, slot));
            scene.sim.run_for(Duration::from_millis(40));
        }
        scene.sim.run_for(Duration::from_secs(5));

        // 一根手指的事件只在它按下到抬起之间出现。
        let mut down = [false; 3];
        let events = entered(scene.sim.take_events(scene.boxed));
        assert!(!events.is_empty(), "种子 {seed}：没有任何触控到达");
        for event in events {
            let Input::Touch(touch) = event else {
                panic!("种子 {seed}：发出的只有触控");
            };
            let held = &mut down[usize::from(touch.pointer)];
            match touch.phase {
                Phase::Began => *held = true,
                Phase::Moved => assert!(*held, "种子 {seed}：未经按下即移动"),
                Phase::Ended | Phase::Cancelled => {
                    assert!(*held, "种子 {seed}：未经按下即抬起");
                    *held = false;
                }
            }
        }
    });
}

/// 画面传输一次：下达计划、交付一帧关键帧，车机请求，返回车机收到的画面。
fn one_picture(scene: &mut Scene, data: &'static [u8]) -> Vec<Bytes> {
    let now = scene.sim.now();
    scene.sim.command(scene.boxed, SinkRequest::Start(plan()));
    scene
        .sim
        .command(scene.boxed, SinkRequest::Content(keyframe(data, now)));
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_secs(5));
    scene
        .sim
        .take_events(scene.car)
        .into_iter()
        .filter_map(|event| match event {
            Event::Picture(frame) => Some(inner(&frame)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_car_that_reconnects_at_once_is_served_again() {
    sweep(0..80, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        assert!(scene.sim.take_events(scene.car).contains(&Event::Linked));
        scene.sim.take_events(scene.boxed);

        // 车机断开，同一时刻又建立连接：新的连接可能先于旧连接的关闭到达。
        scene.sim.command(scene.car, Command::HangUp);
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));

        assert_eq!(
            scene.sim.take_events(scene.car),
            [
                Event::Ended,
                Event::PhoneInfo(PhoneInfo::default().handshake_body(false)),
                Event::Negotiated {
                    width: 1904,
                    height: 672
                },
                Event::Linked,
            ],
            "种子 {seed}"
        );
        // 转接盒一侧：先前的投屏报告一次结束，新的投屏重新报告一次能力，没有其他报告。
        let notices = scene.sim.take_events(scene.boxed);
        let summary: Vec<&str> = notices
            .iter()
            .map(|notice| match notice {
                SinkNotice::Ended(EndReason::PeerClosed) => "ended",
                SinkNotice::Offer(_) => "offer",
                _ => "other",
            })
            .collect();
        assert_eq!(summary, ["ended", "offer"], "种子 {seed}：{notices:?}");
        assert_eq!(scene.sim.census().links, 4, "种子 {seed}");

        assert_eq!(
            one_picture(&mut scene, b"again"),
            [Bytes::from_static(b"again")],
            "种子 {seed}"
        );
    });
}

#[test]
fn stopping_lets_the_car_go_and_a_car_that_returns_is_offered_again() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.boxed);
    scene.sim.take_events(scene.car);

    scene
        .sim
        .command(scene.boxed, SinkRequest::Stop(EndReason::Requested));
    scene.sim.run_for(Duration::from_secs(1));

    // 会话要求停止时，转接盒不向上层报告结束；车机一侧观察到连接已断开。
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.take_events(scene.car), [Event::Ended]);
    assert_eq!(scene.sim.census().links, 0);

    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    let offered = scene
        .sim
        .take_events(scene.boxed)
        .iter()
        .filter(|notice| matches!(notice, SinkNotice::Offer(_)))
        .count();
    assert_eq!(offered, 1);
    scene.sim.take_events(scene.car);
    assert_eq!(
        one_picture(&mut scene, b"back"),
        [Bytes::from_static(b"back")]
    );
}

const CD: Format = Format {
    sample_rate: 44100,
    channels: 2,
};
const SPEECH: Format = Format {
    sample_rate: 24000,
    channels: 1,
};

fn content(scene: &mut Scene, content: Content) {
    scene
        .sim
        .command(scene.boxed, SinkRequest::Content(content));
}

fn piece(lane: Lane, data: Bytes, now: box_types::Instant) -> Content {
    Content::Audio(AudioFrame {
        lane,
        data,
        received: now,
    })
}

fn heard(events: Vec<Event>) -> Vec<Event> {
    events
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                Event::SoundStarted(_) | Event::Sound { .. } | Event::SoundStopped(_)
            )
        })
        .collect()
}

fn declared(track: Track, format: Format) -> Event {
    Event::SoundStarted(Start {
        track,
        sample_rate: format.sample_rate,
        channels: format.channels,
        format: FORMAT_S16LE,
    })
}

#[test]
fn sound_reaches_the_car_track_by_track_in_the_order_it_was_given() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.car);
    scene.sim.take_events(scene.boxed);
    let now = scene.sim.now();

    content(
        &mut scene,
        Content::AudioStart {
            lane: Lane::Media,
            format: CD,
        },
    );
    content(
        &mut scene,
        piece(Lane::Media, Bytes::from_static(b"song 1"), now),
    );
    content(
        &mut scene,
        Content::AudioStart {
            lane: Lane::Guidance,
            format: SPEECH,
        },
    );
    content(
        &mut scene,
        piece(Lane::Guidance, Bytes::from_static(b"turn"), now),
    );
    content(
        &mut scene,
        piece(Lane::Media, Bytes::from_static(b"song 2"), now),
    );
    content(
        &mut scene,
        Content::AudioStop {
            lane: Lane::Guidance,
        },
    );
    content(&mut scene, Content::AudioStop { lane: Lane::Media });
    scene.sim.run_for(Duration::from_secs(1));

    let sound = |track, data: &'static [u8]| Event::Sound {
        track,
        data: Bytes::from_static(data),
    };
    assert_eq!(
        heard(scene.sim.take_events(scene.car)),
        [
            declared(Track::Music, CD),
            sound(Track::Music, b"song 1"),
            declared(Track::Prompt, SPEECH),
            sound(Track::Prompt, b"turn"),
            sound(Track::Music, b"song 2"),
            Event::SoundStopped(Track::Prompt),
            Event::SoundStopped(Track::Music),
        ]
    );
    assert!(
        scene.sim.take_events(scene.boxed).is_empty(),
        "车机的回执不引起任何动作"
    );
}

#[test]
fn in_harsh_worlds_sound_arrives_whole_in_order_after_its_start() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.take_events(scene.car);
        let now = scene.sim.now();

        content(
            &mut scene,
            Content::AudioStart {
                lane: Lane::Media,
                format: CD,
            },
        );
        // 每 20 毫秒一段，共四秒。每段中写有它的序号。
        for n in 0..200u32 {
            let data = Bytes::from(n.to_le_bytes().repeat(64));
            content(&mut scene, piece(Lane::Media, data, now));
            scene.sim.run_for(Duration::from_millis(20));
        }
        content(&mut scene, Content::AudioStop { lane: Lane::Media });
        scene.sim.run_for(Duration::from_secs(10));

        let heard = heard(scene.sim.take_events(scene.car));
        assert_eq!(
            heard.first(),
            Some(&declared(Track::Music, CD)),
            "种子 {seed}"
        );
        assert_eq!(
            heard.last(),
            Some(&Event::SoundStopped(Track::Music)),
            "种子 {seed}"
        );
        // 其间的每一段都完整，段号只增不减：链路无法及时发送时丢弃的是整段，没有错序与重复。
        let mut numbers = Vec::new();
        for event in heard.get(1..heard.len() - 1).unwrap_or_default() {
            let Event::Sound { track, data } = event else {
                panic!("种子 {seed}：开始与停止之间只有声音：{event:?}");
            };
            assert_eq!(*track, Track::Music);
            let number = u32::from_le_bytes(data[..4].try_into().expect("四个字节"));
            assert_eq!(data[..], number.to_le_bytes().repeat(64), "种子 {seed}");
            numbers.push(number);
        }
        assert!(
            numbers.windows(2).all(|pair| pair[0] < pair[1]),
            "种子 {seed}：{numbers:?}"
        );
        assert!(
            numbers.len() > 100,
            "种子 {seed}：只到达 {} 段",
            numbers.len()
        );
    });
}

#[test]
fn the_car_turning_to_its_own_radio_is_acknowledged_and_silences_the_media_lane() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    let now = scene.sim.now();
    content(
        &mut scene,
        Content::AudioStart {
            lane: Lane::Media,
            format: CD,
        },
    );
    content(
        &mut scene,
        piece(Lane::Media, Bytes::from_static(b"song"), now),
    );
    scene.sim.run_for(Duration::from_secs(1));
    scene.sim.take_events(scene.car);
    scene.sim.take_events(scene.boxed);

    let lost = Packet::new(c2p::CAR_STATUS, focus_body(Focus::LostPermanently));
    scene.sim.command(scene.car, Command::Ask(lost));
    scene.sim.run_for(Duration::from_secs(1));
    content(
        &mut scene,
        piece(Lane::Media, Bytes::from_static(b"unheard"), now),
    );
    scene.sim.run_for(Duration::from_secs(1));

    assert_eq!(
        scene.sim.take_events(scene.car),
        [Event::Answered(Packet::command(c2p::CAR_STATUS + 1))],
        "车机得到回执，此后没有声音到达"
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Feedback(Feedback::AudioOutput {
            lane: Lane::Media,
            available: false
        })]
    );
}

fn says(scene: &mut Scene, run: Run) {
    let status = Packet::new(c2p::CAR_STATUS, run_body(run));
    scene.sim.command(scene.car, Command::Ask(status));
}

fn feedback_of(notices: Vec<SinkNotice>) -> Vec<Feedback> {
    notices
        .into_iter()
        .map(|notice| match notice {
            SinkNotice::Feedback(feedback) => feedback,
            other => panic!("只应当有回馈：{other:?}"),
        })
        .collect()
}

#[test]
fn the_car_going_to_another_screen_keeps_the_sound_and_gets_its_picture_back_on_return() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.command(scene.boxed, SinkRequest::Start(plan()));
    content(
        &mut scene,
        Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: sets(b"PS"),
        }),
    );
    content(
        &mut scene,
        Content::AudioStart {
            lane: Lane::Media,
            format: CD,
        },
    );
    scene.sim.run_for(Duration::from_secs(1));
    scene.sim.take_events(scene.car);
    scene.sim.take_events(scene.boxed);

    // 驾驶员切换到其他界面：两条连接被关闭，约半秒后车机声明应用处于后台。
    scene.sim.command(scene.car, Command::Leave);
    scene.sim.run_for(Duration::from_millis(500));
    says(&mut scene, Run::Background);
    scene.sim.run_for(Duration::from_secs(30));
    assert_eq!(scene.sim.census().links, 2, "业务端口的两条连接保留");
    assert_eq!(
        feedback_of(scene.sim.take_events(scene.boxed)),
        [Feedback::Presence(Presence::Hidden)]
    );

    // 其间声音不受影响，画面不接收。
    let now = scene.sim.now();
    content(&mut scene, keyframe(b"unseen", now));
    content(
        &mut scene,
        piece(Lane::Media, Bytes::from_static(b"song"), now),
    );
    scene.sim.run_for(Duration::from_secs(1));
    let away = scene.sim.take_events(scene.car);
    assert!(
        away.contains(&Event::Sound {
            track: Track::Music,
            data: Bytes::from_static(b"song")
        }),
        "{away:?}"
    );
    assert!(!away.contains(&Event::Ended), "{away:?}");

    // 回到投屏页面：先声明处于前台，再重新建立两条连接。
    says(&mut scene, Run::Foreground);
    scene.sim.command(scene.car, Command::Return);
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        feedback_of(scene.sim.take_events(scene.boxed)),
        [
            Feedback::Presence(Presence::Shown),
            Feedback::KeyframeNeeded
        ]
    );
    assert_eq!(scene.sim.census().links, 4);
    assert!(scene.sim.take_events(scene.car).contains(&Event::Linked));

    assert_eq!(
        one_picture(&mut scene, b"back"),
        [Bytes::from_static(b"PSback")]
    );
}

#[test]
fn in_harsh_worlds_the_car_leaves_and_returns_again_and_again_without_losing_the_projection() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.command(scene.boxed, SinkRequest::Start(plan()));
        scene.sim.take_events(scene.car);
        scene.sim.take_events(scene.boxed);

        for round in 0..4 {
            scene.sim.command(scene.car, Command::Leave);
            scene.sim.run_for(Duration::from_millis(500));
            says(&mut scene, Run::Background);
            scene.sim.run_for(Duration::from_secs(20));
            says(&mut scene, Run::Foreground);
            scene.sim.command(scene.car, Command::Return);
            scene.sim.run_for(Duration::from_secs(5));

            let car = scene.sim.take_events(scene.car);
            assert!(
                car.contains(&Event::Linked),
                "种子 {seed} 第 {round} 次：{car:?}"
            );
            assert!(!car.contains(&Event::Ended), "种子 {seed} 第 {round} 次");
            let notices = scene.sim.take_events(scene.boxed);
            assert_eq!(
                feedback_of(notices),
                [
                    Feedback::Presence(Presence::Hidden),
                    Feedback::Presence(Presence::Shown),
                    Feedback::KeyframeNeeded
                ],
                "种子 {seed} 第 {round} 次"
            );
        }
        assert_eq!(scene.sim.census().links, 4, "种子 {seed}");
    });
}

#[test]
fn with_the_standard_cushion_the_car_hears_silence_before_the_first_sound_and_none_after() {
    let mut sim = Sim::new(1);
    let boxed = sim.add_node("box", Strict::new(Sink::new(Settings::default())));
    let address = sim.address(boxed.id());
    let car = sim.add_node("car", Strict::new(Car::new(address, Manner::default())));
    let mut scene = Scene { sim, boxed, car };
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.car);

    content(
        &mut scene,
        Content::AudioStart {
            lane: Lane::Media,
            format: CD,
        },
    );
    // 两秒的声音，每段 20 毫秒，按实时速度交付。
    for _ in 0..100 {
        let now = scene.sim.now();
        content(
            &mut scene,
            piece(Lane::Media, Bytes::from(vec![1u8; 3528]), now),
        );
        scene.sim.run_for(Duration::from_millis(20));
    }
    scene.sim.run_for(Duration::from_secs(1));

    let pieces: Vec<Bytes> = scene
        .sim
        .take_events(scene.car)
        .into_iter()
        .filter_map(|event| match event {
            Event::Sound { data, .. } => Some(data),
            _ => None,
        })
        .collect();
    let leading: Vec<&Bytes> = pieces
        .iter()
        .take_while(|data| data.iter().all(|byte| *byte == 0))
        .collect();
    let silence: usize = leading.iter().map(|data| data.len()).sum();
    assert_eq!(silence, 27562 * 4, "第一段之前垫入 625 毫秒");
    let rest = &pieces[leading.len()..];
    assert_eq!(rest.len(), 100);
    assert!(
        rest.iter().all(|data| data.iter().all(|byte| *byte == 1)),
        "此后均为交出的声音，其间不再垫入静音"
    );
}

#[test]
fn the_cars_microphone_is_opened_heard_and_closed_across_the_link() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.car);
    scene.sim.take_events(scene.boxed);

    content(
        &mut scene,
        Content::MicrophoneOpen {
            format: Format {
                sample_rate: 16000,
                channels: 1,
            },
        },
    );
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        scene.sim.take_events(scene.car),
        [Event::Recording(Recording {
            sample_rate: 16000,
            channels: 1,
            format: FORMAT_S16LE
        })]
    );

    // 车机发来三包录到的声音，每一包均等待回执。
    for chunk in [&b"one"[..], b"two", b"three"] {
        let packet = Packet::new(c2p::CAR_RECORD_DATA, Bytes::from_static(chunk));
        scene.sim.command(scene.car, Command::Ask(packet));
        scene.sim.run_for(Duration::from_millis(30));
    }
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        scene.sim.take_events(scene.car),
        vec![Event::Answered(Packet::command(c2p::AUDIO_DATA_REPLY)); 3]
    );
    let heard: Vec<Bytes> = feedback_of(scene.sim.take_events(scene.boxed))
        .into_iter()
        .map(|feedback| match feedback {
            Feedback::Microphone(MicrophoneAudio { data, .. }) => data,
            other => panic!("只应当有麦克风的声音：{other:?}"),
        })
        .collect();
    assert_eq!(
        heard,
        [
            Bytes::from_static(b"one"),
            Bytes::from_static(b"two"),
            Bytes::from_static(b"three")
        ]
    );

    content(&mut scene, Content::MicrophoneClose);
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(scene.sim.take_events(scene.car), [Event::RecordingStopped]);
}

#[test]
fn a_car_that_keeps_reporting_in_is_kept_for_minutes_and_one_that_falls_silent_is_given_up() {
    let mut scene = scene(Sim::new(1), Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(2));
    scene.sim.take_events(scene.boxed);

    // 五分钟之内没有任何内容，只有车机的心跳。
    scene.sim.run_for(Duration::from_secs(300));
    assert!(scene.sim.take_events(scene.boxed).is_empty());
    assert_eq!(scene.sim.census().links, 4);

    // 该车机没有声明时限，按无线连接的缺省时限判定。
    scene.sim.command(scene.car, Command::FallSilent);
    scene.sim.run_for(QUIET_WIRELESS - Duration::from_secs(1));
    assert!(
        scene.sim.take_events(scene.boxed).is_empty(),
        "尚未到达时限"
    );
    scene.sim.run_for(Duration::from_secs(2));

    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Ended(EndReason::Timeout)]
    );
}

#[test]
fn in_harsh_worlds_a_car_that_reports_in_is_never_given_up() {
    sweep(0..60, |seed| {
        let mut scene = scene(Sim::harsh(seed), Manner::default());
        scene.sim.command(scene.car, Command::Dial);
        scene.sim.run_for(Duration::from_secs(10));
        scene.sim.take_events(scene.boxed);

        scene.sim.run_for(Duration::from_secs(120));

        assert!(scene.sim.take_events(scene.boxed).is_empty(), "种子 {seed}");
        assert_eq!(scene.sim.census().links, 4, "种子 {seed}");
    });
}

/// 车机收到的各帧画面。
fn pictures(events: Vec<Event>) -> Vec<Bytes> {
    let picture = |event| match event {
        Event::Picture(frame) => Some(inner(&frame)),
        _ => None,
    };
    events.into_iter().filter_map(picture).collect()
}

/// 车机已接入，计划已下达，参数集已给出。
fn projecting(sim: Sim) -> Scene {
    projecting_at(sim, 30)
}

/// 车机已接入，画面为每秒 `frame_rate` 帧的计划已下达，参数集已给出。
fn projecting_at(sim: Sim, frame_rate: u8) -> Scene {
    let mut scene = scene(sim, Manner::default());
    scene.sim.command(scene.car, Command::Dial);
    scene.sim.run_for(Duration::from_secs(10));
    scene.sim.take_events(scene.car);
    scene.sim.take_events(scene.boxed);
    scene
        .sim
        .command(scene.boxed, SinkRequest::Start(plan_at(frame_rate)));
    let config = VideoConfig {
        codec: Codec::H264,
        parameter_sets: sets(b"PS"),
    };
    content(&mut scene, Content::VideoConfig(config));
    // 投屏开始时报告一次车机的明暗，此外没有其他报告。
    scene.sim.run_for(Duration::from_millis(100));
    let appearance = Feedback::Appearance(Appearance::Day);
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Feedback(appearance)]
    );
    scene
}

#[test]
fn a_picture_that_stands_still_for_minutes_does_not_cost_the_projection() {
    let mut scene = projecting(Sim::new(1));
    let now = scene.sim.now();
    content(&mut scene, keyframe(b"one", now));
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(
        pictures(scene.sim.take_events(scene.car)),
        [Bytes::from_static(b"PSone")]
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SinkNotice::Progress(Progress::FirstPicture)]
    );

    // 车机请求下一帧，而画面此后五分钟没有变化：车机的每个请求在它的时限之内得到空帧，
    // 两侧均不结束，四条连接俱在。
    scene.sim.command(scene.car, Command::Pull);
    scene.sim.run_for(Duration::from_secs(300));
    assert_eq!(scene.sim.take_events(scene.car), []);
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.census().links, 4);

    // 画面再次变化：车机无须上层再次要求即得到它，且不迟于两次请求之间的间隔。
    let now = scene.sim.now();
    content(&mut scene, keyframe(b"two", now));
    scene.sim.run_for(Duration::from_millis(200));
    assert_eq!(
        pictures(scene.sim.take_events(scene.car)),
        [Bytes::from_static(b"PStwo")]
    );
    // 此后车机没有在等待的请求：转接盒不再为应答空帧而计时，下一次唤醒是判定掉线的时刻。
    let wake = scene.sim.machine(scene.boxed).next_wake();
    let wake = wake.expect("车机在场时总有判定掉线的时刻");
    assert!(wake > scene.sim.now() + Duration::from_secs(5), "{wake:?}");
}

#[test]
fn in_harsh_worlds_a_still_picture_is_waited_out_and_the_next_one_arrives() {
    sweep(0..40, |seed| {
        let mut scene = projecting(Sim::harsh(seed));
        scene.sim.command(scene.car, Command::Pull);

        // 画面尚未出现的一分钟。
        scene.sim.run_for(Duration::from_secs(60));
        assert_eq!(scene.sim.take_events(scene.car), [], "种子 {seed}");
        assert_eq!(scene.sim.take_events(scene.boxed), [], "种子 {seed}");
        assert_eq!(scene.sim.census().links, 4, "种子 {seed}");

        let now = scene.sim.now();
        content(&mut scene, keyframe(b"one", now));
        scene.sim.run_for(Duration::from_secs(2));
        assert_eq!(
            pictures(scene.sim.take_events(scene.car)),
            [Bytes::from_static(b"PSone")],
            "种子 {seed}"
        );
        assert_eq!(
            scene.sim.take_events(scene.boxed),
            [SinkNotice::Progress(Progress::FirstPicture)],
            "种子 {seed}"
        );
    });
}

/// 码流的帧率，以及相邻两帧的间隔。
const RATE: u8 = 60;
const EVERY: Duration = Duration::from_micros(1_000_000 / RATE as u64);
/// 一帧的长度：每秒 60 帧时约合 8 Mbit/s。
const FRAME: usize = 16 * 1024;
/// 内容源在被请求之后经过该时长给出关键帧。
const KEYFRAME_AFTER: Duration = Duration::from_millis(400);

/// 码流中的第 `index` 帧：内容以它的序号（八位十进制数字）开头。
fn numbered(index: usize, keyframe: bool, now: box_types::Instant) -> Content {
    let mut content = format!("{index:08}").into_bytes();
    content.resize(FRAME, 0x5A);
    let header = if keyframe { 0x65 } else { 0x41 };
    Content::Video(VideoFrame {
        data: unit(header, &content),
        keyframe,
        received: now,
    })
}

/// 车机收到的一帧在码流中的序号。
fn number_of(frame: &Bytes) -> usize {
    let content = inner(frame);
    let digits = &content[content.len() - FRAME..][..8];
    let digits = std::str::from_utf8(digits).expect("序号是十进制数字");
    digits.parse().expect("序号是十进制数字")
}

/// 一段码流经转接盒到达车机的经过。
#[derive(Debug, Default)]
struct Watched {
    /// 车机收到的各帧的序号。
    shown: Vec<usize>,
    /// 车机相邻两次收到画面的最长间隔。
    longest_gap: Duration,
    /// 一帧自交给转接盒至到达车机的最长时间。
    longest_wait: Duration,
    /// 转接盒请求关键帧的次数。
    keyframes_asked: usize,
}

/// 每秒 [`RATE`] 帧的码流持续 `length`：其中 `paused` 一段之内应到的帧在该段结束时一同到达。
/// 车机收到一帧之后经过 `decoding` 请求下一帧。内容源被请求关键帧之后经过 [`KEYFRAME_AFTER`] 给出。
fn watch(length: Duration, paused: std::ops::Range<Duration>, decoding: Duration) -> Watched {
    let mut scene = projecting_at(Sim::new(1), RATE);
    let start = scene.sim.now();
    let step = Duration::from_millis(1);
    let mut watched = Watched::default();
    let mut given = Vec::new();
    let mut keyframe_at = Some(start);
    let mut last_shown = None;
    let mut pulls: Vec<box_types::Instant> = vec![start];
    let mut index = 0;
    while scene.sim.now() < start + length {
        let now = scene.sim.now();
        let elapsed = now - start;
        while EVERY * index as u32 <= elapsed && !paused.contains(&elapsed) {
            let keyframe = keyframe_at.is_some_and(|at| now >= at);
            if keyframe {
                keyframe_at = None;
            }
            content(&mut scene, numbered(index, keyframe, now));
            given.push(now);
            index += 1;
        }
        for at in std::mem::take(&mut pulls) {
            if at <= now {
                scene.sim.command(scene.car, Command::Pull);
            } else {
                pulls.push(at);
            }
        }
        scene.sim.run_for(step);
        let now = scene.sim.now();
        for event in scene.sim.take_events(scene.car) {
            let Event::Picture(frame) = event else {
                panic!("车机一侧只应有画面：{event:?}");
            };
            let number = number_of(&frame);
            watched.shown.push(number);
            watched.longest_wait = watched.longest_wait.max(now - given[number]);
            if let Some(last) = last_shown.replace(now) {
                watched.longest_gap = watched.longest_gap.max(now - last);
            }
            pulls.push(now + decoding);
        }
        for notice in scene.sim.take_events(scene.boxed) {
            match notice {
                SinkNotice::Progress(Progress::FirstPicture) => {}
                SinkNotice::Feedback(Feedback::KeyframeNeeded) => {
                    watched.keyframes_asked += 1;
                    keyframe_at = Some(now + KEYFRAME_AFTER);
                }
                other => panic!("转接盒一侧不应有其他报告：{other:?}"),
            }
        }
    }
    watched
}

/// 码流持续三秒，其中自第一秒起停顿 `stall`。车机收到一帧之后随即请求下一帧。
fn stalled_for(stall: Duration) -> Watched {
    let from = Duration::from_secs(1);
    watch(Duration::from_secs(3), from..from + stall, Duration::ZERO)
}

#[test]
fn frames_that_arrive_together_after_a_short_stall_all_reach_the_car_in_order() {
    for stall in [70, 100, 150, 200].map(Duration::from_millis) {
        let watched = stalled_for(stall);

        assert_eq!(watched.keyframes_asked, 0, "停顿 {stall:?}");
        assert_eq!(
            watched.shown,
            (0..180).collect::<Vec<_>>(),
            "停顿 {stall:?}"
        );
        // 停顿期间车机的请求得到空帧，它稍后再次请求：无画面的间隔至多是停顿、等待空帧与再次请求之前的间隔之和。
        let most = stall + PULL_HOLD + EMPTY_BACKOFF;
        assert!(watched.longest_gap <= most, "停顿 {stall:?}：{watched:?}");
        // 车机追上之后画面不再落后：最后到达的各帧随到随发。
        assert!(watched.longest_wait < stall, "停顿 {stall:?}：{watched:?}");
    }
}

#[test]
fn a_stall_longer_than_the_backlog_costs_one_keyframe() {
    for stall in [300, 400].map(Duration::from_millis) {
        let watched = stalled_for(stall);

        assert_eq!(watched.keyframes_asked, 1, "停顿 {stall:?}");
        assert!(watched.longest_gap >= KEYFRAME_AFTER, "{watched:?}");
        // 停顿之后缓存的帧作废，画面自关键帧继续，此后的各帧俱在。
        let skipped = 180 - watched.shown.len();
        let resumed = watched.shown[watched.shown.len() - 60];
        assert!((15..60).contains(&skipped), "停顿 {stall:?}：{watched:?}");
        assert_eq!(
            watched.shown[watched.shown.len() - 60..],
            (resumed..180).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_car_slower_than_the_stream_falls_no_further_behind_than_the_backlog() {
    let never = Duration::ZERO..Duration::ZERO;
    for decoding in [15, 20, 25, 40].map(Duration::from_millis) {
        let watched = watch(Duration::from_secs(10), never.clone(), decoding);

        // 一帧在缓存之中等待的时间不超过缓存的时长；此外是正在发送的一帧与链路上的往返。
        let most = BACKLOG + Duration::from_millis(5);
        assert!(
            watched.longest_wait <= most,
            "间隔 {decoding:?}：{watched:?}"
        );
        assert!(watched.shown.is_sorted(), "间隔 {decoding:?}");
        if decoding > EVERY {
            assert!(watched.keyframes_asked > 0, "间隔 {decoding:?}");
        }
    }
}
