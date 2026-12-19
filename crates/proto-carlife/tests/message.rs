//! 各种消息的正文：对照逐字节写出的例子，以及缺失、越界与多余的字段。

use proto_carlife::message::{
    self, car, key, phone, Action, Contact, Contacts, Device, Encoder, Feature, FrameRate, Matched,
    Module, Pcm, Pressed, Sound, Spot, Version, MOST_CONTACTS, MOST_LISTED, MOST_TEXT,
};
use proto_carlife::proto::{Malformed, Writer};
use proto_carlife::wire::{from_car, Channel};

/// 车机发出的各个消息号及其所在的通道。
const FROM_CAR: [(u32, Channel); 28] = [
    (car::VERSION, Channel::Command),
    (car::DEVICE, Channel::Command),
    (car::ENCODER, Channel::Command),
    (car::START, Channel::Command),
    (car::PAUSE, Channel::Command),
    (car::RESET, Channel::Command),
    (car::FRAME_RATE, Channel::Command),
    (car::PAUSE_MEDIA, Channel::Command),
    (car::STATISTICS, Channel::Command),
    (car::MODULE, Channel::Command),
    (car::CHALLENGE, Channel::Command),
    (car::VERDICT, Channel::Command),
    (car::AUTHENTICATED, Channel::Command),
    (car::FEATURES, Channel::Command),
    (car::PUBLIC_KEY, Channel::Command),
    (car::KEY_RECEIVED, Channel::Command),
    (car::CIPHER_ON, Channel::Command),
    (car::MICROPHONE, Channel::Voice),
    (car::ACTION, Channel::Touch),
    (car::DOWN, Channel::Touch),
    (car::UP, Channel::Touch),
    (car::MOVE, Channel::Touch),
    (car::CLICK, Channel::Touch),
    (car::DOUBLE_CLICK, Channel::Touch),
    (car::LONG_PRESS, Channel::Touch),
    (car::KEY, Channel::Touch),
    (car::BEGIN, Channel::Touch),
    (car::CONTACTS, Channel::Touch),
];

/// 手机发出的各个消息号及其所在的通道。
const FROM_PHONE: [(u32, Channel); 22] = [
    (phone::MATCH, Channel::Command),
    (phone::DEVICE, Channel::Command),
    (phone::ENCODER_READY, Channel::Command),
    (phone::FRAME_RATE_SET, Channel::Command),
    (phone::FOREGROUND, Channel::Command),
    (phone::BACKGROUND, Channel::Command),
    (phone::MICROPHONE_WAKE, Channel::Command),
    (phone::MICROPHONE_END, Channel::Command),
    (phone::MICROPHONE_START, Channel::Command),
    (phone::MODULES, Channel::Command),
    (phone::ANSWER, Channel::Command),
    (phone::VERDICT_SEEN, Channel::Command),
    (phone::FEATURES_WANTED, Channel::Command),
    (phone::EXIT, Channel::Command),
    (phone::PUBLIC_KEY_WANTED, Channel::Command),
    (phone::KEY, Channel::Command),
    (phone::CIPHER_READY, Channel::Command),
    (phone::PICTURE, Channel::Video),
    (phone::HEARTBEAT, Channel::Video),
    (phone::MEDIA_PAUSE, Channel::Media),
    (phone::MEDIA_RESUME, Channel::Media),
    (phone::VOICE_INTERRUPT, Channel::Voice),
];

#[test]
fn every_message_number_names_its_channel_and_its_sender() {
    for (id, channel) in FROM_CAR {
        assert_eq!(Channel::of(id), Some(channel), "{id:#x}");
        assert!(from_car(id), "{id:#x}");
    }
    for (id, channel) in FROM_PHONE {
        assert_eq!(Channel::of(id), Some(channel), "{id:#x}");
        assert!(!from_car(id), "{id:#x}");
    }

    let mut all: Vec<u32> = FROM_CAR
        .iter()
        .chain(&FROM_PHONE)
        .map(|(id, _)| *id)
        .collect();
    for channel in [Channel::Media, Channel::Guidance, Channel::Voice] {
        let sound = Sound::on(channel).expect("该通道承载声音");
        for id in [sound.start, sound.data, sound.stop] {
            assert_eq!(Channel::of(id), Some(channel), "{id:#x}");
            assert!(!from_car(id), "{id:#x}");
            all.push(id);
        }
    }
    let listed = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), listed, "消息号不应当重复");
}

