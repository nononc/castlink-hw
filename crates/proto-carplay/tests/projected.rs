//! 扮演车机的会话状态机与虚拟 iPhone 在仿真中完成整个过程。会话层由用例扮演：收到报告的能力之后下达计划。

mod support;

use std::time::Duration;

use box_model::audio::{AudioFrame, Lane, MicrophoneAudio};
use box_model::capability::Plan;
use box_model::display::Appearance;
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input, Key, Phase, Point, Ratio, Touch};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig};
use box_sim::{sweep, End, Node, Sim};
use box_types::datagram::Datagrams;
use box_types::stream::Streams;
use box_types::{Beside, Both, Instant, Passthrough, Stack, Strict};
use bytes::Bytes;
use proto_carplay::audio;
use proto_carplay::hid::Device;
use proto_carplay::modes::{self, Entity};
use proto_carplay::pairing::Phones;
use proto_carplay::phone::{Command, Event, Manner, Phone, Sound, FEEDBACK};
use proto_carplay::plist::Value;
use proto_carplay::receiver::{Receiver, ALIVE, QUIET_LIMIT, TENURE};
use proto_carplay::streams::Kind;
use proto_carplay::timing::Stamp;
use support::{
    accessory, annex_b, avc_record, capabilities, counting, force_keyframe, knowing,
    length_prefixed, night_mode, owner, passenger, plan, plan_of, settings, sounding_plan, Shelf,
    EPOCH, IDR, PPS, SLICE, SPEECH, SPS,
};

/// 转接盒：扮演车机的状态机，下方是仿真的连接与数据报，配对记录保存在内存中。
type Boxed = Strict<Stack<Beside<Passthrough<Both<Streams, Datagrams>>, Shelf>, Receiver>>;
type Handset = Strict<Phone>;

/// 每一阶段之后仿真运行的时长：链路状况最差时该阶段也能完成。
const SETTLE: Duration = Duration::from_secs(10);
/// 手机的时钟比转接盒的时钟快的时长。
const AHEAD: Duration = Duration::from_secs(5);

struct Scene {
    sim: Sim,
    boxed: Node<Boxed>,
    phone: Node<Handset>,
}

fn scene(mut sim: Sim, phones: Phones, manner: Manner) -> Scene {
    let lower = Beside::new(Passthrough::new(), Shelf::default());
    let receiver = Receiver::new(settings(), phones);
    let boxed = sim.add_node("box", Strict::new(Stack::new(lower, receiver)));
    let address = sim.address(boxed.id());
    let phone = sim.add_node("phone", Strict::new(Phone::new(address, manner)));
    Scene { sim, boxed, phone }
}

/// 车主的手机，已与该转接盒配对。它的时钟比转接盒的快。
fn known() -> Manner {
    Manner {
        epoch: Stamp(EPOCH.0 + Stamp::after(AHEAD).0),
        ..support::known()
    }
}

/// 车主的手机，尚未与该转接盒配对。
fn stranger() -> Manner {
    Manner {
        accessory: None,
        ..known()
    }
}

/// 手机在该阶段中观察到的事件，配件在事件连接上发来的命令单独给出。
fn seen(scene: &mut Scene) -> (Vec<Event>, Vec<Value>) {
    let mut commands = Vec::new();
    let mut others = Vec::new();
    for event in scene.sim.take_events(scene.phone) {
        match event {
            Event::Commanded(command) => commands.push(command),
            other => others.push(other),
        }
    }
    (others, commands)
}

/// 手机接入，会话收到能力之后下达计划，直至连通。
fn joined(scene: &mut Scene, plan: &Plan) {
    scene.sim.command(scene.phone, Command::Dial);
    scene.sim.run_for(SETTLE);
    let offered = scene.sim.take_events(scene.boxed);
    assert!(
        matches!(offered.as_slice(), [SourceNotice::Offer(_)]),
        "{offered:?}"
    );
    scene
        .sim
        .command(scene.boxed, SourceRequest::Start(plan.clone()));
    scene.sim.run_for(SETTLE);
}

