//! 声音的开始、数据、停止三种包的字节，对照参照实现的取值。

use box_model::audio::{AudioFrame, Format, Lane};
use std::time::Duration;

use box_sim::Rng;
use box_types::{Instant, Segments};
use bytes::{Bytes, BytesMut};
use proto_easyconn::audio::{
    data_command, formats, parse_stop, stop_body, track_for, track_of, Cushion, Outgoing, Routing,
    Start, Track, Unreadable, FLOW_STARTS_AFTER_QUIET, FORMAT_S16LE, GAPS_CLOSE_TOGETHER,
    LARGEST_SILENCE,
};
use proto_easyconn::business::{self, Kind, Packet, MAX_BODY};
use proto_easyconn::command::p2c;

fn start(track: Track, sample_rate: u32, channels: u8, format: i64) -> Start {
    Start {
        track,
        sample_rate,
        channels,
        format,
    }
}

#[test]
fn the_tracks_are_numbered_as_the_car_numbers_them() {
    let numbers: Vec<u8> = Track::ALL.into_iter().map(Track::number).collect();

    assert_eq!(numbers, [1, 2, 3, 4]);
    assert_eq!(Track::Prompt.number(), 1);
    assert_eq!(Track::Recognition.number(), 2);
    assert_eq!(Track::Talkie.number(), 3);
    assert_eq!(Track::Music.number(), 4);
    for track in Track::ALL {
        assert_eq!(Track::from_number(i64::from(track.number())), Some(track));
    }
    for other in [0, 5, -1, 260] {
        assert_eq!(Track::from_number(other), None, "{other}");
    }
}

#[test]
fn pcm_is_declared_by_its_number_not_its_bit_depth() {
    assert_eq!(FORMAT_S16LE, 3);
    assert_eq!(p2c::AUDIO_START, 0x0002_0090);
    assert_eq!(p2c::AUDIO_STOP, 0x0002_00D0);
}