#[test]
fn the_message_numbers_are_those_of_the_protocol() {
    let from_car = [
        0x0001_8001,
        0x0001_8003,
        0x0001_8007,
        0x0001_8009,
        0x0001_800A,
        0x0001_800B,
        0x0001_800C,
        0x0001_800E,
        0x0001_8027,
        0x0001_8028,
        0x0001_8048,
        0x0001_804A,
        0x0001_804C,
        0x0001_8052,
        0x0001_806B,
        0x0001_806D,
        0x0001_806F,
        0x0005_8001,
        0x0006_8001,
        0x0006_8002,
        0x0006_8003,
        0x0006_8004,
        0x0006_8005,
        0x0006_8006,
        0x0006_8007,
        0x0006_8008,
        0x0006_800A,
        0x0006_800E,
    ];
    assert_eq!(FROM_CAR.map(|(id, _)| id), from_car);

    let from_phone = [
        0x0001_0002,
        0x0001_0004,
        0x0001_0008,
        0x0001_000D,
        0x0001_001B,
        0x0001_001C,
        0x0001_0022,
        0x0001_0023,
        0x0001_0024,
        0x0001_0026,
        0x0001_0049,
        0x0001_004B,
        0x0001_0051,
        0x0001_0059,
        0x0001_006A,
        0x0001_006C,
        0x0001_006E,
        0x0002_0001,
        0x0002_0002,
        0x0003_0003,
        0x0003_0004,
        0x0005_0006,
    ];
    assert_eq!(FROM_PHONE.map(|(id, _)| id), from_phone);
}

#[test]
fn only_the_three_sound_channels_carry_sound() {
    for channel in Channel::ALL {
        let carries = matches!(channel, Channel::Media | Channel::Guidance | Channel::Voice);
        assert_eq!(Sound::on(channel).is_some(), carries, "{channel:?}");
    }
    assert_eq!(
        Sound::on(Channel::Media),
        Some(Sound {
            start: 0x0003_0001,
            data: 0x0003_0006,
            stop: 0x0003_0002,
        })
    );
    assert_eq!(
        Sound::on(Channel::Guidance),
        Some(Sound {
            start: 0x0004_0001,
            data: 0x0004_0003,
            stop: 0x0004_0002,
        })
    );
    assert_eq!(
        Sound::on(Channel::Voice),
        Some(Sound {
            start: 0x0005_0002,
            data: 0x0005_0003,
            stop: 0x0005_0004,
        })
    );
}

#[test]
fn the_version_is_two_numbers_and_the_minor_may_be_left_out() {
    let version = Version { major: 1, minor: 0 };
    assert_eq!(&version.encode()[..], [0x08, 1, 0x10, 0]);
    assert_eq!(Version::parse(&version.encode()), Ok(version));
    assert_eq!(
        Version::parse(&[0x08, 4]),
        Ok(Version { major: 4, minor: 0 })
    );
    assert_eq!(Version::parse(&[0x10, 1]), Err(Malformed), "主版本不可省略");
    assert_eq!(Version::parse(&[0x08]), Err(Malformed));
}

#[test]
fn whether_the_versions_match_is_one_for_yes_and_two_for_no() {
    assert_eq!(&Matched(true).encode()[..], [0x08, 1]);
    assert_eq!(&Matched(false).encode()[..], [0x08, 2]);
    assert_eq!(Matched::parse(&[0x08, 1]), Ok(Matched(true)));
    assert_eq!(Matched::parse(&[0x08, 2]), Ok(Matched(false)));
    assert_eq!(Matched::parse(&[0x08, 0]), Ok(Matched(false)));
    assert_eq!(Matched::parse(&[]), Err(Malformed));
}

#[test]
fn the_device_is_told_in_texts_under_their_own_numbers() {
    let device = Device {
        os: "Android".into(),
        brand: "Example".into(),
        manufacturer: "Example Works".into(),
        model: "Relay".into(),
        release: "11".into(),
        sdk: "30".into(),
        level: 30,
        app: "4.0.0".into(),
    };
    let expected = Writer::new()
        .text(1, "Android")
        .text(4, "Example")
        .text(13, "Example Works")
        .text(14, "Relay")
        .text(19, "11")
        .text(20, "30")
        .number(21, 30)
        .text(24, "4.0.0")
        .finish();
    assert_eq!(device.encode(), expected);
    assert_eq!(Device::parse(&expected), Ok(device));
}

