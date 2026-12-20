//! 扮演车机的状态机与虚拟手机通过各端点共用的一致性场景。

mod support;

use box_conformance::suite;
use box_model::input::InputKinds;
use proto_androidauto::phone::Phone;
use proto_androidauto::source::{Source, MEDIA, SPEECH};
use support::{phone_settings, settings};

#[test]
fn the_source_keeps_to_the_agreement_of_a_source_before_the_virtual_phone() {
    let plan = suite::source(
        |boxed| Phone::new(phone_settings(boxed)),
        |_phone| Source::new(settings()),
    );

    // 场景只核对计划中有的通道：画面、媒体声音、三种输入与麦克风均在其内。
    assert!(plan.video.is_some());
    assert_eq!(plan.audio.media, Some(MEDIA));
    assert_eq!(plan.audio.guidance, Some(SPEECH));
    let all = InputKinds {
        touch: true,
        keys: true,
        rotary: true,
    };
    assert_eq!(plan.inputs, all);
    assert_eq!(plan.microphone, [SPEECH]);
}