#[test]
fn a_start_is_written_with_its_fields_in_a_fixed_order() {
    assert_eq!(
        start(Track::Music, 44100, 2, 1).encode(),
        Bytes::from_static(br#"{"type":4,"sampleRate":44100,"channel":2,"format":1}"#)
    );
}

#[test]
fn a_start_comes_back_from_its_bytes() {
    for track in Track::ALL {
        let declared = start(track, 48000, 2, FORMAT_S16LE);

        assert_eq!(Start::parse(&declared.encode()), Ok(declared));
    }
}

#[test]
fn a_start_is_read_whatever_the_spacing_and_the_order_of_its_fields() {
    assert_eq!(
        Start::parse(br#"{"type":1,"sampleRate":16000,"channel":1,"format":2}"#),
        Ok(start(Track::Prompt, 16000, 1, 2))
    );
    assert_eq!(
        Start::parse(br#"{ "channel":2, "type":4, "format":0, "sampleRate":48000 }"#),
        Ok(start(Track::Music, 48000, 2, 0))
    );
}

#[test]
fn a_start_that_is_not_json_or_lacks_a_field_is_not_read() {
    let unreadable: [&[u8]; 5] = [
        b"not json",
        b"",
        b"[4,48000,2,3]",
        br#"{"type":4,"sampleRate":48000,"channel":2}"#,
        br#"{"type":"4","sampleRate":48000,"channel":2,"format":3}"#,
    ];

    for body in unreadable {
        assert_eq!(
            Start::parse(body),
            Err(Unreadable),
            "{:?}",
            Bytes::copy_from_slice(body)
        );
    }
}

#[test]
fn a_start_naming_no_track_or_a_rate_or_channel_count_out_of_range_is_not_read() {
    let with = |track: i64, rate: i64, channels: i64| {
        Start::parse(
            format!(r#"{{"type":{track},"sampleRate":{rate},"channel":{channels},"format":1}}"#)
                .as_bytes(),
        )
    };

    assert_eq!(with(9, 48000, 2), Err(Unreadable));
    assert_eq!(with(0, 48000, 2), Err(Unreadable));
    assert_eq!(with(4, 100, 2), Err(Unreadable));
    assert_eq!(with(4, 7999, 2), Err(Unreadable));
    assert_eq!(with(4, 192_001, 2), Err(Unreadable));
    assert_eq!(with(4, -48000, 2), Err(Unreadable));
    assert_eq!(with(4, 48000, 0), Err(Unreadable));
    assert_eq!(with(4, 48000, 9), Err(Unreadable));
    assert_eq!(with(4, 48000, 300), Err(Unreadable));

    assert_eq!(with(4, 8000, 1), Ok(start(Track::Music, 8000, 1, 1)));
    assert_eq!(with(4, 192_000, 8), Ok(start(Track::Music, 192_000, 8, 1)));
}

#[test]
fn each_track_has_its_own_data_command_sixteen_apart() {
    assert_eq!(data_command(Track::Prompt), 0x6000_0000);
    assert_eq!(data_command(Track::Recognition), 0x6000_0010);
    assert_eq!(data_command(Track::Talkie), 0x6000_0020);
    assert_eq!(data_command(Track::Music), 0x6000_0030);
    for track in Track::ALL {
        assert_eq!(track_of(data_command(track)), Some(track));
    }
}

#[test]
fn a_command_outside_the_family_names_no_track() {
    for command in [
        0x6000_0040,
        0x6000_0001,
        0x6000_0031,
        0x0002_0090,
        0x5FFF_FFF0,
        0,
    ] {
        assert_eq!(track_of(command), None, "{command:#x}");
    }
}

#[test]
fn a_stop_names_its_track_and_is_read_back() {
    assert_eq!(
        stop_body(Track::Music),
        Bytes::from_static(br#"{"type":4}"#)
    );
    for track in Track::ALL {
        assert_eq!(parse_stop(&stop_body(track)), Some(track));
    }
    let unreadable: [&[u8]; 5] = [
        b"",
        b"not json",
        b"{}",
        br#"{"type":7}"#,
        br#"{"type":"4"}"#,
    ];
    for body in unreadable {
        assert_eq!(parse_stop(body), None, "{:?}", Bytes::copy_from_slice(body));
    }
}

#[test]
fn no_bytes_bring_the_readers_down() {
    let mut rng = Rng::new(21);
    for _ in 0..2000 {
        let len = rng.below(49) as usize;
        let bytes = rng.bytes(len);
        let _ = Start::parse(&bytes);
        let _ = parse_stop(&bytes);
    }
}

const CD: Format = Format {
    sample_rate: 44100,
    channels: 2,
};
const SPEECH: Format = Format {
    sample_rate: 16000,
    channels: 1,
};

fn piece(lane: Lane, data: &'static [u8]) -> AudioFrame {
    AudioFrame {
        lane,
        data: Bytes::from_static(data),
        received: Instant::ORIGIN,
    }
}

/// 取出排队的全部包，并解析为各个业务包。
fn released(outgoing: &mut Outgoing) -> Vec<Packet> {
    let mut out = Segments::new();
    outgoing.release(Instant::ORIGIN, usize::MAX, &mut out);
    let mut decoder = business::Decoder::new(Kind::Business);
    decoder.push(BytesMut::from(&out.parts().concat()[..]));
    let packets = std::iter::from_fn(|| decoder.poll().expect("各包均合乎格式")).collect();
    assert_eq!(decoder.pending(), 0, "没有不完整的包");
    packets
}

fn started(track: Track, format: Format) -> Packet {
    Packet::new(
        p2c::AUDIO_START,
        Start {
            track,
            sample_rate: format.sample_rate,
            channels: format.channels,
            format: FORMAT_S16LE,
        }
        .encode(),
    )
}

fn stopped(track: Track) -> Packet {
    Packet::new(p2c::AUDIO_STOP, stop_body(track))
}

fn sound(track: Track, data: &'static [u8]) -> Packet {
    Packet::new(data_command(track), Bytes::from_static(data))
}

#[test]
fn guidance_has_its_own_track_and_the_rest_share_the_music_track() {
    assert_eq!(track_for(Lane::Guidance), Track::Prompt);
    for lane in [Lane::Media, Lane::Voice, Lane::Call] {
        assert_eq!(track_for(lane), Track::Music, "{lane:?}");
    }
}

#[test]
fn the_formats_offered_run_from_the_highest_rate_down_stereo_first() {
    let listed: Vec<(u32, u8)> = formats()
        .into_iter()
        .map(|format| (format.sample_rate, format.channels))
        .collect();

    assert_eq!(
        listed,
        [
            (48000, 2),
            (48000, 1),
            (44100, 2),
            (44100, 1),
            (32000, 2),
            (32000, 1),
            (24000, 2),
            (24000, 1),
            (16000, 2),
            (16000, 1),
            (8000, 2),
            (8000, 1),
        ]
    );
}

#[test]
fn a_lane_goes_out_as_its_start_its_sound_and_its_stop_in_that_order() {
    let mut outgoing = Outgoing::new(8, None);

    outgoing.start(Lane::Media, CD);
    outgoing.sound(piece(Lane::Media, b"one"));
    outgoing.sound(piece(Lane::Media, b"two"));
    outgoing.stop(Lane::Media);

    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            sound(Track::Music, b"one"),
            sound(Track::Music, b"two"),
            stopped(Track::Music),
        ]
    );
    assert_eq!(
        started(Track::Music, CD).body,
        Bytes::from_static(br#"{"type":4,"sampleRate":44100,"channel":2,"format":3}"#)
    );
    assert!(released(&mut outgoing).is_empty(), "已交出的内容不再交出");
}

#[test]
fn sound_on_a_lane_that_has_not_started_or_has_stopped_is_dropped() {
    let mut outgoing = Outgoing::new(8, None);

    outgoing.sound(piece(Lane::Media, b"early"));
    outgoing.start(Lane::Media, CD);
    outgoing.stop(Lane::Media);
    outgoing.sound(piece(Lane::Media, b"late"));

    assert_eq!(
        released(&mut outgoing),
        [started(Track::Music, CD), stopped(Track::Music)]
    );
}

#[test]
fn guidance_plays_alongside_media_each_on_its_own_track() {
    let mut outgoing = Outgoing::new(8, None);

    outgoing.start(Lane::Media, CD);
    outgoing.start(Lane::Guidance, SPEECH);
    outgoing.sound(piece(Lane::Media, b"song"));
    outgoing.sound(piece(Lane::Guidance, b"turn left"));
    outgoing.stop(Lane::Guidance);
    outgoing.sound(piece(Lane::Media, b"song goes on"));

    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            started(Track::Prompt, SPEECH),
            sound(Track::Music, b"song"),
            sound(Track::Prompt, b"turn left"),
            stopped(Track::Prompt),
            sound(Track::Music, b"song goes on"),
        ]
    );
}

#[test]
fn a_lane_starting_on_a_track_in_use_takes_it_over_from_the_lane_before() {
    let mut outgoing = Outgoing::new(8, None);

    outgoing.start(Lane::Media, CD);
    outgoing.start(Lane::Voice, SPEECH);
    // 音轨已归语音助手：媒体声音此后到达的数据及其停止均不起作用。
    outgoing.sound(piece(Lane::Media, b"song"));
    outgoing.stop(Lane::Media);
    outgoing.sound(piece(Lane::Voice, b"hello"));
    outgoing.stop(Lane::Voice);

    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            stopped(Track::Music),
            started(Track::Music, SPEECH),
            sound(Track::Music, b"hello"),
            stopped(Track::Music),
        ]
    );
}

