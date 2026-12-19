//! 建立会话、打开各路流的要求与应答，各路声音的近况，以及关闭哪几路流。

use box_model::audio::Lane;
use box_model::video::{Codec, Size};
use proto_carplay::audio::{Codec as Sound, Format};
use proto_carplay::plist::Value;
use proto_carplay::streams::{
    audio_reply, closing, enabled_features, feedback, read, screen_reply, session_reply,
    streams_reply, Audio, Closing, Heard, Kind, Purpose, Setup, Stream, MOST_STREAMS,
};
use proto_carplay::timing::Stamp;

fn strings(names: &[&str]) -> Value {
    Value::Array(names.iter().map(|name| Value::string(name)).collect())
}

fn with_streams(streams: Vec<Value>) -> Value {
    Value::dict([("streams", Value::Array(streams))])
}

fn audio(fields: Vec<(&str, Value)>) -> Audio {
    let stream = Value::Dict(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    );
    match read(&with_streams(vec![stream])) {
        Some(Setup::Streams(streams)) => match streams.as_slice() {
            [Stream::Audio(audio)] => audio.clone(),
            other => panic!("不是恰好一路声音：{other:?}"),
        },
        other => panic!("不是打开流的要求：{other:?}"),
    }
}

fn mono(sample_rate: u32) -> Format {
    Format {
        codec: Sound::Pcm,
        sample_rate,
        channels: 1,
    }
}

#[test]
fn the_first_setup_tells_the_phone_s_timing_port_and_the_features_it_proposes() {
    let request = Value::dict([
        ("timingPort", Value::integer(52000)),
        ("features", strings(&["viewAreas", "hevc", "other"])),
        ("deviceID", Value::string("02:00:00:00:00:01")),
    ]);

    assert_eq!(
        read(&request),
        Some(Setup::Session {
            timing_port: 52000,
            proposed: Some(vec![
                "viewAreas".to_string(),
                "hevc".to_string(),
                "other".to_string()
            ]),
        })
    );
    assert_eq!(
        read(&Value::dict([])),
        Some(Setup::Session {
            timing_port: 0,
            proposed: None
        })
    );
    // 列出了功能而其中一项也没有，与未列出不同：此时不启用任何功能。
    assert_eq!(
        read(&Value::dict([("features", strings(&[]))])),
        Some(Setup::Session {
            timing_port: 0,
            proposed: Some(vec![])
        })
    );
}

#[test]
fn a_timing_port_that_is_no_port_reads_as_none() {
    for odd in [
        Value::integer(65536),
        Value::integer(-1),
        Value::string("52000"),
        Value::Unsigned(u64::MAX),
    ] {
        assert_eq!(
            read(&Value::dict([("timingPort", odd)])),
            Some(Setup::Session {
                timing_port: 0,
                proposed: None
            })
        );
    }
    assert_eq!(
        read(&Value::dict([("timingPort", Value::integer(65535))])),
        Some(Setup::Session {
            timing_port: 65535,
            proposed: None
        })
    );
}

#[test]
fn a_setup_that_is_no_dictionary_cannot_be_read() {
    assert_eq!(read(&Value::string("streams")), None);
    assert_eq!(read(&Value::Array(vec![])), None);
}

#[test]
fn a_setup_with_streams_lists_the_screen_and_the_sounds_in_the_phone_s_order() {
    let request = with_streams(vec![
        Value::dict([
            ("type", Value::integer(102)),
            ("audioType", Value::string("media")),
            ("audioFormat", Value::integer(0x8000)),
            ("streamConnectionID", Value::integer(7)),
        ]),
        Value::dict([
            ("type", Value::integer(110)),
            ("streamConnectionID", Value::Unsigned(0x8000_0000_0000_0001)),
        ]),
        Value::dict([("type", Value::integer(99))]),
        Value::dict([("streamConnectionID", Value::integer(3))]),
        Value::string("not a stream"),
        Value::dict([("type", Value::integer(101))]),
    ]);

    assert_eq!(
        read(&request),
        Some(Setup::Streams(vec![
            Stream::Audio(Audio {
                kind: Kind::MainHigh,
                purpose: Purpose::Other,
                connection: Some(Value::integer(7)),
                format: Some(Format {
                    codec: Sound::Pcm,
                    sample_rate: 48000,
                    channels: 2
                }),
                microphone: None,
                withdraws_microphone: false,
                frames_per_packet: None,
            }),
            Stream::Screen {
                connection: 0x8000_0000_0000_0001
            },
            Stream::Audio(Audio {
                kind: Kind::Alternate,
                purpose: Purpose::Other,
                connection: None,
                format: None,
                microphone: None,
                withdraws_microphone: false,
                frames_per_packet: None,
            }),
        ]))
    );
}

