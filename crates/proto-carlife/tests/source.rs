//! 扮演车机的会话状态机：用例扮演手机，逐条消息往来。
//!
//! 转接盒在数据报端口上等待；用例发来一个数据报，它连接用例给出的六个端口并给出版本；用例答复版本相符，
//! 它报告可输出的内容；用例下达计划之后，它把画面的大小告知用例，用例答复输出的大小，它要求开始发送画面；
//! 用例在画面通道上发来一帧，它向上层报告参数集与画面。

mod driving;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_entropy::Random;
use box_model::audio::{Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{Bounds, MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoOffered};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input as InputEvent, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Either, Input, Instant, Machine, Output};
use bytes::BytesMut;
use proto_carlife::cipher::Cipher;
use proto_carlife::head_unit::MOST_SOUND;
use proto_carlife::message::{
    self, car, key, phone, Action, Contact, Contacts, Encoder, Matched, Module, Pcm, Pressed,
    Sound, Spot,
};
use proto_carlife::source::{Phone as Known, Picture, Settings, KEYFRAME_SPACING};
use proto_carlife::wire::{self, Channel};

use driving::*;

/// 一路声音可采用的格式，与转接盒报告的一致。
fn audio_formats(first: u8) -> Vec<Format> {
    let other = if first == 1 { 2 } else { 1 };
    [48_000u32, 44_100, 32_000, 24_000, 16_000, 8_000]
        .into_iter()
        .flat_map(|sample_rate| {
            [first, other].map(|channels| Format {
                sample_rate,
                channels,
            })
        })
        .collect()
}

/// 转接盒可输出的内容：H.264 画面（大小不超过设定的上限，每秒至多 30 帧）、三路 PCM 声音、
/// 车机的麦克风、触控、按键与旋钮。
fn offer() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            // 各边为偶数，不小于 16、不超过设定的上限。
            sizes: Sizes::Within(Bounds {
                smallest: Size {
                    width: 16,
                    height: 16,
                },
                largest: SCREEN,
                most_pixels: u32::MAX,
                even: true,
            }),
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: audio_formats(2),
            guidance: audio_formats(1),
            voice: audio_formats(1),
            call: Vec::new(),
        },
        microphone: MicrophoneAccepted::Listed(vec![Format {
            sample_rate: 16_000,
            channels: 1,
        }]),
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

#[test]
fn a_phone_is_discovered_handshakes_and_is_offered_what_it_can_send() {
    let mut phone = Phone::new();
    assert_eq!(phone.greeted(), offer());
}

#[test]
fn the_phone_information_it_sends_is_recorded() {
    let mut phone = Phone::new();
    phone.greeted();
    let device = proto_carlife::message::Device {
        model: String::from("Example Phone"),
        ..proto_carlife::message::Device::default()
    };
    assert!(notices(&phone.say(Channel::Command, phone::DEVICE, &device.encode())).is_empty());
    assert_eq!(phone.source.inner().phone().device, Some(device));
}

#[test]
fn what_is_known_of_the_phone_builds_up_and_starts_anew_with_the_next_handshake() {
    let mut phone = Phone::new();
    assert_eq!(*phone.source.inner().phone(), Known::default());
    phone.greeted();
    let device = proto_carlife::message::Device {
        model: String::from("Example Phone"),
        ..proto_carlife::message::Device::default()
    };
    phone.say(Channel::Command, phone::DEVICE, &device.encode());
    let size = Size {
        width: 1280,
        height: 720,
    };
    phone.projecting(size.width, size.height);
    let known = Known {
        device: Some(device),
        sealed: false,
        picture: Some(Picture {
            asked: size,
            answered: size,
        }),
    };
    assert_eq!(*phone.source.inner().phone(), known);

    // 手机离开之后保留，供查看。
    let conn = phone.conns[place(Channel::Command)].expect("已建立");
    phone.feed(Input::Below(Either::Left(Notice::Closed { conn })));
    assert_eq!(*phone.source.inner().phone(), known);

    // 下一次手机答复版本相符时重新开始：此前的各项不沿用。
    phone.discover();
    assert_eq!(*phone.source.inner().phone(), known);
    phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(*phone.source.inner().phone(), Known::default());
}