#[test]
fn a_lane_that_starts_again_is_stopped_first_and_declared_anew() {
    let mut outgoing = Outgoing::new(8, None);

    outgoing.start(Lane::Media, CD);
    outgoing.start(Lane::Media, SPEECH);
    outgoing.stop(Lane::Media);
    outgoing.stop(Lane::Media);

    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            stopped(Track::Music),
            started(Track::Music, SPEECH),
            stopped(Track::Music),
        ],
        "已停止的一路再次停止时，不再发送停止"
    );
}

#[test]
fn beyond_the_limit_the_oldest_sound_gives_way_and_starts_and_stops_stay() {
    let mut outgoing = Outgoing::new(3, None);

    outgoing.start(Lane::Media, CD);
    outgoing.sound(piece(Lane::Media, b"1"));
    outgoing.sound(piece(Lane::Media, b"2"));
    outgoing.start(Lane::Guidance, SPEECH);
    outgoing.sound(piece(Lane::Media, b"3"));
    assert_eq!(outgoing.waiting(), 3);
    outgoing.sound(piece(Lane::Guidance, b"4"));
    outgoing.sound(piece(Lane::Media, b"5"));
    assert_eq!(outgoing.waiting(), 3);

    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            started(Track::Prompt, SPEECH),
            sound(Track::Music, b"3"),
            sound(Track::Prompt, b"4"),
            sound(Track::Music, b"5"),
        ]
    );
    assert_eq!(outgoing.waiting(), 0);
}

#[test]
fn an_empty_piece_of_sound_or_one_too_long_for_a_packet_is_not_sent() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Media, CD);

    outgoing.sound(piece(Lane::Media, b""));
    outgoing.sound(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from(vec![0; MAX_BODY + 1]),
        received: Instant::ORIGIN,
    });

    assert_eq!(outgoing.waiting(), 0);
    assert_eq!(released(&mut outgoing), [started(Track::Music, CD)]);
}

#[test]
fn hushing_drops_the_sound_still_waiting_and_stops_every_track_playing() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Media, CD);
    outgoing.start(Lane::Guidance, SPEECH);
    outgoing.sound(piece(Lane::Media, b"song"));
    outgoing.sound(piece(Lane::Guidance, b"turn"));

    outgoing.hush();

    assert_eq!(outgoing.waiting(), 0);
    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Music, CD),
            started(Track::Prompt, SPEECH),
            stopped(Track::Prompt),
            stopped(Track::Music),
        ]
    );
    // 各路均已停止：此后到达的声音须待重新开始之后才发送。
    outgoing.sound(piece(Lane::Media, b"more"));
    outgoing.hush();
    assert!(released(&mut outgoing).is_empty());
}

