//! 内部条件的核对：投屏经过的各个状态满足这些条件，条件被破坏时能够发现。

use box_model::audio::PerLane;
use box_model::capability::VideoPlan;
use box_model::input::InputKinds;
use box_model::video::Size;
use box_types::Top;
use bytes::Bytes;

use super::call::{self, Picture, Sound, Uplink};
use super::desk::Link;
use super::*;
use crate::audio;
use crate::control::Control;
use crate::hid::CONTACTS;
use crate::keyframes::Chaser;
use crate::pairing::Shared;

const CALL: ConnId = ConnId(1);
const EVENT: ConnId = ConnId(2);
const VIEW: ConnId = ConnId(3);

/// 刚构造的状态机；在三个端口上监听的要求已被取走。
fn idle() -> Receiver {
    let settings = Settings {
        name: String::from("box"),
        device_id: String::from("02:00:5E:10:00:02"),
        identity: Identity::new(b"accessory", [0x20; 32]),
        pin: String::from("3939"),
        seed: [5; 32],
        width_mm: 200,
        right_hand_drive: false,
        epoch: Stamp(0),
    };
    let mut receiver = Receiver::new(settings, Phones::new());
    receiver.outputs.clear();
    receiver
}

fn plan(width: u16) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size { width, height: 720 },
            frame_rate: 30,
        }),
        audio: PerLane::default(),
        microphone: Vec::new(),
        inputs: InputKinds::default(),
    }
}

/// 手机的地址。
fn phone() -> SocketAddr {
    SocketAddr::new(core::net::Ipv4Addr::new(192, 168, 50, 7).into(), 49_152)
}

fn admit(receiver: &mut Receiver, port: u16, conn: ConnId) -> Option<ConnId> {
    let greeting = Greeting {
        night: false,
        main_audio_taken: receiver.hold.taken(),
    };
    receiver
        .desk
        .admit(port, conn, phone(), Instant::ORIGIN, greeting)
}

fn link(id: ConnId) -> Link {
    Link {
        id,
        from: phone(),
        control: Control::new(),
        outbox: Segments::new(),
        held: None,
    }
}

/// 有呼叫、会话尚未下达计划的状态机。
fn calling() -> Receiver {
    let mut receiver = idle();
    assert_eq!(admit(&mut receiver, CONTROL, CALL), None);
    let verified = Verified {
        shared: Shared::of([7; 32]),
        phone: Vec::from(*b"phone"),
    };
    receiver.promote(Instant::ORIGIN, CALL, verified);
    receiver.outputs.clear();
    receiver
}

/// 有呼叫正在投屏、事件端口与画面端口均已建立连接的状态机。
fn projecting() -> Receiver {
    let mut receiver = calling();
    receiver.start(Instant::ORIGIN, &plan(1280));
    let call = receiver.desk.call.as_mut().expect("有呼叫");
    call.screen = Some(Picture {
        connection: 9,
        codec: Codec::H264,
        viewing: None,
    });
    receiver.expecting = None;
    assert_eq!(admit(&mut receiver, EVENTS, EVENT), None);
    assert_eq!(admit(&mut receiver, SCREEN, VIEW), None);
    receiver
}

/// 计划变更、正在等待手机重新接入的状态机。
fn returning() -> Receiver {
    let mut receiver = projecting();
    receiver.start(Instant::ORIGIN, &plan(800));
    receiver.outputs.clear();
    receiver
}

fn broken(mut receiver: Receiver, change: impl FnOnce(&mut Receiver)) -> Result<(), String> {
    change(&mut receiver);
    receiver.check()
}

fn call_of(receiver: &mut Receiver) -> &mut Call {
    receiver.desk.call.as_mut().expect("有呼叫")
}

#[test]
fn the_states_a_projection_passes_through_satisfy_the_check() {
    let mut waiting = calling();
    call_of(&mut waiting).held = Some(Asked::Info);
    let mut crowded = projecting();
    for conn in 10..10 + MOST_UNVERIFIED as u32 {
        assert_eq!(admit(&mut crowded, CONTROL, ConnId(conn)), None);
    }

    for sound in [
        idle(),
        calling(),
        waiting,
        projecting(),
        crowded,
        returning(),
    ] {
        assert_eq!(sound.check(), Ok(()));
    }
}

