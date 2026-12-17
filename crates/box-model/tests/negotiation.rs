use box_model::audio::{Format, PerLane};
use box_model::capability::{
    negotiate, Bounds, MicrophoneAccepted, Mismatch, Plan, SinkOffer, Sizes, SourceOffer,
    VideoOffered, VideoPlan, VideoWanted,
};
use box_model::input::InputKinds;
use box_model::video::{Codec, Size};

const WIDE: Size = Size {
    width: 1908,
    height: 672,
};
const HD: Size = Size {
    width: 1280,
    height: 720,
};
const FULL_HD: Size = Size {
    width: 1920,
    height: 1080,
};
const CD: Format = Format {
    sample_rate: 44_100,
    channels: 2,
};
const STUDIO: Format = Format {
    sample_rate: 48_000,
    channels: 2,
};
const SPEECH: Format = Format {
    sample_rate: 16_000,
    channels: 1,
};
const WIDEBAND: Format = Format {
    sample_rate: 24_000,
    channels: 1,
};
const NARROW: Format = Format {
    sample_rate: 8_000,
    channels: 1,
};

/// 一台只接收一种大小的画面的车机。
fn car() -> SinkOffer {
    SinkOffer {
        video: Some(VideoWanted {
            codecs: vec![Codec::H264],
            sizes: vec![WIDE],
            max_frame_rate: 30,
        }),
        audio: PerLane {
            media: vec![STUDIO, CD],
            guidance: vec![SPEECH, CD],
            voice: vec![SPEECH],
            call: Vec::new(),
        },
        microphone: vec![SPEECH],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: false,
        },
    }
}

/// 一部可输出任意大小画面的手机。
fn phone() -> SourceOffer {
    SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H265, Codec::H264],
            sizes: Sizes::Within(Bounds::up_to(FULL_HD)),
            max_frame_rate: 60,
        }),
        audio: PerLane {
            media: vec![CD, STUDIO],
            guidance: vec![CD],
            voice: vec![SPEECH],
            call: vec![SPEECH],
        },
        microphone: MicrophoneAccepted::Listed(vec![SPEECH, CD]),
        inputs: InputKinds {
            touch: true,
            keys: false,
            rotary: true,
        },
    }
}

#[test]
fn the_plan_takes_the_first_choice_of_the_car_that_the_phone_can_do() {
    assert_eq!(
        negotiate(&car(), &phone()),
        Ok(Plan {
            video: Some(VideoPlan {
                codec: Codec::H264,
                size: WIDE,
                frame_rate: 30,
            }),
            audio: PerLane {
                media: Some(STUDIO),
                guidance: Some(CD),
                voice: Some(SPEECH),
                call: None,
            },
            microphone: vec![SPEECH],
            inputs: InputKinds {
                touch: true,
                keys: false,
                rotary: false,
            },
        })
    );
}

#[test]
fn the_car_s_order_of_preference_decides_between_several_common_choices() {
    let mut car = car();
    let video = car.video.as_mut().expect("有画面");
    video.codecs = vec![Codec::H265, Codec::H264];
    video.sizes = vec![FULL_HD, HD, WIDE];

    let plan = negotiate(&car, &phone()).expect("可以协商一致");

    assert_eq!(
        plan.video,
        Some(VideoPlan {
            codec: Codec::H265,
            size: FULL_HD,
            frame_rate: 30,
        })
    );
}

#[test]
fn a_phone_with_only_a_few_fixed_sizes_cannot_serve_a_car_that_wants_another() {
    let mut phone = phone();
    phone.video.as_mut().expect("有画面").sizes = Sizes::Listed(vec![HD, FULL_HD]);

    assert_eq!(negotiate(&car(), &phone), Err(Mismatch::NoCommonSize));

    let mut car = car();
    car.video.as_mut().expect("有画面").sizes = vec![WIDE, HD];
    assert_eq!(
        negotiate(&car, &phone).map(|plan| plan.video.map(|video| video.size)),
        Ok(Some(HD))
    );
}

#[test]
fn a_size_larger_than_the_phone_can_produce_in_either_direction_is_not_common() {
    let mut phone = phone();
    for (max, fits) in [
        (WIDE, true),
        (
            Size {
                width: 1907,
                ..WIDE
            },
            false,
        ),
        (
            Size {
                height: 671,
                ..WIDE
            },
            false,
        ),
    ] {
        phone.video.as_mut().expect("有画面").sizes = Sizes::Within(Bounds::up_to(max));

        assert_eq!(negotiate(&car(), &phone).is_ok(), fits, "{max:?}");
    }
}

