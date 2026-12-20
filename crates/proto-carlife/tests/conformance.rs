//! 扮演手机的会话状态机与虚拟 CarLife 车机通过各端点共用的一致性场景。
//!
//! 各台车机在版本、认证、内容加密、触控的写法、连接所经的介质与各项功能上各不相同：每一种各运行一次。

use box_conformance::suite;
use box_model::capability::Plan;
use proto_carlife::car::MICROPHONE;
use proto_carlife::head_unit::{HeadUnit, Manner};
use proto_carlife::message::Version;
use proto_carlife::sink::{Medium, Settings, Sink};

/// 在 `manner` 所述的虚拟车机面前运行场景，返回场景所用的计划。
fn served(manner: Manner) -> Plan {
    let settings = Settings {
        medium: manner.medium,
        ..Settings::new([7; 32])
    };
    suite::sink(
        |boxed| HeadUnit::new(boxed, manner.clone()),
        |_car| Sink::new(settings.clone()),
    )
}

/// 场景只核对计划中有的通道：画面、媒体的声音、三种输入与麦克风均在其内。
fn whole(plan: &Plan) {
    assert!(plan.video.is_some());
    assert!(plan.audio.media.is_some());
    assert!(plan.inputs.touch && plan.inputs.keys && plan.inputs.rotary);
    assert_eq!(plan.microphone, [MICROPHONE]);
}

#[test]
fn the_sink_keeps_to_the_agreement_of_a_sink_before_the_virtual_car() {
    whole(&served(Manner::default()));
}

#[test]
fn a_car_that_wants_its_content_encrypted_is_served_the_same() {
    whole(&served(Manner {
        encrypts: true,
        ..Manner::default()
    }));
}

#[test]
fn a_car_that_challenges_the_phone_is_served_the_same() {
    whole(&served(Manner {
        challenge: Some("2.0;q1w2e3".into()),
        ..Manner::default()
    }));
}

#[test]
fn a_car_that_gets_the_sets_with_every_keyframe_is_served_the_same() {
    for major in [3, 4] {
        whole(&served(Manner {
            version: Version { major, minor: 0 },
            ..Manner::default()
        }));
    }
}

#[test]
fn a_car_that_tells_all_its_contacts_is_served_the_same() {
    whole(&served(Manner {
        contacts: true,
        ..Manner::default()
    }));
}

#[test]
fn a_car_on_the_multiplexed_channel_is_served_the_same() {
    whole(&served(Manner {
        medium: Medium::Multiplexed,
        ..Manner::default()
    }));
}

#[test]
fn a_car_without_a_usable_microphone_or_with_its_sound_elsewhere_is_served_what_it_takes() {
    let plan = served(Manner {
        microphone: 1,
        sound_path: 1,
        ..Manner::default()
    });
    assert!(plan.video.is_some());
    assert!(plan.inputs.touch && plan.inputs.keys && plan.inputs.rotary);
    // 车机声明使用手机的麦克风、声音经其他途径传送：二者不在计划之内，场景不核对。
    assert!(plan.microphone.is_empty());
    assert_eq!(plan.audio.media, None);
    assert_eq!(plan.audio.guidance, None);
}

#[test]
fn a_car_that_keeps_its_features_to_itself_is_served_after_a_short_wait() {
    whole(&served(Manner {
        silent_about_features: true,
        ..Manner::default()
    }));
}
