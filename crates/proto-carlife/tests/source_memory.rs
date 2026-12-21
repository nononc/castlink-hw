//! 性能约束：投屏稳定之后，收取一帧画面与一包声音、送出麦克风的声音、查看手机是否仍在均不分配内存；
//! 内容加密生效时同样如此。

mod driving;

use box_budget::{measure, MeteredAllocator};
use box_model::audio::MicrophoneAudio;
use box_model::endpoint::{Feedback, SourceRequest};
use box_types::stream::{ConnId, Notice};
use box_types::{Either, Input, Instant, Machine, Pool, Segments, Top};
use bytes::{Bytes, BytesMut};
use driving::{clear, keyframe, place, unit, Phone, SCREEN};
use proto_carlife::head_unit::WATCH_EVERY;
use proto_carlife::message::{phone, Pcm, Sound};
use proto_carlife::source::Settings;
use proto_carlife::wire::{self, Channel};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 握手完成，手机已按要求的大小输出画面，参数集与第一个关键帧已到，媒体一路已开始出声，
/// 手机正在使用车机的麦克风；各条通道上待发送的均已取走。
fn under_way(settings: Settings) -> Phone {
    let sealing = settings.encrypts;
    let mut driven = Phone::with(settings);
    driven.greeted();
    if sealing {
        driven.keyed();
    }
    driven.projecting(SCREEN.width, SCREEN.height);
    driven.say(Channel::Video, phone::PICTURE, &keyframe());
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    let format = Pcm {
        sample_rate: 48_000,
        channels: 2,
        bits: 16,
    };
    driven.say(Channel::Media, media.start, &format.encode());
    driven.say(Channel::Command, phone::MICROPHONE_START, &[]);
    for channel in Channel::ALL {
        driven.said(channel);
    }
    driven.stashed();
    driven
}

/// 手机在 `channel` 上发来的一条消息的字节：内容加密生效时正文加密。它位于读入数据的缓冲区 `arrived` 之中，
/// 与下层交来的相同。
fn written(driven: &Phone, arrived: &mut Pool, channel: Channel, id: u32, body: &[u8]) -> BytesMut {
    let mut sealed = BytesMut::new();
    let body = match driven.cipher.as_ref().filter(|_| !body.is_empty()) {
        Some(cipher) => {
            cipher.seal(body, &mut sealed);
            &sealed[..]
        }
        None => body,
    };
    let buffer = arrived.reserve(channel.header() + body.len());
    wire::encode(channel, id, 0, body, buffer).expect("可以容纳");
    buffer.split()
}

/// `channel` 的连接。
fn conn(driven: &Phone, channel: Channel) -> ConnId {
    driven.conns[place(channel)].expect("该通道的连接已建立")
}

/// 交付一项输入并取尽各项动作：返回动作的个数。
fn feed(driven: &mut Phone, now: Instant, input: driving::In) -> usize {
    driven.source.handle(now, input);
    std::iter::from_fn(|| driven.source.poll_output(now)).count()
}

/// 下层取走 `conn` 上待发送的全部字节：返回字节数。
fn pull(driven: &mut Phone, now: Instant, conn: ConnId, out: &mut Segments) -> usize {
    out.clear();
    let lane = Either::Left(conn);
    driven
        .source
        .poll_transmit(now, lane, 1 << 22, out, &mut Top);
    assert!(driven.source.poll_output(now).is_none());
    out.bytes()
}