/// 已配对的车主手机按给定计划连通之后的场景。转接盒同时有乘客手机的配对记录。
fn linked(sim: Sim, plan: &Plan) -> Scene {
    let mut scene = scene(sim, knowing(&[owner(), passenger()]), known());
    joined(&mut scene, plan);
    let (events, commands) = seen(&mut scene);
    assert_eq!(
        events,
        [Event::Informed(capabilities(plan)), Event::Linked],
        "先取得能力表，再连通"
    );
    assert_eq!(
        commands,
        [night_mode(false), force_keyframe(), force_keyframe()],
        "事件连接开头发送昼夜模式；画面连接建立之后始终没有画面，转接盒请求了两次关键帧"
    );
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    scene
}

/// 转接盒在该阶段中向上层报告的内容。
fn contents(scene: &mut Scene) -> Vec<Content> {
    let content = |notice| match notice {
        SourceNotice::Content(content) => content,
        other => panic!("不是内容：{other:?}"),
    };
    let notices = scene.sim.take_events(scene.boxed);
    notices.into_iter().map(content).collect()
}

/// 向上层交付的画面：是否为关键帧，以及其字节。不应有其他内容。
fn pictures(contents: Vec<Content>) -> Vec<(bool, Bytes)> {
    let picture = |content| match content {
        Content::Video(frame) => (frame.keyframe, frame.data),
        other => panic!("不是画面：{other:?}"),
    };
    contents.into_iter().map(picture).collect()
}

fn feedback(scene: &mut Scene, feedback: Feedback) {
    scene
        .sim
        .command(scene.boxed, SourceRequest::Feedback(feedback));
}

#[test]
fn a_phone_paired_before_dials_in_and_is_told_the_planned_screen() {
    let scene = linked(Sim::new(1), &plan());

    assert_eq!(
        scene.sim.census().links,
        3,
        "控制、事件、画面三条连接均保持"
    );
}

#[test]
fn a_phone_never_paired_pairs_first_and_is_known_the_next_time() {
    let mut first = scene(Sim::new(1), Phones::new(), stranger());
    joined(&mut first, &plan());

    let (events, _) = seen(&mut first);
    assert_eq!(
        events,
        [
            Event::Paired(accessory().public()),
            Event::Informed(capabilities(&plan())),
            Event::Linked
        ]
    );
    let kept = first.sim.machine(first.boxed).inner().lower().right();
    let kept = kept.left().kept().cloned().expect("配对记录已交给下层保存");
    assert_eq!(kept, knowing(&[owner()]));

    // 该手机挂断之后再次接入：它保存了配件的公钥，不再配对。
    first.sim.command(first.phone, Command::HangUp);
    first.sim.run_for(SETTLE);
    first.sim.take_events(first.phone);
    first.sim.take_events(first.boxed);
    joined(&mut first, &plan());
    let (events, _) = seen(&mut first);
    assert_eq!(
        events,
        [Event::Informed(capabilities(&plan())), Event::Linked]
    );

    // 下一次：转接盒持有已保存的记录，手机保存了配件的公钥，无需再次配对。
    let mut next = scene(Sim::new(2), kept, known());
    joined(&mut next, &plan());
    let (events, _) = seen(&mut next);
    assert_eq!(
        events,
        [Event::Informed(capabilities(&plan())), Event::Linked]
    );
}

