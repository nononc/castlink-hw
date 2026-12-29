use std::time::Duration;

use box_model::audio::{Format, Lane, PerLane};
use box_model::capability::{
    Bounds, MicrophoneAccepted, Plan, SinkOffer, Sizes, SourceOffer, VideoOffered, VideoPlan,
    VideoWanted,
};
use box_model::display::Appearance;
use box_model::endpoint::{
    Content, Feedback, SinkNotice, SinkRequest, SourceNotice, SourceRequest,
};
use box_model::input::{InputKinds, Turn};
use box_model::status::{EndReason, Liveness, Progress};
use box_model::video::{Codec, Size, VideoFrame};
use box_session::{Command, Event, Origin, Session, Side};
use box_types::{Either, Input, InputOf, Instant, Machine, Output, OutputOf, Strict};

const WIDE: Size = Size {
    width: 1908,
    height: 672,
};
const SQUARE: Size = Size {
    width: 800,
    height: 800,
};
const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};

fn car(size: Size) -> SinkOffer {
    SinkOffer {
        video: Some(VideoWanted {
            codecs: vec![Codec::H264],
            sizes: vec![size],
            max_frame_rate: 30,
        }),
        audio: PerLane {
            guidance: vec![SPEECH],
            ..PerLane::default()
        },
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            ..InputKinds::default()
        },
    }
}

fn phone() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            sizes: Sizes::Within(Bounds::up_to(Size {
                width: 1920,
                height: 1080,
            })),
            max_frame_rate: 60,
        }),
        audio: PerLane {
            guidance: vec![SPEECH],
            ..PerLane::default()
        },
        microphone: MicrophoneAccepted::default(),
        inputs: InputKinds {
            touch: true,
            ..InputKinds::default()
        },
    }
}

fn plan(size: Size) -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size,
            frame_rate: 30,
        }),
        audio: PerLane {
            guidance: Some(SPEECH),
            ..PerLane::default()
        },
        microphone: Vec::new(),
        inputs: InputKinds {
            touch: true,
            ..InputKinds::default()
        },
    }
}

fn frame() -> Content {
    Content::Video(VideoFrame {
        data: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65]),
        keyframe: true,
        received: Instant::ORIGIN,
    })
}

fn night() -> Feedback {
    Feedback::Appearance(Appearance::Night)
}

fn from_source(notice: SourceNotice) -> InputOf<Session> {
    Input::Below(Either::Left(notice))
}

fn from_sink(notice: SinkNotice) -> InputOf<Session> {
    Input::Below(Either::Right(notice))
}

fn to_source(request: SourceRequest) -> OutputOf<Session> {
    Output::Below(Either::Left(request))
}

fn to_sink(request: SinkRequest) -> OutputOf<Session> {
    Output::Below(Either::Right(request))
}

fn event(event: Event) -> OutputOf<Session> {
    Output::Above(event)
}

/// 报告一侧已经可以投屏，或不再可以。
fn ready(side: Side, ready: bool) -> OutputOf<Session> {
    event(Event::Ready { side, ready })
}

struct Driven {
    session: Strict<Session>,
    now: Instant,
}

impl Driven {
    fn new() -> Self {
        let mut driven = Driven {
            session: Strict::new(Session::new()),
            now: Instant::ORIGIN,
        };
        assert!(driven.drain().is_empty());
        driven
    }

    fn drain(&mut self) -> Vec<OutputOf<Session>> {
        std::iter::from_fn(|| self.session.poll_output(self.now)).collect()
    }

    /// 交付一项输入，返回由此产生的全部动作。
    fn feed(&mut self, input: InputOf<Session>) -> Vec<OutputOf<Session>> {
        self.now = self.now + Duration::from_millis(1);
        self.session.handle(self.now, input);
        self.drain()
    }

    /// 一次已经开始的投屏。
    fn running() -> Self {
        let mut driven = Driven::new();
        driven.feed(Input::Above(Command::Start));
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
        driven.feed(from_source(SourceNotice::Offer(phone())));
        driven
    }
}

#[test]
fn once_both_sides_have_offered_the_sink_starts_first_then_the_source() {
    let mut driven = Driven::new();

    assert!(driven.feed(Input::Above(Command::Start)).is_empty());
    assert_eq!(
        driven.feed(from_source(SourceNotice::Offer(phone()))),
        [ready(Side::Source, true)]
    );
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE)))),
        [
            ready(Side::Sink, true),
            to_sink(SinkRequest::Start(plan(WIDE))),
            to_source(SourceRequest::Start(plan(WIDE))),
            event(Event::Started(plan(WIDE))),
        ]
    );
}

