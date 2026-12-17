//! 每个端点、每一对端点都应当通过的场景。
//!
//! 场景在仿真中运行。构造虚拟对端与端点的函数各自取得对方的地址；虚拟对端使用 [`peer`](box_model::peer)
//! 中的命令与事件，场景因此与协议无关。端点与会话之间的约定见 `box_model::endpoint`。
//! 有一条没有满足时 panic，并说明是哪一条。
//!
//! - [`source`]：一个内容源与它的虚拟手机。
//! - [`sink`]：一个接收端与它的虚拟车机。
//! - [`pair`]：虚拟手机、组装在一起的内容源与接收端加会话、虚拟车机。组装方式见 [`assembled`]。
//! - [`disturbed`]：同样的三个节点，送往转接盒的数据有一部分被改坏，连接不时被切断，每一次之后两侧重新开始。

use std::cell::Cell;
use std::fmt::Debug;
use std::net::IpAddr;
use std::time::Duration;

use box_model::audio::{AudioFrame, Format, Lane, MicrophoneAudio};
use box_model::capability::{
    negotiate, Bounds, MicrophoneAccepted, Plan, SinkOffer, Sizes, SourceOffer, VideoOffered,
    VideoPlan, VideoWanted,
};
use box_model::endpoint::{
    Content, Feedback, SinkEnd, SinkNotice, SinkRequest, SourceEnd, SourceNotice, SourceRequest,
};
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::peer::{CarCommand, CarEvent, PhoneCommand, PhoneEvent};
use box_model::status::{EndReason, Progress};
use box_model::video::{Size, VideoConfig, VideoFrame};
use box_session::{assemble, Assembled, Command, Event, Origin, Side};
use box_sim::{
    labelled, sweep, CommandOf, DatagramProfile, End, Hostable, LinkProfile, Node, Rng, Sim, Step,
};
use box_types::record::Recordable;
use box_types::{replay, Control, Instant, Machine, Recorded, Stack};
use bytes::Bytes;

use crate::Expose;

/// 按转接盒中的方式把一个内容源与一个接收端组装在一起的构造函数，供 [`pair`] 与 [`disturbed`] 使用。
///
/// `source` 与 `sink` 分别以虚拟手机、虚拟车机的地址构造端点。
pub fn assembled<S, K>(
    source: impl Fn(IpAddr) -> S,
    sink: impl Fn(IpAddr) -> K,
) -> impl Fn(IpAddr, IpAddr) -> Assembled<S, K>
where
    S: Machine<Up = SourceEnd>,
    K: Machine<Up = SinkEnd>,
{
    move |phone, car| assemble(source(phone), sink(car))
}

/// 每一步之后仿真运行的时长，足以使对端重新连接、端点重新发起连接：链路状况最不利、车机经 USB 上的复用通道接入时，
/// 自两侧开始连接至手机得知画面约需 3.5 秒。
const SETTLE: Duration = Duration::from_secs(5);
/// 链路状况固定不变的一次运行所用的种子。
const PLAIN: u64 = 7;
/// 链路状况固定不变的一次运行失败时的说明。
const STEADY: &str = "链路状况固定不变时";
/// 链路状况最不利的一次运行失败时的说明。
const TIGHT: &str = "链路状况最不利时";
/// 链路状况各不相同的次数。
const WORLDS: u64 = 12;
/// 转接盒的记录保留的步数，超过一个场景所需。
const STEPS: usize = 1 << 20;

/// 一切随种子而定的仿真（见 [`Sim::harsh`]），但数据报不丢失、不重复、不被改坏，只保留时延与乱序。
///
/// 场景逐项核对内容与回馈是否如实送达；数据报丢失时无从逐项核对，该情形由各协议自身的用例覆盖。
fn harsh(seed: u64) -> Sim {
    let mut sim = Sim::harsh(seed);
    sim.set_datagram_profile(DatagramProfile {
        loss: 0,
        duplicate: 0,
        garble: 0,
        ..sim.datagram_profile()
    });
    sim
}

/// 每条链路的传输特性都取抽取范围内最不利的一组的仿真（见 [`LinkProfile::HARSHEST`]），其余与链路状况
/// 固定不变的仿真相同。只在窗口较窄、数据被拆分为很小的块或时延较长时显现的错误，在该仿真中必然显现，
/// 不取决于种子抽取的结果。
fn tight() -> Sim {
    let mut sim = Sim::new(PLAIN);
    sim.set_default_profile(LinkProfile::HARSHEST);
    sim
}

/// 先在链路状况固定不变的仿真中运行一次，再在链路状况最不利的仿真中运行一次（见 [`tight`]），
/// 最后在若干个一切随种子而定的仿真中各运行一次（见 [`harsh`]）。各次的结果须相同，返回该结果。
fn each_world<T: PartialEq + Debug>(scenario: impl Fn(Sim) -> T) -> T {
    let first = labelled(STEADY, || scenario(Sim::new(PLAIN)));
    let same = |again: T| assert_eq!(again, first, "场景的结果不应当随链路的状况改变");
    labelled(TIGHT, || same(scenario(tight())));
    sweep(0..WORLDS, |seed| same(scenario(harsh(seed))));
    first
}

/// 场景中使用的参数集：序列参数集与图像参数集各一个。
pub const SETS: &[u8] = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];

/// 场景中使用的一段麦克风的声音。
const VOICE: &[u8] = &[9, 8, 7, 6];