#[test]
fn a_frame_is_reported_as_its_parameter_sets_and_then_each_picture() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let outputs = phone.say(Channel::Video, phone::PICTURE, &keyframe());
    match notices(&outputs).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(config)), SourceNotice::Content(Content::Video(frame))] =>
        {
            assert_eq!(
                *config,
                VideoConfig {
                    codec: Codec::H264,
                    parameter_sets: bytes::Bytes::copy_from_slice(&SETS),
                }
            );
            assert!(frame.keyframe);
            assert_eq!(
                &frame.data[..],
                &keyframe()[SETS.len()..],
                "报告的画面不含参数集"
            );
        }
        other => panic!("应当先报告参数集，再报告画面：{other:?}"),
    }

    // 参数集只报告一次；其后以不依赖此前各帧的片开头的帧是关键帧，只报告画面。
    let idr = unit(0x65, 48);
    let outputs = phone.say(Channel::Video, phone::PICTURE, &idr);
    match notices(&outputs).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe, "以 IDR 片开头的帧是关键帧");
            assert_eq!(&frame.data[..], &idr[..]);
        }
        other => panic!("参数集不应再次报告：{other:?}"),
    }

    // 依赖此前各帧的帧不是关键帧。
    let delta = unit(0x41, 48);
    match notices(&phone.say(Channel::Video, phone::PICTURE, &delta)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => assert!(!frame.keyframe),
        other => panic!("应当报告一帧画面：{other:?}"),
    }

    // 其后再次带有参数集的关键帧也只报告画面：参数集不再报告，画面中不含参数集。
    match notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe);
            assert_eq!(&frame.data[..], &keyframe()[SETS.len()..]);
        }
        other => panic!("参数集只应报告一次：{other:?}"),
    }

    // 参数集之后是依赖此前各帧的片时，该帧不是关键帧。
    let led = [&SETS[..], &unit(0x41, 48)].concat();
    match notices(&phone.say(Channel::Video, phone::PICTURE, &led)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(!frame.keyframe, "参数集之后不是 IDR 片的帧不是关键帧");
            assert_eq!(&frame.data[..], &led[SETS.len()..]);
        }
        other => panic!("应当报告一帧画面：{other:?}"),
    }

    // 只有参数集的一帧没有画面可报告。
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &SETS)).is_empty());

    // 画面通道上的心跳（空正文）不产生报告。
    assert!(notices(&phone.say(Channel::Video, phone::HEARTBEAT, &[])).is_empty());
}

#[test]
fn parameter_sets_that_arrive_alone_are_reported_before_the_pictures_that_follow() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    match notices(&phone.say(Channel::Video, phone::PICTURE, &SETS)).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(config))] => {
            assert_eq!(&config.parameter_sets[..], &SETS[..]);
        }
        other => panic!("只有参数集的一帧应当只报告参数集：{other:?}"),
    }
    let idr = unit(0x65, 48);
    match notices(&phone.say(Channel::Video, phone::PICTURE, &idr)).as_slice() {
        [SourceNotice::Content(Content::Video(frame))] => {
            assert!(frame.keyframe);
            assert_eq!(&frame.data[..], &idr[..]);
        }
        other => panic!("参数集已报告，其后的画面应当逐帧报告：{other:?}"),
    }
}

/// 已完成握手、要求内容加密的转接盒面前，手机取得公钥并交来以它加密的密钥。返回手机生成的密钥，
/// 以及交来密钥时转接盒的各项动作。
fn key_handed_over(phone: &mut Phone) -> ([u8; 16], Vec<Out>) {
    phone.say(Channel::Command, phone::PUBLIC_KEY_WANTED, &[]);
    let said = phone.said(Channel::Command);
    assert_eq!(said[0].0, car::PUBLIC_KEY);
    let public = message::text(&said[0].1).expect("公钥文本");
    let mut random = box_entropy::Entropy::new([91; 32]);
    let (secret, sealed) = proto_carlife::key::exchange(public, &mut random).expect("公钥可用");
    let outputs = phone.say(Channel::Command, phone::KEY, &message::with_text(&sealed));
    (secret, outputs)
}

