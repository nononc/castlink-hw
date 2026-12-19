//! 扮演车机的状态机与虚拟 iPhone 通过各端点共用的一致性场景。

mod support;

use box_conformance::suite;
use box_types::{Beside, Passthrough, Stack};
use proto_carplay::phone::{Interpreter, Phone};
use proto_carplay::receiver::Receiver;
use support::{knowing, known, owner, settings, Shelf, ALL_INPUTS, SPEECH, STEREO, WIDE};

#[test]
fn the_receiver_keeps_to_the_agreement_of_a_source_before_the_virtual_phone() {
    let plan = suite::source(
        // 场景逐字节核对声音：手机只采用未压缩的格式。
        |boxed| Stack::new(Phone::new(boxed, known()), Interpreter::uncompressed()),
        |_phone| {
            let lower = Beside::new(Passthrough::new(), Shelf::default());
            Stack::new(lower, Receiver::new(settings(), knowing(&[owner()])))
        },
    );

    // 场景只核对计划中有的通道：画面、媒体声音、三种输入与麦克风均在其内。
    assert!(plan.video.is_some());
    assert_eq!(plan.audio.media, Some(STEREO));
    assert_eq!(plan.inputs, ALL_INPUTS);
    assert_eq!(plan.microphone, [WIDE, SPEECH], "语音助手与通话两路的格式");
}
