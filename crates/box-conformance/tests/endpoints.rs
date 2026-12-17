//! 每个虚构的端点各自在直连与一条改写每个字节的链路上通过 [`suite::source`] 或 [`suite::sink`] 的场景。

mod support;

use box_conformance::fake::{cedar, maple, orchid, tulip};
use box_conformance::suite;
use support::{
    cedar_car, maple_car, maple_sink, orchid_source, tulip_phone, tulip_source, veiled, TOWARD_CAR,
    TOWARD_PHONE,
};

#[test]
fn the_pushing_source_with_any_size_keeps_to_the_agreement() {
    let plan = suite::source(orchid::Phone::new, orchid_source);

    assert_eq!(plan.audio.media, Some(orchid::MEDIA));
    assert_eq!(plan.microphone, [], "该内容源不使用麦克风");
}

#[test]
fn the_source_with_fixed_sizes_keeps_to_the_agreement() {
    let plan = suite::source(tulip_phone, tulip_source);

    assert_eq!(plan.audio.guidance, Some(tulip::GUIDANCE));
    assert_eq!(plan.microphone, [tulip::MICROPHONE]);
}

#[test]
fn the_pulling_sink_keeps_to_the_agreement() {
    let plan = suite::sink(maple_car, maple_sink);

    assert_eq!(plan.microphone, [maple::MICROPHONE]);
}

#[test]
fn the_dialling_sink_keeps_to_the_agreement() {
    let plan = suite::sink(cedar_car, cedar::Cedar::new);

    assert_eq!(plan.microphone, [], "该接收端没有麦克风");
}

#[test]
fn the_sources_keep_to_the_agreement_over_a_link_that_rewrites_every_byte() {
    suite::source(
        veiled(TOWARD_PHONE, orchid::Phone::new),
        veiled(TOWARD_PHONE, orchid_source),
    );
    suite::source(
        veiled(TOWARD_PHONE, tulip_phone),
        veiled(TOWARD_PHONE, tulip_source),
    );
}

#[test]
fn the_sinks_keep_to_the_agreement_over_a_link_that_rewrites_every_byte() {
    suite::sink(
        veiled(TOWARD_CAR, maple_car),
        veiled(TOWARD_CAR, maple_sink),
    );
    suite::sink(
        veiled(TOWARD_CAR, cedar_car),
        veiled(TOWARD_CAR, cedar::Cedar::new),
    );
}
