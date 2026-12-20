//! 各种消息：每一种对照逐字节写出的例子，必需的字段缺失时不予采用，未知的字段不影响已知的字段。

use box_sim::Rng;
use bytes::Bytes;
use message_coding::{Malformed, Writer};
use proto_androidauto::message::{
    action, audio_focus, codec, driving, key, sensing, stamped, stream, tier_of, tier_size, Ack,
    AudioConfig, AudioFocus, Batch, Binding, Choice, Config, Event, Keystroke, Microphone,
    MicrophoneWanted, Offer, Open, Ping, Pointer, Report, Screen, SensorWanted, Service, Services,
    Start, Status, Unit, Version, VideoConfig, VideoFocus, VideoFocusWanted, Wanted, RATE_SIXTY,
    RATE_THIRTY,
};

/// 末尾另有一个未知的字段的正文。
fn with_unknown(body: &[u8]) -> Vec<u8> {
    let unknown = Writer::new().text(900, "?").number(901, 7).finish();
    [body, &unknown[..]].concat()
}

#[test]
fn the_message_numbers_and_the_values_are_those_of_the_protocol() {
    use proto_androidauto::message::{
        action, audio_focus, audio_wanted, bye, codec, control, driving, input, key, media,
        navigation, sensing, sensor, stream, video_focus, RATE_SIXTY, RATE_THIRTY,
    };
    let on_control = [
        control::VERSION,
        control::VERSION_ANSWER,
        control::HANDSHAKE,
        control::AUTHENTICATED,
        control::SERVICES_WANTED,
        control::SERVICES,
        control::OPEN,
        control::OPENED,
        control::PING,
        control::PONG,
        control::NAVIGATION_FOCUS_WANTED,
        control::NAVIGATION_FOCUS,
        control::BYE,
        control::BYE_ANSWER,
        control::VOICE_SESSION,
        control::AUDIO_FOCUS_WANTED,
        control::AUDIO_FOCUS,
    ];
    let expected = [1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 13, 14, 15, 16, 17, 18, 19];
    assert_eq!(on_control, expected);
    let on_media = [
        media::DATA,
        media::CODEC,
        media::SETUP,
        media::START,
        media::STOP,
        media::CONFIG,
        media::ACK,
        media::MICROPHONE_WANTED,
        media::MICROPHONE,
        media::VIDEO_FOCUS_WANTED,
        media::VIDEO_FOCUS,
    ];
    let expected = [
        0, 1, 0x8000, 0x8001, 0x8002, 0x8003, 0x8004, 0x8005, 0x8006, 0x8007, 0x8008,
    ];
    assert_eq!(on_media, expected);
    let on_input = [input::REPORT, input::BINDING, input::BOUND];
    assert_eq!(on_input, [0x8001, 0x8002, 0x8003]);
    let on_sensors = [sensor::WANTED, sensor::STARTED, sensor::BATCH];
    assert_eq!(on_sensors, [0x8001, 0x8002, 0x8003]);

    assert_eq!([codec::PCM, codec::H264], [1, 3]);
    let streams = [
        stream::GUIDANCE,
        stream::SYSTEM,
        stream::MEDIA,
        stream::TELEPHONY,
    ];
    assert_eq!(streams, [1, 2, 3, 4]);
    let focuses = [
        video_focus::PROJECTED,
        video_focus::NATIVE,
        video_focus::NATIVE_TRANSIENT,
    ];
    assert_eq!(focuses, [1, 2, 3]);
    let wanted = [
        audio_wanted::GAIN,
        audio_wanted::TRANSIENT,
        audio_wanted::TRANSIENT_MAY_DUCK,
        audio_wanted::RELEASE,
    ];
    assert_eq!(wanted, [1, 2, 3, 4]);
    let granted = [
        audio_focus::GAIN,
        audio_focus::GAIN_TRANSIENT,
        audio_focus::LOSS,
        audio_focus::LOSS_CAN_DUCK,
        audio_focus::LOSS_TRANSIENT,
    ];
    assert_eq!(granted, [1, 2, 3, 4, 5]);
    assert_eq!([navigation::NATIVE, navigation::PROJECTED], [1, 2]);
    assert_eq!([bye::USER, bye::SWITCH, bye::UNSUPPORTED], [1, 2, 3]);
    let actions = [
        action::DOWN,
        action::UP,
        action::MOVED,
        action::POINTER_DOWN,
        action::POINTER_UP,
    ];
    assert_eq!(actions, [0, 1, 2, 5, 6]);
    let keys = [
        key::HOME,
        key::BACK,
        key::CALL,
        key::END_CALL,
        key::UP,
        key::DOWN,
        key::LEFT,
        key::RIGHT,
        key::SELECT,
        key::VOLUME_UP,
        key::VOLUME_DOWN,
        key::MENU,
        key::VOICE,
        key::PLAY_PAUSE,
        key::STOP,
        key::NEXT,
        key::PREVIOUS,
        key::REWIND,
        key::FAST_FORWARD,
        key::PLAY,
        key::PAUSE,
        key::MUTE,
        key::ROTARY,
    ];
    let expected = [
        3, 4, 5, 6, 19, 20, 21, 22, 23, 24, 25, 82, 84, 85, 86, 87, 88, 89, 90, 126, 127, 164,
        65_536,
    ];
    assert_eq!(keys, expected);
    assert_eq!([sensing::NIGHT, sensing::DRIVING], [10, 13]);
    let limits = [
        driving::UNRESTRICTED,
        driving::NO_VIDEO,
        driving::NO_KEYBOARD,
        driving::NO_CONFIG,
        driving::LIMIT_MESSAGE,
        driving::MOVING,
    ];
    assert_eq!(limits, [0, 1, 2, 8, 16, 27]);
    assert_eq!([RATE_SIXTY, RATE_THIRTY], [1, 2]);
}

