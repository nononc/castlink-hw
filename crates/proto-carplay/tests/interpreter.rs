//! 虚拟 iPhone 之上转换共用命令与事件的一层：单独驱动，核对它交给虚拟 iPhone 的命令与上报的事件。

mod support;

use box_model::audio::Lane;
use box_model::capability::Plan;
use box_model::input::{Key, Phase, Ratio, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_types::{Input, InputOf, Instant, Machine, Output, Strict};
use bytes::{Bytes, BytesMut};
use proto_carplay::audio;
use proto_carplay::modes;
use proto_carplay::phone::{Command, Event, Interpreter, Sound};
use proto_carplay::plist::Value;
use proto_carplay::streams::Kind;
use support::{
    annex_b, assert_tone, avc_record, capabilities, force_keyframe, length_prefixed, night_mode,
    plan, report, request_siri, sounding_plan, tone, IDR, PPS, SIZE, SPEECH, SPS, STEREO, WIDE,
};

const TOUCH: &str = "2a2a2a2a";
const KNOB: &str = "2a2a2a2b";
const MEDIA: &str = "2a2a2a2c";
const TELEPHONY: &str = "2a2a2a2d";

/// 被直接驱动的一层。
struct Driven {
    layer: Strict<Interpreter>,
}

impl Driven {
    fn new() -> Self {
        Driven::over(Interpreter::new())
    }

    fn over(interpreter: Interpreter) -> Self {
        let mut layer = Strict::new(interpreter);
        assert!(layer.poll_output(Instant::ORIGIN).is_none());
        Driven { layer }
    }

    /// 交付一项输入，给出它随即交给虚拟 iPhone 的命令与上报的事件。
    fn feed(&mut self, input: InputOf<Interpreter>) -> (Vec<Command>, Vec<PhoneEvent>) {
        self.layer.handle(Instant::ORIGIN, input);
        let (mut asked, mut seen) = (Vec::new(), Vec::new());
        while let Some(output) = self.layer.poll_output(Instant::ORIGIN) {
            match output {
                Output::Below(command) => asked.push(command),
                Output::Above(event) => seen.push(event),
                Output::Job(never) => match never {},
            }
        }
        (asked, seen)
    }

    /// 下达一条共用的命令，给出它交给虚拟 iPhone 的命令。命令不引起任何事件。
    fn command(&mut self, command: PhoneCommand) -> Vec<Command> {
        let (asked, seen) = self.feed(Input::Above(command));
        assert_eq!(seen, []);
        asked
    }

    /// 虚拟 iPhone 上报一件事，给出它上报的共用事件。该事不引起任何命令。
    fn event(&mut self, event: Event) -> Vec<PhoneEvent> {
        let (asked, seen) = self.feed(Input::Below(event));
        assert_eq!(asked, []);
        seen
    }

    /// 配件在事件连接上发来一条命令。
    fn told(&mut self, command: Value) -> Vec<PhoneEvent> {
        self.event(Event::Commanded(command))
    }
}

/// 已按 `plan` 连通的一层。
fn linked(plan: &Plan) -> Driven {
    informed(Interpreter::new(), capabilities(plan))
}

/// 已按 `plan` 连通、只采用未压缩格式的一层。
fn linked_uncompressed(plan: &Plan) -> Driven {
    informed(Interpreter::uncompressed(), capabilities(plan))
}

/// 已连通的一层，配件应答的能力表是 `table`。
fn informed(interpreter: Interpreter, table: Value) -> Driven {
    let mut driven = Driven::over(interpreter);
    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    assert_eq!(driven.event(Event::Informed(table)), []);
    // 连通时上报计划，另有用例核对。
    driven.event(Event::Linked);
    driven
}

fn pcm(format: box_model::audio::Format) -> audio::Format {
    audio::Format {
        codec: audio::Codec::Pcm,
        sample_rate: format.sample_rate,
        channels: format.channels,
    }
}

/// 单声道的 Opus。
fn opus(sample_rate: u32) -> audio::Format {
    audio::Format {
        codec: audio::Codec::Opus,
        sample_rate,
        channels: 1,
    }
}

/// 以媒体的用途打开主声音流的请求。
fn music() -> Command {
    Command::OpenSound(Sound {
        kind: Kind::Main,
        purpose: "media".to_string(),
        format: pcm(STEREO),
        connection: 2,
        microphone: false,
    })
}

/// 以通话的用途、给定的格式打开主声音流并请求麦克风声音的请求。
fn call_in(format: audio::Format) -> Command {
    Command::OpenSound(Sound {
        kind: Kind::Main,
        purpose: "telephony".to_string(),
        format,
        connection: 3,
        microphone: true,
    })
}

/// 有声音的计划中通话是 16 kHz 单声道：以同一采样率的 Opus 打开。
fn call() -> Command {
    call_in(opus(16_000))
}

fn play(samples: &'static [u8], frames: u32) -> Command {
    Command::Play {
        kind: Kind::Main,
        samples: Bytes::from_static(samples),
        frames,
    }
}

fn close() -> Command {
    Command::CloseSound(Kind::Main)
}

fn touched(pointer: u8, phase: Phase, x: u16, y: u16) -> PhoneEvent {
    PhoneEvent::Touched {
        pointer,
        phase,
        x: Ratio::of(u32::from(x), u32::from(SIZE.width)).0,
        y: Ratio::of(u32::from(y), u32::from(SIZE.height)).0,
    }
}

fn pressed(key: Key, pressed: bool) -> PhoneEvent {
    PhoneEvent::Pressed { key, pressed }
}

#[test]
fn joining_dials_and_the_capability_table_is_reported_as_the_plan_once_the_link_is_up() {
    let mut driven = Driven::new();

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    // 能力表到达时尚未连通，交来的内容无法执行：计划留待连通时上报。
    assert_eq!(driven.event(Event::Informed(capabilities(&plan()))), []);
    assert_eq!(
        driven.event(Event::Linked),
        [PhoneEvent::Planned {
            size: SIZE,
            frame_rate: 50
        }]
    );
}

#[test]
fn a_table_without_a_screen_is_not_reported_as_a_plan() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);

    assert_eq!(driven.event(Event::Informed(Value::dict([]))), []);
    assert_eq!(driven.event(Event::Linked), []);
}