#[test]
fn more_unverified_connections_than_allowed_do_not_pass() {
    let crowded = broken(projecting(), |receiver| {
        let more = (10..=10 + MOST_UNVERIFIED as u32).map(|conn| link(ConnId(conn)));
        receiver.desk.links.extend(more);
    });

    assert_eq!(crowded, Err(String::from("未通过验证的控制连接超过了上限")));
}

#[test]
fn more_attestations_admitted_or_waiting_than_allowed_do_not_pass() {
    let admitted = broken(idle(), |receiver| {
        let times = (0..=MOST_ATTESTS).map(|_| Instant::ORIGIN);
        receiver.attests.extend(times);
    });
    assert_eq!(
        admitted,
        Err(String::from("记录的受理配件认证的时刻超过了上限"))
    );

    let waiting = |count: usize| {
        broken(idle(), |receiver| {
            let attesting = (0..count).map(|_| Attesting {
                conn: ConnId(9),
                certificate: None,
            });
            receiver.attesting.extend(attesting);
        })
    };
    assert_eq!(waiting(MOST_ATTESTING), Ok(()));
    assert_eq!(
        waiting(MOST_ATTESTING + 1),
        Err(String::from("等待配件身份答复的认证超过了上限"))
    );
}

#[test]
fn a_call_whose_control_connection_is_not_kept_does_not_pass() {
    assert_eq!(
        broken(projecting(), |receiver| receiver.desk.links.clear()),
        Err(String::from("当前呼叫的控制连接不在已建立的连接之中"))
    );
}

#[test]
fn a_connection_kept_in_two_places_does_not_pass() {
    let twice = Err(String::from("同一条连接被记录了两次"));
    let in_two_links = broken(projecting(), |receiver| {
        admit(receiver, CONTROL, CALL);
    });
    let link_and_events = broken(projecting(), |receiver| {
        admit(receiver, EVENTS, CALL);
    });
    let events_and_screen = broken(projecting(), |receiver| {
        admit(receiver, SCREEN, EVENT);
    });

    for kept in [in_two_links, link_and_events, events_and_screen] {
        assert_eq!(kept, twice);
    }
}

/// 验证第 1 步的一项计算。
fn respond() -> Box<Work> {
    Box::new(Work::Respond {
        secret: [1; 32],
        phone: [2; 32],
        identity: Identity::new(b"accessory", [0x20; 32]),
    })
}

fn leaver(last: u8) -> Leaver {
    Leaver {
        address: core::net::Ipv4Addr::new(192, 168, 50, last).into(),
        brief: 1,
        until: Instant::ORIGIN,
    }
}

#[test]
fn verifications_put_off_in_a_way_nothing_accounts_for_do_not_pass() {
    let gone = Gone {
        address: phone().ip(),
        since: Instant::ORIGIN,
        blamed: true,
    };
    assert_eq!(
        broken(idle(), |receiver| receiver.gone = Some(gone)),
        Err(String::from("结束的呼叫尚未计入推迟验证的各个地址"))
    );

    let mut full = idle();
    full.leavers.extend((0..MOST_LEAVERS as u8).map(leaver));
    assert_eq!(full.check(), Ok(()));
    assert_eq!(
        broken(full, |receiver| receiver.leavers.push(leaver(200))),
        Err(String::from("记录的推迟验证的地址超过了上限"))
    );

    let twice =
        |receiver: &mut Receiver| receiver.leavers.extend([leaver(7), leaver(9), leaver(7)]);
    assert_eq!(
        broken(idle(), twice),
        Err(String::from("同一个地址被记录了两次"))
    );

    // 一条连接上有被推迟的验证：来自该地址的验证约定了开始的时刻时符合条件，没有约定时不符合。
    let mut holding = idle();
    assert_eq!(admit(&mut holding, CONTROL, CALL), None);
    holding.desk.links[0].held = Some(respond());
    holding.leavers.push(leaver(7));
    assert_eq!(holding.check(), Ok(()));
    assert_eq!(
        broken(holding, |receiver| receiver.leavers.clear()),
        Err(String::from("有验证被推迟，却没有约定开始的时刻"))
    );

    let on_the_call = |receiver: &mut Receiver| {
        receiver.leavers.push(leaver(7));
        receiver.desk.links[0].held = Some(respond());
    };
    assert_eq!(
        broken(calling(), on_the_call),
        Err(String::from("当前呼叫的控制连接上有被推迟的验证"))
    );
}

