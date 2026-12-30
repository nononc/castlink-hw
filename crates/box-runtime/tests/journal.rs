//! 运行日志的文字：转接盒的状态各以一行说明，其间得知的各件事写成若干行；会话的事件与投屏的计划
//! 写成句子，不写出程序内部的表示。

use std::time::Duration;

use box_model::audio::{Format, PerLane};
use box_model::capability::{Plan, VideoPlan};
use box_model::input::InputKinds;
use box_model::status::{EndReason, Liveness, Progress};
use box_model::video::{Codec, Size};
use box_runtime::journal::{event, facts, lines, plan, state, why, Seen};
use box_runtime::session::{Event, Origin, Side};
use box_runtime::supervisor::{Phase, Status};
use box_types::Instant;

fn status(phase: Phase, source: bool, sink: bool, failures: u32) -> Status {
    Status {
        phase,
        flowing: phase == Phase::Projecting,
        source,
        sink,
        ended: None,
        failures,
    }
}

#[test]
fn each_state_of_the_box_is_told_in_one_line() {
    let later = Instant::from_origin(Duration::from_secs(9));
    let told = [
        (
            status(Phase::Waiting, false, false, 0),
            "状态：等待车机与手机",
        ),
        (status(Phase::Waiting, true, false, 0), "状态：等待车机"),
        (status(Phase::Waiting, false, true, 0), "状态：等待手机"),
        (
            status(Phase::Waiting, true, true, 0),
            "状态：车机与手机均已到齐",
        ),
        (status(Phase::Projecting, true, true, 0), "状态：正在投屏"),
        (
            Status {
                flowing: false,
                ..status(Phase::Projecting, true, true, 0)
            },
            "状态：已开始投屏，等待画面",
        ),
        (
            status(Phase::Resting(later), true, false, 3),
            "状态：连续失败 3 次，暂缓之后重试；手机已到，车机未到",
        ),
        (
            status(Phase::Resting(later), false, true, 1),
            "状态：连续失败 1 次，暂缓之后重试；车机已到，手机未到",
        ),
        (
            status(Phase::Resting(later), false, false, 1),
            "状态：连续失败 1 次，暂缓之后重试；车机与手机均未到",
        ),
        (
            status(Phase::Held, true, true, 0),
            "状态：已按要求停止；车机与手机均已到齐",
        ),
        (
            status(Phase::Held, false, false, 0),
            "状态：已按要求停止；车机与手机均未到",
        ),
    ];

    for (status, line) in told {
        assert_eq!(state(&status), line);
    }
}

#[test]
fn what_the_box_learns_is_written_as_lines_and_readiness_is_left_to_the_status() {
    let waiting = status(Phase::Waiting, true, false, 0);
    assert_eq!(lines(Seen::Status(&waiting)), ["状态：等待车机"]);

    let told = ["第一行".to_string(), "第二行".to_string()];
    assert_eq!(lines(Seen::Told(&told)), told);

    let ended = Event::Ended {
        reason: EndReason::PeerClosed,
        origin: Origin::Side(Side::Sink),
    };
    assert_eq!(lines(Seen::Event(&ended)), ["投屏结束：车机断开了连接"]);
    // 两侧可否投屏的变化已体现在状态中。
    let ready = Event::Ready {
        side: Side::Source,
        ready: true,
    };
    assert_eq!(lines(Seen::Event(&ready)), Vec::<String>::new());
}

#[test]
fn why_the_last_projection_ended_is_told_in_words() {
    let (phone, car) = (Origin::Side(Side::Source), Origin::Side(Side::Sink));
    let told = [
        (EndReason::PeerClosed, car, "车机断开了连接"),
        (EndReason::PeerClosed, phone, "手机断开了连接"),
        (EndReason::Timeout, car, "车机不再应答"),
        (EndReason::Timeout, phone, "手机不再应答"),
        (EndReason::AuthenticationFailed, phone, "手机未通过认证"),
        (EndReason::Requested, phone, "手机要求停止"),
        (EndReason::Requested, car, "车机要求停止"),
        (
            EndReason::Superseded,
            car,
            "车机接入，改按车机的要求重新开始",
        ),
        (EndReason::Requested, Origin::Session, "按要求停止"),
        (EndReason::Internal, car, "车机一侧出错"),
        (EndReason::Internal, Origin::Session, "转接盒一侧出错"),
        (
            EndReason::NegotiationFailed,
            Origin::Session,
            "手机与车机可用的内容没有交集",
        ),
    ];

    for (reason, origin, line) in told {
        assert_eq!(why(reason, origin), line);
    }
}

fn format(sample_rate: u32, channels: u8) -> Format {
    Format {
        sample_rate,
        channels,
    }
}

/// 一份各项齐全的计划。
fn full() -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size {
                width: 1904,
                height: 672,
            },
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(format(48_000, 2)),
            guidance: Some(format(44_100, 2)),
            voice: Some(format(16_000, 1)),
            call: Some(format(8_000, 1)),
        },
        microphone: vec![format(16_000, 1), format(8_000, 1)],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 一份各项均没有的计划。
fn bare() -> Plan {
    Plan {
        video: None,
        audio: PerLane {
            media: None,
            guidance: None,
            voice: None,
            call: None,
        },
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: false,
            keys: false,
            rotary: false,
        },
    }
}