#[test]
fn a_phone_with_the_wrong_pin_is_turned_away_and_nothing_is_kept() {
    let mistaken = Manner {
        pin: "0000".to_string(),
        ..stranger()
    };
    let mut scene = scene(Sim::new(1), Phones::new(), mistaken);

    scene.sim.command(scene.phone, Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(seen(&mut scene), (vec![Event::Ended], vec![]));
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    let shelf = scene.sim.machine(scene.boxed).inner().lower().right();
    assert_eq!(shelf.left().kept(), None);
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn a_second_phone_takes_the_projection_over_only_once_the_first_has_gone_quiet() {
    let mut scene = linked(Sim::new(1), &plan());
    let riding = Manner {
        identity: passenger(),
        seed: counting(0x90),
        ..known()
    };
    let address = scene.sim.address(scene.boxed.id());
    let other = Strict::new(Phone::new(address, riding));
    let other = scene.sim.add_node("passenger", other);
    let met = |scene: &mut Scene| -> Vec<Event> {
        let events = scene.sim.take_events(other);
        let plain = |event: &Event| !matches!(event, Event::Commanded(_));
        events.into_iter().filter(plain).collect()
    };

    // 车主的手机连通期间按时有字节到达：乘客的手机通过验证之后被关闭，投屏不受影响。
    scene.sim.command(other, Command::Dial);
    scene.sim.run_for(SETTLE);
    assert_eq!(met(&mut scene), [Event::Ended]);
    assert_eq!(seen(&mut scene).0, []);
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.census().links, 3);

    // 车主的手机的各条连接停滞而并未关闭，满 `ALIVE` 没有字节到达：乘客的手机取代它。
    let owner = scene.phone.id();
    let links = scene.sim.links();
    for link in links.iter().filter(|link| link.initiator == owner) {
        scene.sim.stall(link.id, End::Acceptor);
    }
    scene.sim.run_for(ALIVE);
    scene.sim.command(other, Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(seen(&mut scene).0, [Event::Ended]);
    assert_eq!(
        met(&mut scene),
        [Event::Informed(capabilities(&plan())), Event::Linked]
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [],
        "不视为结束，也不再报告能力"
    );
    assert_eq!(scene.sim.census().links, 3);
}

#[test]
fn two_phones_that_both_keep_coming_back_change_places_only_now_and_then() {
    // 会话不下达计划：两部手机的呼叫都在等待计划，其间没有字节到达。
    let mut scene = scene(Sim::new(1), knowing(&[owner(), passenger()]), known());
    let riding = Manner {
        identity: passenger(),
        seed: counting(0x90),
        ..known()
    };
    let address = scene.sim.address(scene.boxed.id());
    let other = Strict::new(Phone::new(address, riding));
    let other = scene.sim.add_node("passenger", other);
    scene.sim.command(scene.phone, Command::Dial);
    scene.sim.command(other, Command::Dial);

    // 连接被关闭的手机随即重新接入：真实的手机即如此。
    let watched = Duration::from_secs(180);
    let step = Duration::from_millis(250);
    let (mut holder, mut changes, mut returns) = (None, 0, 0);
    for _ in 0..watched.as_millis() / step.as_millis() {
        scene.sim.run_for(step);
        for phone in [scene.phone, other] {
            if scene.sim.take_events(phone).contains(&Event::Ended) {
                scene.sim.command(phone, Command::Dial);
                returns += 1;
            }
        }
        // 配对记录中排在最后的是最近构成呼叫的手机。
        let shelf = scene.sim.machine(scene.boxed).inner().lower().right();
        let kept = shelf.left().kept();
        let latest = kept.and_then(|phones| phones.iter().last().map(|(id, _)| id.to_vec()));
        if latest != holder {
            holder = latest;
            changes += 1;
        }
    }

    // 先到的一部构成呼叫，另一部在 `ALIVE` 之后取代它，此后每隔 `TENURE` 更换一次。
    let swaps = watched.as_secs() / TENURE.as_secs();
    assert!(
        (swaps - 1..=swaps + 2).contains(&changes),
        "呼叫更换了 {changes} 次手机，配对记录随之保存了同样的次数"
    );
    // 被关闭的手机的下一次验证推迟开始，推迟的时长逐次加长至 30 秒：它重新接入的次数因此很少。
    assert!(
        (10..=30).contains(&returns),
        "其间被关闭的手机重新接入了 {returns} 次"
    );
}

#[test]
fn a_phone_that_leaves_as_soon_as_it_is_in_and_comes_straight_back_is_slowed_down() {
    let mut scene = scene(Sim::new(1), knowing(&[owner()]), known());
    scene.sim.command(scene.phone, Command::Dial);

    // 转接盒每次得知手机接入，手机随即挂断并再次接入：真实的手机得不到配件认证时即如此。
    let watched = Duration::from_secs(200);
    let step = Duration::from_millis(50);
    let mut calls = 0;
    for _ in 0..watched.as_millis() / step.as_millis() {
        scene.sim.run_for(step);
        let reported = scene.sim.take_events(scene.boxed);
        let offered = |notice: &&SourceNotice| matches!(notice, SourceNotice::Offer(_));
        if reported.iter().filter(offered).count() > 0 {
            calls += 1;
            scene.sim.command(scene.phone, Command::HangUp);
            scene.sim.command(scene.phone, Command::Dial);
        }
    }

    // 第一次之后，其后各次相隔 1、2、4、8、16 秒，此后每 30 秒一次。
    assert!(
        (10..=12).contains(&calls),
        "200 秒之内手机构成了 {calls} 次呼叫"
    );
}

#[test]
fn a_phone_that_stays_linked_with_nothing_to_show_is_kept() {
    let mut scene = linked(Sim::new(1), &plan());

    // 手机没有画面可送，只按时查询各路声音的近况：投屏不因此结束。
    scene.sim.run_for(QUIET_LIMIT * 4);

    assert_eq!(seen(&mut scene).0, []);
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.census().links, 3);
}

#[test]
fn a_phone_whose_connections_stall_without_closing_is_given_up() {
    let mut scene = linked(Sim::new(1), &plan());
    for link in scene.sim.links() {
        scene.sim.stall(link.id, End::Acceptor);
    }

    // 停滞之前最近的一次查询至多在 `FEEDBACK` 之前到达。
    let margin = Duration::from_secs(1);
    scene.sim.run_for(QUIET_LIMIT - FEEDBACK - margin);
    assert_eq!(scene.sim.take_events(scene.boxed), []);

    scene.sim.run_for(FEEDBACK + margin + margin);
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SourceNotice::Ended(EndReason::Timeout)]
    );
    assert_eq!(seen(&mut scene).0, [Event::Ended]);
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn pictures_reach_the_layer_above_from_the_keyframe_on() {
    let mut scene = linked(Sim::new(1), &plan());
    let show = |scene: &mut Scene, units: &[&[u8]]| {
        let picture = Bytes::from(length_prefixed(units));
        scene.sim.command(scene.phone, Command::Picture(picture));
    };

    let record = Bytes::from(avc_record(&[SPS], &[PPS]));
    scene.sim.command(scene.phone, Command::Configure(record));
    show(&mut scene, &[SLICE]);
    show(&mut scene, &[IDR]);
    show(&mut scene, &[SLICE]);
    scene.sim.run_for(SETTLE);

    let mut contents = contents(&mut scene);
    let config = Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: annex_b(&[SPS, PPS]).into(),
    });
    assert_eq!(contents.remove(0), config);
    assert_eq!(
        pictures(contents),
        [
            (true, Bytes::from(annex_b(&[IDR]))),
            (false, Bytes::from(annex_b(&[SLICE])))
        ],
        "关键帧之前的一帧不向上层交付"
    );
}