#[test]
fn a_plan_or_a_wait_that_nothing_accounts_for_does_not_pass() {
    assert_eq!(
        broken(returning(), |receiver| receiver.returning = None),
        Err(String::from("有计划，却没有呼叫，也不在等待手机重新接入"))
    );
    assert_eq!(
        broken(returning(), |receiver| receiver.profile = None),
        Err(String::from("没有计划，却在等待手机重新接入"))
    );
    for with_plan in [calling(), projecting()] {
        let away = Away {
            since: Instant::ORIGIN,
            owner: Vec::from(*b"phone"),
        };
        assert_eq!(
            broken(with_plan, |receiver| receiver.returning = Some(away)),
            Err(String::from("有呼叫，却仍在等待手机重新接入"))
        );
    }
}

#[test]
fn a_wait_for_the_screen_stream_that_nothing_accounts_for_does_not_pass() {
    let unready = Err(String::from("呼叫与计划并未齐备，却在等待手机打开画面流"));
    let expect = |receiver: &mut Receiver| receiver.expecting = Some(Instant::ORIGIN);

    assert_eq!(broken(idle(), expect), unready);
    assert_eq!(broken(calling(), expect), unready);
    assert_eq!(
        broken(projecting(), expect),
        Err(String::from("画面流已经打开，却仍在等待手机打开画面流"))
    );
    let mut planned = calling();
    planned.start(Instant::ORIGIN, &plan(1280));
    assert_eq!(planned.expecting, Some(Instant::ORIGIN));
    assert_eq!(planned.check(), Ok(()));
}

#[test]
fn a_request_held_after_the_plan_or_a_screen_open_before_it_does_not_pass() {
    assert_eq!(
        broken(projecting(), |receiver| {
            call_of(receiver).held = Some(Asked::Info);
        }),
        Err(String::from("计划已经下达，却仍有请求在等待计划"))
    );
    assert_eq!(
        broken(projecting(), |receiver| receiver.profile = None),
        Err(String::from("没有计划，却打开了画面流"))
    );
}

#[test]
fn words_owed_to_the_phone_while_an_event_connection_is_up_do_not_pass() {
    let owed = Err(String::from("有事件连接，却仍有待发送的内容"));
    let keyframe = broken(projecting(), |receiver| {
        call_of(receiver).keyframe_owed = true;
    });
    let lift = broken(projecting(), |receiver| {
        call_of(receiver).lifted = Some([0; 6 * CONTACTS]);
    });
    let unconnected = broken(calling(), |receiver| {
        call_of(receiver).keyframe_owed = true;
        call_of(receiver).lifted = Some([0; 6 * CONTACTS]);
    });

    assert_eq!(keyframe, owed);
    assert_eq!(lift, owed);
    assert_eq!(unconnected, Ok(()));
}

#[test]
fn a_keyframe_chaser_whose_own_rules_are_broken_does_not_pass() {
    let chased = broken(projecting(), |receiver| {
        call_of(receiver).chaser = Chaser::broken();
    });

    assert_eq!(
        chased,
        Err(String::from(
            "已请求的关键帧尚未到达，却另有一次被推迟的请求"
        ))
    );
}

/// 手机已打开的一路主声音流，对应媒体声音。
fn main_sound(forwarded: bool) -> Sound {
    let format = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    Sound {
        kind: Kind::Main,
        lane: Lane::Media,
        connection: 1,
        wire: audio::Format {
            codec: audio::Codec::Pcm,
            sample_rate: format.sample_rate,
            channels: format.channels,
        },
        forward: forwarded.then_some(format),
        decoder: None,
        receiver: audio::Receiver::new(b"shared", 1),
        heard: None,
        refused: false,
    }
}

