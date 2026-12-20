//! 性能约束：投屏稳定之后，收取一帧画面与一段声音、送出麦克风的声音、询问手机是否仍在均不分配内存。

mod support;

use box_budget::{measure, MeteredAllocator};
use box_model::audio::MicrophoneAudio;
use box_model::endpoint::{Feedback, SourceRequest};
use box_types::stream::Notice;
use box_types::{Input, Instant, Machine, Pool, Segments, Top};
use bytes::{Bytes, BytesMut};
use proto_androidauto::message::{codec, control, media, MicrophoneWanted};
use proto_androidauto::source::{channel, PING_EVERY};
use proto_androidauto::wire::CONTROL;
use support::{picture, Driven};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 用例一侧待发送的全部字节：与手机送来的一样已经加密，合为一段。它位于读入数据的缓冲区 `arrived` 之中，
/// 与下层交来的相同。
fn written(driven: &mut Driven, arrived: &mut Pool) -> BytesMut {
    let mut out = Segments::new();
    driven.peer.transmit(usize::MAX, &mut out);
    let buffer = arrived.reserve(out.bytes());
    for part in out.parts() {
        buffer.extend_from_slice(part);
    }
    buffer.split()
}

/// 下层取走待发送的全部字节：返回字节数。
fn pull(driven: &mut Driven, now: Instant, out: &mut Segments) -> usize {
    out.clear();
    let conn = driven.conn;
    driven
        .machine
        .poll_transmit(now, conn, 1 << 22, out, &mut Top);
    assert!(driven.machine.poll_output(now).is_none());
    out.bytes()
}

#[test]
fn once_under_way_a_picture_a_sound_and_the_microphone_take_no_allocations() {
    const ROUNDS: usize = 96;
    let mut driven = Driven::under_way();
    // 参数集与第一个关键帧已到，媒体一路已开始出声，手机正在使用麦克风。
    let sets = [
        &[0, 0, 0, 1, 0x67, 66, 0, 30, 1][..],
        &[0, 0, 0, 1, 0x68, 1],
    ]
    .concat();
    driven.say(channel::VIDEO, media::CODEC, &sets);
    driven.say(channel::VIDEO, media::DATA, &picture(0x65, 500));
    driven.begin(channel::MEDIA, codec::PCM, 3);
    let wanted = MicrophoneWanted {
        open: true,
        unacked: 0,
    };
    driven.say(
        channel::MICROPHONE,
        media::MICROPHONE_WANTED,
        &wanted.write(),
    );
    assert_eq!(driven.reported().len(), 4);
    driven.hear();

    // 每一轮手机送来的字节事先写出：一帧 20 KB 的画面（拆为两帧，每 16 帧一个关键帧）与一段声音。
    let mut arrived = Pool::new(256 * 1024);
    let rounds: Vec<[BytesMut; 2]> = (0..ROUNDS)
        .map(|index| {
            let kind = if index % 16 == 0 { 0x65 } else { 0x41 };
            let frame = picture(kind, 20_000);
            driven
                .peer
                .send(channel::VIDEO, false, media::DATA, &[&frame]);
            let video = written(&mut driven, &mut arrived);
            let sound = [&[0; 8][..], &[0x5A; 3840]];
            driven.peer.send(channel::MEDIA, false, media::DATA, &sound);
            [video, written(&mut driven, &mut arrived)]
        })
        .collect();
    let voice = MicrophoneAudio {
        data: Bytes::from(vec![1; 3200]),
        received: Instant::ORIGIN,
    };
    let (conn, now) = (driven.conn, driven.now);
    let mut out = Segments::new();
    // 每一轮：画面与声音到达并向上层交付，麦克风的一段声音交来，下层随即取走待发送的字节。
    let mut round = |driven: &mut Driven, arrived: [BytesMut; 2]| {
        for bytes in arrived {
            let data = Notice::Data { conn, bytes };
            driven.machine.handle(now, Input::Below(data));
            let delivered = std::iter::from_fn(|| driven.machine.poll_output(now));
            assert_eq!(delivered.count(), 1);
        }
        let heard = Feedback::Microphone(voice.clone());
        let heard = Input::Above(SourceRequest::Feedback(heard));
        driven.machine.handle(now, heard);
        pull(driven, now, &mut out)
    };
    let mut rounds = rounds.into_iter();
    for arrived in rounds.by_ref().take(ROUNDS / 2) {
        // 两条确认与麦克风的声音。
        assert!(round(&mut driven, arrived) > 3200);
    }

    let (sent, usage) = measure(|| {
        let mut sent = 0;
        for arrived in rounds {
            sent += round(&mut driven, arrived);
        }
        sent
    });

    assert_eq!(usage.allocations, 0, "{usage:?}");
    assert!(sent > ROUNDS / 2 * 3200);
}

#[test]
fn asking_whether_the_phone_is_there_takes_no_allocations() {
    let mut driven = Driven::under_way();
    // 手机的答复事先写出。
    let mut arrived = Pool::new(64 * 1024);
    let mut answers: Vec<BytesMut> = (0..400)
        .map(|_| {
            driven.peer.send_plain(CONTROL, control::PONG, &[&[8, 1]]);
            written(&mut driven, &mut arrived)
        })
        .collect();
    let conn = driven.conn;
    let mut out = Segments::new();
    let mut beat = |driven: &mut Driven, answer: BytesMut| {
        driven.now = driven.now + PING_EVERY;
        let now = driven.now;
        driven.machine.handle(now, Input::Tick);
        assert!(driven.machine.poll_output(now).is_none());
        let _ = driven.machine.next_wake();
        let asked = pull(driven, now, &mut out);
        let data = Notice::Data {
            conn,
            bytes: answer,
        };
        driven.machine.handle(now, Input::Below(data));
        assert!(driven.machine.poll_output(now).is_none());
        asked
    };
    let later = answers.split_off(200);
    for answer in answers {
        // 帧头、消息号与带有时间戳的正文。
        assert!(beat(&mut driven, answer) > 6);
    }

    let (sent, usage) = measure(|| {
        let mut sent = 0;
        for answer in later {
            sent += beat(&mut driven, answer);
        }
        sent
    });

    assert_eq!(usage.allocations, 0, "{usage:?}");
    assert!(sent > 200 * 6);
}