#[test]
fn unsealing_the_key_is_left_to_the_runtime_and_other_messages_are_handled_meanwhile() {
    let mut phone = Phone::with(Settings::new(SCREEN));
    phone.greeted();
    phone.deferring = true;

    // 密钥交来之后，还原交给运行环境：结果返回之前加密尚未生效，也不确认收到。
    let (secret, outputs) = key_handed_over(&mut phone);
    assert_eq!(outputs, []);
    assert_eq!(phone.jobs.len(), 1);
    assert!(!phone.source.inner().sealed());
    assert_eq!(phone.said(Channel::Command), []);

    // 其间手机的其他消息仍然得到处理。
    phone.say(Channel::Command, phone::FEATURES_WANTED, &[]);
    let said = phone.said(Channel::Command);
    assert_eq!(said.first().map(|(id, _)| *id), Some(car::FEATURES));

    // 结果返回：加密生效，确认收到。
    assert_eq!(notices(&phone.finish()), []);
    assert!(phone.source.inner().sealed());
    assert_eq!(phone.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
    phone.cipher = Some(Cipher::new(&secret));
    assert!(phone.source.inner().phone().sealed);
}

#[test]
fn a_key_unsealed_after_its_connection_ended_does_not_touch_the_next_connection() {
    let mut phone = Phone::with(Settings::new(SCREEN));
    phone.greeted();
    phone.deferring = true;
    key_handed_over(&mut phone);
    let ended = phone.say(Channel::Command, phone::EXIT, &[]);
    assert_eq!(
        notices(&ended),
        [SourceNotice::Ended(EndReason::PeerClosed)]
    );

    // 连接已经结束时结果返回：不予理会。
    assert_eq!(phone.finish(), []);
    assert!(!phone.source.inner().sealed());

    // 手机再次接入之后，上一次连接上交来的密钥才还原完毕：新的连接不受影响。
    phone.greeted();
    key_handed_over(&mut phone);
    phone.say(Channel::Command, phone::EXIT, &[]);
    phone.greeted();
    let (secret, _) = key_handed_over(&mut phone);
    let current = phone.jobs.split_off(1);
    assert_eq!(phone.finish(), []);
    assert!(!phone.source.inner().sealed());
    assert_eq!(phone.said(Channel::Command), []);

    // 新的连接上交来的密钥还原完毕时才生效。
    phone.jobs = current;
    assert_eq!(phone.finish(), []);
    assert!(phone.source.inner().sealed());
    phone.cipher = Some(Cipher::new(&secret));
    assert_eq!(phone.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
}

#[test]
fn a_key_that_cannot_be_unsealed_ends_the_connection_when_the_result_returns() {
    let mut phone = Phone::with(Settings::new(SCREEN));
    phone.greeted();
    phone.deferring = true;

    let garbled = message::with_text("AAAA");
    assert_eq!(phone.say(Channel::Command, phone::KEY, &garbled), []);
    assert_eq!(
        notices(&phone.finish()),
        [SourceNotice::Ended(EndReason::Internal)]
    );
    assert!(phone.open.is_empty(), "六条连接均已关闭");
}

#[test]
fn a_box_without_a_private_key_drops_a_phone_that_asks_for_the_public_key_or_hands_over_a_key() {
    for id in [phone::PUBLIC_KEY_WANTED, phone::KEY] {
        let mut phone = Phone::holding(clear(), None);
        phone.greeted();

        let outputs = phone.say(Channel::Command, id, &message::with_text("AAAA"));

        assert_eq!(
            notices(&outputs),
            [SourceNotice::Ended(EndReason::Internal)]
        );
        assert!(phone.jobs.is_empty(), "没有私钥时没有可交出的计算");
        assert!(phone.open.is_empty(), "六条连接均已关闭");
    }
}

#[test]
fn a_sound_channel_accepts_a_packet_of_sound_and_no_more_whatever_a_picture_may_be() {
    for channel in [Channel::Media, Channel::Guidance, Channel::Voice] {
        let ids = message::Sound::on(channel).expect("是声音的通道");
        let announced = |phone: &mut Phone, length: usize| {
            let conn = phone.conns[place(channel)].expect("该通道的连接已建立");
            let mut bytes = BytesMut::new();
            wire::header(channel, ids.data, 0, length, &mut bytes).expect("可以写出");
            phone.feed(Input::Below(Either::Left(Notice::Data { conn, bytes })))
        };

        // 包头声明的长度恰为一包声音的上限：等待正文到齐。
        let mut phone = Phone::new();
        phone.greeted();
        assert_eq!(announced(&mut phone, MOST_SOUND), []);

        // 超出一个字节：连接随即结束，不等待正文。
        let mut phone = Phone::new();
        phone.greeted();
        assert_eq!(
            notices(&announced(&mut phone, MOST_SOUND + 1)),
            [SourceNotice::Ended(EndReason::Internal)],
            "{channel:?}"
        );
    }
}

#[test]
fn content_encryption_is_negotiated_and_applied_both_ways() {
    struct Filler<'a>(&'a mut box_sim::Rng);
    impl Random for Filler<'_> {
        fn fill(&mut self, out: &mut [u8]) {
            out.copy_from_slice(&self.0.bytes(out.len()));
        }
    }

    let mut phone = Phone::with(Settings::new(SCREEN));
    phone.greeted();

    // 手机询问各项功能：车机声明要求内容加密。
    assert!(notices(&phone.say(Channel::Command, phone::FEATURES_WANTED, &[])).is_empty());
    assert_eq!(
        phone.said(Channel::Command).first().map(|(id, _)| *id),
        Some(car::FEATURES)
    );

    // 密钥交换：取公钥、生成密钥、封好交回。
    assert!(notices(&phone.say(Channel::Command, phone::PUBLIC_KEY_WANTED, &[])).is_empty());
    let said = phone.said(Channel::Command);
    assert_eq!(said[0].0, car::PUBLIC_KEY);
    let public = message::text(&said[0].1).expect("公钥文本");
    let mut rng = box_sim::Rng::new(91);
    let (secret, sealed) =
        proto_carlife::key::exchange(public, &mut Filler(&mut rng)).expect("公钥可用");

    assert!(!phone.source.inner().sealed());
    assert!(!phone.source.inner().phone().sealed);
    let keyed = phone.say(Channel::Command, phone::KEY, &message::with_text(&sealed));
    assert!(notices(&keyed).is_empty());
    assert!(phone.source.inner().sealed(), "车机收到密钥后加密生效");
    assert!(phone.source.inner().phone().sealed);
    assert_eq!(phone.said(Channel::Command), [(car::KEY_RECEIVED, vec![])]);
    phone.cipher = Some(Cipher::new(&secret));

    // 加密尚未就绪：即使下达计划也不发送显示区域的大小。
    assert!(notices(&phone.above(SourceRequest::Start(plan(1280, 720)))).is_empty());
    assert!(
        phone.said(Channel::Command).is_empty(),
        "加密就绪之前不发送大小"
    );

    // 手机声明加密就绪：这才发送大小，并且已加密（用例解密后核对）。
    assert!(notices(&phone.say(Channel::Command, phone::CIPHER_READY, &[])).is_empty());
    let said = phone.said(Channel::Command);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, car::ENCODER);
    let encoder = Encoder::parse(&said[0].1).expect("可解析");
    assert_eq!((encoder.width, encoder.height), (1280, 720));

    let ready = Encoder {
        width: 1280,
        height: 720,
        frame_rate: 30,
    }
    .encode();
    assert!(notices(&phone.say(Channel::Command, phone::ENCODER_READY, &ready)).is_empty());
    assert_eq!(phone.said(Channel::Command), [(car::START, vec![])]);

    // 加密之后画面仍然报告。
    match notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).as_slice() {
        [SourceNotice::Content(Content::VideoConfig(_)), SourceNotice::Content(Content::Video(_))] =>
            {}
        other => panic!("加密之后画面应仍然报告：{other:?}"),
    }
}