#[test]
fn the_version_is_four_bytes_and_its_answer_six() {
    let version = Version { major: 1, minor: 6 };
    assert_eq!(version.request(), [0, 1, 0, 6]);
    assert_eq!(version.answer(Version::MATCH), [0, 1, 0, 6, 0, 0]);
    assert_eq!(
        Version {
            major: 0x0102,
            minor: 0x0304
        }
        .answer(Version::MISMATCH),
        [1, 2, 3, 4, 0xFF, 0xFF]
    );

    assert_eq!(Version::read(&[0, 1, 0, 6]), Some(version));
    assert_eq!(
        Version::read_answer(&[0, 1, 0, 7, 0xFF, 0xFF]),
        Some((Version { major: 1, minor: 7 }, Version::MISMATCH))
    );
    // 其后的字节不读；不足时没有。
    assert_eq!(Version::read(&[0, 1, 0, 6, 9, 9, 9]), Some(version));
    assert_eq!(
        Version::read_answer(&[0, 1, 0, 6, 0, 0, 0x0A, 0x00]),
        Some((version, Version::MATCH))
    );
    for len in 0..4 {
        assert_eq!(Version::read(&[0, 1, 0, 6][..len]), None);
    }
    for len in 0..6 {
        assert_eq!(Version::read_answer(&[0, 1, 0, 6, 0, 0][..len]), None);
    }
}

#[test]
fn a_status_is_one_signed_number() {
    assert_eq!(&Status::SUCCESS.write()[..], [0x08, 0x00]);
    assert_eq!(Status::read(&[0x08, 0x00]), Ok(Status(0)));
    let failed = Status(-2).write();
    assert_eq!(failed.len(), 11, "负数按补码写出");
    assert_eq!(Status::read(&failed), Ok(Status(-2)));
    assert_eq!(Status::read(&with_unknown(&failed)), Ok(Status(-2)));
    assert_eq!(Status::read(&[]), Err(Malformed));
    assert_eq!(Status::read(&[0x08]), Err(Malformed));
}

#[test]
fn the_phone_names_itself_when_asking_for_the_services() {
    let wanted = Wanted {
        name: "Pixel".into(),
        label: "Android".into(),
    };
    let body = wanted.write();
    let mut expected = vec![0x22, 7];
    expected.extend(b"Android");
    expected.extend([0x2A, 5]);
    expected.extend(b"Pixel");
    assert_eq!(&body[..], expected);
    assert_eq!(Wanted::read(&body), Ok(wanted.clone()));
    assert_eq!(Wanted::read(&with_unknown(&body)), Ok(wanted));
    // 两项均可省略：较早的手机不报告名称。
    assert_eq!(Wanted::read(&[]), Ok(Wanted::default()));
    assert_eq!(Wanted::read(&[0x22]), Err(Malformed));
}

fn video() -> Service {
    Service {
        channel: 1,
        offer: Offer::Video(vec![VideoConfig {
            tier: 2,
            rate: RATE_THIRTY,
            margin_width: 0,
            margin_height: 0,
            density: 160,
        }]),
    }
}

fn media() -> Service {
    Service {
        channel: 2,
        offer: Offer::Audio {
            stream: stream::MEDIA,
            formats: vec![AudioConfig {
                rate: 48_000,
                bits: 16,
                channels: 2,
            }],
        },
    }
}