#[test]
fn a_lane_that_sounds_without_a_stream_to_match_does_not_pass() {
    let unmatched = Err(String::from("正在出声的一路声音没有对应的流"));
    let sounding = |receiver: &mut Receiver, lane: Lane, sound: Option<Sound>| {
        let call = call_of(receiver);
        *call.sounding.get_mut(lane) = Some(Kind::Main);
        call.sounds.extend(sound);
    };

    let matched = broken(projecting(), |receiver| {
        sounding(receiver, Lane::Media, Some(main_sound(true)));
    });
    let no_stream = broken(projecting(), |receiver| {
        sounding(receiver, Lane::Media, None);
    });
    let another_lane = broken(projecting(), |receiver| {
        sounding(receiver, Lane::Guidance, Some(main_sound(true)));
    });
    let not_passed_on = broken(projecting(), |receiver| {
        sounding(receiver, Lane::Media, Some(main_sound(false)));
    });
    let twice = broken(projecting(), |receiver| {
        let sounds = &mut call_of(receiver).sounds;
        sounds.extend([main_sound(true), main_sound(true)]);
    });

    assert_eq!(matched, Ok(()));
    for refused in [no_stream, another_lane, not_passed_on, twice] {
        assert_eq!(refused, unmatched);
    }
}

#[test]
fn a_microphone_that_does_not_match_what_was_told_or_has_no_stream_does_not_pass() {
    let unmatched = Err(String::from(
        "麦克风的请求状态与上层已知的状态或已打开的流不一致",
    ));
    let speech = Format {
        sample_rate: 16_000,
        channels: 1,
    };
    let uplink = || Uplink {
        kind: Kind::Main,
        to: phone(),
        format: speech,
        sender: audio::Sender::microphone(b"shared", 1),
        coding: None,
        packing: None,
        sent: false,
    };

    let matched = broken(projecting(), |receiver| {
        let call = call_of(receiver);
        call.sounds.push(main_sound(false));
        call.uplink = Some(uplink());
        call.listening = Some(speech);
    });
    let untold = broken(projecting(), |receiver| {
        let call = call_of(receiver);
        call.sounds.push(main_sound(false));
        call.uplink = Some(uplink());
    });
    let told_too_much = broken(projecting(), |receiver| {
        call_of(receiver).listening = Some(speech);
    });
    let without_stream = broken(projecting(), |receiver| {
        let call = call_of(receiver);
        call.uplink = Some(uplink());
        call.listening = Some(speech);
    });
    let told_another_format = broken(projecting(), |receiver| {
        let call = call_of(receiver);
        call.sounds.push(main_sound(false));
        call.uplink = Some(uplink());
        call.listening = Some(Format {
            sample_rate: 24_000,
            channels: 1,
        });
    });
    // 该路上的请求记为未获接受，却有麦克风的去向。
    let served_though_refused = broken(projecting(), |receiver| {
        let call = call_of(receiver);
        call.sounds.push(Sound {
            refused: true,
            ..main_sound(false)
        });
        call.uplink = Some(uplink());
        call.listening = Some(speech);
    });
    // 请求未获接受而没有去向：符合。
    let only_refused = broken(projecting(), |receiver| {
        call_of(receiver).sounds.push(Sound {
            refused: true,
            ..main_sound(false)
        });
    });

    assert_eq!((matched, only_refused), (Ok(()), Ok(())));
    let broken = [
        untold,
        told_too_much,
        without_stream,
        told_another_format,
        served_though_refused,
    ];
    for refused in broken {
        assert_eq!(refused, unmatched);
    }
}