#[test]
fn a_plan_is_told_as_its_picture_its_sound_its_microphone_and_its_inputs() {
    assert_eq!(
        plan(&full()),
        "画面 1904×672，每秒 30 帧，H.264；\
         声音：媒体 48000 Hz 双声道、播报 44100 Hz 双声道、语音助手 16000 Hz 单声道、通话 8000 Hz 单声道；\
         麦克风：16000 Hz 单声道、8000 Hz 单声道；输入：触控、按键、旋钮"
    );
    assert_eq!(plan(&bare()), "没有画面；没有声音；不使用麦克风；没有输入");

    // 只有其中几项：没有的不写出；其他编码方式与声道数。
    let mut partly = bare();
    partly.video = full().video.map(|video| VideoPlan {
        codec: Codec::H265,
        ..video
    });
    partly.audio.guidance = Some(format(48_000, 6));
    partly.audio.call = Some(format(16_000, 1));
    partly.microphone = vec![format(16_000, 1)];
    partly.inputs.keys = true;
    assert_eq!(
        plan(&partly),
        "画面 1904×672，每秒 30 帧，H.265；声音：播报 48000 Hz 6 声道、通话 16000 Hz 单声道；\
         麦克风：16000 Hz 单声道；输入：按键"
    );
    let mut turning = bare();
    turning.audio.media = Some(format(44_100, 2));
    turning.audio.voice = Some(format(16_000, 1));
    turning.inputs.touch = true;
    turning.inputs.rotary = true;
    assert_eq!(
        plan(&turning),
        "没有画面；声音：媒体 44100 Hz 双声道、语音助手 16000 Hz 单声道；不使用麦克风；输入：触控、旋钮"
    );
}

#[test]
fn a_plan_is_listed_as_the_name_and_the_value_of_each_item_it_has() {
    let listed = |plan: &Plan| -> Vec<String> {
        let facts = facts(plan).into_iter();
        facts
            .map(|(term, value)| format!("{term}={value}"))
            .collect()
    };

    assert_eq!(
        listed(&full()),
        [
            "画面=1904 × 672",
            "帧率=每秒 30 帧",
            "编码=H.264",
            "声音=媒体、播报、语音助手、通话",
            "麦克风=16000 Hz 单声道、8000 Hz 单声道",
            "输入=触控、按键、旋钮",
        ]
    );
    // 计划中没有的一项不列出。
    assert_eq!(listed(&bare()), Vec::<String>::new());
}

#[test]
fn each_event_of_the_session_is_told_in_one_sentence() {
    let (phone, car) = (Side::Source, Side::Sink);
    let told = [
        (
            Event::Started(bare()),
            "投屏开始：没有画面；没有声音；不使用麦克风；没有输入",
        ),
        (
            Event::Replanned(bare()),
            "投屏的内容有变化：没有画面；没有声音；不使用麦克风；没有输入",
        ),
        (
            Event::Liveness {
                side: car,
                liveness: Liveness::Suspect,
            },
            "车机迟迟没有应答",
        ),
        (
            Event::Liveness {
                side: phone,
                liveness: Liveness::Suspect,
            },
            "手机迟迟没有应答",
        ),
        (
            Event::Liveness {
                side: car,
                liveness: Liveness::Alive,
            },
            "车机恢复应答",
        ),
        (
            Event::Progress(Progress::FirstPicture),
            "第一帧画面已交给车机",
        ),
        (
            Event::Ended {
                reason: EndReason::Timeout,
                origin: Origin::Side(phone),
            },
            "投屏结束：手机不再应答",
        ),
        (
            Event::Ended {
                reason: EndReason::Requested,
                origin: Origin::Session,
            },
            "投屏结束：按要求停止",
        ),
    ];
    for (reported, line) in told {
        assert_eq!(event(&reported).as_deref(), Some(line));
        assert_eq!(lines(Seen::Event(&reported)), [line]);
    }
    let started = event(&Event::Started(full())).expect("有一行");
    assert!(
        started.starts_with("投屏开始：画面 1904×672，每秒 30 帧，H.264；声音：媒体 "),
        "{started}"
    );
    // 两侧可否投屏的变化没有相应的一行。
    for ready in [true, false] {
        let side = car;
        assert_eq!(event(&Event::Ready { side, ready }), None);
    }
}

#[test]
fn how_far_the_host_has_come_on_the_pairing_service_is_told_line_by_line() {
    use box_runtime::cable::describe;
    use link_lockdown::device::{Outcome, Preflight, Step};

    assert_eq!(describe(&Preflight::default()), [] as [&str; 0]);

    let began = "配对服务：车机一侧的主机开始核对转接盒";
    let steps = [
        (Step::Type, "询问服务的类型"),
        (Step::Session, "开始会话"),
        (Step::Version, "读取系统的版本"),
        (Step::HostId, "写入主机的标识"),
        (Step::Key, "读取设备的公钥"),
        (Step::Pair, "配对"),
        (Step::Validate, "核对配对"),
        (Step::Other, "其他请求"),
    ];
    for (step, name) in steps {
        let reached = Preflight {
            round: 1,
            reached: Some(step),
            outcome: None,
        };
        let line = format!("配对服务：主机进行到「{name}」");
        assert_eq!(describe(&reached), [began, line.as_str()]);
    }

    let outcomes = [
        (
            Outcome::Passed,
            "配对服务：核对通过，转接盒接受了主机的配对或会话",
        ),
        (Outcome::Left, "配对服务：主机在核对通过之前断开了连接"),
        (
            Outcome::Refused,
            "配对服务：主机的请求无法读出，或主机不取走应答，转接盒关闭了连接",
        ),
    ];
    for (outcome, line) in outcomes {
        // 第一个请求即无法读出时没有进行到任何一步：只有开始与结束两行。
        let ended = Preflight {
            round: 3,
            reached: None,
            outcome: Some(outcome),
        };
        assert_eq!(describe(&ended), [began, line]);
    }
}