#[test]
fn the_frames_in_a_packet_are_read_under_either_of_their_two_names() {
    let stated = |fields: Vec<(&str, Value)>| audio(fields).frames_per_packet;
    let kind = || ("type", Value::integer(100));

    assert_eq!(stated(vec![kind()]), None);
    assert_eq!(
        stated(vec![kind(), ("spf", Value::integer(320))]),
        Some(320)
    );
    assert_eq!(
        stated(vec![kind(), ("framesPerPacket", Value::integer(480))]),
        Some(480)
    );
    // 两种写法并存时取前一种。
    let both = vec![
        kind(),
        ("framesPerPacket", Value::integer(480)),
        ("spf", Value::integer(352)),
    ];
    assert_eq!(stated(both), Some(352));
    // 不是正整数、超出 32 位的取值视为未填写。
    for odd in [
        Value::integer(0),
        Value::integer(-1),
        Value::Unsigned(1 << 32),
        Value::string("320"),
    ] {
        assert_eq!(stated(vec![kind(), ("spf", odd.clone())]), None, "{odd:?}");
    }
}

#[test]
fn only_so_many_streams_of_one_setup_are_looked_at() {
    assert_eq!(MOST_STREAMS, 32);
    let screen = || Value::dict([("type", Value::integer(110))]);
    let many = with_streams((0..MOST_STREAMS + 5).map(|_| screen()).collect());

    let Some(Setup::Streams(streams)) = read(&many) else {
        panic!("不是打开流的要求");
    };
    assert_eq!(streams.len(), MOST_STREAMS);
}

#[test]
fn a_stream_number_is_kept_the_way_the_phone_wrote_it() {
    let negative = audio(vec![
        ("type", Value::integer(100)),
        ("streamConnectionID", Value::Integer(-2)),
    ]);
    let unsigned = audio(vec![
        ("type", Value::integer(100)),
        ("streamConnectionID", Value::Unsigned(u64::MAX - 1)),
    ]);
    let odd = audio(vec![
        ("type", Value::integer(100)),
        ("streamConnectionID", Value::string("7")),
    ]);

    // 相同的 64 位，两种写法。
    assert_eq!(negative.connection_id(), u64::MAX - 1);
    assert_eq!(unsigned.connection_id(), u64::MAX - 1);
    assert_eq!(negative.connection, Some(Value::Integer(-2)));
    assert_eq!(unsigned.connection, Some(Value::Unsigned(u64::MAX - 1)));
    assert_eq!((odd.connection.clone(), odd.connection_id()), (None, 0));

    assert_eq!(
        audio_reply(&negative, 7100, 7101),
        Value::dict([
            ("type", Value::integer(100)),
            ("dataPort", Value::integer(7100)),
            ("controlPort", Value::integer(7101)),
            ("streamConnectionID", Value::Integer(-2)),
        ])
    );
    assert_eq!(
        audio_reply(&unsigned, 7100, 7101).get("streamConnectionID"),
        Some(&Value::Unsigned(u64::MAX - 1))
    );
    assert_eq!(
        audio_reply(&odd, 7100, 7101).get("streamConnectionID"),
        Some(&Value::integer(0))
    );
}