#[test]
fn before_the_link_is_up_only_joining_and_leaving_are_carried_out() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);
    driven.event(Event::Informed(capabilities(&sounding_plan())));

    for early in [
        PhoneCommand::Configure(annex_b(&[SPS, PPS])),
        PhoneCommand::Picture {
            keyframe: true,
            data: annex_b(&[IDR]),
        },
        PhoneCommand::SoundStart,
        PhoneCommand::Sound(vec![1, 2, 3, 4]),
    ] {
        assert_eq!(driven.command(early.clone()), [], "{early:?}");
    }

    driven.event(Event::Linked);
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [call()],
        "连通之前的出声命令没有占用主声音流"
    );
}

#[test]
fn parameter_sets_go_as_a_configuration_record_and_pictures_with_length_prefixes() {
    let mut driven = linked(&plan());

    assert_eq!(
        driven.command(PhoneCommand::Configure(annex_b(&[SPS, PPS]))),
        [Command::Configure(avc_record(&[SPS], &[PPS]).into())]
    );
    let picture = PhoneCommand::Picture {
        keyframe: true,
        data: annex_b(&[IDR, SPS]),
    };
    assert_eq!(
        driven.command(picture),
        [Command::Picture(length_prefixed(&[IDR, SPS]).into())]
    );
}

#[test]
fn bytes_that_are_not_annex_b_are_not_sent() {
    let mut driven = linked(&plan());

    assert_eq!(driven.command(PhoneCommand::Configure(SPS.to_vec())), []);
    let picture = PhoneCommand::Picture {
        keyframe: true,
        data: IDR.to_vec(),
    };
    assert_eq!(driven.command(picture), []);
}