/// 场景中使用的一帧画面：一个 NAL 单元，首字节为 `kind`，共 `len` 字节。
pub fn picture(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

fn keyframe() -> Vec<u8> {
    picture(0x65, 3_000)
}

/// 关键帧送达车机时的内容：参数集在前。
pub fn with_sets(picture: &[u8]) -> Vec<u8> {
    [SETS, picture].concat()
}

/// 范围内的一种大小：宽取上限，高取其余各项限制允许的最大值。
fn widest(bounds: &Bounds) -> Size {
    let aligned = |pixels: u16| if bounds.even { pixels & !1 } else { pixels };
    let width = aligned(bounds.largest.width);
    let rows = bounds.most_pixels / u32::from(width.max(1));
    let rows = u16::try_from(rows).unwrap_or(u16::MAX);
    let size = Size {
        width,
        height: aligned(bounds.largest.height.min(rows)),
    };
    assert!(
        bounds.includes(size),
        "内容源报告的大小范围内应当有可用的大小：{bounds:?}"
    );
    size
}

/// 要求内容源可输出的每一项的接收端能力。内容源的麦克风与语音助手、通话两路共用格式时，
/// 麦克风可提供这两路的每一种格式。
fn accepting(offer: &SourceOffer) -> SinkOffer {
    let microphone = match &offer.microphone {
        MicrophoneAccepted::Listed(formats) => formats.clone(),
        MicrophoneAccepted::SameAsSpeech => {
            let mut formats = offer.audio.voice.clone();
            for format in &offer.audio.call {
                if !formats.contains(format) {
                    formats.push(*format);
                }
            }
            formats
        }
    };
    SinkOffer {
        video: offer.video.as_ref().map(|video| VideoWanted {
            codecs: video.codecs.clone(),
            sizes: match &video.sizes {
                Sizes::Within(bounds) => vec![widest(bounds)],
                Sizes::Listed(sizes) => sizes.clone(),
            },
            max_frame_rate: video.max_frame_rate,
        }),
        audio: offer.audio.clone(),
        microphone,
        inputs: offer.inputs,
    }
}

/// 可输出接收端要求的每一项的内容源能力。
fn providing(offer: &SinkOffer) -> SourceOffer {
    SourceOffer {
        video: offer.video.as_ref().map(|video| VideoOffered {
            codecs: video.codecs.clone(),
            sizes: Sizes::Listed(video.sizes.clone()),
            max_frame_rate: video.max_frame_rate,
        }),
        audio: offer.audio.clone(),
        microphone: MicrophoneAccepted::Listed(offer.microphone.clone()),
        inputs: offer.inputs,
    }
}

/// 车机上的三种输入各一次：左上角的一次触控、一次完整的按键（按下、抬起）、旋钮转动一格。
fn stimuli() -> [CarCommand; 4] {
    let key = Key::Home;
    [
        CarCommand::Tap {
            pointer: 0,
            phase: Phase::Began,
            x: 0,
            y: 0,
        },
        CarCommand::Press { key, pressed: true },
        CarCommand::Press {
            key,
            pressed: false,
        },
        CarCommand::Turn(Turn::Clockwise),
    ]
}

/// 车机上依次发生 [`stimuli`] 中的各项输入，每一项之后仿真运行一段时间。
///
/// 有的协议中不同种类的输入经不同的连接到达转接盒：同一时刻发生的两种输入，到达的先后没有保证。
/// 场景核对的是每一种输入如实转达，各项因此先后发生。
fn enter<M>(sim: &mut Sim, car: Node<M>)
where
    M: Hostable<Up = Control<CarCommand, CarEvent>>,
{
    for input in stimuli() {
        settle(sim, car, [input]);
    }
}

fn video_of(plan: &Plan) -> VideoPlan {
    plan.video.expect("场景只适用于有画面的端点")
}

/// 计划中的第一路声音及其格式。
fn first_sound(plan: &Plan) -> Option<(Lane, Format)> {
    Lane::ALL
        .into_iter()
        .find_map(|lane| plan.audio.get(lane).map(|format| (lane, format)))
}

/// 依次下达几条命令，然后让仿真运行一段时间。
fn settle<M: Hostable>(
    sim: &mut Sim,
    node: Node<M>,
    commands: impl IntoIterator<Item = CommandOf<M>>,
) {
    for command in commands {
        sim.command(node, command);
    }
    sim.run_for(SETTLE);
}

/// 切断节点现有的每一条连接：两端立即得知连接已断开，双方均未及告别。然后让仿真运行一段时间。
///
/// 一次投屏使用多条连接时，其中一条被切断，两端可能随即关闭其余各条：已被关闭的连接不再切断。
fn cut<M: Hostable>(sim: &mut Sim, node: Node<M>) {
    let links: Vec<_> = sim
        .links()
        .into_iter()
        .filter(|link| link.initiator == node.id() || link.acceptor == node.id())
        .collect();
    assert!(!links.is_empty(), "此刻应当有可以切断的连接");
    for link in links {
        if sim.links().iter().any(|open| open.id == link.id) {
            sim.reset_link(link.id);
        }
    }
    sim.run_for(SETTLE);
}

/// 内容源的报告，存活的报告除外。
fn source_notices<M>(sim: &mut Sim, node: Node<M>) -> Vec<SourceNotice>
where
    M: Hostable<Up = Control<SourceRequest, SourceNotice>>,
{
    let mut notices = sim.take_events(node);
    notices.retain(|notice| !matches!(notice, SourceNotice::Liveness(_)));
    notices
}

/// 接收端的报告，存活与明暗的报告除外：各协议的车机何时报告明暗各不相同，不属于约定。
fn sink_notices<M>(sim: &mut Sim, node: Node<M>) -> Vec<SinkNotice>
where
    M: Hostable<Up = Control<SinkRequest, SinkNotice>>,
{
    let aside = |notice: &SinkNotice| {
        let appearance = matches!(notice, SinkNotice::Feedback(Feedback::Appearance(_)));
        appearance || matches!(notice, SinkNotice::Liveness(_))
    };
    let mut notices = sim.take_events(node);
    notices.retain(|notice| !aside(notice));
    notices
}

/// 会话至此上报的事件，两侧可否投屏的变化与内容送达的进展除外：前者由会话自身的用例核对，
/// 后者由 [`pair`] 在第一帧画面送达之后核对。
pub fn session_events<M>(sim: &mut Sim, node: Node<M>) -> Vec<Event>
where
    M: Hostable<Up = Control<Command, Event>>,
{
    let mut events = sim.take_events(node);
    events.retain(|event| !matches!(event, Event::Ready { .. } | Event::Progress(_)));
    events
}

/// 虚拟手机至此看到的事件，关键帧请求除外，以及其间关键帧请求的次数。
///
/// 内容源可以按协议自身的规则向手机请求关键帧（例如迟迟没有画面时），其时机与次数不属于约定。
fn phone_saw<M>(sim: &mut Sim, node: Node<M>) -> (Vec<PhoneEvent>, usize)
where
    M: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
{
    let events = sim.take_events(node);
    let total = events.len();
    let others: Vec<PhoneEvent> = events
        .into_iter()
        .filter(|event| *event != PhoneEvent::KeyframeAsked)
        .collect();
    let asked = total - others.len();
    (others, asked)
}

/// 虚拟手机出声、送出一段声音，然后停止。
///
/// 停止与该段声音不在同一步下达：两者可以经不同的通道送达，其间的先后没有保证。
fn sound<M>(sim: &mut Sim, phone: Node<M>)
where
    M: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
{
    let piece = PhoneCommand::Sound(vec![1, 2, 3, 4]);
    settle(sim, phone, [PhoneCommand::SoundStart, piece]);
    settle(sim, phone, [PhoneCommand::SoundStop]);
}

fn only_source_offer(notices: Vec<SourceNotice>, when: &str) -> SourceOffer {
    match notices.as_slice() {
        [SourceNotice::Offer(offer)] => offer.clone(),
        _ => panic!("{when}，内容源应当恰好报告一次能力：{notices:?}"),
    }
}

fn only_sink_offer(notices: Vec<SinkNotice>, when: &str) -> SinkOffer {
    match notices.as_slice() {
        [SinkNotice::Offer(offer)] => offer.clone(),
        _ => panic!("{when}，接收端应当恰好报告一次能力：{notices:?}"),
    }
}

fn planned(plan: &Plan) -> PhoneEvent {
    let video = video_of(plan);
    PhoneEvent::Planned {
        size: video.size,
        frame_rate: video.frame_rate,
    }
}

fn began(plan: &Plan) -> CarEvent {
    CarEvent::Began {
        size: video_of(plan).size,
    }
}

/// 一个内容源面对它的虚拟手机时遵守约定。
///
/// `phone` 以内容源的地址构造虚拟手机，`source` 以虚拟手机的地址构造内容源。返回场景所用的计划：
/// 计划中没有的通道场景不核对，调用方可据此核对场景覆盖了哪些通道。
pub fn source<P, S>(phone: impl Fn(IpAddr) -> P, source: impl Fn(IpAddr) -> S) -> Plan
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    S: Machine<Up = SourceEnd> + 'static,
    Stack<S, Expose<SourceEnd>>: Hostable<Up = Control<SourceRequest, SourceNotice>>,
{
    each_world(|sim| source_in(sim, &phone, &source))
}

fn source_in<P, S>(
    mut sim: Sim,
    phone: &impl Fn(IpAddr) -> P,
    source: &impl Fn(IpAddr) -> S,
) -> Plan
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    S: Machine<Up = SourceEnd> + 'static,
    Stack<S, Expose<SourceEnd>>: Hostable<Up = Control<SourceRequest, SourceNotice>>,
{
    let phone = sim.add_node("phone", phone(Sim::nth_address(1)));
    let source = sim.add_node(
        "source",
        Stack::new(source(Sim::nth_address(0)), Expose::<SourceEnd>::new()),
    );

    settle(&mut sim, phone, [PhoneCommand::Join]);
    let offer = only_source_offer(source_notices(&mut sim, source), "手机报到之后");
    let plan = negotiate(&accepting(&offer), &offer).expect("内容源报告的能力应当可以协商一致");

    settle(&mut sim, source, [SourceRequest::Start(plan.clone())]);
    assert_eq!(
        phone_saw(&mut sim, phone).0,
        [planned(&plan)],
        "计划下达时，内容源应当把计划告知手机"
    );

    let key = keyframe();
    settle(
        &mut sim,
        phone,
        [
            PhoneCommand::Configure(SETS.to_vec()),
            PhoneCommand::Picture {
                keyframe: true,
                data: key.clone(),
            },
        ],
    );
    let notices = source_notices(&mut sim, source);
    let [SourceNotice::Content(Content::VideoConfig(config)), SourceNotice::Content(Content::Video(frame))] =
        notices.as_slice()
    else {
        panic!("手机送来的画面配置与一帧画面，内容源应当依次报告：{notices:?}");
    };
    assert_eq!(
        (config.codec, &config.parameter_sets[..]),
        (video_of(&plan).codec, SETS)
    );
    assert_eq!((frame.keyframe, &frame.data[..]), (true, &key[..]));

    sound(&mut sim, phone);
    let notices = source_notices(&mut sim, source);
    match notices.as_slice() {
        [] => assert_eq!(
            first_sound(&plan),
            None,
            "内容源报告了可输出声音，手机出声时却没有报告"
        ),
        [SourceNotice::Content(Content::AudioStart { lane, format }), SourceNotice::Content(Content::Audio(audio)), SourceNotice::Content(Content::AudioStop { lane: stopped })] =>
        {
            assert_eq!(*plan.audio.get(*lane), Some(*format));
            assert_eq!((audio.lane, &audio.data[..]), (*lane, &[1, 2, 3, 4][..]));
            assert_eq!(stopped, lane);
        }
        _ => panic!("手机的一段声音应当报告为开始、内容、停止：{notices:?}"),
    }

    let mut feedback = vec![SourceRequest::Feedback(Feedback::KeyframeNeeded)];
    let mut told = Vec::new();
    if plan.inputs.touch {
        feedback.push(SourceRequest::Feedback(Feedback::Input(Input::Touch(
            Touch {
                pointer: 1,
                phase: Phase::Began,
                point: Point {
                    x: Ratio(u16::MAX),
                    y: Ratio(0),
                },
            },
        ))));
        told.push(PhoneEvent::Touched {
            pointer: 1,
            phase: Phase::Began,
            x: u16::MAX,
            y: 0,
        });
    }
    if plan.inputs.keys {
        for pressed in [true, false] {
            let key = Key::Home;
            feedback.push(SourceRequest::Feedback(Feedback::Input(Input::Key {
                key,
                pressed,
            })));
            told.push(PhoneEvent::Pressed { key, pressed });
        }
    }
    if plan.inputs.rotary {
        feedback.push(SourceRequest::Feedback(Feedback::Input(Input::Rotary(
            Turn::Clockwise,
        ))));
        told.push(PhoneEvent::Turned(Turn::Clockwise));
    }
    settle(&mut sim, source, feedback);
    let (saw, asked) = phone_saw(&mut sim, phone);
    assert_eq!(saw, told, "会话下达的回馈，内容源应当转达给手机");
    assert!(asked > 0, "会话下达的关键帧请求，内容源应当转达给手机");

    if !plan.microphone.is_empty() {
        settle(&mut sim, phone, [PhoneCommand::Listen(true)]);
        let notices = source_notices(&mut sim, source);
        let [SourceNotice::Content(Content::MicrophoneOpen { format })] = notices.as_slice() else {
            panic!("手机开始使用麦克风时，内容源应当报告一次：{notices:?}");
        };
        assert!(
            plan.microphone.contains(format),
            "内容源报告的麦克风格式应当是计划中的格式之一：{format:?}"
        );
        let voice = SourceRequest::Feedback(Feedback::Microphone(MicrophoneAudio {
            data: Bytes::from_static(VOICE),
            received: Instant::ORIGIN,
        }));
        settle(&mut sim, source, [voice]);
        assert_eq!(
            phone_saw(&mut sim, phone).0,
            [PhoneEvent::Voice(VOICE.to_vec())],
            "手机使用麦克风期间，会话下达的麦克风声音应当转达给手机"
        );
        settle(&mut sim, phone, [PhoneCommand::Listen(false)]);
        assert_eq!(
            source_notices(&mut sim, source),
            [SourceNotice::Content(Content::MicrophoneClose)],
            "手机停止使用麦克风时，内容源应当报告"
        );
    }

    settle(
        &mut sim,
        source,
        [SourceRequest::Stop(EndReason::Requested)],
    );
    let seen = sim.take_events(phone);
    assert!(
        seen.contains(&PhoneEvent::Stopped),
        "被要求停止时，内容源应当告知手机：{seen:?}"
    );
    if seen.contains(&PhoneEvent::Gone) {
        settle(&mut sim, phone, [PhoneCommand::Join]);
    }
    let again = only_source_offer(source_notices(&mut sim, source), "停止之后可以再次投屏时");
    assert_eq!(again, offer);

    settle(&mut sim, source, [SourceRequest::Start(plan.clone())]);
    assert_eq!(
        phone_saw(&mut sim, phone).0,
        [planned(&plan)],
        "停止之后再次下达计划时，手机应当再次得知计划，且只得知一次"
    );

    settle(&mut sim, phone, [PhoneCommand::Leave]);
    assert_eq!(
        source_notices(&mut sim, source),
        [SourceNotice::Ended(EndReason::PeerClosed)],
        "手机离开时，内容源应当报告一次结束"
    );

    settle(&mut sim, phone, [PhoneCommand::Join]);
    let back = only_source_offer(source_notices(&mut sim, source), "手机返回之后");
    assert_eq!(back, offer);

    cut(&mut sim, phone);
    let mut notices = source_notices(&mut sim, source);
    assert_eq!(
        notices.first(),
        Some(&SourceNotice::Ended(EndReason::PeerClosed)),
        "连接被切断时，内容源应当报告一次结束：{notices:?}"
    );
    notices.remove(0);
    if notices.is_empty() {
        settle(&mut sim, phone, [PhoneCommand::Join]);
        notices = source_notices(&mut sim, source);
    }
    let back = only_source_offer(notices, "连接被切断、手机重新连接之后");
    assert_eq!(back, offer);
    plan
}

/// 一个接收端面对它的虚拟车机时遵守约定。
///
/// `car` 以接收端的地址构造虚拟车机，`sink` 以虚拟车机的地址构造接收端。返回场景所用的计划，用途同 [`source`]。
pub fn sink<C, K>(car: impl Fn(IpAddr) -> C, sink: impl Fn(IpAddr) -> K) -> Plan
where
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    K: Machine<Up = SinkEnd> + 'static,
    Stack<K, Expose<SinkEnd>>: Hostable<Up = Control<SinkRequest, SinkNotice>>,
{
    each_world(|sim| sink_in(sim, &car, &sink))
}

fn sink_in<C, K>(mut sim: Sim, car: &impl Fn(IpAddr) -> C, sink: &impl Fn(IpAddr) -> K) -> Plan
where
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    K: Machine<Up = SinkEnd> + 'static,
    Stack<K, Expose<SinkEnd>>: Hostable<Up = Control<SinkRequest, SinkNotice>>,
{
    let car = sim.add_node("car", car(Sim::nth_address(1)));
    let sink = sim.add_node(
        "sink",
        Stack::new(sink(Sim::nth_address(0)), Expose::<SinkEnd>::new()),
    );

    settle(&mut sim, car, [CarCommand::Arrive]);
    let offer = only_sink_offer(sink_notices(&mut sim, sink), "车机报到之后");
    let plan = negotiate(&offer, &providing(&offer)).expect("接收端报告的能力应当可以协商一致");

    settle(&mut sim, sink, [SinkRequest::Start(plan.clone())]);
    assert_eq!(
        sim.take_events(car),
        [began(&plan)],
        "计划下达时，接收端应当把计划告知车机"
    );

    let (key, ordinary) = (keyframe(), picture(0x41, 700));
    let frame = |keyframe, data: &[u8]| {
        SinkRequest::Content(Content::Video(VideoFrame {
            data: Bytes::copy_from_slice(data),
            keyframe,
            received: Instant::ORIGIN,
        }))
    };
    let mut content = vec![
        SinkRequest::Content(Content::VideoConfig(VideoConfig {
            codec: video_of(&plan).codec,
            parameter_sets: Bytes::from_static(SETS),
        })),
        frame(true, &key),
        frame(false, &ordinary),
    ];
    let mut heard = Vec::new();
    if let Some((lane, format)) = first_sound(&plan) {
        content.extend(
            [
                Content::AudioStart { lane, format },
                Content::Audio(AudioFrame {
                    lane,
                    data: Bytes::from_static(&[1, 2, 3, 4]),
                    received: Instant::ORIGIN,
                }),
                Content::AudioStop { lane },
            ]
            .map(SinkRequest::Content),
        );
        heard.extend([
            CarEvent::SoundStarted { lane, format },
            CarEvent::Sound {
                lane,
                data: vec![1, 2, 3, 4],
            },
            CarEvent::SoundStopped { lane },
        ]);
    }
    settle(&mut sim, sink, content);
    let (shown, rest): (Vec<_>, Vec<_>) = sim
        .take_events(car)
        .into_iter()
        .partition(|event| matches!(event, CarEvent::Picture { .. }));
    assert_eq!(
        pictures(&shown),
        [(true, with_sets(&key)), (false, ordinary)],
        "会话下达的画面，接收端应当送达车机：关键帧附带参数集，顺序不变"
    );
    assert_eq!(
        sink_notices(&mut sim, sink),
        [SinkNotice::Progress(Progress::FirstPicture)],
        "第一帧画面交给车机时，接收端应当报告一次进展；此后的画面不再报告"
    );
    assert_eq!(
        rest, heard,
        "会话下达的一段声音，接收端应当送达车机：开始、内容、停止"
    );

    let mut entered = Vec::new();
    if offer.inputs.touch {
        entered.push(Input::Touch(Touch {
            pointer: 0,
            phase: Phase::Began,
            point: Point {
                x: Ratio(0),
                y: Ratio(0),
            },
        }));
    }
    if offer.inputs.keys {
        for pressed in [true, false] {
            let key = Key::Home;
            entered.push(Input::Key { key, pressed });
        }
    }
    if offer.inputs.rotary {
        entered.push(Input::Rotary(Turn::Clockwise));
    }
    enter(&mut sim, car);
    let expected: Vec<SinkNotice> = entered
        .into_iter()
        .map(|input| SinkNotice::Feedback(Feedback::Input(input)))
        .collect();
    assert_eq!(
        sink_notices(&mut sim, sink),
        expected,
        "车机上的输入，接收端应当按它报告的种类报告"
    );

    for format in plan.microphone.iter().copied() {
        settle(
            &mut sim,
            sink,
            [SinkRequest::Content(Content::MicrophoneOpen { format })],
        );
        settle(&mut sim, car, [CarCommand::Speak(VOICE.to_vec())]);
        settle(
            &mut sim,
            sink,
            [SinkRequest::Content(Content::MicrophoneClose)],
        );
        assert_eq!(
            sim.take_events(car),
            [CarEvent::Listening(true), CarEvent::Listening(false)],
            "会话要求打开、关闭麦克风，接收端应当转达给车机"
        );
        let notices = sink_notices(&mut sim, sink);
        let [SinkNotice::Feedback(Feedback::Microphone(audio))] = notices.as_slice() else {
            panic!("车机麦克风的一段声音，接收端应当报告：{notices:?}");
        };
        assert_eq!(&audio.data[..], VOICE);
    }

    settle(&mut sim, sink, [SinkRequest::Stop(EndReason::Requested)]);
    let seen = sim.take_events(car);
    assert!(
        seen.contains(&CarEvent::Ended),
        "被要求停止时，接收端应当告知车机：{seen:?}"
    );
    if seen.contains(&CarEvent::Gone) {
        settle(&mut sim, car, [CarCommand::Arrive]);
    }
    let again = only_sink_offer(sink_notices(&mut sim, sink), "停止之后可以再次投屏时");
    assert_eq!(again, offer);

    settle(&mut sim, sink, [SinkRequest::Start(plan.clone())]);
    assert_eq!(
        sim.take_events(car),
        [began(&plan)],
        "停止之后再次下达计划时，车机应当再次得知计划，且只得知一次"
    );

    settle(&mut sim, car, [CarCommand::Leave]);
    assert_eq!(
        sink_notices(&mut sim, sink),
        [SinkNotice::Ended(EndReason::PeerClosed)],
        "车机离开时，接收端应当报告一次结束"
    );

    settle(&mut sim, car, [CarCommand::Arrive]);
    let back = only_sink_offer(sink_notices(&mut sim, sink), "车机返回之后");
    assert_eq!(back, offer);

    cut(&mut sim, car);
    let mut notices = sink_notices(&mut sim, sink);
    assert_eq!(
        notices.first(),
        Some(&SinkNotice::Ended(EndReason::PeerClosed)),
        "连接被切断时，接收端应当报告一次结束：{notices:?}"
    );
    notices.remove(0);
    if notices.is_empty() {
        settle(&mut sim, car, [CarCommand::Arrive]);
        notices = sink_notices(&mut sim, sink);
    }
    let back = only_sink_offer(notices, "连接被切断、车机重新连接之后");
    assert_eq!(back, offer);
    plan
}

/// 一对端点接通之后的结果，由 [`pair`] 给出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Joined {
    /// 计划中画面的大小。
    pub size: Size,
    /// 手机输出的一路声音到达车机时对应哪一路、采用何种格式；计划中没有该路时为 `None`。
    pub sound: Option<(Lane, Format)>,
    /// 计划中有麦克风：手机使用麦克风期间，车机麦克风的声音到达了手机。
    pub microphone: bool,
}