#[test]
fn packets_are_released_whole_and_only_while_there_is_room() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Media, CD);
    outgoing.sound(piece(Lane::Media, b"one"));
    outgoing.sound(piece(Lane::Media, b"two"));
    let start = 16 + started(Track::Music, CD).body.len();

    let mut out = Segments::new();
    outgoing.release(Instant::ORIGIN, 0, &mut out);
    assert_eq!(out.bytes(), 0, "没有空间时不交出");

    outgoing.release(Instant::ORIGIN, 1, &mut out);
    assert_eq!(out.bytes(), start, "空间为一个字节时，交出一整个包");

    outgoing.release(Instant::ORIGIN, start, &mut out);
    assert_eq!(out.bytes(), start, "已达到所需的字节数，不再交出");

    outgoing.release(Instant::ORIGIN, start + 1, &mut out);
    assert_eq!(out.bytes(), start + 16 + 3);
    assert_eq!(outgoing.waiting(), 1);
}

#[test]
fn the_sound_itself_is_not_copied() {
    let mut outgoing = Outgoing::new(8, None);
    let data = Bytes::from(vec![7u8; 4096]);
    outgoing.start(Lane::Media, CD);
    outgoing.sound(AudioFrame {
        lane: Lane::Media,
        data: data.clone(),
        received: Instant::ORIGIN,
    });

    let mut out = Segments::new();
    outgoing.release(Instant::ORIGIN, usize::MAX, &mut out);

    let last = out.parts().last().expect("存在声音段");
    assert_eq!(last.as_ptr(), data.as_ptr());
    assert_eq!(last.len(), data.len());
}

#[test]
fn a_track_the_car_stopped_by_itself_forgets_its_lane_and_is_not_told_to_stop() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Media, CD);
    outgoing.start(Lane::Guidance, SPEECH);
    assert_eq!(released(&mut outgoing).len(), 2);
    outgoing.sound(piece(Lane::Media, b"song"));
    outgoing.sound(piece(Lane::Guidance, b"turn"));

    assert_eq!(outgoing.displace(Track::Music), Some(Lane::Media));

    // 音乐音轨上排队的声音被丢弃，也没有停止；播报不受影响。
    assert_eq!(released(&mut outgoing), [sound(Track::Prompt, b"turn")]);
    // 媒体声音不再视为播放中：此后到达的数据及其停止均不起作用。
    outgoing.sound(piece(Lane::Media, b"more"));
    outgoing.stop(Lane::Media);
    assert!(released(&mut outgoing).is_empty());
    assert_eq!(
        outgoing.displace(Track::Music),
        None,
        "该音轨上已没有正在播放的一路"
    );
}

#[test]
fn a_start_still_waiting_on_a_displaced_track_is_dropped_and_a_stop_is_kept() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Media, CD);
    assert_eq!(released(&mut outgoing), [started(Track::Music, CD)]);
    // 语音助手取代音轨上的声音：「停止原来的一路」与「按新格式声明」均在排队，尚未发送。
    outgoing.start(Lane::Voice, SPEECH);

    assert_eq!(outgoing.displace(Track::Music), Some(Lane::Voice));

    // 车机不应再为手机创建播放器：声明被丢弃；停止仍然发送，它不会使播放器被创建。
    assert_eq!(released(&mut outgoing), [stopped(Track::Music)]);
}

#[test]
fn displacing_a_track_leaves_the_other_track_as_it_was() {
    let mut outgoing = Outgoing::new(8, None);
    outgoing.start(Lane::Guidance, SPEECH);
    outgoing.sound(piece(Lane::Guidance, b"turn"));

    assert_eq!(outgoing.displace(Track::Music), None);

    outgoing.stop(Lane::Guidance);
    assert_eq!(
        released(&mut outgoing),
        [
            started(Track::Prompt, SPEECH),
            sound(Track::Prompt, b"turn"),
            stopped(Track::Prompt),
        ]
    );
}

const MS: Duration = Duration::from_millis(1);
/// 44100 赫兹双声道下 20 毫秒的声音：882 个采样，每个 4 字节。
const TWENTY_MS_OF_CD: usize = 3528;

/// 垫入静音之后发送声音的一条音轨，以及一只计时的时钟。
struct Padded {
    outgoing: Outgoing,
    now: Instant,
    lane: Lane,
}

impl Padded {
    /// 该路已经开始，声明已经交出。
    fn started(lane: Lane, format: Format, limit: usize) -> Padded {
        let mut outgoing = Outgoing::new(limit, Some(Cushion::STANDARD));
        outgoing.start(lane, format);
        let mut out = Segments::new();
        outgoing.release(Instant::ORIGIN, usize::MAX, &mut out);
        Padded {
            outgoing,
            now: Instant::ORIGIN,
            lane,
        }
    }

    /// 当前到达一段 `bytes` 字节的声音，先排队。
    fn arrives(&mut self, bytes: usize) {
        self.outgoing.sound(AudioFrame {
            lane: self.lane,
            data: Bytes::from(vec![1; bytes]),
            received: self.now,
        });
    }