#[test]
fn sound_opens_the_main_stream_for_media_and_pieces_wait_until_it_is_open() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    let longer = vec![5, 6, 7, 8, 9, 10, 11, 12];
    assert_eq!(driven.command(PhoneCommand::Sound(longer)), []);

    let (asked, seen) = driven.feed(Input::Below(Event::SoundOpened(Kind::Main)));
    assert_eq!(
        asked,
        [
            play(&[2, 1, 4, 3], 1),
            play(&[6, 5, 8, 7, 10, 9, 12, 11], 2)
        ],
        "排队的声音依次发送，每个采样高字节在前"
    );
    assert_eq!(seen, []);

    assert_eq!(
        driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])),
        [play(&[2, 1, 4, 3], 1)],
        "打开之后交来的声音立即发送"
    );
    assert_eq!(driven.command(PhoneCommand::SoundStop), [close()]);
    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), []);
}

#[test]
fn the_microphone_is_asked_for_on_a_call_stream_and_its_sound_is_reported_low_byte_first() {
    let mut driven = linked_uncompressed(&sounding_plan());

    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [call_in(pcm(SPEECH))]
    );
    assert_eq!(driven.event(Event::SoundOpened(Kind::Main)), []);
    let packet = audio::Packet {
        timestamp: 0,
        payload: [0x12, 0x34, 0xAB, 0xCD][..].into(),
    };
    assert_eq!(
        driven.event(Event::Voice(packet)),
        [PhoneEvent::Voice(vec![0x34, 0x12, 0xCD, 0xAB])]
    );
    assert_eq!(driven.command(PhoneCommand::Listen(false)), [close()]);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), []);
}

#[test]
fn on_a_call_stream_in_opus_the_voice_of_the_car_is_decoded_before_it_is_reported() {
    let mut driven = linked(&sounding_plan());
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
    driven.event(Event::SoundOpened(Kind::Main));
    let mut encoder = audio_coding::Encoder::new(16_000, 1, 32_000).expect("有编码器");

    let mut heard = Vec::new();
    for index in 0..25 {
        let mut payload = Vec::new();
        encoder
            .encode(&tone(16_000, index * 320, 320), &mut payload)
            .expect("可以编码");
        let packet = audio::Packet {
            timestamp: 0,
            payload: payload[..].into(),
        };
        let reported = driven.event(Event::Voice(packet));
        let [PhoneEvent::Voice(voice)] = reported.as_slice() else {
            panic!("上报的不是麦克风的一段声音：{reported:?}");
        };
        assert_eq!(voice.len(), 640, "每包 20 毫秒的 16 kHz 单声道");
        heard.extend_from_slice(voice);
    }

    assert_tone(&heard, 16_000, 1);
    // 无法解码的包不上报。
    let broken = audio::Packet {
        timestamp: 0,
        payload: BytesMut::new(),
    };
    assert_eq!(driven.event(Event::Voice(broken)), []);
}

#[test]
fn while_the_microphone_is_in_use_sound_goes_out_on_the_call_stream() {
    // 未压缩：一段声音一包，采样高字节在前。
    let mut driven = linked_uncompressed(&sounding_plan());
    driven.command(PhoneCommand::Listen(true));
    assert_eq!(
        driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])),
        [],
        "该路打开之前排队"
    );
    let (asked, _) = driven.feed(Input::Below(Event::SoundOpened(Kind::Main)));
    assert_eq!(asked, [play(&[2, 1, 4, 3], 2)]);
    assert_eq!(
        driven.command(PhoneCommand::Sound(vec![5, 6])),
        [play(&[6, 5], 1)]
    );

    // Opus：每满 20 毫秒编码为一包，余下的留待下一段；各包解码之后是交来的声音。
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::Listen(true));
    driven.event(Event::SoundOpened(Kind::Main));
    let spoken = tone(16_000, 0, 25 * 320);
    let mut decoder = audio_coding::Decoder::new(16_000, 1).expect("有解码器");
    let (mut packets, mut heard) = (0, Vec::new());
    // 每段 7 毫秒：112 个采样帧。
    for (index, piece) in spoken.chunks(224).enumerate() {
        let sent = driven.command(PhoneCommand::Sound(piece.to_vec()));
        for command in sent {
            let Command::Play {
                kind: Kind::Main,
                samples,
                frames: 320,
            } = command
            else {
                panic!("不是主声音流上 20 毫秒的一包：{command:?}");
            };
            assert_eq!(decoder.decode(&samples, &mut heard), Ok(320));
            packets += 1;
        }
        assert_eq!(packets, (index + 1) * 112 / 320, "第 {index} 段之后");
    }
    assert_eq!(packets, 25);
    assert_tone(&heard, 16_000, 1);
}