#[test]
fn a_device_with_nothing_to_tell_is_an_empty_body_and_an_empty_body_a_device() {
    assert!(Device::default().encode().is_empty());
    assert_eq!(Device::parse(&[]), Ok(Device::default()));

    // 其余的各项（主板、序列号等）不被保留。
    let others = Writer::new().text(2, "board").text(16, "serial").finish();
    assert_eq!(Device::parse(&others), Ok(Device::default()));
}

#[test]
fn a_long_text_of_the_device_is_cut_where_a_character_ends() {
    let long = "车".repeat(40);
    let body = Writer::new().text(14, &long).finish();
    let device = Device::parse(&body).expect("正文合乎编码");

    assert!(device.model.len() <= MOST_TEXT);
    assert_eq!(device.model, "车".repeat(MOST_TEXT / 3));

    assert_eq!(MOST_TEXT, 64);
    let exact = "a".repeat(64);
    let body = Writer::new().text(1, &exact).finish();
    assert_eq!(Device::parse(&body).expect("正文合乎编码").os, exact);
    let longer = "a".repeat(65);
    let body = Writer::new().text(1, &longer).finish();
    assert_eq!(Device::parse(&body).expect("正文合乎编码").os, exact);
}

#[test]
fn a_negative_level_of_the_device_is_refused() {
    let body = Writer::new().int(21, -1).finish();
    assert_eq!(Device::parse(&body), Err(Malformed));
}

#[test]
fn the_picture_is_width_height_and_frames_a_second() {
    let encoder = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    };
    assert_eq!(
        &encoder.encode()[..],
        [0x08, 0x80, 0x0A, 0x10, 0xD0, 0x05, 0x18, 30]
    );
    assert_eq!(Encoder::parse(&encoder.encode()), Ok(encoder));

    let unstated = Writer::new().number(1, 800).number(2, 480).finish();
    assert_eq!(
        Encoder::parse(&unstated),
        Ok(Encoder {
            width: 800,
            height: 480,
            frame_rate: 0,
        })
    );
}

#[test]
fn a_picture_without_a_side_or_with_a_negative_one_is_refused() {
    let cases = [
        Writer::new().number(1, 800).finish(),
        Writer::new().number(2, 480).finish(),
        Writer::new().int(1, -800).number(2, 480).finish(),
        Writer::new().number(1, 800).int(2, -480).finish(),
        Writer::new()
            .number(1, 800)
            .number(2, 480)
            .int(3, -1)
            .finish(),
        Writer::new().number(1, 1 << 40).number(2, 480).finish(),
    ];
    for body in cases {
        assert_eq!(Encoder::parse(&body), Err(Malformed), "{body:?}");
    }
}

#[test]
fn the_frames_a_second_are_one_number() {
    assert_eq!(&FrameRate(25).encode()[..], [0x08, 25]);
    assert_eq!(FrameRate::parse(&[0x08, 25]), Ok(FrameRate(25)));
    assert_eq!(FrameRate::parse(&[]), Err(Malformed));
}

#[test]
fn the_state_of_a_module_is_two_numbers_and_a_list_counts_its_entries() {
    let microphone = Module {
        module: Module::MICROPHONE,
        status: 1,
    };
    assert_eq!(&microphone.encode()[..], [0x08, 6, 0x10, 1]);
    assert_eq!(Module::parse(&microphone.encode()), Ok(microphone));
    assert_eq!(Module::parse(&[0x08, 6]), Err(Malformed));

    assert_eq!((Module::WIRELESS, Module::MULTIPLEXED), (5, 8));
    let connection = Module {
        module: Module::CONNECTION,
        status: Module::WIRELESS,
    };
    let list = Module::encode_list(&[microphone, connection]);
    assert_eq!(
        &list[..],
        [0x08, 2, 0x12, 4, 0x08, 6, 0x10, 1, 0x12, 4, 0x08, 5, 0x10, 5]
    );
    assert_eq!(Module::parse_list(&list), Ok(vec![microphone, connection]));
    assert_eq!(Module::parse_list(&[]), Ok(vec![]));
}

