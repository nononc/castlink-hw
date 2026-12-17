//! 投屏期间没有事可做时，会话不分配内存。
//!
//! 驱动在每次调用状态机之后核对它内部的条件：会话核对所用的计划是否由两侧现有的能力确定，
//! 核对不应当占用投屏所需的资源。

use std::time::Duration;

use box_budget::{measure, MeteredAllocator};
use box_model::audio::{Format, PerLane};
use box_model::capability::{
    Bounds, MicrophoneAccepted, SinkOffer, Sizes, SourceOffer, VideoOffered, VideoWanted,
};
use box_model::endpoint::{SinkNotice, SourceNotice};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};
use box_session::{Command, Event, Session};
use box_types::{Either, Input, Instant, Machine, Output, Strict};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

const SIZE: Size = Size {
    width: 1904,
    height: 672,
};
const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
const STUDIO: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};

/// 一台有画面、四路声音与麦克风的车机。
fn car() -> SinkOffer {
    SinkOffer {
        video: Some(VideoWanted {
            codecs: vec![Codec::H264],
            sizes: vec![SIZE],
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: vec![STUDIO],
            guidance: vec![STUDIO],
            voice: vec![SPEECH, STUDIO],
            call: vec![SPEECH],
        },
        microphone: vec![SPEECH, STUDIO],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 一部麦克风与语音共用格式的手机。
fn phone() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            sizes: Sizes::Within(Bounds::up_to(SIZE)),
            max_frame_rate: 60,
        }),
        audio: PerLane {
            media: vec![STUDIO],
            guidance: vec![STUDIO],
            voice: vec![SPEECH],
            call: vec![SPEECH],
        },
        microphone: MicrophoneAccepted::SameAsSpeech,
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

#[test]
fn a_session_that_is_projecting_and_has_nothing_to_do_allocates_nothing() {
    let now = Instant::from_origin(Duration::from_secs(1));
    let mut session = Strict::new(Session::new());
    assert!(session.poll_output(now).is_none());
    let inputs = [
        Input::Above(Command::Start),
        Input::Below(Either::Right(SinkNotice::Offer(car()))),
        Input::Below(Either::Left(SourceNotice::Offer(phone()))),
    ];
    let mut started = None;
    for input in inputs {
        session.handle(now, input);
        while let Some(output) = session.poll_output(now) {
            if let Output::Above(Event::Started(plan)) = output {
                started = Some(plan);
            }
        }
    }
    // 计划中有麦克风的格式：重新协商一次须分配内存，核对时不重新协商。
    let plan = started.expect("两侧到齐之后应当开始");
    assert_eq!(plan.microphone, [SPEECH]);

    let ((), usage) = measure(|| {
        for _ in 0..1000 {
            assert!(session.poll_output(now).is_none());
            let _ = session.next_wake();
        }
    });

    assert_eq!(usage.allocations, 0);
}