/// 一条命令的种类；输入设备的报告另给出所属的设备。
fn kind(command: &Value) -> (&str, Option<&str>) {
    let name = command.get("type").and_then(Value::as_str);
    let device = command.get("uuid").and_then(Value::as_str);
    (name.expect("命令有种类"), device)
}

#[test]
fn what_the_car_enters_reaches_the_phone_in_order() {
    let mut scene = linked(Sim::new(1), &plan());
    let corner = Point {
        x: Ratio(0),
        y: Ratio(0),
    };

    feedback(
        &mut scene,
        Feedback::Input(Input::Touch(Touch {
            pointer: 0,
            phase: Phase::Began,
            point: corner,
        })),
    );
    feedback(
        &mut scene,
        Feedback::Input(Input::Key {
            key: Key::Home,
            pressed: true,
        }),
    );
    feedback(&mut scene, Feedback::Appearance(Appearance::Night));
    scene.sim.run_for(SETTLE);

    let (events, commands) = seen(&mut scene);
    assert_eq!(events, []);
    let touch = Some(Device::Touch.uuid());
    let knob = Some(Device::Knob.uuid());
    assert_eq!(
        commands.iter().map(kind).collect::<Vec<_>>(),
        [
            ("hidSendReport", touch),
            ("hidSendReport", knob),
            ("hidSendReport", knob),
            ("setNightMode", None)
        ]
    );
    assert_eq!(commands.last(), Some(&night_mode(true)));
}

/// 通话声音：16 kHz 单声道，并请求车机的麦克风。
fn call() -> Sound {
    Sound {
        kind: Kind::Main,
        purpose: "telephony".to_string(),
        format: audio::Format {
            codec: audio::Codec::Pcm,
            sample_rate: SPEECH.sample_rate,
            channels: SPEECH.channels,
        },
        connection: 9,
        microphone: true,
    }
}