    /// 交出当前排队的全部内容。返回各数据包的正文。
    fn released(&mut self) -> Vec<Bytes> {
        let mut out = Segments::new();
        self.outgoing.release(self.now, usize::MAX, &mut out);
        let mut decoder = business::Decoder::new(Kind::Business);
        decoder.push(BytesMut::from(&out.parts().concat()[..]));
        let own = data_command(track_for(self.lane));
        std::iter::from_fn(|| decoder.poll().expect("各包均合乎格式"))
            .filter(|packet| track_of(packet.command).is_some())
            .map(|packet| {
                assert_eq!(packet.command, own, "静音与声音均使用该路的音轨");
                packet.body
            })
            .collect()
    }

    /// 当前到达一段声音并立即交出。返回它之前垫入的静音各包的字节数。
    fn plays(&mut self, bytes: usize) -> Vec<usize> {
        self.arrives(bytes);
        let mut packets = self.released();
        let sound = packets.pop().expect("存在声音包");
        assert_eq!(sound, Bytes::from(vec![1; bytes]), "最后一包是声音");
        for silence in &packets {
            assert!(silence.iter().all(|byte| *byte == 0), "此前各包均为静音");
        }
        packets.iter().map(Bytes::len).collect()
    }

    /// 每 20 毫秒到达一段 20 毫秒的声音，持续 `span`。返回其间垫入的静音的总字节数。
    fn flows(&mut self, span: Duration) -> usize {
        let mut padded = 0;
        let until = self.now + span;
        while self.now < until {
            self.now = self.now + MS * 20;
            padded += self.plays(TWENTY_MS_OF_CD).iter().sum::<usize>();
        }
        padded
    }
}

#[test]
fn the_standard_cushion_and_its_limits_are_fixed() {
    assert_eq!(
        Cushion::STANDARD,
        Cushion {
            music: MS * 250,
            music_at_start: MS * 625,
            prompts: MS * 80,
        }
    );
    assert_eq!(FLOW_STARTS_AFTER_QUIET, Duration::from_secs(1));
    assert_eq!(GAPS_CLOSE_TOGETHER, Duration::from_secs(2));
    assert_eq!(LARGEST_SILENCE, 8192);
}

#[test]
fn music_that_starts_to_play_follows_625_milliseconds_of_silence_cut_like_its_first_piece() {
    let mut music = Padded::started(Lane::Media, CD, 64);

    let silence = music.plays(TWENTY_MS_OF_CD);

    // 44100 × 0.625 = 27562 个采样（不足一个的舍去），每个 4 字节。
    assert_eq!(silence.iter().sum::<usize>(), 27562 * 4);
    let (last, whole) = silence.split_last().expect("已垫入静音");
    assert!(whole.iter().all(|bytes| *bytes == TWENTY_MS_OF_CD));
    assert_eq!(whole.len(), 31);
    assert_eq!(*last, 27562 * 4 - 31 * TWENTY_MS_OF_CD);
}

#[test]
fn a_prompt_follows_80_milliseconds_of_silence() {
    let mut prompt = Padded::started(Lane::Guidance, SPEECH, 64);

    // 16000 赫兹单声道：20 毫秒是 640 字节，80 毫秒是 2560 字节。
    assert_eq!(prompt.plays(640), [640, 640, 640, 640]);
}

#[test]
fn speech_on_the_music_track_follows_80_milliseconds_of_silence_like_a_prompt() {
    // 语音助手与通话使用音乐音轨，却是实时的对话：垫入的时长与播报相同，而不是媒体的 625 毫秒。
    for lane in [Lane::Voice, Lane::Call] {
        assert_eq!(track_for(lane), Track::Music);
        let mut speech = Padded::started(lane, SPEECH, 64);

        assert_eq!(speech.plays(640), [640, 640, 640, 640], "{lane:?}");

        // 持续到达时不再垫入。车机缓存有 80 毫秒的静音与 40 毫秒的声音；下一段在缓存耗尽 80 毫秒时到达，
        // 已达到应垫入的时长：随即垫入 80 毫秒，而不是媒体的 250 毫秒。
        speech.now = speech.now + MS * 20;
        assert!(speech.plays(640).is_empty(), "{lane:?}");
        speech.now = speech.now + MS * (100 + 80);
        assert_eq!(speech.plays(640), [640, 640, 640, 640], "{lane:?}");

        // 持续到达一秒以上之后同样如此：此时按持续到达时的时长垫入，仍是 80 毫秒。
        for _ in 0..60 {
            speech.now = speech.now + MS * 20;
            assert!(speech.plays(640).is_empty(), "{lane:?}");
        }
        speech.now = speech.now + MS * (20 + 80 + 80);
        assert_eq!(speech.plays(640), [640, 640, 640, 640], "{lane:?}");
    }

    // 同一条音轨上的媒体仍然按媒体的时长：16000 × 0.625 = 10000 个采样，每个 2 字节。
    let mut music = Padded::started(Lane::Media, SPEECH, 64);
    assert_eq!(music.plays(640).iter().sum::<usize>(), 10_000 * 2);
}