fn services() -> Services {
    Services {
        services: vec![
            video(),
            media(),
            Service {
                channel: 3,
                offer: Offer::Microphone(AudioConfig {
                    rate: 16_000,
                    bits: 16,
                    channels: 1,
                }),
            },
            Service {
                channel: 4,
                offer: Offer::Input {
                    keys: vec![key::HOME, key::BACK, key::ROTARY],
                    screen: Some(Screen {
                        width: 1280,
                        height: 720,
                    }),
                },
            },
            Service {
                channel: 5,
                offer: Offer::Sensors(vec![sensing::NIGHT, sensing::DRIVING]),
            },
        ],
        unit: Unit {
            make: "Make".into(),
            model: "Model".into(),
            year: "2026".into(),
            vehicle: "id".into(),
            head_make: "Head".into(),
            head_model: "Unit".into(),
            build: "b1".into(),
            version: "1.0".into(),
        },
        right_hand_drive: true,
        name: "Box".into(),
    }
}

#[test]
fn each_kind_of_service_is_written_field_by_field() {
    // 每一项服务是整条消息中编号 1 的一段；只有一项服务、其余各项均为空时，其后是各个空的文本。
    let only = |service: Service| {
        let body = Services {
            services: vec![service],
            ..Services::default()
        }
        .write();
        let length = usize::from(body[1]);
        assert_eq!(body[0], 0x0A);
        body.slice(2..2 + length)
    };

    // 画面：通道 1；接收的一方，编码为 H.264，一种配置（第 2 档、每秒 30 帧、不留边、密度 160），通话期间可用。
    let config = [0x08, 2, 0x10, 2, 0x18, 0, 0x20, 0, 0x28, 0xA0, 0x01];
    let mut sink = vec![0x08, 3, 0x22, 11];
    sink.extend(config);
    sink.extend([0x28, 1]);
    let mut expected = vec![0x08, 1, 0x1A, sink.len() as u8];
    expected.extend(&sink);
    assert_eq!(&only(video())[..], expected);

    // 媒体的声音：通道 2；接收的一方，未压缩，用途为媒体，一种格式（48000、16 位、双声道）。
    let format = [0x08, 0x80, 0xF7, 0x02, 0x10, 16, 0x18, 2];
    let mut sink = vec![0x08, 1, 0x10, 3, 0x1A, 8];
    sink.extend(format);
    sink.extend([0x28, 1]);
    let mut expected = vec![0x08, 2, 0x1A, sink.len() as u8];
    expected.extend(&sink);
    assert_eq!(&only(media())[..], expected);

    // 麦克风：通道 3；提供的一方，未压缩，格式为 16000、16 位、单声道。
    let microphone = Service {
        channel: 3,
        offer: Offer::Microphone(AudioConfig {
            rate: 16_000,
            bits: 16,
            channels: 1,
        }),
    };
    assert_eq!(
        &only(microphone)[..],
        [0x08, 3, 0x2A, 11, 0x08, 1, 0x12, 7, 0x08, 0x80, 0x7D, 0x10, 16, 0x18, 1]
    );

    // 输入：通道 4；成组写出的键码，触摸屏的宽与高。
    let input = Service {
        channel: 4,
        offer: Offer::Input {
            keys: vec![3, 4],
            screen: Some(Screen {
                width: 800,
                height: 480,
            }),
        },
    };
    assert_eq!(
        &only(input)[..],
        [0x08, 4, 0x22, 12, 0x0A, 2, 3, 4, 0x12, 6, 0x08, 0xA0, 0x06, 0x10, 0xE0, 0x03]
    );

    // 传感器：通道 5；每一种各是一段。
    let sensors = Service {
        channel: 5,
        offer: Offer::Sensors(vec![10, 13]),
    };
    assert_eq!(
        &only(sensors)[..],
        [0x08, 5, 0x12, 8, 0x0A, 2, 0x08, 10, 0x0A, 2, 0x08, 13]
    );
}

#[test]
fn the_services_read_back_and_the_unit_is_written_twice() {
    let services = services();
    let body = services.write();
    assert_eq!(Services::read(&body), Ok(services.clone()));
    assert_eq!(Services::read(&with_unknown(&body)), Ok(services.clone()));

    // 车机自身的说明既写在整条消息的各个字段中，也写成单独的一份；驾驶位的位置是编号 6，名称是编号 14。
    let fields = message_coding::Fields::parse(&body).expect("合乎编码");
    let whole: Vec<_> = [2, 3, 4, 5, 7, 8, 9, 10]
        .into_iter()
        .map(|number| fields.text(number))
        .collect();
    let items = ["Make", "Model", "2026", "id", "Head", "Unit", "b1", "1.0"];
    assert_eq!(whole, items.map(Some));
    let alone = message_coding::Fields::parse(fields.bytes(17).expect("有单独的说明"));
    let alone = alone.expect("合乎编码");
    let alone: Vec<_> = (1..=8).map(|number| alone.text(number)).collect();
    assert_eq!(alone, items.map(Some));
    assert_eq!((fields.number(6), fields.text(14)), (Some(1), Some("Box")));

    // 只有整条消息中的各个字段时读取它们：较早的车机如此写出。
    let mut old = Writer::new().number(6, 0);
    for (number, item) in [2, 3, 4, 5, 7, 8, 9, 10].into_iter().zip(items) {
        old = old.text(number, item);
    }
    let read = Services::read(&old.finish()).expect("合乎格式");
    assert_eq!(read.unit, services.unit);
    assert!(!read.right_hand_drive && read.services.is_empty());
    // 两处不一致时以单独的一份为准。
    let both = Writer::new()
        .text(2, "旧")
        .message(17, Writer::new().text(1, "新"))
        .finish();
    assert_eq!(
        Services::read(&both).map(|read| read.unit.make),
        Ok("新".into())
    );
}