/// 第 `number` 段声音：四个采样，每个采样均为段号。给出线上的形式（高字节在前）与向上层交付的形式。
fn piece(number: u16) -> (Bytes, Bytes) {
    let wire = number.to_be_bytes().repeat(4);
    let heard = number.to_le_bytes().repeat(4);
    (wire.into(), heard.into())
}

fn play(scene: &mut Scene, number: u16) {
    let (samples, _) = piece(number);
    let play = Command::Play {
        kind: Kind::Main,
        samples,
        frames: 4,
    };
    scene.sim.command(scene.phone, play);
}

/// 转接盒在该阶段中向上层交付的声音，各段的段号；开始、停止与其他内容单独给出。
fn sounds(contents: Vec<Content>) -> (Vec<u16>, Vec<Content>) {
    let mut numbers = Vec::new();
    let mut others = Vec::new();
    for content in contents {
        match content {
            Content::Audio(AudioFrame { lane, data, .. }) => {
                assert_eq!(lane, Lane::Call);
                let number = u16::from_le_bytes([data[0], data[1]]);
                assert_eq!(data, piece(number).1, "每一段都完整");
                numbers.push(number);
            }
            other => others.push(other),
        }
    }
    (numbers, others)
}

fn started() -> Content {
    Content::AudioStart {
        lane: Lane::Call,
        format: SPEECH,
    }
}

fn microphone_opened() -> Content {
    Content::MicrophoneOpen { format: SPEECH }
}

#[test]
fn a_call_s_sound_goes_up_and_the_car_s_voice_comes_back() {
    let mut scene = linked(Sim::new(1), &sounding_plan());

    scene.sim.command(scene.phone, Command::OpenSound(call()));
    scene.sim.run_for(SETTLE);
    assert_eq!(seen(&mut scene).0, [Event::SoundOpened(Kind::Main)]);
    assert_eq!(contents(&mut scene), [microphone_opened()]);

    for number in 0..5 {
        play(&mut scene, number);
        scene.sim.run_for(Duration::from_millis(20));
    }
    let voice = MicrophoneAudio {
        data: Bytes::from_static(&[0x34, 0x12, 0xCD, 0xAB]),
        received: Instant::ORIGIN,
    };
    feedback(&mut scene, Feedback::Microphone(voice));
    scene.sim.run_for(SETTLE);

    let (numbers, others) = sounds(contents(&mut scene));
    assert_eq!(numbers, [0, 1, 2, 3, 4]);
    assert_eq!(others, [started()], "第一段之前报告该路开始");
    let heard = audio::Packet {
        timestamp: 0,
        payload: [0x12, 0x34, 0xAB, 0xCD][..].into(),
    };
    assert_eq!(seen(&mut scene).0, [Event::Voice(heard)]);

    scene
        .sim
        .command(scene.phone, Command::CloseSound(Kind::Main));
    scene.sim.run_for(SETTLE);
    assert_eq!(
        contents(&mut scene),
        [
            Content::AudioStop { lane: Lane::Call },
            Content::MicrophoneClose
        ]
    );
}

/// `/feedback` 的应答中第一路声音的一项。
fn first_heard<'a>(heard: &'a Value, key: &str) -> Option<&'a Value> {
    heard.get("streams")?.as_array()?.first()?.get(key)
}

#[test]
fn asked_how_the_sound_is_doing_the_box_answers_on_the_phone_s_clock() {
    let mut scene = linked(Sim::new(1), &sounding_plan());

    scene.sim.command(scene.phone, Command::AskFeedback);
    scene.sim.run_for(SETTLE);
    assert_eq!(seen(&mut scene).0, [Event::Heard(None)], "没有任何一路声音");

    scene.sim.command(scene.phone, Command::OpenSound(call()));
    scene.sim.run_for(SETTLE);
    play(&mut scene, 0);
    play(&mut scene, 1);
    scene.sim.run_for(SETTLE);
    let asked = scene.sim.now();
    scene.sim.command(scene.phone, Command::AskFeedback);
    scene.sim.run_for(SETTLE);

    let (events, _) = seen(&mut scene);
    let [Event::SoundOpened(Kind::Main), Event::Heard(Some(heard))] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(first_heard(heard, "type"), Some(&Value::integer(100)));
    assert_eq!(first_heard(heard, "sampleTime"), Some(&Value::integer(4)));
    // 时间同步之后：转接盒应答的时刻以手机的时钟为准，不以它自身的时钟为准。
    let stamp = first_heard(heard, "timestamp").and_then(Value::bits64);
    let stamp = stamp.expect("带有当前时刻");
    let on_the_phone = EPOCH.0 + Stamp::after(AHEAD + asked.since_origin()).0;
    let apart = stamp.abs_diff(on_the_phone);
    assert!(
        apart < Stamp::after(Duration::from_millis(100)).0,
        "相差 {apart}"
    );
}