#[test]
fn a_prompt_that_starts_while_music_plays_is_cushioned_on_its_own_track() {
    let mut playing = Padded::started(Lane::Media, CD, 64);
    playing.plays(TWENTY_MS_OF_CD);
    playing.flows(Duration::from_secs(1));

    // 音乐的缓存尚有余量。播报在另一条音轨上开始，它的播放器是新创建的：仍然垫入 80 毫秒。
    playing.outgoing.start(Lane::Guidance, SPEECH);
    playing.lane = Lane::Guidance;
    assert_eq!(playing.plays(640), [640, 640, 640, 640]);

    // 音乐不受影响：持续到达，不再垫入。
    playing.lane = Lane::Media;
    assert_eq!(playing.flows(Duration::from_secs(1)), 0);
}

#[test]
fn sound_that_keeps_coming_in_real_time_is_not_padded_again() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);

    assert_eq!(music.flows(Duration::from_secs(5)), 0);
}

#[test]
fn a_car_run_dry_briefly_is_not_padded_the_first_time_but_is_when_it_happens_again_soon() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(3));

    // 车机缓存有 625 毫秒。下一段延迟 725 毫秒到达：缓存耗尽 100 毫秒，不足应垫入的 250 毫秒，第一次不垫入。
    music.now = music.now + MS * (20 + 725);
    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());
    assert_eq!(
        music.flows(Duration::from_secs(1)),
        0,
        "没有余量，但缓存也未再次耗尽"
    );

    // 两秒之内缓存再次耗尽 50 毫秒：余量没有自行恢复，垫入 250 毫秒（声音持续到达，不按起播的时长）。
    music.now = music.now + MS * (20 + 50);
    let silence = music.plays(TWENTY_MS_OF_CD);
    assert_eq!(silence.iter().sum::<usize>(), 11025 * 4);

    // 垫入之后重新起算：随即短暂耗尽（缓存的 250 毫秒用完之后又过 50 毫秒），又是第一次，不垫入。
    music.now = music.now + MS * (20 + 250 + 50);
    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());
}

#[test]
fn sound_arriving_just_as_the_car_runs_out_is_not_counted_as_a_gap() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);

    // 车机缓存有 625 毫秒的静音与 20 毫秒的声音，恰好播放完毕时下一段到达。
    music.now = music.now + MS * 645;
    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());

    // 此前未耗尽过，因此随后的短暂耗尽是第一次，不垫入。
    music.now = music.now + MS * (20 + 50);
    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());
}

#[test]
fn a_lane_whose_sound_kept_coming_while_it_was_not_playing_is_padded_as_in_mid_flow() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(1));

    // 车机停止音轨三秒，声音持续到达（均不发送）；随后该路重新开始。
    assert_eq!(music.outgoing.displace(Track::Music), Some(Lane::Media));
    for _ in 0..150 {
        music.now = music.now + MS * 20;
        music.arrives(TWENTY_MS_OF_CD);
    }
    assert!(music.released().is_empty());
    music.outgoing.start(Lane::Media, CD);
    music.now = music.now + MS * 20;
    let silence = music.plays(TWENTY_MS_OF_CD);

    assert_eq!(
        silence.iter().sum::<usize>(),
        11025 * 4,
        "声音未曾中断，不按起播的时长"
    );
}

#[test]
fn a_cushion_at_the_start_is_never_shorter_than_the_one_in_mid_flow() {
    let cushion = Cushion {
        music: MS * 300,
        music_at_start: MS * 100,
        prompts: MS * 80,
    };
    let mut outgoing = Outgoing::new(8, Some(cushion));
    outgoing.start(Lane::Media, CD);
    outgoing.sound(AudioFrame {
        lane: Lane::Media,
        data: Bytes::from(vec![1; TWENTY_MS_OF_CD]),
        received: Instant::ORIGIN,
    });

    let silence: usize = released(&mut outgoing)
        .iter()
        .filter(|packet| packet.body.iter().all(|byte| *byte == 0))
        .map(|packet| packet.body.len())
        .sum();

    assert_eq!(silence, 13230 * 4, "300 毫秒");
}

#[test]
fn a_short_gap_long_after_the_last_one_is_again_let_pass() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.now = music.now + MS * (20 + 725);
    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());

    // 上一次缓存耗尽已是两秒多以前。
    music.flows(GAPS_CLOSE_TOGETHER);
    music.now = music.now + MS * (20 + 50);

    assert!(music.plays(TWENTY_MS_OF_CD).is_empty());
}