#[test]
fn each_picture_and_each_piece_of_sound_carries_the_time_it_arrived() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    phone.advance(Duration::from_millis(40));
    let first = phone.now;
    let outputs = phone.say(Channel::Video, phone::PICTURE, &keyframe());
    let noticed = notices(&outputs);
    let [_, SourceNotice::Content(Content::Video(frame))] = noticed.as_slice() else {
        panic!("应当报告参数集与一帧画面");
    };
    assert_eq!(frame.received, first);

    phone.advance(Duration::from_millis(33));
    let outputs = phone.say(Channel::Video, phone::PICTURE, &unit(0x41, 48));
    let noticed = notices(&outputs);
    let [SourceNotice::Content(Content::Video(frame))] = noticed.as_slice() else {
        panic!("应当报告一帧画面");
    };
    assert_eq!(frame.received, first + Duration::from_millis(33));

    let ids = Sound::on(Channel::Media).expect("声音通道");
    let pcm = Pcm {
        sample_rate: 48_000,
        channels: 2,
        bits: 16,
    };
    phone.say(Channel::Media, ids.start, &pcm.encode());
    phone.advance(Duration::from_millis(7));
    let outputs = phone.say(Channel::Media, ids.data, &[0; 8]);
    let noticed = notices(&outputs);
    let [SourceNotice::Content(Content::Audio(piece))] = noticed.as_slice() else {
        panic!("应当报告一段声音");
    };
    assert_eq!(piece.received, phone.now);
    assert_ne!(phone.now, Instant::ORIGIN);
}

#[test]
fn a_second_version_answer_ends_the_connection() {
    let mut phone = Phone::new();
    phone.greeted();
    // 版本只答复一次：再次答复是违反协议，本次连接结束。
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(
        notices(&outputs),
        [SourceNotice::Ended(EndReason::Internal)]
    );
}

#[test]
fn a_picture_before_the_size_is_confirmed_is_ignored() {
    let mut phone = Phone::new();
    phone.greeted();
    // 尚未下达计划、手机尚未确认大小：画面通道上到达的帧不向上层报告。
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());
}

#[test]
fn audio_on_each_channel_is_reported_with_its_declared_format() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let cases = [
        (Channel::Media, Lane::Media, 48_000u32, 2u8),
        (Channel::Guidance, Lane::Guidance, 16_000, 1),
        (Channel::Voice, Lane::Voice, 16_000, 1),
    ];
    for (channel, lane, sample_rate, channels) in cases {
        let ids = Sound::on(channel).expect("声音通道");
        let pcm = Pcm {
            sample_rate,
            channels: u32::from(channels),
            bits: 16,
        };
        match notices(&phone.say(channel, ids.start, &pcm.encode())).as_slice() {
            [SourceNotice::Content(Content::AudioStart {
                lane: reported,
                format,
            })] => {
                assert_eq!(*reported, lane);
                assert_eq!(
                    *format,
                    Format {
                        sample_rate,
                        channels
                    }
                );
            }
            other => panic!("{channel:?} 开始应报告起播：{other:?}"),
        }

        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        match notices(&phone.say(channel, ids.data, &data)).as_slice() {
            [SourceNotice::Content(Content::Audio(frame))] => {
                assert_eq!(frame.lane, lane);
                assert_eq!(&frame.data[..], &data[..]);
            }
            other => panic!("{channel:?} 的声音应逐段报告：{other:?}"),
        }

        match notices(&phone.say(channel, ids.stop, &[])).as_slice() {
            [SourceNotice::Content(Content::AudioStop { lane: reported })] => {
                assert_eq!(*reported, lane);
            }
            other => panic!("{channel:?} 停止应报告：{other:?}"),
        }
    }
}

