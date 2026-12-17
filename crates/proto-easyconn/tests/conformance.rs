//! 扮演手机的会话状态机与虚拟亿连车机通过各端点共用的一致性场景。

use box_conformance::suite;
use box_types::Stack;
use proto_easyconn::head_unit::{Car, Interpreter, Manner};
use proto_easyconn::microphone;
use proto_easyconn::sink::{Settings, Sink};

#[test]
fn the_sink_keeps_to_the_agreement_of_a_sink_before_the_virtual_car() {
    let manner = Manner::default();
    // 场景逐字节核对到达车机的声音，起播时垫入的静音另有用例覆盖，此处不垫入。
    let settings = Settings {
        cushion: None,
        ..Settings::default()
    };
    let plan = suite::sink(
        |boxed| Stack::new(Car::new(boxed, manner.clone()), Interpreter::new(&manner)),
        |_car| Sink::new(settings.clone()),
    );

    // 场景只核对计划中有的通道：画面、媒体声音、触控与按键、麦克风的每一种格式均在其内。
    assert!(plan.video.is_some());
    assert!(plan.audio.media.is_some());
    assert!(plan.inputs.touch && plan.inputs.keys);
    assert_eq!(plan.microphone, microphone::formats());
}