/// 每一轮：一帧画面与一包声音到达并向上层报告，麦克风的一段声音交来，下层随即取走语音通道上待发送的字节。
/// 前一半的各轮之后，后一半的各轮不应再分配内存。返回后一半发往手机的字节数。
fn streaming(mut driven: Phone) -> usize {
    const ROUNDS: usize = 96;
    let media = Sound::on(Channel::Media).expect("该通道承载声音");
    // 每一轮手机送来的字节事先写出：一帧 20 KB 的画面（每 16 帧一个关键帧）与一包声音。
    let mut arrived = Pool::new(256 * 1024);
    let rounds: Vec<[(ConnId, BytesMut); 2]> = (0..ROUNDS)
        .map(|index| {
            let kind = if index % 16 == 0 { 0x65 } else { 0x41 };
            let picture = unit(kind, 20_000);
            let video = Channel::Video;
            let picture = written(&driven, &mut arrived, video, phone::PICTURE, &picture);
            let sound = [0x5A; 3840];
            let sound = written(&driven, &mut arrived, Channel::Media, media.data, &sound);
            [
                (conn(&driven, video), picture),
                (conn(&driven, Channel::Media), sound),
            ]
        })
        .collect();
    let voice = MicrophoneAudio {
        data: Bytes::from(vec![1; 3200]),
        received: Instant::ORIGIN,
    };
    let (now, toward) = (driven.now, conn(&driven, Channel::Voice));
    let mut out = Segments::new();
    let mut round = |driven: &mut Phone, arrived: [(ConnId, BytesMut); 2]| {
        for (conn, bytes) in arrived {
            let data = Notice::Data { conn, bytes };
            assert_eq!(feed(driven, now, Input::Below(Either::Left(data))), 1);
        }
        let heard = SourceRequest::Feedback(Feedback::Microphone(voice.clone()));
        assert_eq!(feed(driven, now, Input::Above(heard)), 0);
        pull(driven, now, toward, &mut out)
    };
    let mut rounds = rounds.into_iter();
    for arrived in rounds.by_ref().take(ROUNDS / 2) {
        assert!(round(&mut driven, arrived) >= 3200);
    }

    let (sent, usage) = measure(|| {
        let mut sent = 0;
        for arrived in rounds {
            sent += round(&mut driven, arrived);
        }
        sent
    });

    assert_eq!(usage.allocations, 0, "{usage:?}");
    sent
}

#[test]
fn once_under_way_a_picture_a_sound_and_the_microphone_take_no_allocations() {
    let sent = streaming(under_way(clear()));
    assert_eq!(sent, 48 * (12 + 3200));
}

#[test]
fn once_under_way_with_the_content_sealed_they_take_no_allocations_either() {
    let driven = under_way(Settings::new(SCREEN));
    assert!(driven.source.inner().sealed());
    let sent = streaming(driven);
    // 麦克风的一段声音加密之后补足为整块，另有一块填充。
    assert_eq!(sent, 48 * (12 + 3216));
}

#[test]
fn watching_whether_the_phone_is_there_takes_no_allocations() {
    let mut driven = under_way(clear());
    // 手机每秒在画面通道上发来一个心跳；转接盒每秒查看一次该通道。
    let mut arrived = Pool::new(64 * 1024);
    let mut beats: Vec<BytesMut> = (0..400)
        .map(|_| written(&driven, &mut arrived, Channel::Video, phone::HEARTBEAT, &[]))
        .collect();
    let video = conn(&driven, Channel::Video);
    let second = |driven: &mut Phone, bytes: BytesMut| {
        driven.now = driven.now + WATCH_EVERY;
        let now = driven.now;
        let beat = Notice::Data { conn: video, bytes };
        assert_eq!(feed(driven, now, Input::Below(Either::Left(beat))), 0);
        assert_eq!(feed(driven, now, Input::Tick), 0);
        driven.source.next_wake()
    };
    // 版本相符五秒之后才开始查看：先经过若干秒。
    for bytes in beats.drain(..200) {
        assert!(second(&mut driven, bytes).is_some());
    }

    let (woken, usage) = measure(|| {
        let woken = beats.drain(..).map(|bytes| second(&mut driven, bytes));
        woken.flatten().count()
    });

    assert_eq!(woken, 200);
    assert_eq!(usage.allocations, 0, "{usage:?}");
}