#[test]
fn a_list_with_a_broken_entry_or_too_many_entries_is_refused() {
    let broken = Writer::new().bytes(2, &[0x08, 6]).finish();
    assert_eq!(Module::parse_list(&broken), Err(Malformed));

    let entry = Module {
        module: 1,
        status: 0,
    };
    let full = vec![entry; MOST_LISTED];
    assert_eq!(Module::parse_list(&Module::encode_list(&full)), Ok(full));
    let over = vec![entry; MOST_LISTED + 1];
    assert_eq!(
        Module::parse_list(&Module::encode_list(&over)),
        Err(Malformed)
    );
}

fn features(body: &[u8]) -> Result<Vec<(String, i32)>, Malformed> {
    let mut listed = Vec::new();
    Feature::parse_list(body, |feature| {
        listed.push((feature.name.to_owned(), feature.value));
    })?;
    Ok(listed)
}

#[test]
fn the_features_of_a_car_are_names_with_values() {
    let list = [
        Feature {
            name: Feature::MICROPHONE,
            value: 0,
        },
        Feature {
            name: Feature::ENCRYPTION,
            value: 1,
        },
    ];
    let body = Feature::encode_list(&list);
    let entry = |name: &str, value| Writer::new().text(1, name).int(2, value).finish();
    let expected = Writer::new()
        .number(1, 2)
        .bytes(2, &entry("VOICE_MIC", 0))
        .bytes(2, &entry("CONTENT_ENCRYPTION", 1))
        .finish();
    assert_eq!(body, expected);
    assert_eq!(
        features(&body),
        Ok(vec![
            ("VOICE_MIC".to_owned(), 0),
            ("CONTENT_ENCRYPTION".to_owned(), 1)
        ])
    );
    assert_eq!(features(&[]), Ok(vec![]));
}

#[test]
fn a_list_of_features_with_a_broken_entry_gives_none_of_them() {
    let good = Writer::new().text(1, "VOICE_MIC").int(2, 0).finish();
    let nameless = Writer::new().int(2, 1).finish();
    let valueless = Writer::new().text(1, "FOCUS_UI").finish();

    for bad in [nameless, valueless] {
        let body = Writer::new().bytes(2, &good).bytes(2, &bad).finish();
        let mut seen = 0;
        let parsed = Feature::parse_list(&body, |_| seen += 1);
        assert_eq!(parsed, Err(Malformed));
        assert_eq!(seen, 0, "格式不符时一项也不应当交出");
    }

    let mut writer = Writer::new();
    for _ in 0..MOST_LISTED {
        writer = writer.bytes(2, &good);
    }
    let full = writer.finish();
    assert_eq!(
        features(&full).map(|listed| listed.len()),
        Ok(MOST_LISTED),
        "恰在上限之内"
    );
    let over = [&full[..], &Writer::new().bytes(2, &good).finish()[..]].concat();
    assert_eq!(features(&over), Err(Malformed));
}

#[test]
fn the_names_of_the_features_are_those_the_car_uses() {
    assert_eq!(Feature::MICROPHONE, "VOICE_MIC");
    assert_eq!(Feature::SOUND_PATH, "AUDIO_TRANSMISSION_MODE");
    assert_eq!(Feature::MEDIA_RATE, "MEDIA_SAMPLE_RATE");
    assert_eq!(Feature::ENCRYPTION, "CONTENT_ENCRYPTION");
    assert_eq!(Feature::CONNECTION, "CONNECT_TYPE");
    assert_eq!(Feature::AAC, "AAC_SUPPORT");
}

#[test]
fn the_format_of_a_sound_is_rate_channels_and_bits() {
    let pcm = Pcm {
        sample_rate: 48_000,
        channels: 2,
        bits: 16,
    };
    assert_eq!(
        &pcm.encode()[..],
        [0x08, 0x80, 0xF7, 0x02, 0x10, 2, 0x18, 16]
    );
    assert_eq!(Pcm::parse(&pcm.encode()), Ok(pcm));
    for missing in 1..=3u32 {
        let mut writer = Writer::new();
        for number in (1..=3).filter(|number| *number != missing) {
            writer = writer.number(number, 1);
        }
        assert_eq!(Pcm::parse(&writer.finish()), Err(Malformed), "{missing}");
    }
}