#[test]
fn the_microphone_is_opened_fed_back_and_closed() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let voice = MicrophoneAudio {
        data: bytes::Bytes::copy_from_slice(&[9, 8, 7, 6]),
        received: Instant::ORIGIN,
    };
    // 手机尚未要求录音：车机麦克风的声音不发送。
    assert!(phone
        .above(feedback(Feedback::Microphone(voice.clone())))
        .is_empty());
    assert!(phone.said(Channel::Voice).is_empty());

    // 手机要求录音：向上层报告开启，格式是车机麦克风的格式。
    match notices(&phone.say(Channel::Command, phone::MICROPHONE_START, &[])).as_slice() {
        [SourceNotice::Content(Content::MicrophoneOpen { format })] => assert_eq!(
            *format,
            Format {
                sample_rate: 16_000,
                channels: 1,
            }
        ),
        other => panic!("应报告麦克风开启：{other:?}"),
    }

    // 录音期间车机麦克风的声音在语音通道上发往手机。
    assert!(phone
        .above(feedback(Feedback::Microphone(voice)))
        .is_empty());
    assert_eq!(
        phone.said(Channel::Voice),
        [(car::MICROPHONE, vec![9, 8, 7, 6])]
    );

    // 手机要求停止：向上层报告关闭。
    match notices(&phone.say(Channel::Command, phone::MICROPHONE_END, &[])).as_slice() {
        [SourceNotice::Content(Content::MicrophoneClose)] => {}
        other => panic!("应报告麦克风关闭：{other:?}"),
    }
}

#[test]
fn media_losing_and_regaining_the_focus_pauses_and_resumes_the_phone_media() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    let focus = |available| {
        feedback(Feedback::AudioOutput {
            lane: Lane::Media,
            available,
        })
    };
    let idle = Module {
        module: Module::MUSIC,
        status: Module::IDLE,
    };
    let running = Module {
        module: Module::MUSIC,
        status: Module::RUNNING,
    };
    assert!(phone.above(focus(false)).is_empty());
    assert_eq!(
        phone.said(Channel::Command),
        [(car::MODULE, idle.encode().to_vec())]
    );
    assert!(phone.above(focus(true)).is_empty());
    assert_eq!(
        phone.said(Channel::Command),
        [(car::MODULE, running.encode().to_vec())]
    );
}

#[test]
fn a_sound_packet_over_the_limit_ends_the_connection() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    let ids = Sound::on(Channel::Media).expect("声音通道");
    let over = vec![0u8; MOST_SOUND];
    assert_eq!(
        notices(&phone.say(Channel::Media, ids.data, &over)),
        [SourceNotice::Ended(EndReason::Internal)],
        "一包声音不得达到上限"
    );
}

/// 画面为 1280×720 时位于像素 (`x`, `y`) 的一次触控。
fn touch_at(pointer: u8, phase: Phase, x: u32, y: u32) -> SourceRequest {
    feedback(Feedback::Input(InputEvent::Touch(Touch {
        pointer,
        phase,
        point: Point {
            x: Ratio::of(x, 1280),
            y: Ratio::of(y, 720),
        },
    })))
}

#[test]
fn touches_are_sent_with_every_contact_and_its_number() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    let told = |phone: &mut Phone, request: SourceRequest| {
        assert!(notices(&phone.above(request)).is_empty());
        let said = phone.said(Channel::Touch);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].0, car::CONTACTS);
        let all = Contacts::parse(&said[0].1).expect("可解析");
        let action = all.action();
        (action.kind(), action.index(), all.contacts().to_vec())
    };
    let (first, second) = (
        Contact {
            id: 1,
            x: 640,
            y: 360,
        },
        Contact {
            id: 4,
            x: 100,
            y: 50,
        },
    );

    // 触控：比例按已确认的大小换算为像素，触点的编号原样给出。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Began, 640, 360)),
        (Action::DOWN, 0, vec![first])
    );
    // 另一个触点按下：动作码中是它的序号，正文中是全部触点。
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Began, 100, 50)),
        (Action::ANOTHER_DOWN, 1, vec![first, second])
    );
    let moved = Contact { x: 110, ..second };
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Moved, 110, 50)),
        (Action::MOVE, 0, vec![first, moved])
    );
    // 一个触点抬起而另一个仍按下：动作码中是抬起的触点的序号，此后它不再出现。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Ended, 640, 360)),
        (Action::ANOTHER_UP, 0, vec![first, moved])
    );
    assert_eq!(
        told(&mut phone, touch_at(4, Phase::Ended, 110, 50)),
        (Action::UP, 0, vec![moved])
    );
    // 全部抬起之后再次按下是一次新的按下，而非又一个触点按下。
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Began, 640, 360)),
        (Action::DOWN, 0, vec![first])
    );
    assert_eq!(
        told(&mut phone, touch_at(1, Phase::Cancelled, 640, 360)),
        (Action::CANCEL, 0, vec![first])
    );

    // 未经按下的移动与抬起不发送。
    for phase in [Phase::Moved, Phase::Ended, Phase::Cancelled] {
        assert!(phone.above(touch_at(2, phase, 5, 5)).is_empty());
        assert!(phone.said(Channel::Touch).is_empty());
    }
}