#[test]
fn a_car_run_dry_for_as_long_as_the_cushion_is_padded_at_once() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(3));

    // 延迟 875 毫秒到达：缓存耗尽 250 毫秒。声音静默不足一秒，按持续播放的时长垫入。
    music.now = music.now + MS * (20 + 875);
    let silence = music.plays(TWENTY_MS_OF_CD);

    assert_eq!(silence.iter().sum::<usize>(), 11025 * 4);
}

#[test]
fn sound_that_comes_back_after_a_second_of_quiet_is_padded_as_at_the_start() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(3));

    music.now = music.now + FLOW_STARTS_AFTER_QUIET;
    let silence = music.plays(TWENTY_MS_OF_CD);

    assert_eq!(silence.iter().sum::<usize>(), 27562 * 4);
}

#[test]
fn a_gap_made_by_dropping_sound_for_want_of_room_is_not_padded() {
    let mut music = Padded::started(Lane::Media, CD, 2);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(3));

    // 下行通道阻塞两秒：声音持续到达，队列容纳不下的被丢弃；车机的缓存早已耗尽。
    for _ in 0..100 {
        music.now = music.now + MS * 20;
        music.arrives(TWENTY_MS_OF_CD);
    }
    let sent = music.released();

    assert_eq!(sent.len(), 2, "只有排队的两段，之前不垫入静音");
    assert!(sent.iter().all(|piece| piece.iter().all(|byte| *byte == 1)));
}

#[test]
fn a_track_declared_anew_while_its_sound_keeps_coming_is_padded_as_in_mid_flow() {
    let mut music = Padded::started(Lane::Media, CD, 64);
    music.plays(TWENTY_MS_OF_CD);
    music.flows(Duration::from_secs(3));

    // 同一路重新开始：车机的播放器重新创建，其中没有任何数据。声音持续到达，不视为起播。
    music.outgoing.start(Lane::Media, CD);
    music.now = music.now + MS * 20;
    let silence = music.plays(TWENTY_MS_OF_CD);

    assert_eq!(silence.iter().sum::<usize>(), 11025 * 4);
}

#[test]
fn silence_comes_in_pieces_of_whole_samples_no_larger_than_the_cap_and_no_smaller_than_20_ms() {
    // 很长的一段声音：静音每包不超过 8192 字节。
    let mut large = Padded::started(Lane::Media, CD, 64);
    let silence = large.plays(20_000);
    assert_eq!(silence.iter().max(), Some(&LARGEST_SILENCE));
    assert_eq!(silence.iter().sum::<usize>(), 27562 * 4);

    // 六声道：一个采样 12 字节，上限取 12 的整数倍。
    let surround = Format {
        sample_rate: 48000,
        channels: 6,
    };
    let mut wide = Padded::started(Lane::Media, surround, 64);
    let silence = wide.plays(48_000);
    assert_eq!(silence.iter().max(), Some(&8184));
    assert!(silence.iter().all(|bytes| bytes % 12 == 0));
    assert_eq!(silence.iter().sum::<usize>(), 30_000 * 12);

    // 一段不是整数个采样的声音：静音的每一包仍是整数个采样。
    let mut ragged = Padded::started(Lane::Media, CD, 64);
    let silence = ragged.plays(5001);
    assert_eq!(silence.iter().max(), Some(&5000));
    assert!(silence.iter().all(|bytes| bytes % 4 == 0));

    // 只有几个字节的一段：静音不按它的大小切成几千包，每包按 20 毫秒的数据量。
    let mut tiny = Padded::started(Lane::Media, CD, 64);
    let silence = tiny.plays(4);
    assert_eq!(silence.iter().max(), Some(&TWENTY_MS_OF_CD));
    assert_eq!(silence.len(), 32);
}

#[test]
fn the_silence_is_one_shared_block_not_made_anew_for_each_packet() {
    let mut outgoing = Outgoing::new(8, Some(Cushion::STANDARD));
    outgoing.start(Lane::Media, CD);
    outgoing.sound(piece(Lane::Media, b"pcm!"));
    let mut out = Segments::new();
    outgoing.release(Instant::ORIGIN, usize::MAX, &mut out);

    // 各段依次是：声明、（静音的包头、静音）若干、声音的包头、声音。
    let parts = out.parts();
    let silences: Vec<&Bytes> = parts[1..parts.len() - 2]
        .iter()
        .skip(1)
        .step_by(2)
        .collect();
    assert_eq!(silences.len(), 32);
    assert!(silences
        .iter()
        .all(|silence| silence.as_ptr() == silences[0].as_ptr()));
}