#[test]
fn each_sound_goes_to_the_lane_its_kind_and_purpose_say() {
    let of = |kind: i64, purpose: &str| {
        audio(vec![
            ("type", Value::integer(kind)),
            ("audioType", Value::string(purpose)),
        ])
    };
    for (kind, purpose, lane) in [
        (102, "media", Lane::Media),
        (102, "telephony", Lane::Media),
        (101, "default", Lane::Guidance),
        (101, "speechRecognition", Lane::Guidance),
        (100, "alert", Lane::Guidance),
        (100, "speechRecognition", Lane::Voice),
        (100, "SPEECHRECOGNITION", Lane::Voice),
        (100, "telephony", Lane::Call),
        (100, "default", Lane::Media),
        (100, "media", Lane::Media),
        (100, "compatibility", Lane::Media),
    ] {
        assert_eq!(of(kind, purpose).lane(), lane, "{kind} {purpose}");
    }
    assert_eq!(
        audio(vec![("type", Value::integer(100))]).lane(),
        Lane::Media
    );
    assert_eq!(
        [Kind::Main, Kind::Alternate, Kind::MainHigh].map(Kind::number),
        [100, 101, 102]
    );
}

#[test]
fn a_format_is_one_known_bit() {
    let of = |bits: Value| audio(vec![("type", Value::integer(100)), ("audioFormat", bits)]).format;

    assert_eq!(of(Value::integer(0x10)), Some(mono(16000)));
    assert_eq!(of(Value::Unsigned(0x40)), Some(mono(24000)));
    assert_eq!(of(Value::integer(0x50)), None);
    assert_eq!(of(Value::integer(0)), None);
    assert_eq!(of(Value::string("16")), None);
}

#[test]
fn the_phone_asks_for_the_microphone_on_the_main_stream_with_a_port_and_a_mono_format() {
    let asks = |fields: Vec<(&str, Value)>| audio(fields).microphone;
    let full = |kind: i64, purpose: &str, bits: i64, port: i64| {
        vec![
            ("type", Value::integer(kind)),
            ("audioType", Value::string(purpose)),
            ("audioFormat", Value::integer(bits)),
            ("dataPort", Value::integer(port)),
        ]
    };

    for purpose in ["telephony", "speechRecognition", "default"] {
        assert_eq!(
            asks(full(100, purpose, 0x10, 6000)),
            Some(6000),
            "{purpose}"
        );
    }
    // 单声道的压缩格式同样视为请求。
    assert_eq!(asks(full(100, "telephony", 0x1000_0000, 6000)), Some(6000));

    assert_eq!(asks(full(100, "media", 0x10, 6000)), None);
    assert_eq!(asks(full(100, "alert", 0x10, 6000)), None);
    assert_eq!(asks(full(101, "default", 0x10, 6000)), None);
    assert_eq!(asks(full(102, "default", 0x10, 6000)), None);
    assert_eq!(asks(full(100, "telephony", 0x20, 6000)), None, "双声道");
    assert_eq!(
        asks(full(100, "telephony", 0x30, 6000)),
        None,
        "不是一种格式"
    );
    assert_eq!(asks(full(100, "telephony", 0x10, 0)), None);
    assert_eq!(asks(full(100, "telephony", 0x10, 65536)), None);
    let mut no_port = full(100, "telephony", 0x10, 6000);
    no_port.pop();
    assert_eq!(asks(no_port), None);
}

#[test]
fn input_said_to_be_anything_but_true_withdraws_the_microphone() {
    let with_input = |input: Value| {
        audio(vec![
            ("type", Value::integer(100)),
            ("audioType", Value::string("telephony")),
            ("audioFormat", Value::integer(0x10)),
            ("dataPort", Value::integer(6000)),
            ("input", input),
        ])
    };

    let wanted = with_input(Value::Bool(true));
    assert_eq!(
        (wanted.microphone, wanted.withdraws_microphone),
        (Some(6000), false)
    );
    for other in [Value::Bool(false), Value::integer(1), Value::string("true")] {
        let withdrawn = with_input(other);
        assert_eq!(
            (withdrawn.microphone, withdrawn.withdraws_microphone),
            (None, true)
        );
    }
}