#[test]
fn a_use_told_in_opus_is_opened_in_opus_at_the_rate_of_its_uncompressed_format_if_there_is_one() {
    let calling = |call: box_model::audio::Format| Plan {
        audio: box_model::audio::PerLane {
            call: Some(call),
            ..sounding_plan().audio
        },
        microphone: vec![call],
        ..sounding_plan()
    };
    let narrow = box_model::audio::Format {
        sample_rate: 8_000,
        channels: 1,
    };
    // 通话的未压缩格式依次为 16 kHz、24 kHz、8 kHz；Opus 没有 8 kHz：取采样率最低的一种。
    for (planned, chosen) in [(SPEECH, 16_000), (WIDE, 24_000), (narrow, 16_000)] {
        let mut driven = linked(&calling(planned));
        assert_eq!(
            driven.command(PhoneCommand::Listen(true)),
            [call_in(opus(chosen))],
            "{planned:?}"
        );

        // 只采用未压缩格式的一层：该项的未压缩格式。
        let mut driven = linked_uncompressed(&calling(planned));
        assert_eq!(
            driven.command(PhoneCommand::Listen(true)),
            [call_in(pcm(planned))],
            "{planned:?}"
        );
    }
    // 媒体一项没有 Opus：未压缩的格式。
    let mut driven = linked(&sounding_plan());
    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
}

/// 有声音的计划的能力表，其中主声音流上给定用途的一项经过改动；`change` 给出 `None` 时删去该项。
fn table_with(purpose: &str, change: impl Fn(Value) -> Option<Value>) -> Value {
    let Value::Dict(mut table) = capabilities(&sounding_plan()) else {
        panic!("能力表不是字典");
    };
    let Some(Value::Array(uses)) = table.remove("audioFormats") else {
        panic!("能力表中没有声音");
    };
    let named = |entry: &Value| {
        entry.get("type") == Some(&Value::integer(100))
            && entry.get("audioType") == Some(&Value::string(purpose))
    };
    assert_eq!(uses.iter().filter(|entry| named(entry)).count(), 1);
    let uses = uses.into_iter().filter_map(|entry| {
        if named(&entry) {
            change(entry)
        } else {
            Some(entry)
        }
    });
    table.insert("audioFormats".to_string(), Value::Array(uses.collect()));
    Value::Dict(table)
}

/// 把一项中给定的键改为给定的取值；`value` 为 `None` 时删去该键。
fn with_key(entry: Value, key: &str, value: Option<u64>) -> Option<Value> {
    let Value::Dict(mut fields) = entry else {
        panic!("该项不是字典");
    };
    fields.remove(key);
    fields.extend(value.map(|value| (key.to_string(), Value::uint64(value))));
    Some(Value::Dict(fields))
}