fn pictures(events: &[CarEvent]) -> Vec<(bool, Vec<u8>)> {
    events
        .iter()
        .filter_map(|event| match event {
            CarEvent::Picture { keyframe, data } => Some((*keyframe, data.clone())),
            _ => None,
        })
        .collect()
}

/// 虚拟手机、组装在一起的内容源与接收端加会话、虚拟车机，三个节点完成若干次投屏：
/// 手机离开后返回，车机离开后返回，两侧的连接先后被切断，最后由命令停止。
/// 转接盒收到的调用全程记录，结束后在新组装的转接盒上重放。
///
/// `phone` 与 `car` 以转接盒的地址构造虚拟对端，`boxed` 以虚拟手机、虚拟车机的地址构造组装完成的转接盒
/// （见 [`assembled`]）。返回第一次投屏协商的结果，供调用方核对。
pub fn pair<P, C, B>(
    phone: impl Fn(IpAddr) -> P,
    car: impl Fn(IpAddr) -> C,
    boxed: impl Fn(IpAddr, IpAddr) -> B,
) -> Joined
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    B: Recordable<Up = Control<Command, Event>> + 'static,
    Recorded<B>: Hostable<Up = Control<Command, Event>>,
{
    each_world(|sim| pair_in(sim, &phone, &car, &boxed))
}