#[test]
fn offers_that_arrived_before_the_command_are_used_when_it_comes() {
    let mut driven = Driven::new();
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE)))),
        [ready(Side::Sink, true)]
    );
    assert_eq!(
        driven.feed(from_source(SourceNotice::Offer(phone()))),
        [ready(Side::Source, true)]
    );

    let outputs = driven.feed(Input::Above(Command::Start));

    assert_eq!(outputs.len(), 3);
    assert_eq!(outputs[2], event(Event::Started(plan(WIDE))));
    assert!(driven.feed(Input::Above(Command::Start)).is_empty());
}

#[test]
fn content_goes_to_the_sink_and_feedback_goes_to_the_source_while_running() {
    let mut driven = Driven::running();

    assert_eq!(
        driven.feed(from_source(SourceNotice::Content(frame()))),
        [to_sink(SinkRequest::Content(frame()))]
    );
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Feedback(night()))),
        [to_source(SourceRequest::Feedback(night()))]
    );
}

#[test]
fn nothing_is_passed_on_before_the_plan_is_made() {
    let mut driven = Driven::new();
    driven.feed(Input::Above(Command::Start));
    driven.feed(from_source(SourceNotice::Offer(phone())));

    assert!(driven
        .feed(from_source(SourceNotice::Content(frame())))
        .is_empty());
    assert!(driven
        .feed(from_sink(SinkNotice::Feedback(night())))
        .is_empty());
}

#[test]
fn content_and_feedback_outside_the_plan_are_dropped_while_running() {
    let mut driven = Driven::running();
    let media = Content::AudioStart {
        lane: Lane::Media,
        format: SPEECH,
    };
    let guidance = Content::AudioStart {
        lane: Lane::Guidance,
        format: SPEECH,
    };
    let knob = Feedback::Input(box_model::input::Input::Rotary(Turn::Clockwise));

    assert!(driven
        .feed(from_source(SourceNotice::Content(media)))
        .is_empty());
    assert_eq!(
        driven.feed(from_source(SourceNotice::Content(guidance.clone()))),
        [to_sink(SinkRequest::Content(guidance))]
    );
    assert!(driven
        .feed(from_sink(SinkNotice::Feedback(knob)))
        .is_empty());
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Feedback(Feedback::KeyframeNeeded))),
        [to_source(SourceRequest::Feedback(Feedback::KeyframeNeeded))]
    );
}

#[test]
fn when_one_side_ends_the_other_is_stopped_for_the_same_reason() {
    for (ended, stopped, side) in [
        (
            from_source(SourceNotice::Ended(EndReason::PeerClosed)),
            to_sink(SinkRequest::Stop(EndReason::PeerClosed)),
            Side::Source,
        ),
        (
            from_sink(SinkNotice::Ended(EndReason::PeerClosed)),
            to_source(SourceRequest::Stop(EndReason::PeerClosed)),
            Side::Sink,
        ),
    ] {
        let mut driven = Driven::running();

        // 结束之后两侧的能力均被清除：仍与对端保持连接的一侧须重新报告能力。
        assert_eq!(
            driven.feed(ended),
            [
                stopped,
                event(Event::Ended {
                    reason: EndReason::PeerClosed,
                    origin: Origin::Side(side),
                }),
                ready(Side::Source, false),
                ready(Side::Sink, false),
            ]
        );
        assert!(driven
            .feed(from_source(SourceNotice::Content(frame())))
            .is_empty());
    }
}

#[test]
fn a_stop_command_stops_both_sides_as_requested() {
    let mut driven = Driven::running();

    assert_eq!(
        driven.feed(Input::Above(Command::Stop)),
        [
            to_source(SourceRequest::Stop(EndReason::Requested)),
            to_sink(SinkRequest::Stop(EndReason::Requested)),
            event(Event::Ended {
                reason: EndReason::Requested,
                origin: Origin::Session,
            }),
            ready(Side::Source, false),
            ready(Side::Sink, false),
        ]
    );
    assert!(driven.feed(Input::Above(Command::Stop)).is_empty());
}