#[test]
fn a_format_the_car_would_not_build_a_player_for_is_not_declared_and_its_sound_is_not_sent() {
    let unplayable = [
        (0, 0),
        (7999, 2),
        (192_001, 2),
        (u32::MAX, 2),
        (44100, 0),
        (44100, 9),
        (44100, u8::MAX),
    ];
    for (sample_rate, channels) in unplayable {
        let mut outgoing = Outgoing::new(8, Some(Cushion::STANDARD));
        outgoing.start(Lane::Media, CD);

        outgoing.start(
            Lane::Voice,
            Format {
                sample_rate,
                channels,
            },
        );
        outgoing.sound(piece(Lane::Voice, b"unplayable"));
        outgoing.sound(piece(Lane::Media, b"displaced"));

        // 音轨仍然被取代（原来的一路停止），只是新的一路没有声明、没有声音。
        assert_eq!(
            released(&mut outgoing),
            [started(Track::Music, CD), stopped(Track::Music)],
            "{sample_rate} 赫兹 {channels} 声道"
        );
    }
}

#[test]
fn the_formats_at_the_edge_of_what_the_car_plays_are_declared_and_padded() {
    for (sample_rate, channels) in [(8000, 1), (192_000, 8)] {
        let format = Format {
            sample_rate,
            channels,
        };
        let mut edge = Padded::started(Lane::Media, format, 64);

        let silence = edge.plays(1600);

        let frame = 2 * usize::from(channels);
        let frames = sample_rate as usize * 625 / 1000;
        assert_eq!(silence.iter().sum::<usize>(), frames * frame);
        assert!(silence.iter().all(|bytes| *bytes <= LARGEST_SILENCE));
    }
}

/// 一台车机实际发送的对各条音轨的要求。
const ASKED_BY_A_CAR: &str = "{\n   \"autoChangeToBT\" : false,\n   \"music\" : true,\n   \"talkie\" : true,\n   \"tts\" : false,\n   \"vr\" : true\n}\n";

#[test]
fn what_a_car_asks_about_each_track_is_read() {
    let routing = Routing::parse(ASKED_BY_A_CAR.as_bytes()).expect("是对象");

    assert_eq!(
        routing,
        Routing {
            prompt: Some(false),
            recognition: Some(true),
            talkie: Some(true),
            music: Some(true),
            to_bluetooth: Some(false),
        }
    );
}

#[test]
fn what_a_car_leaves_out_or_writes_wrongly_about_its_tracks_counts_as_not_said() {
    assert_eq!(Routing::parse(b"{}"), Some(Routing::default()));
    assert_eq!(
        Routing::parse(br#"{"music":1,"tts":"false","vr":null,"talkie":false}"#),
        Some(Routing {
            talkie: Some(false),
            ..Routing::default()
        })
    );
    for body in [&b"[true]"[..], b"true", b"{", b""] {
        assert_eq!(Routing::parse(body), None);
    }
}

#[test]
fn what_is_asked_about_the_tracks_round_trips_through_its_bytes() {
    let all = Routing {
        prompt: Some(false),
        recognition: Some(true),
        talkie: Some(false),
        music: Some(true),
        to_bluetooth: Some(true),
    };
    assert_eq!(
        all.encode(),
        r#"{"autoChangeToBT":true,"music":true,"talkie":false,"tts":false,"vr":true}"#
    );
    let some = Routing {
        music: Some(false),
        ..Routing::default()
    };
    assert_eq!(some.encode(), r#"{"music":false}"#);
    assert_eq!(Routing::default().encode(), "{}");
    for routing in [all, some, Routing::default()] {
        assert_eq!(Routing::parse(&routing.encode()), Some(routing));
    }
}

#[global_allocator]
static ALLOCATOR: box_budget::MeteredAllocator = box_budget::MeteredAllocator;

#[test]
fn once_under_way_sound_and_the_silence_before_it_are_queued_and_released_without_allocating() {
    static SILENT: [u8; 3840] = [0; 3840];
    let mut outgoing = Outgoing::new(8, Some(Cushion::STANDARD));
    outgoing.start(Lane::Media, CD);
    let mut out = Segments::new();
    let mut now = Instant::ORIGIN;
    // 每 500 毫秒到达不足 22 毫秒的声音：车机的缓存接连耗尽，每一段之前都垫入静音。
    let mut round = |outgoing: &mut Outgoing| {
        now = now + Duration::from_millis(500);
        outgoing.sound(AudioFrame {
            lane: Lane::Media,
            data: Bytes::from_static(&SILENT),
            received: now,
        });
        out.clear();
        outgoing.release(now, usize::MAX, &mut out);
        out.bytes()
    };
    // 预热期间存放包头的块更换过几轮。
    for _ in 0..1000 {
        assert!(round(&mut outgoing) >= 16 + SILENT.len());
    }

    let (sent, usage) = box_budget::measure(|| {
        let mut sent = 0;
        for _ in 0..1000 {
            sent += round(&mut outgoing);
        }
        sent
    });

    assert!(sent > 1000 * (16 + SILENT.len() + 16), "共 {sent} 字节");
    assert_eq!(usage.allocations, 0, "{usage:?}");
}