fn pair_in<P, C, B>(
    mut sim: Sim,
    phone: &impl Fn(IpAddr) -> P,
    car: &impl Fn(IpAddr) -> C,
    boxed: &impl Fn(IpAddr, IpAddr) -> B,
) -> Joined
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    B: Recordable<Up = Control<Command, Event>> + 'static,
    Recorded<B>: Hostable<Up = Control<Command, Event>>,
{
    let (phone_at, car_at, box_at) = (
        Sim::nth_address(0),
        Sim::nth_address(1),
        Sim::nth_address(2),
    );
    let fresh = || boxed(phone_at, car_at);
    let phone = sim.add_node("phone", phone(box_at));
    let car = sim.add_node("car", car(box_at));
    let boxed = sim.add_node("box", Recorded::new(fresh(), STEPS));

    // 两侧到齐，计划确定，两侧各自得知画面的大小。
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    settle(&mut sim, phone, [PhoneCommand::Join]);
    let started = session_events(&mut sim, boxed);
    let [Event::Started(plan)] = started.as_slice() else {
        panic!("两侧到齐之后应当开始一次投屏：{started:?}");
    };
    assert_eq!(phone_saw(&mut sim, phone).0, [planned(plan)]);
    assert_eq!(sim.take_events(car), [began(plan)]);

    // 画面：关键帧附带参数集，各帧顺序不变、逐字节一致。
    let (key, first, second) = (keyframe(), picture(0x41, 700), picture(0x41, 900));
    let show = |keyframe, data: &Vec<u8>| PhoneCommand::Picture {
        keyframe,
        data: data.clone(),
    };
    settle(
        &mut sim,
        phone,
        [
            PhoneCommand::Configure(SETS.to_vec()),
            show(true, &key),
            show(false, &first),
            show(false, &second),
        ],
    );
    let progress = Event::Progress(Progress::FirstPicture);
    let reported = sim.take_events(boxed);
    assert_eq!(
        reported.iter().filter(|event| **event == progress).count(),
        1,
        "第一帧画面交给车机时，会话应当转报一次进展：{reported:?}"
    );
    assert_eq!(
        pictures(&sim.take_events(car)),
        [
            (true, with_sets(&key)),
            (false, first.clone()),
            (false, second)
        ],
        "手机送出的画面应当如实到达车机：关键帧附带参数集，顺序不变"
    );

    // 声音：计划中有该路时才能到达车机。
    sound(&mut sim, phone);
    let heard = sim.take_events(car);
    let sound = match heard.as_slice() {
        [] => None,
        [CarEvent::SoundStarted { lane, format }, CarEvent::Sound {
            lane: sounded,
            data,
        }, CarEvent::SoundStopped { lane: stopped }] => {
            assert_eq!(*plan.audio.get(*lane), Some(*format));
            assert_eq!((sounded, &data[..]), (lane, &[1, 2, 3, 4][..]));
            assert_eq!(stopped, lane);
            Some((*lane, *format))
        }
        _ => panic!("手机的一段声音到达车机时应当是开始、内容、停止：{heard:?}"),
    };
    let joined = Joined {
        size: video_of(plan).size,
        sound,
        microphone: !plan.microphone.is_empty(),
    };

    // 输入：计划中有的种类可以到达手机。
    let mut entered = Vec::new();
    if plan.inputs.touch {
        entered.push(PhoneEvent::Touched {
            pointer: 0,
            phase: Phase::Began,
            x: 0,
            y: 0,
        });
    }
    if plan.inputs.keys {
        for pressed in [true, false] {
            let key = Key::Home;
            entered.push(PhoneEvent::Pressed { key, pressed });
        }
    }
    if plan.inputs.rotary {
        entered.push(PhoneEvent::Turned(Turn::Clockwise));
    }
    enter(&mut sim, car);
    assert_eq!(phone_saw(&mut sim, phone).0, entered);

    // 麦克风：计划中有麦克风时，手机才能使用。
    settle(&mut sim, phone, [PhoneCommand::Listen(true)]);
    settle(&mut sim, car, [CarCommand::Speak(VOICE.to_vec())]);
    settle(&mut sim, phone, [PhoneCommand::Listen(false)]);
    let (listening, voice) = if joined.microphone {
        (
            vec![CarEvent::Listening(true), CarEvent::Listening(false)],
            vec![PhoneEvent::Voice(VOICE.to_vec())],
        )
    } else {
        (Vec::new(), Vec::new())
    };
    assert_eq!(sim.take_events(car), listening);
    assert_eq!(phone_saw(&mut sim, phone).0, voice);

    // 手机离开：会话结束，车机被告知。
    settle(&mut sim, phone, [PhoneCommand::Leave]);
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Ended {
            reason: EndReason::PeerClosed,
            origin: Origin::Side(Side::Source),
        }]
    );
    let seen = sim.take_events(car);
    assert!(seen.contains(&CarEvent::Ended), "{seen:?}");

    // 手机返回，车机若被断开也重新接入：协商出相同的计划，画面同样送达。
    sim.command(boxed, Command::Start);
    if seen.contains(&CarEvent::Gone) {
        sim.command(car, CarCommand::Arrive);
    }
    settle(&mut sim, phone, [PhoneCommand::Join]);
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Started(plan.clone())]
    );
    sim.take_events(car);
    settle(
        &mut sim,
        phone,
        [PhoneCommand::Configure(SETS.to_vec()), show(true, &key)],
    );
    assert_eq!(
        pictures(&sim.take_events(car)),
        [(true, with_sets(&key))],
        "手机返回之后送出的画面应当如实到达车机"
    );
    sim.take_events(phone);

    // 车机离开：会话结束，手机被告知。
    settle(&mut sim, car, [CarCommand::Leave]);
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Ended {
            reason: EndReason::PeerClosed,
            origin: Origin::Side(Side::Sink),
        }]
    );
    let seen = sim.take_events(phone);
    assert!(seen.contains(&PhoneEvent::Stopped), "{seen:?}");

    // 车机返回，手机若被断开也重新接入：再次接通。
    sim.command(boxed, Command::Start);
    if seen.contains(&PhoneEvent::Gone) {
        sim.command(phone, PhoneCommand::Join);
    }
    settle(&mut sim, car, [CarCommand::Arrive]);
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Started(plan.clone())]
    );
    sim.take_events(phone);
    sim.take_events(car);

    // 两侧的连接相继被切断，双方均未及告别：会话各结束一次，另一侧被告知；断开的连接重新建立之后可以再次投屏。
    for (side, told_phone, told_car) in [(Side::Source, false, true), (Side::Sink, true, false)] {
        match side {
            Side::Source => cut(&mut sim, phone),
            Side::Sink => cut(&mut sim, car),
        }
        let ended = session_events(&mut sim, boxed);
        assert_eq!(
            ended.first(),
            Some(&Event::Ended {
                reason: EndReason::PeerClosed,
                origin: Origin::Side(side),
            }),
            "{ended:?}"
        );
        let (phone_saw, car_saw) = (sim.take_events(phone), sim.take_events(car));
        assert!(
            !told_phone || phone_saw.contains(&PhoneEvent::Stopped),
            "{phone_saw:?}"
        );
        assert!(
            !told_car || car_saw.contains(&CarEvent::Ended),
            "{car_saw:?}"
        );

        sim.command(boxed, Command::Start);
        if phone_saw.contains(&PhoneEvent::Gone) {
            sim.command(phone, PhoneCommand::Join);
        }
        if car_saw.contains(&CarEvent::Gone) {
            sim.command(car, CarCommand::Arrive);
        }
        sim.run_for(SETTLE);
        assert_eq!(
            session_events(&mut sim, boxed),
            [Event::Started(plan.clone())]
        );
        sim.take_events(phone);
        sim.take_events(car);
    }

    // 命令停止：两侧均被告知。
    settle(&mut sim, boxed, [Command::Stop]);
    assert_eq!(
        session_events(&mut sim, boxed),
        [Event::Ended {
            reason: EndReason::Requested,
            origin: Origin::Session,
        }]
    );
    assert!(sim.take_events(phone).contains(&PhoneEvent::Stopped));
    assert!(sim.take_events(car).contains(&CarEvent::Ended));

    // 重放：转接盒在该场景中收到的每一次调用，交给一个新组装的转接盒，每一步的所得均相同。
    assert_eq!(replay(sim.machine(boxed).log(), fresh()), Ok(()));
    joined
}