#[test]
fn two_sides_that_cannot_be_joined_are_both_stopped_and_the_reason_is_reported() {
    let mut driven = Driven::new();
    driven.feed(Input::Above(Command::Start));
    let mut phone = phone();
    phone.video.as_mut().expect("有画面").sizes = Sizes::Listed(vec![SQUARE]);
    driven.feed(from_source(SourceNotice::Offer(phone)));

    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE)))),
        [
            ready(Side::Sink, true),
            to_source(SourceRequest::Stop(EndReason::NegotiationFailed)),
            to_sink(SinkRequest::Stop(EndReason::NegotiationFailed)),
            event(Event::Ended {
                reason: EndReason::NegotiationFailed,
                origin: Origin::Session,
            }),
            ready(Side::Source, false),
            ready(Side::Sink, false),
        ]
    );
}

#[test]
fn two_sides_that_cannot_be_joined_are_left_alone_until_a_start_is_asked_for() {
    let mut driven = Driven::new();
    let mut phone = phone();
    phone.video.as_mut().expect("有画面").sizes = Sizes::Listed(vec![SQUARE]);

    // 没有被要求开始：两侧的能力只是记下，两侧均不被要求停止。
    assert_eq!(
        driven.feed(from_source(SourceNotice::Offer(phone))),
        [ready(Side::Source, true)]
    );
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE)))),
        [ready(Side::Sink, true)]
    );

    // 被要求开始时才协商，并以无法协商一致结束。
    let outputs = driven.feed(Input::Above(Command::Start));
    assert_eq!(
        outputs[2],
        event(Event::Ended {
            reason: EndReason::NegotiationFailed,
            origin: Origin::Session,
        })
    );
}

#[test]
fn after_an_end_a_new_start_waits_for_both_sides_to_offer_again() {
    let mut driven = Driven::running();
    driven.feed(Input::Above(Command::Stop));

    assert!(driven.feed(Input::Above(Command::Start)).is_empty());
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(WIDE)))),
        [ready(Side::Sink, true)]
    );
    let outputs = driven.feed(from_source(SourceNotice::Offer(phone())));
    assert_eq!(outputs.first(), Some(&ready(Side::Source, true)));
    assert_eq!(outputs.last(), Some(&event(Event::Started(plan(WIDE)))));
}

#[test]
fn the_projections_begun_so_far_are_counted() {
    let begun = |driven: &Driven| driven.session.inner().projections();
    let mut driven = Driven::new();
    assert_eq!(begun(&driven), 0);

    // 已被要求开始而只有一侧报告了能力：尚未开始。
    driven.feed(Input::Above(Command::Start));
    driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
    assert_eq!(begun(&driven), 0);
    driven.feed(from_source(SourceNotice::Offer(phone())));
    assert_eq!(begun(&driven), 1);

    // 计划随一侧的能力改变：仍是同一次投屏。
    let replanned = driven.feed(from_sink(SinkNotice::Offer(car(SQUARE))));
    assert!(replanned.contains(&event(Event::Replanned(plan(SQUARE)))));
    assert_eq!(begun(&driven), 1);

    // 结束之后再次开始：另一次投屏。
    driven.feed(Input::Above(Command::Stop));
    assert_eq!(begun(&driven), 1);
    driven.feed(Input::Above(Command::Start));
    driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
    assert_eq!(begun(&driven), 1);
    driven.feed(from_source(SourceNotice::Offer(phone())));
    assert_eq!(begun(&driven), 2);
}

#[test]
fn a_changed_offer_while_running_restarts_both_sides_on_the_new_plan() {
    let mut driven = Driven::running();

    assert_eq!(
        driven.feed(from_sink(SinkNotice::Offer(car(SQUARE)))),
        [
            to_sink(SinkRequest::Start(plan(SQUARE))),
            to_source(SourceRequest::Start(plan(SQUARE))),
            event(Event::Replanned(plan(SQUARE))),
        ]
    );
    assert_eq!(
        driven.feed(from_source(SourceNotice::Content(frame()))),
        [to_sink(SinkRequest::Content(frame()))]
    );
}

#[test]
fn an_offer_that_leaves_the_plan_unchanged_disturbs_nothing() {
    let mut driven = Driven::running();

    assert!(driven
        .feed(from_sink(SinkNotice::Offer(car(WIDE))))
        .is_empty());
    assert!(driven
        .feed(from_source(SourceNotice::Offer(phone())))
        .is_empty());
}