#[test]
fn a_table_the_phone_does_not_take_opens_no_sound_at_all() {
    // 通话与语音识别两项均须列出并带有输入格式。
    let lacking = [
        table_with("telephony", |_| None),
        table_with("speechRecognition", |_| None),
        table_with("telephony", |entry| {
            with_key(entry, "audioInputFormats", None)
        }),
        table_with("speechRecognition", |entry| {
            with_key(entry, "audioInputFormats", None)
        }),
    ];
    for table in lacking {
        for interpreter in [Interpreter::new(), Interpreter::uncompressed()] {
            let mut driven = informed(interpreter, table.clone());
            assert_eq!(driven.command(PhoneCommand::SoundStart), []);
            assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
        }
    }

    // 通话一项的输入格式或输出格式中没有 Opus：采用压缩格式的手机不打开任何一路声音，
    // 只采用未压缩格式的一层不受影响。
    let uncompressed = [
        table_with("telephony", |entry| {
            with_key(entry, "audioOutputFormats", Some(0x10))
        }),
        table_with("telephony", |entry| {
            with_key(entry, "audioInputFormats", Some(0x150))
        }),
    ];
    for table in uncompressed {
        let mut driven = informed(Interpreter::new(), table.clone());
        assert_eq!(driven.command(PhoneCommand::SoundStart), []);
        assert_eq!(driven.command(PhoneCommand::Listen(true)), []);

        let mut driven = informed(Interpreter::uncompressed(), table);
        assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
        assert_eq!(driven.command(PhoneCommand::SoundStop), [close()]);
        assert_eq!(
            driven.command(PhoneCommand::Listen(true)),
            [call_in(pcm(SPEECH))]
        );
    }

    // 语音识别一项没有 Opus 时仍然打开。
    let spoken = table_with("speechRecognition", |entry| {
        let entry = with_key(entry, "audioOutputFormats", Some(0x40))?;
        with_key(entry, "audioInputFormats", Some(0x10))
    });
    let mut driven = informed(Interpreter::new(), spoken);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn of_several_uncompressed_formats_the_first_is_taken_and_opus_at_its_rate() {
    // 通话一项的未压缩格式有 16 kHz、24 kHz、32 kHz 三种，另有 Opus 的三种。
    let several = table_with("telephony", |entry| {
        let entry = with_key(entry, "audioOutputFormats", Some(0x7000_0150))?;
        with_key(entry, "audioInputFormats", Some(0x7000_0150))
    });

    let mut driven = informed(Interpreter::uncompressed(), several.clone());
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [call_in(pcm(SPEECH))]
    );
    let mut driven = informed(Interpreter::new(), several);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn an_entry_for_another_kind_of_stream_is_not_taken_for_the_main_stream() {
    // 媒体一项改为另一种流的：主声音流上没有该用途。
    let moved = table_with("media", |entry| {
        let Value::Dict(mut fields) = entry else {
            panic!("该项不是字典");
        };
        fields.insert("type".to_string(), Value::integer(101));
        Some(Value::Dict(fields))
    });
    let mut driven = informed(Interpreter::new(), moved);

    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn the_format_of_a_stream_with_the_microphone_is_one_both_the_input_and_the_output_are_told_in() {
    // 输出格式中有 Opus 的三种，输入格式中只有 24 kHz 的一种与未压缩的 16 kHz。
    let narrowed = table_with("telephony", |entry| {
        with_key(entry, "audioInputFormats", Some(0x2000_0010))
    });
    let mut driven = informed(Interpreter::new(), narrowed.clone());
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [call_in(opus(24_000))]
    );

    // 输入格式与输出格式没有共同的未压缩格式：只采用未压缩格式的一层不打开该路。
    let apart = table_with("telephony", |entry| {
        with_key(entry, "audioInputFormats", Some(0x7000_0040))
    });
    let mut driven = informed(Interpreter::uncompressed(), apart.clone());
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
    let mut driven = informed(Interpreter::new(), apart);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn the_main_stream_serves_one_purpose_at_a_time() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), [close()]);

    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::SoundStop), []);
    assert_eq!(driven.command(PhoneCommand::Listen(false)), [close()]);
}

