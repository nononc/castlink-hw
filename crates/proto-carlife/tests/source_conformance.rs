//! 扮演车机的会话状态机与虚拟 CarLife 手机通过各端点共用的一致性场景。
//!
//! 各部手机在内容加密、连接所经的介质、参数集的给法与出声所用的一路上各不相同：每一种各运行一次。

use std::sync::OnceLock;

use box_conformance::suite;
use box_entropy::Entropy;
use box_model::audio::{Format, Lane};
use box_model::capability::Plan;
use box_model::video::Size;
use proto_carlife::car::MICROPHONE;
use proto_carlife::key::Private;
use proto_carlife::phone::{Manner, Phone};
use proto_carlife::sink::Medium;
use proto_carlife::source::{Settings, Source};

/// 转接盒报告的显示区域的大小。
const SCREEN: Size = Size {
    width: 1280,
    height: 720,
};

/// 内容加密所用的私钥：生成一次，各个用例共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

/// 在 `manner` 所述的虚拟手机面前运行场景，返回场景所用的计划。
fn served(manner: Manner, settings: Settings) -> Plan {
    suite::source(
        |boxed| Phone::new(boxed, manner.clone()),
        |_phone| Source::new(settings.clone(), Some(private())),
    )
}

/// 场景只核对计划中有的通道：画面、三路声音、三种输入与麦克风均在其内。
fn whole(plan: &Plan) {
    assert_eq!(plan.video.map(|video| video.size), Some(SCREEN));
    assert!(plan.audio.media.is_some());
    assert!(plan.audio.guidance.is_some());
    assert!(plan.audio.voice.is_some());
    assert!(plan.inputs.touch && plan.inputs.keys && plan.inputs.rotary);
    assert_eq!(plan.microphone, [MICROPHONE]);
}

#[test]
fn the_source_keeps_to_the_agreement_of_a_source_before_the_virtual_phone() {
    whole(&served(Manner::default(), Settings::new(SCREEN)));
}

#[test]
fn a_phone_that_is_not_asked_to_encrypt_is_served_the_same() {
    let clear = Settings {
        encrypts: false,
        ..Settings::new(SCREEN)
    };
    whole(&served(Manner::default(), clear));
}

#[test]
fn a_phone_on_the_multiplexed_channel_is_served_the_same() {
    let medium = Medium::Multiplexed;
    let manner = Manner {
        medium,
        ..Manner::default()
    };
    let settings = Settings {
        medium,
        ..Settings::new(SCREEN)
    };
    whole(&served(manner, settings));
}

#[test]
fn a_phone_that_gives_the_sets_with_every_keyframe_is_served_the_same() {
    let manner = Manner {
        repeats: true,
        ..Manner::default()
    };
    whole(&served(manner, Settings::new(SCREEN)));
}

#[test]
fn a_phone_that_sounds_on_the_guidance_or_the_voice_channel_is_served_the_same() {
    for lane in [Lane::Guidance, Lane::Voice] {
        let manner = Manner {
            lane,
            sound: Format {
                sample_rate: 48_000,
                channels: 1,
            },
            ..Manner::default()
        };
        whole(&served(manner, Settings::new(SCREEN)));
    }
}