#[test]
fn services_that_miss_what_they_need_are_refused_and_unknown_ones_are_kept_as_such() {
    let read = |service: Writer| {
        Services::read(&Writer::new().message(1, service).finish())
            .map(|services| services.services)
    };
    // 没有通道号；通道号超出一个字节。
    assert_eq!(read(Writer::new()), Err(Malformed));
    assert_eq!(read(Writer::new().number(1, 256)), Err(Malformed));
    // 此处不识别的服务：只有通道号，或带有其他编号的内容。
    let other = |channel| Service {
        channel,
        offer: Offer::Other,
    };
    assert_eq!(read(Writer::new().number(1, 9)), Ok(vec![other(9)]));
    assert_eq!(
        read(Writer::new().number(1, 9).message(12, Writer::new())),
        Ok(vec![other(9)])
    );
    // 接收的一方，编码既不是 H.264 也不是未压缩的声音。
    let strange = Writer::new().number(1, 7);
    assert_eq!(
        read(Writer::new().number(1, 9).message(3, strange)),
        Ok(vec![other(9)])
    );
    // 编码省略时是未压缩的声音，此时须有用途。
    let sink = |sink: Writer| read(Writer::new().number(1, 2).message(3, sink));
    assert_eq!(sink(Writer::new()), Err(Malformed));
    assert_eq!(
        sink(Writer::new().number(2, u64::from(stream::GUIDANCE))),
        Ok(vec![Service {
            channel: 2,
            offer: Offer::Audio {
                stream: stream::GUIDANCE,
                formats: vec![],
            },
        }])
    );
    // 声音的格式缺少一项；画面的配置缺少档位或帧率。
    let format = Writer::new().number(1, 48_000).number(2, 16);
    let audio = Writer::new().number(2, 3).message(3, format);
    assert_eq!(sink(audio), Err(Malformed));
    for missing in [1, 2] {
        let mut config = Writer::new();
        for number in [1, 2] {
            if number != missing {
                config = config.number(number, 2);
            }
        }
        let video = Writer::new()
            .number(1, u64::from(codec::H264))
            .message(4, config);
        assert_eq!(sink(video), Err(Malformed), "{missing}");
    }
    // 留边与密度可以省略。
    let config = Writer::new().number(1, 3).number(2, u64::from(RATE_SIXTY));
    let video = Writer::new()
        .number(1, u64::from(codec::H264))
        .message(4, config);
    assert_eq!(
        sink(video),
        Ok(vec![Service {
            channel: 2,
            offer: Offer::Video(vec![VideoConfig {
                tier: 3,
                rate: RATE_SIXTY,
                margin_width: 0,
                margin_height: 0,
                density: 0,
            }]),
        }])
    );
    // 麦克风没有格式；触摸屏缺少高；键码超出范围；传感器没有种类。
    let source = |number, source: Writer| read(Writer::new().number(1, 2).message(number, source));
    assert_eq!(source(5, Writer::new()), Err(Malformed));
    let screen = Writer::new().number(1, 800);
    assert_eq!(source(4, Writer::new().message(2, screen)), Err(Malformed));
    assert_eq!(
        source(4, Writer::new().packed(1, [1 << 32])),
        Err(Malformed)
    );
    assert_eq!(
        source(2, Writer::new().message(1, Writer::new())),
        Err(Malformed)
    );
    // 没有触摸屏、没有按键的输入，以及没有传感器的传感器服务均可以读取。
    assert_eq!(
        source(4, Writer::new()),
        Ok(vec![Service {
            channel: 2,
            offer: Offer::Input {
                keys: vec![],
                screen: None,
            },
        }])
    );
    assert_eq!(
        source(2, Writer::new()),
        Ok(vec![Service {
            channel: 2,
            offer: Offer::Sensors(vec![]),
        }])
    );
}

#[test]
fn the_tiers_are_the_nine_fixed_sizes() {
    let sizes = [
        (800, 480),
        (1280, 720),
        (1920, 1080),
        (2560, 1440),
        (3840, 2160),
        (720, 1280),
        (1080, 1920),
        (1440, 2560),
        (2160, 3840),
    ];
    for (index, (width, height)) in sizes.into_iter().enumerate() {
        let tier = index as u32 + 1;
        assert_eq!(tier_size(tier), Some((width, height)));
        assert_eq!(tier_of(width, height), Some(tier));
    }
    assert_eq!(tier_size(0), None);
    assert_eq!(tier_size(10), None);
    assert_eq!(tier_size(u32::MAX), None);
    assert_eq!(tier_of(1281, 720), None);
    assert_eq!(tier_of(480, 800), None);
}