#[test]
fn a_refused_stream_leaves_the_main_stream_free() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::SoundStart);

    assert_eq!(driven.event(Event::SoundRefused(Kind::Main)), []);

    assert_eq!(driven.command(PhoneCommand::Sound(vec![1, 2, 3, 4])), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn without_sound_in_the_table_no_stream_is_asked_for() {
    let mut driven = linked(&plan());

    assert_eq!(driven.command(PhoneCommand::SoundStart), []);
    assert_eq!(driven.command(PhoneCommand::Listen(true)), []);
}

#[test]
fn lowering_the_media_volume_is_not_something_this_phone_asks_for() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.command(PhoneCommand::Quiet(30)), []);
}

/// 触控屏的一份报告：两个触点各自的像素位置与是否按下。
fn touches(contacts: [(u16, u16, bool); 2]) -> Value {
    let mut bytes = Vec::new();
    for (slot, (x, y, down)) in (0..).zip(contacts) {
        bytes.extend([slot, u8::from(down)]);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    report(TOUCH, &bytes)
}

#[test]
fn touch_reports_become_presses_moves_and_lifts_in_proportion_to_the_picture() {
    let mut driven = linked(&plan());
    let (right, bottom) = (SIZE.width - 1, SIZE.height - 1);

    assert_eq!(
        driven.told(touches([(0, 0, true), (0, 0, false)])),
        [touched(0, Phase::Began, 0, 0)]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, true), (640, 360, true)])),
        [
            PhoneEvent::Touched {
                pointer: 0,
                phase: Phase::Moved,
                x: u16::MAX,
                y: u16::MAX
            },
            touched(1, Phase::Began, 640, 360)
        ]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, true), (640, 360, true)])),
        [],
        "与上一份相同的报告中没有变化"
    );
    assert_eq!(
        driven.told(touches([(right, bottom, false), (640, 361, true)])),
        [
            touched(0, Phase::Ended, right, bottom),
            touched(1, Phase::Moved, 640, 361)
        ]
    );
    assert_eq!(
        driven.told(touches([(right, bottom, false), (640, 361, false)])),
        [touched(1, Phase::Ended, 640, 361)]
    );
}

#[test]
fn a_touch_report_before_the_table_is_known_is_not_reported() {
    let mut driven = Driven::new();
    driven.command(PhoneCommand::Join);

    assert_eq!(driven.told(touches([(0, 0, true), (0, 0, false)])), []);
}

#[test]
fn knob_reports_become_key_presses_releases_and_turns() {
    let mut driven = linked(&plan());
    let mut knob = |bytes: [u8; 4]| driven.told(report(KNOB, &bytes));

    assert_eq!(knob([2, 0, 0, 0]), [pressed(Key::Home, true)]);
    assert_eq!(knob([0, 0, 0, 0]), [pressed(Key::Home, false)]);
    assert_eq!(
        knob([5, 0, 0, 0]),
        [pressed(Key::Select, true), pressed(Key::Back, true)]
    );
    assert_eq!(knob([4, 0, 0, 0]), [pressed(Key::Select, false)]);
    assert_eq!(knob([4, 0, 0, 1]), [PhoneEvent::Turned(Turn::Clockwise)]);
    let back = PhoneEvent::Turned(Turn::CounterClockwise);
    assert_eq!(knob([4, 0, 0, 0xFE]), [back.clone(), back]);
    assert_eq!(knob([0, 0, 0, 0]), [pressed(Key::Back, false)]);
}

#[test]
fn media_reports_become_key_presses_and_releases() {
    let mut driven = linked(&plan());
    let mut media = |value: u8| driven.told(report(MEDIA, &[value]));

    assert_eq!(media(4), [pressed(Key::Next, true)]);
    assert_eq!(media(4), [], "同一个键仍处于按下状态");
    assert_eq!(
        media(5),
        [pressed(Key::Next, false), pressed(Key::Previous, true)]
    );
    assert_eq!(media(0), [pressed(Key::Previous, false)]);
    for (value, key) in [(1, Key::Play), (2, Key::Pause), (3, Key::PlayPause)] {
        assert_eq!(media(value), [pressed(key, true)]);
        assert_eq!(media(0), [pressed(key, false)]);
    }
    assert_eq!(media(6), [], "该取值表示的键不在共用的事件之内");
    assert_eq!(media(0), []);
}