#[test]
fn a_changed_offer_that_cannot_be_met_ends_the_session() {
    let mut driven = Driven::running();
    let mut car = car(WIDE);
    car.video.as_mut().expect("有画面").codecs = vec![Codec::H265];

    let outputs = driven.feed(from_sink(SinkNotice::Offer(car)));

    assert_eq!(
        outputs[2..],
        [
            event(Event::Ended {
                reason: EndReason::NegotiationFailed,
                origin: Origin::Session,
            }),
            ready(Side::Source, false),
            ready(Side::Sink, false),
        ]
    );
}

#[test]
fn liveness_is_reported_with_the_side_it_concerns() {
    let mut driven = Driven::new();

    assert_eq!(
        driven.feed(from_sink(SinkNotice::Liveness(Liveness::Suspect))),
        [event(Event::Liveness {
            side: Side::Sink,
            liveness: Liveness::Suspect,
        })]
    );
    assert_eq!(
        driven.feed(from_source(SourceNotice::Liveness(Liveness::Alive))),
        [event(Event::Liveness {
            side: Side::Source,
            liveness: Liveness::Alive,
        })]
    );
}

#[test]
fn a_side_that_ends_while_nothing_is_running_only_loses_its_offer() {
    let mut driven = Driven::new();
    driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
    driven.feed(from_source(SourceNotice::Offer(phone())));

    // 另一侧不受影响：它的能力仍在。
    assert_eq!(
        driven.feed(from_sink(SinkNotice::Ended(EndReason::PeerClosed))),
        [ready(Side::Sink, false)]
    );
    assert!(driven.feed(Input::Above(Command::Start)).is_empty());
    let outputs = driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
    assert_eq!(outputs.first(), Some(&ready(Side::Sink, true)));
    assert_eq!(outputs.last(), Some(&event(Event::Started(plan(WIDE)))));

    // 没有能力的一侧结束时不报告任何事。
    let mut driven = Driven::new();
    assert!(driven
        .feed(from_source(SourceNotice::Ended(EndReason::PeerClosed)))
        .is_empty());
    assert_eq!(
        driven.feed(from_source(SourceNotice::Offer(phone()))),
        [ready(Side::Source, true)]
    );
    assert_eq!(
        driven.feed(from_source(SourceNotice::Ended(EndReason::Timeout))),
        [ready(Side::Source, false)]
    );
}

#[test]
fn a_side_that_ends_while_the_session_waits_for_both_only_loses_its_offer() {
    // 已被要求开始，内容源已报告能力，接收端的对端尚未报告。
    let mut driven = Driven::new();
    driven.feed(Input::Above(Command::Start));
    driven.feed(from_source(SourceNotice::Offer(phone())));

    // 内容源离开：没有投屏可以结束，接收端不被要求停止。
    assert_eq!(
        driven.feed(from_source(SourceNotice::Ended(EndReason::PeerClosed))),
        [ready(Side::Source, false)]
    );
    // 尚未报告能力的接收端离开：内容源不被要求停止，它的能力仍在。
    assert_eq!(
        driven.feed(from_source(SourceNotice::Offer(phone()))),
        [ready(Side::Source, true)]
    );
    assert!(driven
        .feed(from_sink(SinkNotice::Ended(EndReason::PeerClosed)))
        .is_empty());

    // 会话仍在等待：两侧到齐即开始，不必再次被要求开始。
    let outputs = driven.feed(from_sink(SinkNotice::Offer(car(WIDE))));
    assert_eq!(outputs.first(), Some(&ready(Side::Sink, true)));
    assert_eq!(outputs.last(), Some(&event(Event::Started(plan(WIDE)))));
}

#[test]
fn the_progress_of_the_sink_is_passed_up_only_while_a_projection_is_running() {
    let delivered = || from_sink(SinkNotice::Progress(Progress::FirstPicture));

    // 没有投屏时到达的进展不属于任何一次投屏：不予转报。
    let mut driven = Driven::new();
    assert_eq!(driven.feed(delivered()), []);
    driven.feed(Input::Above(Command::Start));
    assert_eq!(driven.feed(delivered()), []);

    let mut driven = Driven::running();
    assert_eq!(
        driven.feed(delivered()),
        [event(Event::Progress(Progress::FirstPicture))]
    );
    // 投屏结束之后同样不予转报。
    driven.feed(Input::Above(Command::Stop));
    assert_eq!(driven.feed(delivered()), []);
}
