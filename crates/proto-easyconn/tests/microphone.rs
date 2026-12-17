//! 请求车机录制麦克风的报文的字节，对照参照实现的取值。

use box_model::audio::Format;
use box_sim::Rng;
use bytes::Bytes;
use proto_easyconn::command::{c2p, p2c};
use proto_easyconn::microphone::{formats, Recording, Unreadable};

#[test]
fn the_commands_are_fixed() {
    assert_eq!(p2c::CAR_RECORD_START, 0x0002_00F0);
    assert_eq!(p2c::CAR_RECORD_STOP, 0x0002_0100);
    assert_eq!(c2p::CAR_RECORD_DATA, 0x0001_0060);
    assert_eq!(c2p::AUDIO_DATA_REPLY, 0x0001_0061);
}

#[test]
fn the_cars_microphone_is_offered_in_mono_at_the_rates_it_gives_in_whole_packets() {
    let listed: Vec<(u32, u8)> = formats()
        .into_iter()
        .map(|format| (format.sample_rate, format.channels))
        .collect();

    assert_eq!(listed, [(16000, 1), (48000, 1), (8000, 1)]);
}

#[test]
fn a_request_is_written_with_its_keys_in_order_and_pcm_by_its_number() {
    let request = Recording::pcm(Format {
        sample_rate: 16000,
        channels: 1,
    });

    assert_eq!(
        request,
        Recording {
            sample_rate: 16000,
            channels: 1,
            format: 3
        }
    );
    assert_eq!(
        request.encode(),
        Bytes::from_static(br#"{"channel":1,"format":3,"sampleRate":16000}"#)
    );
}

#[test]
fn a_request_comes_back_from_its_bytes_whatever_the_order_of_its_keys() {
    let request = Recording {
        sample_rate: 48000,
        channels: 2,
        format: 3,
    };

    assert_eq!(Recording::parse(&request.encode()), Ok(request));
    assert_eq!(
        Recording::parse(br#"{ "sampleRate":48000, "format":3, "channel":2 }"#),
        Ok(request)
    );
}

#[test]
fn a_request_lacking_a_key_or_with_a_key_that_is_not_a_whole_number_is_not_read() {
    let unreadable: [&[u8]; 7] = [
        br#"{"sampleRate":16000,"channel":1}"#,
        br#"{"sampleRate":16000,"format":3}"#,
        br#"{"channel":1,"format":3}"#,
        br#"{"sampleRate":"x","channel":1,"format":3}"#,
        b"[16000,1,3]",
        b"",
        b"not json",
    ];

    for body in unreadable {
        assert_eq!(
            Recording::parse(body),
            Err(Unreadable),
            "{:?}",
            Bytes::copy_from_slice(body)
        );
    }
}

#[test]
fn no_bytes_bring_the_reader_down() {
    let mut rng = Rng::new(33);
    for _ in 0..2000 {
        let len = rng.below(49) as usize;
        let _ = Recording::parse(&rng.bytes(len));
    }
}