#[test]
fn reports_of_other_devices_and_malformed_reports_are_not_reported() {
    let mut driven = linked(&plan());

    assert_eq!(driven.told(report(TELEPHONY, &[1])), []);
    assert_eq!(driven.told(report("2a2a2a2e", &[2, 0, 0, 0])), []);
    assert_eq!(driven.told(report(KNOB, &[2, 0, 0])), []);
    assert_eq!(driven.told(report(MEDIA, &[])), []);
    assert_eq!(driven.told(report(TOUCH, &[2, 1, 0, 0, 0, 0])), []);
    assert_eq!(driven.told(Value::dict([])), []);
}

#[test]
fn the_other_commands_of_the_accessory_are_reported_in_the_shared_events() {
    let mut driven = linked(&sounding_plan());

    assert_eq!(driven.told(force_keyframe()), [PhoneEvent::KeyframeAsked]);
    assert_eq!(driven.told(night_mode(false)), [], "原本即为白天");
    assert_eq!(driven.told(night_mode(true)), [PhoneEvent::Night(true)]);
    assert_eq!(driven.told(night_mode(true)), []);
    assert_eq!(driven.told(night_mode(false)), [PhoneEvent::Night(false)]);
    assert_eq!(driven.told(request_siri(2)), [pressed(Key::Voice, true)]);
    assert_eq!(driven.told(request_siri(3)), [pressed(Key::Voice, false)]);
    assert_eq!(driven.told(request_siri(1)), []);
    let output = |available| PhoneEvent::Output {
        lane: Lane::Media,
        available,
    };
    assert_eq!(driven.told(modes::take_main_audio()), [output(false)]);
    assert_eq!(driven.told(modes::untake_main_audio()), [output(true)]);
    let other = Value::dict([("type", Value::string("changeModes"))]);
    assert_eq!(driven.told(other), []);
}

#[test]
fn the_box_closing_is_reported_as_stopped_then_gone_and_the_next_visit_starts_afresh() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::SoundStart);
    driven.told(night_mode(true));
    driven.told(touches([(0, 0, true), (0, 0, false)]));

    assert_eq!(
        driven.event(Event::Ended),
        [PhoneEvent::Stopped, PhoneEvent::Gone]
    );
    assert_eq!(
        driven.command(PhoneCommand::Listen(true)),
        [],
        "已不在连通状态"
    );

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    driven.event(Event::Informed(capabilities(&sounding_plan())));
    driven.event(Event::Linked);
    assert_eq!(driven.told(night_mode(true)), [PhoneEvent::Night(true)]);
    assert_eq!(
        driven.told(touches([(0, 0, true), (0, 0, false)])),
        [touched(0, Phase::Began, 0, 0)]
    );
    assert_eq!(driven.command(PhoneCommand::Listen(true)), [call()]);
}

#[test]
fn leaving_hangs_up_and_the_end_that_follows_is_reported_as_gone_only() {
    let mut driven = linked(&sounding_plan());
    driven.command(PhoneCommand::Listen(true));

    assert_eq!(driven.command(PhoneCommand::Leave), [Command::HangUp]);
    assert_eq!(driven.event(Event::Ended), [PhoneEvent::Gone]);
    assert_eq!(driven.command(PhoneCommand::SoundStart), []);

    assert_eq!(driven.command(PhoneCommand::Join), [Command::Dial]);
    driven.event(Event::Informed(capabilities(&sounding_plan())));
    driven.event(Event::Linked);
    assert_eq!(driven.command(PhoneCommand::SoundStart), [music()]);
}

#[test]
fn what_the_phone_reports_about_pairing_and_its_own_questions_is_not_passed_on() {
    let mut driven = linked(&plan());

    assert_eq!(driven.event(Event::Paired([7; 32])), []);
    assert_eq!(driven.event(Event::Heard(None)), []);
}