#[test]
fn touch_keys_and_the_knob_are_sent_to_the_phone() {
    let mut phone = Phone::with(Settings {
        contacts: false,
        ..clear()
    });
    phone.greeted();
    phone.projecting(1280, 720);

    // 触控：比例按已确认的大小换算为像素。不以全部触点的写法报告时，采用一个动作码加触点的写法。
    assert!(notices(&phone.above(touch_at(0, Phase::Began, 640, 360))).is_empty());
    let said = phone.said(Channel::Touch);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, car::ACTION);
    let action = Action::parse(&said[0].1).expect("可解析");
    assert_eq!(action.kind(), Action::DOWN);
    assert_eq!(action.first, Some(Spot { x: 640, y: 360 }));

    phone.above(touch_at(0, Phase::Ended, 640, 360));
    let said = phone.said(Channel::Touch);
    assert_eq!(
        Action::parse(&said[0].1).expect("可解析").kind(),
        Action::UP
    );

    // 抬起之后再次按下是一次新的按下，而非又一个触点按下。
    phone.above(touch_at(0, Phase::Began, 640, 360));
    let said = phone.said(Channel::Touch);
    assert_eq!(
        Action::parse(&said[0].1).expect("可解析").kind(),
        Action::DOWN
    );
    // 清理此后的按下状态。
    phone.above(touch_at(0, Phase::Ended, 640, 360));
    let _ = phone.said(Channel::Touch);

    // 按键：按下发送，抬起不发送。
    phone.above(feedback(Feedback::Input(InputEvent::Key {
        key: Key::Home,
        pressed: true,
    })));
    assert_eq!(
        phone.said(Channel::Touch),
        [(car::KEY, Pressed(key::HOME).encode().to_vec())]
    );
    let released = feedback(Feedback::Input(InputEvent::Key {
        key: Key::Home,
        pressed: false,
    }));
    assert!(phone.above(released).is_empty());
    assert!(phone.said(Channel::Touch).is_empty());

    // 旋钮：转过一格切换焦点。
    phone.above(feedback(Feedback::Input(InputEvent::Rotary(
        Turn::Clockwise,
    ))));
    assert_eq!(
        phone.said(Channel::Touch),
        [(car::KEY, Pressed(key::NEXT_ITEM).encode().to_vec())]
    );
}

#[test]
fn hiding_and_showing_pause_and_resume_the_picture() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    assert!(!notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());

    // 隐藏：要求暂停，此后到达的帧不向上层报告。
    phone.above(feedback(Feedback::Presence(Presence::Hidden)));
    assert_eq!(phone.said(Channel::Command), [(car::PAUSE, vec![])]);
    assert!(notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());

    // 显示：要求开始，帧重新报告。
    phone.above(feedback(Feedback::Presence(Presence::Shown)));
    assert_eq!(phone.said(Channel::Command), [(car::START, vec![])]);
    assert!(!notices(&phone.say(Channel::Video, phone::PICTURE, &keyframe())).is_empty());
}

#[test]
fn a_keyframe_request_asks_the_phone_to_restart_from_a_keyframe() {
    let mut phone = Phone::new();
    phone.greeted();
    // 画面的大小尚未确认时，手机尚未发送画面：不必请求。
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert!(phone.said(Channel::Command).is_empty());

    phone.projecting(1280, 720);
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert_eq!(phone.said(Channel::Command), [(car::RESET, vec![])]);

    // 界面隐藏期间手机不发送画面：不必请求；重新显示时要求开始，手机自一个关键帧发送。
    phone.above(feedback(Feedback::Presence(Presence::Hidden)));
    let _ = phone.said(Channel::Command);
    phone.advance(KEYFRAME_SPACING);
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert!(phone.said(Channel::Command).is_empty());
}

#[test]
fn keyframe_requests_close_together_are_merged_into_one_sent_when_the_spacing_has_passed() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    let short = KEYFRAME_SPACING - Duration::from_millis(1);
    let reset = [(car::RESET, vec![])];

    // 第一次请求立即发出；其后不足间隔的各次请求合并为一次，满间隔时补发。
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert_eq!(phone.said(Channel::Command), reset);
    let asked = phone.now;
    for _ in 0..5 {
        phone.above(feedback(Feedback::KeyframeNeeded));
    }
    assert!(phone.said(Channel::Command).is_empty());
    assert_eq!(phone.source.next_wake(), Some(asked + KEYFRAME_SPACING));
    phone.advance(short);
    assert!(phone.said(Channel::Command).is_empty());
    phone.advance(Duration::from_millis(1));
    assert_eq!(phone.said(Channel::Command), reset);

    // 补发之后重新计时。其间关键帧已经到达时不再补发。
    phone.above(feedback(Feedback::KeyframeNeeded));
    phone.say(Channel::Video, phone::PICTURE, &keyframe());
    phone.advance(KEYFRAME_SPACING);
    assert!(phone.said(Channel::Command).is_empty());

    // 已满间隔之后的请求立即发出。
    phone.above(feedback(Feedback::KeyframeNeeded));
    assert_eq!(phone.said(Channel::Command), reset);

    // 界面隐藏时不再补发：重新显示时手机自一个关键帧发送。
    phone.above(feedback(Feedback::KeyframeNeeded));
    phone.above(feedback(Feedback::Presence(Presence::Hidden)));
    assert_eq!(phone.said(Channel::Command), [(car::PAUSE, vec![])]);
    phone.say(Channel::Video, phone::HEARTBEAT, &[]);
    phone.advance(KEYFRAME_SPACING);
    assert!(phone.said(Channel::Command).is_empty());
}