#[test]
fn a_text_alone_and_a_flag_alone_are_under_number_one() {
    assert_eq!(
        &message::with_text("2.0;abc")[..],
        [0x0A, 7, b'2', b'.', b'0', b';', b'a', b'b', b'c']
    );
    assert_eq!(message::text(&message::with_text("2.0;abc")), Ok("2.0;abc"));
    assert_eq!(message::text(&[]), Err(Malformed));
    assert_eq!(message::text(&[0x0A, 1, 0xFF]), Err(Malformed), "不是文本");

    assert_eq!(&message::with_flag(true)[..], [0x08, 1]);
    assert_eq!(message::flag(&message::with_flag(true)), Ok(true));
    assert_eq!(message::flag(&message::with_flag(false)), Ok(false));
    assert_eq!(message::flag(&[]), Err(Malformed));
}

#[test]
fn a_spot_is_two_numbers_that_may_be_negative() {
    let spot = Spot { x: 640, y: 360 };
    assert_eq!(&spot.encode()[..], [0x08, 0x80, 0x05, 0x10, 0xE8, 0x02]);
    assert_eq!(Spot::parse(&spot.encode()), Ok(spot));

    let outside = Spot { x: -3, y: 100_000 };
    assert_eq!(Spot::parse(&outside.encode()), Ok(outside));
    assert_eq!(Spot::parse(&[0x08, 1]), Err(Malformed));
}

#[test]
fn a_touch_action_is_a_code_with_one_or_two_spots() {
    let single = Action {
        code: Action::DOWN,
        first: Some(Spot { x: 10, y: 20 }),
        second: None,
    };
    assert_eq!(&single.encode()[..], [0x08, 0, 0x10, 10, 0x18, 20]);
    assert_eq!(Action::parse(&single.encode()), Ok(single));

    let double = Action {
        code: Action::ANOTHER_DOWN | 1 << 8,
        first: Some(Spot { x: 10, y: 20 }),
        second: Some(Spot { x: 30, y: 40 }),
    };
    assert_eq!(Action::parse(&double.encode()), Ok(double));
    assert_eq!(double.kind(), Action::ANOTHER_DOWN);
    assert_eq!(double.index(), 1);

    let lifted = Action {
        code: Action::UP,
        first: None,
        second: None,
    };
    assert_eq!(&lifted.encode()[..], [0x08, 1]);
    assert_eq!(Action::parse(&lifted.encode()), Ok(lifted));
    assert_eq!(
        Action::parse(&[0x10, 10, 0x18, 20]),
        Err(Malformed),
        "动作码不可省略"
    );
}

#[test]
fn a_second_spot_written_as_zeroes_is_no_second_spot() {
    let body = Writer::new()
        .int(1, Action::MOVE)
        .int(2, 5)
        .int(3, 6)
        .int(4, 0)
        .int(5, 0)
        .finish();
    assert_eq!(
        Action::parse(&body),
        Ok(Action {
            code: Action::MOVE,
            first: Some(Spot { x: 5, y: 6 }),
            second: None,
        })
    );

    // 只有一个坐标为零的第二个触点仍是一个触点。
    for (x, y) in [(0, 40), (30, 0)] {
        let edge = Action {
            code: Action::MOVE,
            first: Some(Spot { x: 5, y: 6 }),
            second: Some(Spot { x, y }),
        };
        assert_eq!(Action::parse(&edge.encode()), Ok(edge));
    }

    // 只给出了一个坐标的触点不成其为触点。
    let half = Writer::new().int(1, Action::MOVE).int(2, 5).finish();
    assert_eq!(Action::parse(&half).expect("正文合乎编码").first, None);
}

#[test]
fn the_kinds_of_action_are_those_of_the_platform_the_car_runs() {
    assert_eq!(
        [
            Action::DOWN,
            Action::UP,
            Action::MOVE,
            Action::CANCEL,
            Action::ANOTHER_DOWN,
            Action::ANOTHER_UP
        ],
        [0, 1, 2, 3, 5, 6]
    );
    let action = |code| Action {
        code,
        first: None,
        second: None,
    };
    assert_eq!(action(0x0206).kind(), Action::ANOTHER_UP);
    assert_eq!(action(0x0206).index(), 2);
    assert_eq!(action(-1).kind(), 0xFF);
    assert_eq!(action(-1).index(), 0xFF);
}