#[test]
fn the_features_enabled_depend_on_the_picture_and_on_what_the_phone_proposed() {
    let size = |width, height| Size { width, height };
    let hd = size(1920, 1080);

    assert_eq!(enabled_features(Codec::H264, hd, None), ["viewAreas"]);
    assert_eq!(
        enabled_features(Codec::H265, hd, None),
        ["hevc", "viewAreas"]
    );
    assert_eq!(
        enabled_features(Codec::H264, size(1922, 1080), None),
        ["viewAreas", "h.264Level5.1"]
    );
    assert_eq!(
        enabled_features(Codec::H265, size(3840, 2160), None),
        ["hevc", "viewAreas"]
    );

    let proposed = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        enabled_features(
            Codec::H265,
            hd,
            Some(&proposed(&["hevc", "viewAreas", "x"]))
        ),
        ["hevc", "viewAreas"]
    );
    assert_eq!(
        enabled_features(Codec::H265, hd, Some(&proposed(&["viewAreas"]))),
        ["viewAreas"]
    );
    assert_eq!(
        enabled_features(
            Codec::H264,
            size(2560, 1440),
            Some(&proposed(&["h.264Level5.1"]))
        ),
        ["h.264Level5.1"]
    );
    assert!(enabled_features(Codec::H265, hd, Some(&[])).is_empty());
}

#[test]
fn the_replies_are_written_the_way_the_phone_reads_them() {
    assert_eq!(
        session_reply(7300, 7400, &["hevc", "viewAreas"]),
        Value::dict([
            ("eventPort", Value::integer(7300)),
            ("timingPort", Value::integer(7400)),
            ("enabledFeatures", strings(&["hevc", "viewAreas"])),
        ])
    );
    assert_eq!(
        screen_reply(7500),
        Value::dict([
            ("type", Value::integer(110)),
            ("dataPort", Value::integer(7500)),
        ])
    );
    assert_eq!(
        streams_reply(vec![screen_reply(7500)]),
        with_streams(vec![screen_reply(7500)])
    );
}

#[test]
fn feedback_tells_where_each_sound_has_got_to_and_the_accessory_s_time() {
    let now = Stamp(0xEEBE_9A80_8000_0000);
    let heard = [
        Heard {
            kind: Kind::MainHigh,
            sample_rate: 48000,
            connection: 0x8000_0000_0000_0001,
            sample_time: Some(960),
        },
        Heard {
            kind: Kind::Main,
            sample_rate: 16000,
            connection: 5,
            sample_time: None,
        },
    ];

    assert_eq!(
        feedback(now, &heard),
        Some(with_streams(vec![
            Value::dict([
                ("type", Value::integer(102)),
                ("sampleRate", Value::integer(48000)),
                ("sampleTime", Value::integer(960)),
                // 最高位为一的数写成无法用有符号 64 位表示的形式。
                ("timestamp", Value::Unsigned(0xEEBE_9A80_8000_0000)),
                ("streamConnectionID", Value::Unsigned(0x8000_0000_0000_0001)),
            ]),
            // 尚未收到过声音的一路只报告种类与采样率。
            Value::dict([
                ("type", Value::integer(100)),
                ("sampleRate", Value::integer(16000)),
            ]),
        ]))
    );
    assert_eq!(feedback(now, &[]), None);
}

#[test]
fn a_teardown_names_the_streams_to_close_or_closes_everything() {
    let named = |numbers: &[i64]| {
        with_streams(
            numbers
                .iter()
                .map(|number| Value::dict([("type", Value::integer(*number))]))
                .collect(),
        )
    };

    assert_eq!(closing(None), Closing::Everything);
    assert_eq!(closing(Some(&Value::dict([]))), Closing::Everything);
    assert_eq!(
        closing(Some(&Value::string("streams"))),
        Closing::Everything
    );
    assert_eq!(
        closing(Some(&named(&[110]))),
        Closing::These {
            screen: true,
            audio: vec![]
        }
    );
    assert_eq!(
        closing(Some(&named(&[102, 99, 100]))),
        Closing::These {
            screen: false,
            audio: vec![Kind::MainHigh, Kind::Main]
        }
    );
    // 列出了流，但其中没有可识别的种类：不关闭任何一路，也不视为整个会话。
    assert_eq!(
        closing(Some(&named(&[]))),
        Closing::These {
            screen: false,
            audio: vec![]
        }
    );
}