#[test]
fn a_size_outside_any_limit_of_the_phone_s_range_is_not_common() {
    let within = Bounds {
        smallest: Size {
            width: 320,
            height: 240,
        },
        largest: Size {
            width: 4000,
            height: 3000,
        },
        most_pixels: 3840 * 2160,
        even: true,
    };
    let size = |width, height| Size { width, height };
    for (wanted, fits) in [
        (size(320, 240), true),
        (size(318, 240), false),
        (size(320, 238), false),
        (size(4000, 2072), true),
        (size(4002, 2072), false),
        (size(2764, 3000), true),
        (size(2762, 3002), false),
        (size(3840, 2160), true),
        (size(3842, 2160), false),
        (size(3840, 2162), false),
        (size(1281, 720), false),
        (size(1280, 721), false),
    ] {
        let mut phone = phone();
        phone.video.as_mut().expect("有画面").sizes = Sizes::Within(within);
        let mut car = car();
        car.video.as_mut().expect("有画面").sizes = vec![wanted];

        assert_eq!(negotiate(&car, &phone).is_ok(), fits, "{wanted:?}");
    }
}

#[test]
fn a_range_without_further_limits_takes_odd_and_tiny_sizes() {
    let mut car = car();
    car.video.as_mut().expect("有画面").sizes = vec![Size {
        width: 1,
        height: 1,
    }];

    assert!(negotiate(&car, &phone()).is_ok());
}

#[test]
fn without_a_common_codec_the_two_sides_cannot_be_joined() {
    let mut phone = phone();
    phone.video.as_mut().expect("有画面").codecs = vec![Codec::H265];

    assert_eq!(negotiate(&car(), &phone), Err(Mismatch::NoCommonCodec));
}

#[test]
fn a_car_that_wants_a_picture_cannot_be_served_by_a_phone_without_one() {
    let mut phone = phone();
    phone.video = None;

    assert_eq!(negotiate(&car(), &phone), Err(Mismatch::NoPicture));
}

#[test]
fn a_car_without_a_screen_gets_a_plan_without_a_picture() {
    let mut car = car();
    car.video = None;

    let plan = negotiate(&car, &phone()).expect("可以协商一致");

    assert_eq!(plan.video, None);
    assert_eq!(plan.audio.media, Some(STUDIO));
}

#[test]
fn the_frame_rate_is_the_lower_of_the_two_limits_and_may_not_be_zero() {
    let mut phone = phone();
    phone.video.as_mut().expect("有画面").max_frame_rate = 24;
    assert_eq!(
        negotiate(&car(), &phone).map(|plan| plan.video.map(|video| video.frame_rate)),
        Ok(Some(24))
    );

    phone.video.as_mut().expect("有画面").max_frame_rate = 0;
    assert_eq!(negotiate(&car(), &phone), Err(Mismatch::NoFrameRate));
}

#[test]
fn sound_microphone_and_input_that_do_not_match_are_simply_left_out() {
    let mut phone = phone();
    phone.audio.media = vec![SPEECH];
    phone.microphone = MicrophoneAccepted::Listed(vec![CD]);
    phone.inputs = InputKinds::default();

    let plan = negotiate(&car(), &phone).expect("画面可以协商一致");

    assert_eq!(plan.audio.media, None);
    assert_eq!(plan.audio.guidance, Some(CD));
    assert_eq!(plan.microphone, []);
    assert_eq!(plan.inputs, InputKinds::default());
}

#[test]
fn every_microphone_format_both_sides_can_use_is_in_the_plan_in_the_car_s_order() {
    let mut car = car();
    car.microphone = vec![NARROW, CD, WIDEBAND, SPEECH];
    let mut phone = phone();
    phone.microphone = MicrophoneAccepted::Listed(vec![SPEECH, CD, NARROW]);

    let plan = negotiate(&car, &phone).expect("画面可以协商一致");

    assert_eq!(plan.microphone, [NARROW, CD, SPEECH]);
}

/// 一台语音助手与通话两路均首选 [`WIDEBAND`] 的车机，它的麦克风可提供 `microphone` 中的各种格式。
fn conversing_car(microphone: &[Format]) -> SinkOffer {
    let mut car = car();
    car.audio.voice = vec![WIDEBAND, SPEECH, NARROW];
    car.audio.call = vec![WIDEBAND, SPEECH, NARROW];
    car.microphone = microphone.to_vec();
    car
}

/// 一部麦克风与语音助手、通话两路共用格式的手机。
fn conversing_phone() -> SourceOffer {
    let mut phone = phone();
    phone.audio.voice = vec![WIDEBAND, SPEECH];
    phone.audio.call = vec![SPEECH, WIDEBAND, NARROW];
    phone.microphone = MicrophoneAccepted::SameAsSpeech;
    phone
}

#[test]
fn speech_shared_with_the_microphone_takes_a_format_the_car_s_microphone_provides() {
    let car = conversing_car(&[NARROW, SPEECH]);

    let plan = negotiate(&car, &conversing_phone()).expect("画面可以协商一致");

    assert_eq!(plan.audio.voice, Some(SPEECH));
    assert_eq!(plan.audio.call, Some(SPEECH));
    assert_eq!(plan.microphone, [SPEECH]);
}

