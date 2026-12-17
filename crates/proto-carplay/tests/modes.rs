//! 模式：配件接管、归还主声音的命令，以及从手机的命令中读取主声音的归属。

use proto_carplay::modes::{
    initial, main_audio, modes_changed, take_main_audio, untake_main_audio, Entity, MainAudio,
};
use proto_carplay::plist::{parse, serialize, Value};

/// `changeModes` 中唯一的一项资源。
fn resource(command: &Value) -> &Value {
    assert_eq!(command.get("type"), Some(&Value::string("changeModes")));
    let Value::Dict(fields) = command else {
        panic!("不是字典");
    };
    assert_eq!(fields.len(), 2);
    let Some(Value::Dict(params)) = command.get("params") else {
        panic!("没有参数");
    };
    assert_eq!(params.len(), 1, "只涉及主声音：不带应用状态");
    match params.get("resources").and_then(Value::as_array) {
        Some([resource]) => resource,
        other => panic!("不是恰好一项资源：{other:?}"),
    }
}

#[test]
fn taking_the_main_audio_asks_for_it_as_user_initiated() {
    assert_eq!(
        resource(&take_main_audio()),
        &Value::dict([
            ("resourceID", Value::integer(2)),
            ("transferType", Value::integer(1)),
            ("transferPriority", Value::integer(500)),
            ("takeConstraint", Value::integer(500)),
            ("borrowConstraint", Value::integer(100)),
        ])
    );
}

#[test]
fn giving_the_main_audio_back_is_an_untake_and_nothing_else() {
    assert_eq!(
        resource(&untake_main_audio()),
        &Value::dict([
            ("resourceID", Value::integer(2)),
            ("transferType", Value::integer(2)),
        ])
    );
}

#[test]
fn the_commands_survive_the_wire_encoding() {
    for command in [
        take_main_audio(),
        untake_main_audio(),
        modes_changed(Entity::Phone, Entity::Accessory),
    ] {
        let wire = serialize(&command).expect("可以序列化");
        assert_eq!(parse(&wire), Ok(command));
    }
}

#[test]
fn who_has_the_main_audio_is_read_from_what_the_phone_says() {
    let phone =
        main_audio(&modes_changed(Entity::Phone, Entity::Phone)).expect("声明了主声音的归属");
    assert_eq!(
        phone,
        MainAudio {
            entity: Some(Entity::Phone),
            permanent: Some(Entity::Phone)
        }
    );
    assert_eq!(phone.owner(), Some(Entity::Phone));

    let accessory = main_audio(&modes_changed(Entity::Accessory, Entity::Accessory))
        .expect("声明了主声音的归属");
    assert_eq!(accessory.owner(), Some(Entity::Accessory));

    // 语音助手、来电借用主声音：当前由手机持有，长期归属仍为配件。
    let borrowed =
        main_audio(&modes_changed(Entity::Phone, Entity::Accessory)).expect("声明了主声音的归属");
    assert_eq!(
        borrowed,
        MainAudio {
            entity: Some(Entity::Phone),
            permanent: Some(Entity::Accessory)
        }
    );
    assert_eq!(borrowed.owner(), Some(Entity::Accessory));
}

fn said(resources: Vec<Value>) -> Value {
    Value::dict([
        ("type", Value::string("modesChanged")),
        (
            "params",
            Value::dict([("resources", Value::Array(resources))]),
        ),
    ])
}

#[test]
fn the_main_audio_is_found_among_the_other_resources_and_without_the_long_term_owner() {
    let bare = said(vec![
        Value::dict([
            ("resourceID", Value::integer(1)),
            ("entity", Value::integer(1)),
        ]),
        Value::dict([
            ("resourceID", Value::integer(2)),
            ("entity", Value::integer(2)),
        ]),
    ]);

    let read = main_audio(&bare).expect("声明了主声音的归属");

    assert_eq!(
        read,
        MainAudio {
            entity: Some(Entity::Accessory),
            permanent: None
        }
    );
    assert_eq!(read.owner(), Some(Entity::Accessory));
}

#[test]
fn an_owner_the_accessory_does_not_know_reads_as_not_given() {
    let unknown = said(vec![Value::dict([
        ("resourceID", Value::integer(2)),
        ("entity", Value::integer(7)),
        ("permanentEntity", Value::string("x")),
    ])]);

    let read = main_audio(&unknown).expect("声明了主声音的归属");

    assert_eq!(
        read,
        MainAudio {
            entity: None,
            permanent: None
        }
    );
    assert_eq!(read.owner(), None);
}

#[test]
fn commands_that_do_not_say_who_has_the_main_audio_read_as_nothing() {
    let screen_only = said(vec![Value::dict([
        ("resourceID", Value::integer(1)),
        ("entity", Value::integer(1)),
    ])]);
    let nothing = [
        Value::dict([
            ("type", Value::string("disableBluetooth")),
            ("params", Value::dict([])),
        ]),
        Value::dict([
            ("type", Value::string("modesChanged")),
            ("params", Value::dict([])),
        ]),
        Value::dict([("type", Value::string("modesChanged"))]),
        Value::dict([("params", Value::dict([]))]),
        screen_only,
        said(vec![]),
        Value::string("modesChanged"),
        take_main_audio(),
    ];

    for command in nothing {
        assert_eq!(main_audio(&command), None, "{command:?}");
    }
}

#[test]
fn at_the_start_the_accessory_holds_the_screen_and_with_sound_the_main_audio_too() {
    let resource = |id: i64| {
        Value::dict([
            ("resourceID", Value::integer(id)),
            ("transferType", Value::integer(1)),
            ("transferPriority", Value::integer(100)),
            ("takeConstraint", Value::integer(100)),
            ("borrowConstraint", Value::integer(100)),
            ("unborrowConstraint", Value::integer(100)),
        ])
    };

    assert_eq!(
        initial(true).get("resources"),
        Some(&Value::Array(vec![resource(1), resource(2)]))
    );
    assert_eq!(
        initial(false).get("resources"),
        Some(&Value::Array(vec![resource(1)]))
    );
    assert_eq!(
        initial(true).get("appStates"),
        initial(false).get("appStates")
    );
    assert_eq!(
        initial(false)
            .get("appStates")
            .and_then(Value::as_array)
            .map(<[Value]>::len),
        Some(3)
    );
}