#[test]
fn the_main_audio_is_taken_and_the_phone_takes_it_back() {
    let mut scene = linked(Sim::new(1), &sounding_plan());
    let output = |scene: &mut Scene, available| {
        let lane = Lane::Media;
        feedback(scene, Feedback::AudioOutput { lane, available });
        scene.sim.run_for(SETTLE);
    };
    let say = |scene: &mut Scene, owner| {
        let said = modes::modes_changed(owner, owner);
        scene.sim.command(scene.phone, Command::Say(said));
        scene.sim.run_for(SETTLE);
    };

    output(&mut scene, false);
    assert_eq!(seen(&mut scene).1, [modes::take_main_audio()]);

    say(&mut scene, Entity::Accessory);
    say(&mut scene, Entity::Phone);
    output(&mut scene, true);
    assert_eq!(
        seen(&mut scene),
        (vec![], vec![]),
        "手机自行收回之后，不再发送归还"
    );

    output(&mut scene, false);
    output(&mut scene, true);
    assert_eq!(
        seen(&mut scene).1,
        [modes::take_main_audio(), modes::untake_main_audio()]
    );
}

#[test]
fn the_phone_hanging_up_ends_the_projection_and_dialling_again_starts_another() {
    let mut scene = linked(Sim::new(1), &plan());

    scene.sim.command(scene.phone, Command::HangUp);
    scene.sim.run_for(SETTLE);

    assert_eq!(seen(&mut scene).0, [Event::Ended]);
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );
    assert_eq!(scene.sim.census().links, 0);

    joined(&mut scene, &plan());
    assert_eq!(
        seen(&mut scene).0,
        [Event::Informed(capabilities(&plan())), Event::Linked]
    );
}

#[test]
fn the_layer_above_stopping_lets_the_phone_go() {
    let mut scene = linked(Sim::new(1), &plan());

    scene
        .sim
        .command(scene.boxed, SourceRequest::Stop(EndReason::Requested));
    scene.sim.run_for(SETTLE);

    assert_eq!(seen(&mut scene).0, [Event::Ended]);
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    assert_eq!(scene.sim.census().links, 0);
}