#[test]
fn each_way_of_speaking_shares_its_own_format_with_the_microphone() {
    let mut phone = conversing_phone();
    phone.audio.voice = vec![WIDEBAND];
    phone.audio.call = vec![NARROW];
    let car = conversing_car(&[NARROW, SPEECH, WIDEBAND]);

    let plan = negotiate(&car, &phone).expect("画面可以协商一致");

    assert_eq!(plan.audio.voice, Some(WIDEBAND));
    assert_eq!(plan.audio.call, Some(NARROW));
    assert_eq!(plan.microphone, [NARROW, WIDEBAND]);
}

#[test]
fn speech_the_car_s_microphone_cannot_match_is_still_played_but_not_answered() {
    let mut phone = conversing_phone();
    phone.audio.voice = vec![WIDEBAND];
    let car = conversing_car(&[SPEECH]);

    let plan = negotiate(&car, &phone).expect("画面可以协商一致");

    assert_eq!(plan.audio.voice, Some(WIDEBAND));
    assert_eq!(plan.audio.call, Some(SPEECH));
    assert_eq!(plan.microphone, [SPEECH]);
}

#[test]
fn only_speech_follows_the_microphone() {
    let mut car = conversing_car(&[CD, SPEECH]);
    car.audio.media = vec![STUDIO, CD];
    car.audio.guidance = vec![STUDIO, CD];
    let mut phone = conversing_phone();
    phone.audio.guidance = vec![CD, STUDIO];

    let plan = negotiate(&car, &phone).expect("画面可以协商一致");

    assert_eq!(plan.audio.media, Some(STUDIO));
    assert_eq!(plan.audio.guidance, Some(STUDIO));
    assert_eq!(plan.microphone, [SPEECH]);
}

#[test]
fn a_phone_whose_microphone_does_not_follow_speech_leaves_the_car_s_first_choice() {
    let car = conversing_car(&[SPEECH]);
    let mut phone = conversing_phone();
    phone.microphone = MicrophoneAccepted::Listed(vec![SPEECH]);

    let plan = negotiate(&car, &phone).expect("画面可以协商一致");

    assert_eq!(plan.audio.voice, Some(WIDEBAND));
    assert_eq!(plan.audio.call, Some(WIDEBAND));
    assert_eq!(plan.microphone, [SPEECH]);
}

#[test]
fn without_any_speech_a_microphone_shared_with_speech_is_not_used() {
    let mut car = conversing_car(&[SPEECH]);
    car.audio.voice = Vec::new();
    car.audio.call = Vec::new();

    let plan = negotiate(&car, &conversing_phone()).expect("画面可以协商一致");

    assert_eq!(plan.microphone, []);
}

/// 若干各不相同的车机与手机：画面、声音、麦克风与输入各有取舍。
fn various() -> (Vec<SinkOffer>, Vec<SourceOffer>) {
    let blind = SinkOffer {
        video: None,
        ..car()
    };
    let slow = SinkOffer {
        video: Some(VideoWanted {
            codecs: vec![Codec::H264],
            sizes: vec![HD],
            max_frame_rate: 24,
        }),
        ..car()
    };
    let hearing = SinkOffer {
        microphone: vec![NARROW, SPEECH, WIDEBAND],
        ..conversing_car(&[SPEECH])
    };
    let untouchable = SinkOffer {
        inputs: InputKinds::default(),
        ..car()
    };
    let cars = vec![
        car(),
        blind,
        slow,
        hearing,
        untouchable,
        SinkOffer::default(),
    ];
    let fixed = SourceOffer {
        video: Some(VideoOffered {
            codecs: vec![Codec::H264],
            sizes: Sizes::Listed(vec![HD]),
            max_frame_rate: 30,
        }),
        ..phone()
    };
    let deaf = SourceOffer {
        microphone: MicrophoneAccepted::Listed(Vec::new()),
        ..phone()
    };
    let phones = vec![
        phone(),
        fixed,
        deaf,
        conversing_phone(),
        SourceOffer::default(),
    ];
    (cars, phones)
}

#[test]
fn a_plan_follows_two_offers_exactly_when_it_is_the_plan_they_give() {
    let (cars, phones) = various();
    let pairs = || {
        cars.iter()
            .flat_map(|car| phones.iter().map(move |phone| (car, phone)))
    };
    let plans: Vec<Plan> = pairs()
        .filter_map(|(car, phone)| negotiate(car, phone).ok())
        .collect();
    assert!(plans.len() >= 20, "只有 {} 份计划", plans.len());
    let mut agreed = 0;

    for (car, phone) in pairs() {
        let given = negotiate(car, phone);
        for plan in &plans {
            let follows = plan.follows(car, phone);
            assert_eq!(
                follows,
                given.as_ref() == Ok(plan),
                "{car:?} {phone:?} {plan:?}"
            );
            agreed += usize::from(follows);
        }
    }
    // 两种情形均被核对到：相符的与不相符的。
    assert!(agreed >= 20 && agreed < plans.len() * plans.len());
    // 无法协商一致的两份能力不给出任何计划，任何计划均不由它们确定。
    let (car, phone) = (&cars[0], &phones[4]);
    assert!(negotiate(car, phone).is_err());
    assert!(plans.iter().all(|plan| !plan.follows(car, phone)));
}