#[test]
fn opening_a_channel_carries_a_zigzag_priority_and_the_channel() {
    let open = Open {
        priority: 0,
        channel: 3,
    };
    assert_eq!(&open.write()[..], [0x08, 0, 0x10, 3]);
    let urgent = Open {
        priority: -1,
        channel: 255,
    };
    assert_eq!(&urgent.write()[..], [0x08, 1, 0x10, 0xFF, 0x01]);
    for open in [open, urgent] {
        assert_eq!(Open::read(&open.write()), Ok(open));
        assert_eq!(Open::read(&with_unknown(&open.write())), Ok(open));
    }
    assert_eq!(Open::read(&[0x08, 0]), Err(Malformed));
    assert_eq!(Open::read(&[0x10, 3]), Err(Malformed));
    assert_eq!(Open::read(&[0x08, 0, 0x10, 0x80, 0x02]), Err(Malformed));
}

#[test]
fn a_ping_carries_a_timestamp() {
    let ping = Ping { timestamp: 300 };
    assert_eq!(&ping.write()[..], [0x08, 0xAC, 0x02]);
    assert_eq!(Ping::read(&ping.write()), Ok(ping));
    let negative = Ping { timestamp: -5 };
    assert_eq!(Ping::read(&with_unknown(&negative.write())), Ok(negative));
    assert_eq!(Ping::read(&[]), Err(Malformed));
    // 写在给出的缓冲之中时内容相同，位于缓冲已有的内容之后。
    let mut buffer = bytes::BytesMut::from(&[9][..]);
    ping.write_onto(&mut buffer);
    assert_eq!(&buffer[..], [9, 0x08, 0xAC, 0x02]);
}

#[test]
fn a_choice_is_one_number_that_is_not_negative() {
    assert_eq!(&Choice(2).write()[..], [0x08, 2]);
    assert_eq!(Choice::read(&[0x08, 2]), Ok(Choice(2)));
    assert_eq!(Choice::read(&with_unknown(&[0x08, 2])), Ok(Choice(2)));
    assert_eq!(Choice::read(&[]), Err(Malformed));
    let negative = Writer::new().int(1, -1).finish();
    assert_eq!(Choice::read(&negative), Err(Malformed));
}

#[test]
fn the_focus_messages_say_whether_they_were_asked_for() {
    let audio = AudioFocus {
        state: audio_focus::LOSS,
        unsolicited: true,
    };
    assert_eq!(&audio.write()[..], [0x08, 3, 0x10, 1]);
    assert_eq!(AudioFocus::read(&audio.write()), Ok(audio));
    assert_eq!(
        AudioFocus::read(&[0x08, 1]),
        Ok(AudioFocus {
            state: audio_focus::GAIN,
            unsolicited: false,
        })
    );
    assert_eq!(AudioFocus::read(&[0x10, 1]), Err(Malformed));

    let video = VideoFocus {
        mode: 1,
        unsolicited: false,
    };
    assert_eq!(&video.write()[..], [0x08, 1, 0x10, 0]);
    assert_eq!(VideoFocus::read(&with_unknown(&video.write())), Ok(video));
    assert_eq!(
        VideoFocus::read(&[0x08, 2, 0x10, 1]),
        Ok(VideoFocus {
            mode: 2,
            unsolicited: true,
        })
    );
    // 没有说明是否为答复时，是对手机请求的答复。
    assert_eq!(VideoFocus::read(&[0x08, 1]), Ok(video));
    assert_eq!(VideoFocus::read(&[]), Err(Malformed));

    let wanted = VideoFocusWanted { mode: 2 };
    assert_eq!(&wanted.write()[..], [0x10, 2]);
    assert_eq!(VideoFocusWanted::read(&wanted.write()), Ok(wanted));
    assert_eq!(
        VideoFocusWanted::read(&[]),
        Ok(VideoFocusWanted { mode: 0 })
    );
}