/// 送往转接盒的每一块数据被改坏一个字节的可能，以千分之几计。
const GARBLED: u16 = 200;

/// 停止改坏数据，两侧断开，等待一段时间使尚未结束的事项结束，然后重新开始：此后建立的连接均未被改坏，
/// 投屏应当正常开始。
fn restart<P, C, B>(sim: &mut Sim, phone: Node<P>, car: Node<C>, boxed: Node<B>)
where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    B: Hostable<Up = Control<Command, Event>>,
{
    for link in sim.links() {
        for toward in [End::Initiator, End::Acceptor] {
            sim.garble(link.id, toward, 0);
        }
    }
    settle(sim, boxed, [Command::Stop]);
    settle(sim, phone, [PhoneCommand::Leave]);
    settle(sim, car, [CarCommand::Leave]);
    sim.run_for(SETTLE);
    session_events(sim, boxed);
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    settle(sim, phone, [PhoneCommand::Join]);
    let events = session_events(sim, boxed);
    assert!(
        matches!(events.as_slice(), [Event::Started(_)]),
        "两侧重新开始之后应当正常开始一次投屏：{events:?}"
    );
}

/// 若干轮中，两侧送往转接盒的数据有一部分被改坏，其间手机正常输出画面与声音、车机正常送来输入，
/// 然后两侧断开并重新开始；重新开始之后可能切断一条连接，然后再次重新开始。
/// 转接盒始终不崩溃、内部的条件不被破坏，每一次重新开始的投屏均正常开始，最后一次的画面逐字节一致。
///
/// 数据被改坏之后，端点可以结束投屏并关闭全部连接（采用加密的协议必然如此），也可能保持连接而此后无法
/// 正常工作；每一轮之后两侧重新开始，使下一轮的改坏与切断均作用于正在进行的投屏。
///
/// 各个参数的含义同 [`pair`]。在若干个一切随种子而定的仿真中各运行一次。
pub fn disturbed<P, C, B>(
    phone: impl Fn(IpAddr) -> P,
    car: impl Fn(IpAddr) -> C,
    boxed: impl Fn(IpAddr, IpAddr) -> B,
) where
    P: Hostable<Up = Control<PhoneCommand, PhoneEvent>>,
    C: Hostable<Up = Control<CarCommand, CarEvent>>,
    B: Hostable<Up = Control<Command, Event>>,
{
    let (garbled, cut) = (Cell::new(0), Cell::new(0));
    sweep(0..WORLDS, |seed| {
        let mut sim = Sim::harsh(seed);
        let (phone_at, car_at, box_at) = (
            Sim::nth_address(0),
            Sim::nth_address(1),
            Sim::nth_address(2),
        );
        let phone = sim.add_node("phone", phone(box_at));
        let car = sim.add_node("car", car(box_at));
        let boxed = sim.add_node("box", boxed(phone_at, car_at));
        let mut dice = Rng::new(seed);
        sim.command(boxed, Command::Start);
        sim.command(car, CarCommand::Arrive);
        settle(&mut sim, phone, [PhoneCommand::Join]);

        for round in 0..3 {
            // 改坏此刻送往转接盒的各条连接上的数据，两侧正常活动。
            for link in sim.links() {
                let toward = if link.initiator == boxed.id() {
                    End::Initiator
                } else {
                    End::Acceptor
                };
                sim.garble(link.id, toward, GARBLED);
            }
            sim.command(phone, PhoneCommand::Configure(SETS.to_vec()));
            for (keyframe, kind) in [(true, 0x65), (false, 0x41), (false, 0x41)] {
                let data = picture(kind, 500 + 100 * round);
                sim.command(phone, PhoneCommand::Picture { keyframe, data });
            }
            sim.command(phone, PhoneCommand::SoundStart);
            sim.command(phone, PhoneCommand::Sound(vec![round as u8; 64]));
            sim.command(phone, PhoneCommand::SoundStop);
            for input in stimuli() {
                sim.command(car, input);
            }
            settle(&mut sim, car, [CarCommand::Speak(VOICE.to_vec())]);
            restart(&mut sim, phone, car, boxed);

            // 投屏正在进行、连接未被改坏时，可能切断其中一条连接。
            if dice.below(2) == 0 {
                let links = sim.links();
                assert!(!links.is_empty(), "投屏正在进行时应当有连接");
                sim.reset_link(links[dice.below(links.len() as u64) as usize].id);
                cut.set(cut.get() + 1);
                sim.run_for(SETTLE);
                restart(&mut sim, phone, car, boxed);
            }
        }
        let damaged = sim
            .trace()
            .of(boxed.id())
            .filter(|entry| matches!(entry.step, Step::Garbled { .. }))
            .count();
        garbled.set(garbled.get() + damaged);

        sim.take_events(car);
        let key = keyframe();
        let show = PhoneCommand::Picture {
            keyframe: true,
            data: key.clone(),
        };
        settle(
            &mut sim,
            phone,
            [PhoneCommand::Configure(SETS.to_vec()), show],
        );
        assert_eq!(
            pictures(&sim.take_events(car)),
            [(true, with_sets(&key))],
            "重新开始的投屏中画面应当逐字节一致"
        );
    });
    assert!(garbled.get() > 0, "这几次运行中没有任何数据被改坏");
    assert!(cut.get() > 0, "这几次运行中没有任何连接被切断");
}