#[test]
fn a_size_the_phone_does_not_match_ends_the_projection() {
    let mut phone = Phone::new();
    phone.greeted();
    let outputs = phone.above(SourceRequest::Start(plan(1280, 720)));
    assert!(notices(&outputs).is_empty());
    assert_eq!(phone.said(Channel::Command)[0].0, car::ENCODER);

    let other = Encoder {
        width: 800,
        height: 480,
        frame_rate: 30,
    };
    let outputs = phone.say(Channel::Command, phone::ENCODER_READY, &other.encode());
    assert_eq!(
        notices(&outputs),
        [SourceNotice::Ended(EndReason::NegotiationFailed)],
        "手机输出的大小与计划不同时应当以协商失败结束"
    );
    // 要求的与手机答复的大小均留待查看。
    let differing = Picture {
        asked: Size {
            width: 1280,
            height: 720,
        },
        answered: Size {
            width: 800,
            height: 480,
        },
    };
    assert_eq!(phone.source.inner().phone().picture, Some(differing));
}

#[test]
fn the_phone_exiting_or_a_connection_closing_ends_the_projection() {
    for ending in ["exit", "close"] {
        let mut phone = Phone::new();
        phone.greeted();
        phone.projecting(1280, 720);
        // 手机告知退出时六条连接均由转接盒关闭；一条连接已断开时，该连接不再存在，只关闭其余五条。
        let (outputs, closing) = match ending {
            "exit" => (phone.say(Channel::Command, phone::EXIT, &[]), 6),
            _ => {
                let conn = phone.conns[place(Channel::Video)].expect("已建立");
                let closed = Notice::Closed { conn };
                (phone.feed(Input::Below(Either::Left(closed))), 5)
            }
        };
        assert_eq!(
            notices(&outputs),
            [SourceNotice::Ended(EndReason::PeerClosed)],
            "{ending}"
        );
        assert_eq!(outputs.len(), closing + 1, "{ending}：{outputs:?}");
        assert!(phone.open.is_empty(), "{ending}：各条连接均应关闭");
    }
}

#[test]
fn a_phone_that_stops_sending_pictures_is_given_up() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);
    // 版本相符之后五秒起每秒查看一次；连续三次没有画面到达即放弃：第八秒放弃，第七秒尚未。
    assert!(
        notices(&phone.advance(Duration::from_secs(7))).is_empty(),
        "连续两次之内不应放弃"
    );
    assert_eq!(
        notices(&phone.advance(Duration::from_secs(1))),
        [SourceNotice::Ended(EndReason::Timeout)],
        "连续三次没有画面到达时应当放弃"
    );
}

#[test]
fn stopping_drops_the_connections_without_reporting_an_end_and_the_phone_is_offered_again() {
    let mut phone = Phone::new();
    phone.greeted();
    phone.projecting(1280, 720);

    // 停止不是对端离开：六条连接被关闭，不向上层报告结束。
    let outputs = phone.above(SourceRequest::Stop(EndReason::Requested));
    let mut closed: Vec<ConnId> = outputs
        .iter()
        .map(|output| match output {
            Output::Below(Either::Left(Request::Close { conn })) => *conn,
            other => panic!("停止时只应关闭连接：{other:?}"),
        })
        .collect();
    closed.sort();
    let mut held: Vec<ConnId> = phone.conns.iter().flatten().copied().collect();
    held.sort();
    assert_eq!(closed, held, "停止时应当关闭全部六条连接");

    // 手机重新接入：再次握手、再次得到能力，计划再次告知手机。
    assert_eq!(phone.greeted(), offer());
    phone.projecting(1280, 720);
    let _ = phone.stashed();
}

#[test]
fn a_connection_left_over_from_an_earlier_round_is_closed_and_not_taken_for_the_current_one() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);

    // 第一轮：一条连接未能建立，本轮到此结束；其余各条的结果尚未到达。
    let first = dials(&phone.feed(datagram_from(from)), from);
    let failed = Notice::ConnectFailed {
        request: first[0].0,
    };
    assert!(phone.feed(Input::Below(Either::Left(failed))).is_empty());

    // 第二轮：连接请求的编号与第一轮的各不相同。
    let second = dials(&phone.feed(datagram_from(from)), from);
    for (request, _) in &first {
        assert!(
            second.iter().all(|(again, _)| again != request),
            "两轮的连接请求应当可以区分"
        );
    }

    // 第一轮迟到的结果：建立的连接随即关闭，未能建立的不影响本轮。
    let late = Notice::Connected {
        request: first[1].0,
        conn: ConnId(900),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(late))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(900)
        }))]
    );
    let failed = Notice::ConnectFailed {
        request: first[2].0,
    };
    assert!(phone.feed(Input::Below(Either::Left(failed))).is_empty());

    // 第二轮的六条连接均建立之后给出版本。
    for (request, channel) in second {
        phone.next += 1;
        let conn = ConnId(phone.next);
        phone.conns[place(channel)] = Some(conn);
        let connected = Notice::Connected { request, conn };
        assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
    }
    let said: Vec<u32> = phone
        .said(Channel::Command)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(said, [car::VERSION]);
}