#[test]
fn a_decoder_or_an_encoder_that_does_not_match_the_format_the_phone_named_does_not_pass() {
    let unmatched = Err(String::from(
        "声音的解码器或麦克风的编码器与手机指定的格式不一致",
    ));
    let speech = Format {
        sample_rate: 16_000,
        channels: 1,
    };
    // 手机以 Opus 打开的一路通话声音；`forwarded` 指出它是否向上层交付，`decoded` 指出它是否有解码器。
    let compressed = |forwarded: bool, decoded: bool| Sound {
        lane: Lane::Call,
        wire: audio::Format {
            codec: audio::Codec::Opus,
            sample_rate: 24_000,
            channels: 1,
        },
        forward: forwarded.then_some(speech),
        decoder: decoded.then(|| audio_coding::Decoder::new(16_000, 1).expect("有解码器")),
        ..main_sound(false)
    };
    let coding = || call::Coding::new(speech, 24_000).expect("有编码器");
    // 手机在主声音流上请求麦克风的声音，`coding` 是编码的一侧。
    let asking = |receiver: &mut Receiver, sound: Sound, coding: Option<call::Coding>| {
        let call = call_of(receiver);
        call.sounds.push(sound);
        call.listening = Some(speech);
        call.uplink = Some(Uplink {
            kind: Kind::Main,
            to: phone(),
            format: speech,
            sender: audio::Sender::microphone(b"shared", 1),
            coding,
            packing: None,
            sent: false,
        });
    };

    let decoding = broken(projecting(), |receiver| {
        call_of(receiver).sounds.push(compressed(true, true));
    });
    let not_passed_on = broken(projecting(), |receiver| {
        call_of(receiver).sounds.push(compressed(false, false));
    });
    let coded = broken(projecting(), |receiver| {
        asking(receiver, compressed(true, true), Some(coding()));
    });
    let plain = broken(projecting(), |receiver| {
        asking(receiver, main_sound(false), None);
    });
    let short = broken(projecting(), |receiver| {
        let mut coding = coding();
        coding.pending.resize(638, 0);
        asking(receiver, compressed(true, true), Some(coding));
    });
    // 一包没有采样帧、或超出一包载荷的上限时不分包。
    assert!(call::Packing::new(speech, 0).is_none());
    assert!(call::Packing::new(speech, 32_000).is_some());
    assert!(call::Packing::new(speech, 32_001).is_none());
    // 未压缩的麦克风声音按每包 4 个采样帧分包，`kept` 是留待下一段的字节数。
    let packing = |kept: usize| {
        let mut packing = call::Packing::new(speech, 4).expect("一包没有超出上限");
        packing.pending.resize(kept, 0);
        packing
    };
    let packed = broken(projecting(), |receiver| {
        asking(receiver, main_sound(false), None);
        let uplink = call_of(receiver).uplink.as_mut().expect("有麦克风的去向");
        uplink.packing = Some(packing(6));
    });
    assert_eq!(decoding, Ok(()));
    assert_eq!(not_passed_on, Ok(()));
    assert_eq!(coded, Ok(()));
    assert_eq!(plain, Ok(()));
    assert_eq!(short, Ok(()));
    assert_eq!(packed, Ok(()));

    let no_decoder = broken(projecting(), |receiver| {
        call_of(receiver).sounds.push(compressed(true, false));
    });
    let idle_decoder = broken(projecting(), |receiver| {
        call_of(receiver).sounds.push(compressed(false, true));
    });
    let decoder_for_plain = broken(projecting(), |receiver| {
        let decoder = audio_coding::Decoder::new(48_000, 2);
        let sound = Sound {
            decoder,
            ..main_sound(true)
        };
        call_of(receiver).sounds.push(sound);
    });
    let not_coded = broken(projecting(), |receiver| {
        asking(receiver, compressed(true, true), None);
    });
    let coded_for_plain = broken(projecting(), |receiver| {
        asking(receiver, main_sound(false), Some(coding()));
    });
    let whole_packet_kept = broken(projecting(), |receiver| {
        let mut coding = coding();
        coding.pending.resize(640, 0);
        asking(receiver, compressed(true, true), Some(coding));
    });
    // 分包的一侧与编码的一侧并存；分包的一侧留有一整包。
    let packed_and_coded = broken(projecting(), |receiver| {
        asking(receiver, compressed(true, true), Some(coding()));
        let uplink = call_of(receiver).uplink.as_mut().expect("有麦克风的去向");
        uplink.packing = Some(packing(0));
    });
    let whole_packet_unsent = broken(projecting(), |receiver| {
        asking(receiver, main_sound(false), None);
        let uplink = call_of(receiver).uplink.as_mut().expect("有麦克风的去向");
        uplink.packing = Some(packing(8));
    });
    let refused = [
        no_decoder,
        idle_decoder,
        decoder_for_plain,
        not_coded,
        coded_for_plain,
        whole_packet_kept,
        packed_and_coded,
        whole_packet_unsent,
    ];
    for refused in refused {
        assert_eq!(refused, unmatched);
    }
}