#[test]
fn a_changed_plan_sends_the_phone_away_and_shows_it_the_new_screen_when_it_returns() {
    let mut scene = linked(Sim::new(1), &plan());
    let smaller = plan_of(
        Codec::H264,
        Size {
            width: 800,
            height: 480,
        },
    );

    scene
        .sim
        .command(scene.boxed, SourceRequest::Start(smaller.clone()));
    scene.sim.run_for(Duration::from_secs(1));
    assert_eq!(seen(&mut scene).0, [Event::Ended]);

    scene.sim.command(scene.phone, Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(
        seen(&mut scene).0,
        [Event::Informed(capabilities(&smaller)), Event::Linked]
    );
    assert_eq!(
        scene.sim.take_events(scene.boxed),
        [],
        "不视为结束，也不再报告能力"
    );
}

#[test]
fn in_harsh_worlds_a_phone_pairs_links_and_its_pictures_arrive_in_order() {
    sweep(0..40, |seed| {
        let mut scene = scene(Sim::harsh(seed), Phones::new(), stranger());
        joined(&mut scene, &plan());
        let (events, commands) = seen(&mut scene);
        assert_eq!(events.last(), Some(&Event::Linked), "{events:?}");
        assert_eq!(commands.first(), Some(&night_mode(false)));
        let asked = commands.get(1..).unwrap_or_default();
        assert!(asked.iter().all(|asked| *asked == force_keyframe()));

        let record = Bytes::from(avc_record(&[SPS], &[PPS]));
        scene.sim.command(scene.phone, Command::Configure(record));
        // 每一帧中写有它的序号；第 0 帧是关键帧。
        let unit = |number: u8| [if number == 0 { IDR[0] } else { SLICE[0] }, number];
        for number in 0..30 {
            let picture = Bytes::from(length_prefixed(&[&unit(number)]));
            scene.sim.command(scene.phone, Command::Picture(picture));
            scene.sim.run_for(Duration::from_millis(33));
        }
        scene.sim.run_for(SETTLE);

        let mut contents = contents(&mut scene);
        assert!(matches!(contents.remove(0), Content::VideoConfig(_)));
        let expected: Vec<(bool, Bytes)> = (0..30)
            .map(|number| (number == 0, Bytes::from(annex_b(&[&unit(number)]))))
            .collect();
        assert_eq!(pictures(contents), expected);
    });
}

#[test]
fn in_harsh_worlds_sound_goes_up_whole_and_in_order_after_its_start() {
    sweep(0..40, |seed| {
        let mut scene = linked_roughly(seed);
        scene.sim.command(scene.phone, Command::OpenSound(call()));
        scene.sim.run_for(SETTLE);
        assert_eq!(contents(&mut scene), [microphone_opened()]);

        for number in 0..200 {
            play(&mut scene, number);
            scene.sim.run_for(Duration::from_millis(20));
        }
        scene
            .sim
            .command(scene.phone, Command::CloseSound(Kind::Main));
        scene.sim.run_for(SETTLE);

        let mut contents = contents(&mut scene);
        assert_eq!(contents.first(), Some(&started()));
        assert_eq!(contents.pop(), Some(Content::MicrophoneClose));
        assert_eq!(
            contents.pop(),
            Some(Content::AudioStop { lane: Lane::Call })
        );
        // 数据报可能丢失、重复、乱序：向上层交付的每一段都完整，段号只增不减。
        let (numbers, others) = sounds(contents);
        assert_eq!(others, [started()]);
        assert!(
            numbers.windows(2).all(|pair| pair[0] < pair[1]),
            "{numbers:?}"
        );
        assert!(numbers.len() > 100, "只到达 {} 段", numbers.len());
    });
}

/// 链路状况随种子而定的仿真中，已配对的车主手机按有声音的计划连通之后的场景。
fn linked_roughly(seed: u64) -> Scene {
    let mut scene = scene(Sim::harsh(seed), knowing(&[owner()]), known());
    joined(&mut scene, &sounding_plan());
    let (events, _) = seen(&mut scene);
    assert_eq!(events.last(), Some(&Event::Linked), "{events:?}");
    assert_eq!(scene.sim.take_events(scene.boxed), []);
    scene
}

#[test]
fn in_harsh_worlds_the_car_s_voice_reaches_the_phone_whole() {
    sweep(0..40, |seed| {
        let mut scene = linked_roughly(seed);
        scene.sim.command(scene.phone, Command::OpenSound(call()));
        scene.sim.run_for(SETTLE);
        seen(&mut scene);

        for number in 0..200u16 {
            let voice = MicrophoneAudio {
                data: Bytes::from(number.to_le_bytes().repeat(4)),
                received: Instant::ORIGIN,
            };
            feedback(&mut scene, Feedback::Microphone(voice));
            scene.sim.run_for(Duration::from_millis(20));
        }
        scene.sim.run_for(SETTLE);

        // 每一包四个采样，时间戳是此前的采样数：由时间戳可知是第几包。
        let (events, _) = seen(&mut scene);
        let mut numbers = Vec::new();
        for event in events {
            let Event::Voice(packet) = event else {
                panic!("不是麦克风的声音：{event:?}");
            };
            let number = u16::try_from(packet.timestamp / 4).expect("两百包以内");
            assert_eq!(packet.payload, number.to_be_bytes().repeat(4));
            numbers.push(number);
        }
        assert!(numbers.len() > 100, "只到达 {} 包", numbers.len());
        let mut sorted = numbers.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert!(sorted.len() > 100, "不重复的只有 {} 包", sorted.len());
    });
}