#[test]
fn all_the_contacts_are_a_code_then_five_bytes_each() {
    let contacts = [
        Contact {
            id: 0,
            x: 0x0102,
            y: 0x0304,
        },
        Contact {
            id: 3,
            x: 0xFFFF,
            y: 0,
        },
    ];
    let whole = Contacts::new(0x0105, &contacts);
    assert_eq!(
        &whole.encode()[..],
        [0, 0, 1, 5, 0, 1, 2, 3, 4, 3, 0xFF, 0xFF, 0, 0]
    );
    let parsed = Contacts::parse(&whole.encode()).expect("正文合乎格式");
    assert_eq!(parsed, whole);
    assert_eq!(parsed.contacts(), contacts);
    assert_eq!(parsed.action().kind(), Action::ANOTHER_DOWN);
    assert_eq!(parsed.action().index(), 1);

    let none = Contacts::parse(&[0, 0, 0, 1]).expect("没有触点的正文合乎格式");
    assert_eq!(none.code, Action::UP);
    assert!(none.contacts().is_empty());
}

#[test]
fn contacts_that_do_not_fill_whole_entries_or_are_too_many_are_refused() {
    for length in [0, 1, 3, 5, 8, 13] {
        assert_eq!(
            Contacts::parse(&vec![0; length]),
            Err(Malformed),
            "{length}"
        );
    }
    assert_eq!(MOST_CONTACTS, 10);
    let most = vec![0; 4 + 5 * MOST_CONTACTS];
    assert_eq!(
        Contacts::parse(&most)
            .expect("恰在上限之内")
            .contacts()
            .len(),
        MOST_CONTACTS
    );
    let over = vec![0; 4 + 5 * (MOST_CONTACTS + 1)];
    assert_eq!(Contacts::parse(&over), Err(Malformed));

    let many = [Contact { id: 1, x: 2, y: 3 }; MOST_CONTACTS + 4];
    assert_eq!(Contacts::new(0, &many).contacts().len(), MOST_CONTACTS);
}

#[test]
fn a_key_of_the_car_is_one_number() {
    assert_eq!(&Pressed(key::BACK).encode()[..], [0x08, 0x0E]);
    assert_eq!(Pressed::parse(&[0x08, 0x0E]), Ok(Pressed(key::BACK)));
    assert_eq!(Pressed::parse(&[]), Err(Malformed));
    assert_eq!(
        Pressed::parse(&Writer::new().int(1, -1).finish()),
        Err(Malformed)
    );
}

#[test]
fn the_key_codes_are_those_of_the_protocol() {
    assert_eq!(
        [
            key::HOME,
            key::CALL,
            key::HANG_UP,
            key::NEXT_ITEM,
            key::PREVIOUS_ITEM,
            key::BACK,
            key::PREVIOUS_TRACK,
            key::NEXT_TRACK,
            key::VOLUME_DOWN,
            key::VOLUME_UP,
            key::MUTE,
            key::SELECT,
            key::LEFT,
            key::RIGHT,
            key::UP,
            key::DOWN,
            key::PLAY,
            key::STOP,
            key::VOICE
        ],
        [1, 2, 3, 6, 7, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 31, 32, 33]
    );
}

#[test]
fn unknown_fields_do_not_disturb_the_known_ones() {
    let body = Writer::new()
        .text(90, "新的字段")
        .number(1, 1024)
        .number(91, 7)
        .number(2, 600)
        .bytes(92, &[1, 2, 3])
        .finish();
    assert_eq!(
        Encoder::parse(&body),
        Ok(Encoder {
            width: 1024,
            height: 600,
            frame_rate: 0,
        })
    );
}

#[test]
fn a_body_that_breaks_the_encoding_is_refused_by_every_message() {
    let broken: &[u8] = &[0x0B];
    assert_eq!(Version::parse(broken), Err(Malformed));
    assert_eq!(Matched::parse(broken), Err(Malformed));
    assert_eq!(Device::parse(broken), Err(Malformed));
    assert_eq!(Encoder::parse(broken), Err(Malformed));
    assert_eq!(FrameRate::parse(broken), Err(Malformed));
    assert_eq!(Module::parse(broken), Err(Malformed));
    assert_eq!(Module::parse_list(broken), Err(Malformed));
    assert_eq!(features(broken), Err(Malformed));
    assert_eq!(Pcm::parse(broken), Err(Malformed));
    assert_eq!(Spot::parse(broken), Err(Malformed));
    assert_eq!(Action::parse(broken), Err(Malformed));
    assert_eq!(Pressed::parse(broken), Err(Malformed));
    assert_eq!(message::text(broken), Err(Malformed));
    assert_eq!(message::flag(broken), Err(Malformed));
}