#[test]
fn the_messages_that_open_and_pace_a_stream() {
    let config = Config {
        ready: true,
        unacked: 1,
        indices: vec![0, 2],
    };
    assert_eq!(&config.write()[..], [0x08, 2, 0x10, 1, 0x18, 0, 0x18, 2]);
    assert_eq!(Config::read(&config.write()), Ok(config.clone()));
    assert_eq!(Config::read(&with_unknown(&config.write())), Ok(config));
    let waiting = Config {
        ready: false,
        unacked: 0,
        indices: vec![],
    };
    assert_eq!(&waiting.write()[..], [0x08, 1, 0x10, 0]);
    assert_eq!(Config::read(&[0x08, 1]), Ok(waiting));
    // 各个序号成组写出时同样读取。
    let packed = Writer::new().number(1, 2).packed(3, [1, 0]).finish();
    assert_eq!(
        Config::read(&packed).map(|config| config.indices),
        Ok(vec![1, 0])
    );
    assert_eq!(Config::read(&[0x10, 1]), Err(Malformed));
    assert_eq!(
        Config::read(&Writer::new().number(1, 2).number(3, 1 << 32).finish()),
        Err(Malformed)
    );

    let start = Start {
        session: 5,
        index: 1,
    };
    assert_eq!(&start.write()[..], [0x08, 5, 0x10, 1]);
    assert_eq!(Start::read(&with_unknown(&start.write())), Ok(start));
    // 配置的序号可以省略：省略时为零。
    let first = Start {
        session: 5,
        index: 0,
    };
    assert_eq!(Start::read(&[0x08, 5]), Ok(first));
    assert_eq!(Start::read(&[0x10, 0]), Err(Malformed));

    let ack = Ack {
        session: 5,
        count: 3,
    };
    assert_eq!(&ack.write()[..], [0x08, 5, 0x10, 3]);
    assert_eq!(Ack::read(&with_unknown(&ack.write())), Ok(ack));
    let mut buffer = bytes::BytesMut::from(&[9][..]);
    ack.write_onto(&mut buffer);
    assert_eq!(&buffer[..], [9, 0x08, 5, 0x10, 3]);
    // 段数省略时为一。
    assert_eq!(
        Ack::read(&[0x08, 5]),
        Ok(Ack {
            session: 5,
            count: 1,
        })
    );
    assert_eq!(Ack::read(&[0x10, 3]), Err(Malformed));
    let negative = Writer::new().int(1, 5).int(2, -1).finish();
    assert_eq!(Ack::read(&negative), Err(Malformed));
}

#[test]
fn the_microphone_is_asked_for_and_granted() {
    let wanted = MicrophoneWanted {
        open: true,
        unacked: 4,
    };
    assert_eq!(&wanted.write()[..], [0x08, 1, 0x20, 4]);
    assert_eq!(
        MicrophoneWanted::read(&with_unknown(&wanted.write())),
        Ok(wanted)
    );
    assert_eq!(
        MicrophoneWanted::read(&[0x08, 0]),
        Ok(MicrophoneWanted {
            open: false,
            unacked: 0,
        })
    );
    assert_eq!(MicrophoneWanted::read(&[0x20, 4]), Err(Malformed));

    let granted = Microphone {
        status: 0,
        session: 7,
    };
    assert_eq!(&granted.write()[..], [0x08, 0, 0x10, 7]);
    assert_eq!(
        Microphone::read(&with_unknown(&granted.write())),
        Ok(granted)
    );
    assert_eq!(
        Microphone::read(&[0x08, 0]),
        Ok(Microphone {
            status: 0,
            session: 0,
        })
    );
    assert_eq!(Microphone::read(&[0x10, 7]), Err(Malformed));
}

#[test]
fn data_begins_with_an_eight_byte_timestamp() {
    let body = Bytes::from_static(&[0, 0, 0, 0, 0, 0, 0x01, 0x02, 0xAA, 0xBB]);
    let (stamp, data) = stamped(&body).expect("有时间戳");
    assert_eq!((stamp, &data[..]), (0x0102, &[0xAA, 0xBB][..]));
    // 数据就在原来的那块内存之中。
    assert_eq!(data.as_ptr(), body.as_ptr().wrapping_add(8));
    let (_, empty) = stamped(&body.slice(..8)).expect("有时间戳");
    assert!(empty.is_empty());
    for len in 0..8 {
        assert_eq!(stamped(&body.slice(..len)), None);
    }
}

fn touch() -> Report {
    Report {
        timestamp: 1,
        event: Event::Touch {
            action: action::DOWN,
            index: 0,
            pointers: vec![Pointer {
                x: 10,
                y: 20,
                id: 0,
            }],
        },
    }
}