#[test]
fn a_connection_established_after_its_round_has_ended_is_closed() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
    let round = dials(&phone.feed(datagram_from(from)), from);

    // 两条已建立。同一个请求的结果再次到达时，其中的连接随即关闭，不取代已建立的一条。
    let mut closed = Vec::new();
    for (index, (request, _)) in round.iter().take(2).enumerate() {
        let conn = ConnId(10 + index as u32);
        let connected = Notice::Connected {
            request: *request,
            conn,
        };
        assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        closed.push(Output::Below(Either::Left(Request::Close { conn })));
    }
    let twice = Notice::Connected {
        request: round[0].0,
        conn: ConnId(30),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(twice))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(30)
        }))]
    );

    // 第三条未能建立：本轮到此结束，已建立的两条被关闭。
    let failed = Notice::ConnectFailed {
        request: round[2].0,
    };
    assert_eq!(phone.feed(Input::Below(Either::Left(failed))), closed);

    // 本轮其余的连接此后才建立：随即关闭。
    let late = Notice::Connected {
        request: round[3].0,
        conn: ConnId(20),
    };
    assert_eq!(
        phone.feed(Input::Below(Either::Left(late))),
        [Output::Below(Either::Left(Request::Close {
            conn: ConnId(20)
        }))]
    );
}

#[test]
fn what_the_phone_sends_before_the_six_connections_are_established_is_ignored() {
    let mut phone = Phone::new();
    let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
    let round = dials(&phone.feed(datagram_from(from)), from);

    // 命令通道与画面通道已建立，其余各条尚未建立：转接盒尚未给出版本，手机的答复不予理会。
    for (request, channel) in &round {
        if matches!(channel, Channel::Command | Channel::Video) {
            phone.next += 1;
            let conn = ConnId(phone.next);
            phone.conns[place(*channel)] = Some(conn);
            let connected = Notice::Connected {
                request: *request,
                conn,
            };
            assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        }
    }
    assert!(phone
        .say(Channel::Command, phone::MATCH, &Matched(true).encode())
        .is_empty());
    assert!(phone.say(Channel::Video, phone::HEARTBEAT, &[]).is_empty());

    // 其余各条建立之后给出版本，此后的答复才被接受。
    for (request, channel) in &round {
        if !matches!(channel, Channel::Command | Channel::Video) {
            phone.next += 1;
            let conn = ConnId(phone.next);
            phone.conns[place(*channel)] = Some(conn);
            let connected = Notice::Connected {
                request: *request,
                conn,
            };
            assert!(phone.feed(Input::Below(Either::Left(connected))).is_empty());
        }
    }
    assert_eq!(phone.said(Channel::Command).len(), 1);
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(notices(&outputs), [SourceNotice::Offer(offer())]);
}

#[test]
fn what_arrives_on_the_other_channels_before_the_versions_match_is_not_reported() {
    let mut phone = Phone::new();
    phone.discover();
    // 版本尚未相符，没有向上层报告过能力：声音与画面通道上到达的内容不予理会。
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    let format = Pcm {
        sample_rate: 48_000,
        channels: 2,
        bits: 16,
    };
    assert!(phone
        .say(Channel::Media, media.start, &format.encode())
        .is_empty());
    assert!(phone
        .say(Channel::Media, media.data, &[1, 2, 3, 4])
        .is_empty());
    assert!(phone.say(Channel::Media, media.stop, &[]).is_empty());
    assert!(phone
        .say(Channel::Video, phone::PICTURE, &keyframe())
        .is_empty());

    // 版本相符之后才报告能力，此后的声音才向上层报告。
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(notices(&outputs), [SourceNotice::Offer(offer())]);
    let outputs = phone.say(Channel::Media, media.start, &format.encode());
    assert_eq!(notices(&outputs).len(), 1, "{outputs:?}");
}

#[test]
fn a_plan_before_the_capability_is_reported_is_not_heeded() {
    let mut phone = Phone::new();
    // 没有手机接入，或六条连接已建立而版本尚未相符：计划无从执行，不予理会，也不因此断开连接。
    assert!(phone
        .above(SourceRequest::Start(plan(1280, 720)))
        .is_empty());
    phone.discover();
    assert!(phone
        .above(SourceRequest::Start(plan(1280, 720)))
        .is_empty());
    let pictureless = Plan {
        video: None,
        ..plan(1280, 720)
    };
    assert!(phone.above(SourceRequest::Start(pictureless)).is_empty());
    assert!(phone.said(Channel::Command).is_empty());

    // 版本相符之后，此前的计划没有留下：转接盒不向手机报告画面的大小，待会话再次下达计划。
    let outputs = phone.say(Channel::Command, phone::MATCH, &Matched(true).encode());
    assert_eq!(notices(&outputs), [SourceNotice::Offer(offer())]);
    let said: Vec<u32> = phone
        .said(Channel::Command)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(said, [car::STATISTICS, car::DEVICE, car::MODULE]);
    phone.projecting(1280, 720);
}

#[test]
fn a_plan_without_a_picture_ends_the_projection_as_a_failed_negotiation() {
    let mut phone = Phone::new();
    phone.greeted();
    let pictureless = Plan {
        video: None,
        ..plan(1280, 720)
    };
    let outputs = phone.above(SourceRequest::Start(pictureless));
    assert_eq!(
        notices(&outputs),
        [SourceNotice::Ended(EndReason::NegotiationFailed)]
    );
    assert!(phone.open.is_empty(), "各条连接均应关闭");
}
