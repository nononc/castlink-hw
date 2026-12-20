//! 性能约束：投屏稳定之后，发送一帧画面、一包声音与心跳均不分配内存；内容加密生效时同样如此。

mod support;

use box_budget::{measure, MeteredAllocator};
use box_model::audio::{AudioFrame, Lane};
use box_model::endpoint::{Content, SinkRequest};
use box_model::video::VideoFrame;
use box_types::stream::ConnId;
use box_types::{Input, Instant, Machine, Pool, Segments, Top};
use proto_carlife::sink::BEAT;
use proto_carlife::wire::Channel;
use support::{config, content, delta, frame, key, sealed, Driven, MUSIC, SETS};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 握手完成，车机已要求开始，第一个关键帧已交给车机，媒体的声音已开始；各条通道上待发送的均已取走。
fn under_way(mut driven: Driven) -> Driven {
    driven.projecting_after_greeting(1280, 720);
    driven.command(config(&SETS));
    driven.command(frame(true, &key(500)));
    let format = MUSIC;
    driven.command(content(Content::AudioStart {
        lane: Lane::Media,
        format,
    }));
    for channel in Channel::ALL {
        driven.said(channel);
    }
    driven.stashed();
    driven
}

fn plain() -> Driven {
    let mut driven = Driven::new();
    driven.greet();
    under_way(driven)
}

/// 交付一项输入并取尽各项动作：返回动作的个数。
fn feed(driven: &mut Driven, now: Instant, input: SinkRequest) -> usize {
    driven.sink.handle(now, Input::Above(input));
    std::iter::from_fn(|| driven.sink.poll_output(now)).count()
}

/// 下层取走 `conn` 上待发送的全部字节：返回字节数。
fn pull(driven: &mut Driven, now: Instant, conn: ConnId, out: &mut Segments) -> usize {
    out.clear();
    driven.sink.poll_transmit(now, conn, 1 << 22, out, &mut Top);
    assert!(driven.sink.poll_output(now).is_none());
    out.bytes()
}

/// 每一轮：一帧画面与一包声音到达，下层随即取走两条连接上待发送的字节。前一半的各轮之后，
/// 后一半的各轮不应再分配内存。返回后一半发出的字节数。
fn streaming(mut driven: Driven) -> usize {
    const ROUNDS: usize = 96;
    // 各帧与各包声音位于读入数据的缓冲区之中，与内容源一侧交来的相同。
    let mut arrived = Pool::new(256 * 1024);
    let rounds: Vec<(SinkRequest, SinkRequest)> = (0..ROUNDS)
        .map(|index| {
            let picture = match index % 16 {
                0 => (true, key(20_000)),
                _ => (false, delta(20_000)),
            };
            let picture = content(Content::Video(VideoFrame {
                data: arrived.copy(&picture.1),
                keyframe: picture.0,
                received: Instant::ORIGIN,
            }));
            let sound = content(Content::Audio(AudioFrame {
                lane: Lane::Media,
                data: arrived.copy(&[0x5A; 3840]),
                received: Instant::ORIGIN,
            }));
            (picture, sound)
        })
        .collect();
    let (video, media) = (driven.conn(Channel::Video), driven.conn(Channel::Media));
    let now = driven.now;
    let mut out = Segments::new();
    let mut round = |driven: &mut Driven, (picture, sound): (SinkRequest, SinkRequest)| {
        assert_eq!(feed(driven, now, picture), 0);
        assert_eq!(feed(driven, now, sound), 0);
        pull(driven, now, video, &mut out) + pull(driven, now, media, &mut out)
    };
    let mut rounds = rounds.into_iter();
    for each in rounds.by_ref().take(ROUNDS / 2) {
        assert!(round(&mut driven, each) > 20_000 + 3840);
    }

    let (sent, usage) = measure(|| {
        let mut sent = 0;
        for each in rounds {
            sent += round(&mut driven, each);
        }
        sent
    });

    assert_eq!(usage.allocations, 0, "{usage:?}");
    sent
}

#[test]
fn once_under_way_sending_a_frame_and_a_sound_takes_no_allocations() {
    let sent = streaming(plain());
    assert!(sent > 48 * (20_000 + 3840));
}

#[test]
fn once_under_way_sealing_a_frame_and_a_sound_takes_no_allocations() {
    let driven = under_way(sealed());
    assert!(driven.sink.inner().sealed());
    let sent = streaming(driven);
    assert!(sent > 48 * (20_000 + 3840));
}

#[test]
fn a_projection_with_nothing_to_show_beats_without_allocating() {
    let mut driven = plain();
    let video = driven.conn(Channel::Video);
    let mut out = Segments::new();
    let mut beat = |driven: &mut Driven| {
        driven.now = driven.now + BEAT;
        let now = driven.now;
        driven.sink.handle(now, Input::Tick);
        assert!(driven.sink.poll_output(now).is_none());
        let _ = driven.sink.next_wake();
        pull(driven, now, video, &mut out)
    };
    for _ in 0..200 {
        assert_eq!(beat(&mut driven), 12);
    }

    let (sent, usage) = measure(|| (0..200).map(|_| beat(&mut driven)).sum::<usize>());

    assert_eq!(sent, 200 * 12);
    assert_eq!(usage.allocations, 0, "{usage:?}");
}