#[test]
fn an_input_report_is_a_touch_some_keys_or_a_relative_change() {
    assert_eq!(
        &touch().write()[..],
        [0x08, 1, 0x1A, 12, 0x0A, 6, 0x08, 10, 0x10, 20, 0x18, 0, 0x10, 0, 0x18, 0]
    );
    let keys = Report {
        timestamp: 1,
        event: Event::Keys(vec![Keystroke {
            code: key::HOME,
            down: true,
        }]),
    };
    assert_eq!(
        &keys.write()[..],
        [0x08, 1, 0x22, 8, 0x0A, 6, 0x08, 3, 0x10, 1, 0x18, 0]
    );
    let knob = Report {
        timestamp: 1,
        event: Event::Relative(vec![(key::ROTARY, 1)]),
    };
    assert_eq!(
        &knob.write()[..],
        [0x08, 1, 0x32, 8, 0x0A, 6, 0x08, 0x80, 0x80, 0x04, 0x10, 1]
    );

    let two_fingers = Report {
        timestamp: u64::MAX,
        event: Event::Touch {
            action: action::POINTER_DOWN,
            index: 1,
            pointers: vec![
                Pointer { x: 1, y: 2, id: 0 },
                Pointer {
                    x: 1279,
                    y: 719,
                    id: 4,
                },
            ],
        },
    };
    let released = Report {
        timestamp: 9,
        event: Event::Keys(vec![
            Keystroke {
                code: key::VOICE,
                down: false,
            },
            Keystroke {
                code: key::NEXT,
                down: true,
            },
        ]),
    };
    let back = Report {
        timestamp: 9,
        event: Event::Relative(vec![(key::ROTARY, -1), (7, 3)]),
    };
    for report in [touch(), keys, knob, two_fingers, released, back] {
        let body = report.write();
        assert_eq!(Report::read(&body), Ok(report.clone()));
        assert_eq!(Report::read(&with_unknown(&body)), Ok(report));
    }
}

#[test]
fn an_input_report_that_misses_what_it_needs_is_refused() {
    // 没有时间戳；三种内容一种也没有。
    let pointer = || Writer::new().number(1, 1).number(2, 2).number(3, 0);
    let touch = || Writer::new().message(1, pointer()).number(3, 0);
    assert_eq!(
        Report::read(&Writer::new().message(3, touch()).finish()),
        Err(Malformed)
    );
    assert_eq!(Report::read(&[0x08, 1]), Err(Malformed));
    let report = |number, event: Writer| {
        Report::read(&Writer::new().number(1, 1).message(number, event).finish())
    };
    assert!(report(3, touch()).is_ok());
    // 触点缺少位置或编号。
    for missing in 1..=3 {
        let mut pointer = Writer::new();
        for number in 1..=3 {
            if number != missing {
                pointer = pointer.number(number, 5);
            }
        }
        assert_eq!(
            report(3, Writer::new().message(1, pointer)),
            Err(Malformed),
            "{missing}"
        );
    }
    // 动作与序号可以省略：省略时为零。
    assert_eq!(
        report(3, Writer::new().message(1, pointer())).map(|report| report.event),
        Ok(Event::Touch {
            action: 0,
            index: 0,
            pointers: vec![Pointer { x: 1, y: 2, id: 0 }],
        })
    );
    // 按键缺少键码或按下与否；相对量缺少键码或变化的量。
    let stroke = |numbers: &[u32]| {
        let mut stroke = Writer::new();
        for number in numbers {
            stroke = stroke.number(*number, 1);
        }
        Writer::new().message(1, stroke)
    };
    assert_eq!(report(4, stroke(&[1])), Err(Malformed));
    assert_eq!(report(4, stroke(&[2])), Err(Malformed));
    assert!(report(4, stroke(&[1, 2])).is_ok());
    assert_eq!(report(6, stroke(&[1])), Err(Malformed));
    assert_eq!(report(6, stroke(&[2])), Err(Malformed));
    assert!(report(6, stroke(&[1, 2])).is_ok());
    // 嵌套的一段不合编码。
    let torn = Writer::new().number(1, 1).bytes(3, &[0x0A]).finish();
    assert_eq!(Report::read(&torn), Err(Malformed));
}

#[test]
fn the_keys_the_phone_wants_are_packed() {
    let binding = Binding {
        codes: vec![key::HOME, key::BACK, key::VOICE],
    };
    assert_eq!(&binding.write()[..], [0x0A, 3, 3, 4, 84]);
    assert_eq!(Binding::read(&with_unknown(&binding.write())), Ok(binding));
    // 逐个写出时同样读取；一个也没有时为空。
    let single = Writer::new().number(1, 3).number(1, 65_536).finish();
    assert_eq!(
        Binding::read(&single),
        Ok(Binding {
            codes: vec![3, key::ROTARY],
        })
    );
    assert_eq!(Binding::read(&[]), Ok(Binding { codes: vec![] }));
    let beyond = Writer::new().packed(1, [1 << 32]).finish();
    assert_eq!(Binding::read(&beyond), Err(Malformed));
}