#[test]
fn a_hold_on_the_main_audio_without_a_plan_or_unknown_to_the_call_does_not_pass() {
    let held = |hold| move |receiver: &mut Receiver| receiver.hold = hold;

    // 没有计划。
    for hold in [Hold::Asked, Hold::Held] {
        assert_eq!(
            broken(calling(), held(hold)),
            Err(String::from("没有计划，却持有主声音"))
        );
    }
    // 没有呼叫：手机此前的确认不再有效。
    assert_eq!(broken(returning(), held(Hold::Asked)), Ok(()));
    assert_eq!(
        broken(returning(), held(Hold::Held)),
        Err(String::from("没有呼叫，却记录了手机对主声音归配件的声明"))
    );
    // 有事件连接：持有主声音时，已向当前呼叫的手机发送过接管命令。
    let unsaid = Err(String::from(
        "持有主声音且有事件连接，却未向当前呼叫的手机发送过接管命令",
    ));
    for hold in [Hold::Asked, Hold::Held] {
        assert_eq!(broken(projecting(), held(hold)), unsaid);
        let said = broken(projecting(), |receiver| {
            receiver.hold = hold;
            call_of(receiver).took = true;
        });
        assert_eq!(said, Ok(()));
        let unconnected = broken(projecting(), |receiver| {
            receiver.hold = hold;
            call_of(receiver).detach_events();
        });
        assert_eq!(unconnected, Ok(()));
    }
}

#[test]
fn replies_not_taken_may_pile_up_to_the_limit_and_no_further() {
    let request = BytesMut::from(&b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n"[..]);
    let mut receiver = idle();
    assert_eq!(admit(&mut receiver, CONTROL, CALL), None);
    receiver.data(Instant::ORIGIN, CALL, request.clone());
    let link = receiver.desk.link_mut(CALL).expect("连接存在");
    let reply = link.outbox.bytes();
    link.outbox.clear();
    link.outbox
        .push(Bytes::from(alloc::vec![0; MOST_UNSENT - reply]));

    receiver.data(Instant::ORIGIN, CALL, request.clone());
    let link = receiver
        .desk
        .link_mut(CALL)
        .expect("恰好达到上限：连接仍然存在");
    assert_eq!(link.outbox.bytes(), MOST_UNSENT);
    assert!(receiver.outputs.is_empty());

    receiver.data(Instant::ORIGIN, CALL, request);
    assert!(receiver.desk.link_mut(CALL).is_none());
    assert!(matches!(
        receiver.outputs.make_contiguous(),
        [Output::Below(Either::Left(Either::Left(Request::Close {
            conn: CALL
        })))]
    ));
}

#[test]
fn an_event_connection_that_can_seal_no_more_ends_the_projection() {
    let mut receiver = projecting();
    let events = call_of(&mut receiver).events.as_mut();
    events.expect("连接存在").events.exhaust();
    let mut out = Segments::new();

    receiver.poll_transmit(
        Instant::ORIGIN,
        Either::Left(Either::Left(EVENT)),
        usize::MAX,
        &mut out,
        &mut Top,
    );

    assert!(out.is_empty());
    assert!(receiver.desk.call.is_none());
    // 结束出自手机、呼叫存续不足 `BRIEF`：在这次调用之内即已计入，来自该地址的下一次验证推迟开始。
    assert_eq!(receiver.check(), Ok(()));
    assert_eq!(
        receiver.deferred(phone().ip()),
        Some(Instant::ORIGIN + RETURN_AFTER[0])
    );
    let ended = |output: &OutputOf<Receiver>| {
        matches!(
            output,
            Output::Above(SourceNotice::Ended(EndReason::Internal))
        )
    };
    assert_eq!(
        receiver
            .outputs
            .iter()
            .filter(|output| ended(output))
            .count(),
        1
    );
}