#[test]
fn a_sensor_is_asked_for_and_its_values_are_batched() {
    let wanted = SensorWanted {
        kind: sensing::DRIVING,
        period: 0,
    };
    assert_eq!(&wanted.write()[..], [0x08, 13, 0x10, 0]);
    assert_eq!(
        SensorWanted::read(&with_unknown(&wanted.write())),
        Ok(wanted)
    );
    // 没有给出间隔时不限定间隔；给出的间隔原样读出。
    let night = |period| SensorWanted { kind: 10, period };
    assert_eq!(SensorWanted::read(&[0x08, 10]), Ok(night(0)));
    assert_eq!(SensorWanted::read(&[0x08, 10, 0x10, 5]), Ok(night(5)));
    assert_eq!(SensorWanted::read(&[0x10, 0]), Err(Malformed));

    let parked = Batch {
        driving: Some(driving::UNRESTRICTED),
        night: None,
    };
    assert_eq!(&parked.write()[..], [0x6A, 2, 0x08, 0]);
    let night = Batch {
        driving: None,
        night: Some(true),
    };
    assert_eq!(&night.write()[..], [0x52, 2, 0x08, 1]);
    let both = Batch {
        driving: Some(driving::MOVING),
        night: Some(false),
    };
    assert_eq!(driving::MOVING, 27);
    for batch in [parked, night, both, Batch::default()] {
        let body = batch.write();
        assert_eq!(Batch::read(&body), Ok(batch));
        assert_eq!(Batch::read(&with_unknown(&body)), Ok(batch));
    }
    // 行驶状态的一段中没有取值；昼夜的一段中没有取值时视为白天。
    assert_eq!(Batch::read(&[0x6A, 0]), Err(Malformed));
    assert_eq!(
        Batch::read(&[0x52, 0]),
        Ok(Batch {
            driving: None,
            night: Some(false),
        })
    );
    assert_eq!(Batch::read(&[0x6A, 1, 0x08]), Err(Malformed));
}

#[test]
fn arbitrary_bytes_are_refused_or_read_without_a_panic() {
    let mut rng = Rng::new(41);
    let mut read = 0;
    for _ in 0..6_000 {
        let len = rng.below(48) as usize;
        let body = rng.bytes(len);
        let results = [
            Status::read(&body).is_ok(),
            Wanted::read(&body).is_ok(),
            Services::read(&body).is_ok(),
            Open::read(&body).is_ok(),
            Ping::read(&body).is_ok(),
            Choice::read(&body).is_ok(),
            AudioFocus::read(&body).is_ok(),
            Config::read(&body).is_ok(),
            Start::read(&body).is_ok(),
            Ack::read(&body).is_ok(),
            VideoFocusWanted::read(&body).is_ok(),
            VideoFocus::read(&body).is_ok(),
            MicrophoneWanted::read(&body).is_ok(),
            Microphone::read(&body).is_ok(),
            Report::read(&body).is_ok(),
            Binding::read(&body).is_ok(),
            SensorWanted::read(&body).is_ok(),
            Batch::read(&body).is_ok(),
        ];
        read += results.into_iter().filter(|ok| *ok).count();
        let _ = (
            Version::read(&body),
            Version::read_answer(&body),
            stamped(&Bytes::from(body)),
        );
    }
    assert!(read > 1_000, "任意的字节中应当有一部分可以读出：{read}");
}

#[test]
fn whatever_services_are_written_read_back() {
    let mut rng = Rng::new(43);
    for _ in 0..200 {
        let mut services = Services::default();
        for channel in 1..=rng.below(8) as u8 {
            let offer = match rng.below(6) {
                0 => Offer::Video(
                    (0..rng.below(3))
                        .map(|_| VideoConfig {
                            tier: 1 + rng.below(9) as u32,
                            rate: 1 + rng.below(2) as u32,
                            margin_width: rng.below(400) as u32,
                            margin_height: rng.below(400) as u32,
                            density: rng.below(600) as u32,
                        })
                        .collect(),
                ),
                1 => Offer::Audio {
                    stream: 1 + rng.below(4) as u32,
                    formats: (0..rng.below(3))
                        .map(|_| AudioConfig {
                            rate: rng.below(96_000) as u32,
                            bits: 16,
                            channels: 1 + rng.below(2) as u32,
                        })
                        .collect(),
                },
                2 => Offer::Microphone(AudioConfig {
                    rate: 16_000,
                    bits: 16,
                    channels: 1,
                }),
                3 => Offer::Input {
                    keys: (0..rng.below(5))
                        .map(|_| rng.below(70_000) as u32)
                        .collect(),
                    screen: (rng.below(2) == 0).then(|| Screen {
                        width: rng.below(4000) as u32,
                        height: rng.below(4000) as u32,
                    }),
                },
                4 => Offer::Sensors((0..rng.below(4)).map(|_| rng.below(30) as u32).collect()),
                _ => Offer::Other,
            };
            services.services.push(Service { channel, offer });
        }
        services.right_hand_drive = rng.below(2) == 0;
        services.name = format!("box-{}", rng.below(100));
        services.unit.make = format!("make-{}", rng.below(100));
        assert_eq!(Services::read(&services.write()), Ok(services));
    }
}
