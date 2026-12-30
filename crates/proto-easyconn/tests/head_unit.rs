//! 直接驱动虚拟亿连车机：手机一侧由用例逐步扮演，检查车机在下行通道上对声音的回执、它的心跳，
//! 以及它请求画面的节奏：得到空帧之后稍后再次请求，请求迟迟得不到应答时断开。

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use box_types::stream::{ConnId, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Supply};
use bytes::{Bytes, BytesMut};
use proto_easyconn::audio::{data_command, stop_body, Start, Track, FORMAT_S16LE};
use proto_easyconn::business::{self, Kind, Packet};
use proto_easyconn::command::p2c;
use proto_easyconn::head_unit::{
    Car, Command, Event, Manner, BEAT, CONTROL_BEAT, EMPTY_BACKOFF, PATIENCE,
};
use proto_easyconn::microphone::Recording;

type Out = OutputOf<Car>;

/// 最上层没有可拉取的一方。
struct Top;

impl Supply<core::convert::Infallible> for Top {
    fn pull(&mut self, lane: core::convert::Infallible, _budget: usize, _out: &mut Segments) {
        match lane {}
    }
}

struct Driven {
    car: Strict<Car>,
    conns: u32,
    now: Instant,
    /// 握手完成之后的四条连接：请求通道、下行通道、控制连接、视频连接。
    wires: [ConnId; 4],
}

impl Driven {
    fn drain(&mut self) -> Vec<Out> {
        std::iter::from_fn(|| self.car.poll_output(self.now)).collect()
    }

    fn feed(&mut self, input: InputOf<Car>) -> Vec<Out> {
        self.car.handle(self.now, input);
        self.drain()
    }

    /// 时间推进到 `elapsed`（从起点算起），途中在车机要求唤醒的各个时刻逐一唤醒。
    /// 返回途中它在请求通道、控制连接上发送心跳的各个时刻。
    fn runs_to(&mut self, elapsed: Duration) -> (Vec<Duration>, Vec<Duration>) {
        let target = Instant::from_origin(elapsed);
        let [c2p, _, control, _] = self.wires;
        let (mut on_c2p, mut on_control) = (Vec::new(), Vec::new());
        for _ in 0..10_000 {
            let Some(wake) = self.car.next_wake().filter(|wake| *wake <= target) else {
                self.now = target;
                return (on_c2p, on_control);
            };
            self.now = self.now.max(wake);
            assert!(self.feed(Input::Tick).is_empty(), "心跳不产生其他动作");
            let at = self.now.since_origin();
            for packet in self.written(c2p, Kind::Business) {
                assert_eq!(packet, Packet::command(0x7000_0000));
                on_c2p.push(at);
            }
            for packet in self.written(control, Kind::Control) {
                assert_eq!(packet, Packet::command(0x0040));
                on_control.push(at);
            }
        }
        panic!("车机一直要求在同一时刻唤醒");
    }

    /// 车机最近一次请求的连接已建立。
    fn connected(&mut self, outputs: &[Out]) -> ConnId {
        let request = outputs
            .iter()
            .find_map(|output| match output {
                Output::Below(Request::Connect { request, .. }) => Some(*request),
                _ => None,
            })
            .expect("车机应当请求建立下一条连接");
        self.conns += 1;
        let conn = ConnId(self.conns);
        self.feed(Input::Below(Notice::Connected { request, conn }));
        conn
    }

    /// 手机在一条连接上发送一个包。
    fn says(&mut self, conn: ConnId, kind: Kind, packet: &Packet) -> Vec<Out> {
        let mut wire = BytesMut::new();
        business::encode(kind, packet, &mut wire).expect("可以容纳");
        self.feed(Input::Below(Notice::Data { conn, bytes: wire }))
    }

    /// 车机在该连接上待发送的包。
    fn written(&mut self, conn: ConnId, kind: Kind) -> Vec<Packet> {
        let mut out = Segments::new();
        self.car
            .poll_transmit(self.now, conn, 1 << 20, &mut out, &mut Top);
        assert!(self.drain().is_empty(), "拉取不应产生其他动作");
        let mut decoder = business::Decoder::new(kind);
        decoder.push(BytesMut::from(&out.parts().concat()[..]));
        std::iter::from_fn(|| decoder.poll().expect("各包均合乎格式")).collect()
    }

    /// 一台做法为 `manner` 的车机，尚未接入：在邀请端口上监听的要求已被取走。
    fn idle(manner: Manner) -> Driven {
        let boxed = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let mut driven = Driven {
            car: Strict::new(Car::new(boxed, manner)),
            conns: 0,
            now: Instant::ORIGIN,
            wires: [ConnId(0); 4],
        };
        assert_eq!(driven.drain().len(), 1, "开始时在邀请端口上监听");
        driven
    }

    /// 接入并完成全部握手：四条连接记入 `wires`，握手期间待发送的包留在各条连接上。
    fn link(&mut self) {
        let outputs = self.feed(Input::Above(Command::Dial));
        let c2p = self.connected(&outputs);
        self.says(c2p, Kind::Business, &Packet::command(0x0001_0001));
        let outputs = self.says(c2p, Kind::Business, &Packet::command(0x0001_0011));
        let downlink = self.connected(&outputs);
        let outputs = self.says(downlink, Kind::Business, &Packet::command(0x0002_0001));
        let control = self.connected(&outputs);
        let reply = Packet::new(
            0x0011,
            Bytes::from_static(&[2, 0, 0, 0, 0x70, 0x07, 0xA0, 0x02]),
        );
        let outputs = self.says(control, Kind::Control, &reply);
        let video = self.connected(&outputs);
        self.wires = [c2p, downlink, control, video];
    }

    /// 四条连接均已建立，握手全部完成，握手期间的包已被取走。返回下行通道。
    fn linked() -> (Driven, ConnId) {
        let mut driven = Driven::idle(Manner::default());
        driven.link();
        let [c2p, downlink, control, video] = driven.wires;
        for (conn, kind) in [
            (c2p, Kind::Business),
            (downlink, Kind::Business),
            (control, Kind::Control),
            (video, Kind::Control),
        ] {
            driven.written(conn, kind);
        }
        (driven, downlink)
    }
}

fn events(outputs: Vec<Out>) -> Vec<Event> {
    outputs
        .into_iter()
        .filter_map(|output| match output {
            Output::Above(event) => Some(event),
            _ => None,
        })
        .collect()
}

#[test]
fn a_start_and_a_stop_it_can_read_are_receipted_and_sound_itself_is_not() {
    let (mut driven, downlink) = Driven::linked();
    let declared = Start {
        track: Track::Music,
        sample_rate: 44100,
        channels: 2,
        format: FORMAT_S16LE,
    };

    let start = Packet::new(p2c::AUDIO_START, declared.encode());
    let outputs = driven.says(downlink, Kind::Business, &start);
    assert_eq!(events(outputs), [Event::SoundStarted(declared)]);
    assert_eq!(
        driven.written(downlink, Kind::Business),
        [Packet::command(p2c::AUDIO_START + 1)]
    );

    let data = Packet::new(data_command(Track::Music), Bytes::from_static(b"pcm"));
    let outputs = driven.says(downlink, Kind::Business, &data);
    assert_eq!(
        events(outputs),
        [Event::Sound {
            track: Track::Music,
            data: Bytes::from_static(b"pcm")
        }]
    );
    assert!(driven.written(downlink, Kind::Business).is_empty());

    let stop = Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music));
    let outputs = driven.says(downlink, Kind::Business, &stop);
    assert_eq!(events(outputs), [Event::SoundStopped(Track::Music)]);
    assert_eq!(
        driven.written(downlink, Kind::Business),
        [Packet::command(p2c::AUDIO_STOP + 1)]
    );
}

#[test]
fn a_start_or_stop_it_cannot_read_and_any_other_request_get_neither_receipt_nor_report() {
    let (mut driven, downlink) = Driven::linked();

    for unheard in [
        Packet::new(p2c::AUDIO_START, Bytes::from_static(b"{}")),
        Packet::new(p2c::AUDIO_STOP, Bytes::from_static(br#"{"type":9}"#)),
        Packet::command(p2c::APP_STATUS_FOREGROUND),
        Packet::command(0x6000_0040),
    ] {
        let outputs = driven.says(downlink, Kind::Business, &unheard);
        assert!(outputs.is_empty(), "{unheard:?}：{outputs:?}");
        assert!(
            driven.written(downlink, Kind::Business).is_empty(),
            "{unheard:?}"
        );
    }
}

#[test]
fn asked_to_record_and_to_stop_it_reports_each_and_gives_a_receipt() {
    let (mut driven, downlink) = Driven::linked();
    let asked = Recording {
        sample_rate: 16000,
        channels: 1,
        format: FORMAT_S16LE,
    };

    let start = Packet::new(p2c::CAR_RECORD_START, asked.encode());
    let outputs = driven.says(downlink, Kind::Business, &start);
    assert_eq!(events(outputs), [Event::Recording(asked)]);
    assert_eq!(
        driven.written(downlink, Kind::Business),
        [Packet::command(p2c::CAR_RECORD_START + 1)]
    );

    let outputs = driven.says(
        downlink,
        Kind::Business,
        &Packet::command(p2c::CAR_RECORD_STOP),
    );
    assert_eq!(events(outputs), [Event::RecordingStopped]);
    assert_eq!(
        driven.written(downlink, Kind::Business),
        [Packet::command(p2c::CAR_RECORD_STOP + 1)]
    );

    // 三项不全的开始录音请求：丢弃，不回执。
    let broken = Packet::new(
        p2c::CAR_RECORD_START,
        Bytes::from_static(br#"{"channel":1}"#),
    );
    assert!(driven.says(downlink, Kind::Business, &broken).is_empty());
    assert!(driven.written(downlink, Kind::Business).is_empty());
}

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn once_linked_it_reports_in_every_three_seconds_on_the_request_channel_and_every_second_on_the_control_port(
) {
    assert_eq!(BEAT, SECOND * 3);
    assert_eq!(CONTROL_BEAT, SECOND);
    let (mut driven, _) = Driven::linked();

    let (on_c2p, on_control) = driven.runs_to(SECOND * 7);

    assert_eq!(on_c2p, [SECOND * 3, SECOND * 6]);
    assert_eq!(on_control, (1..=7).map(|n| SECOND * n).collect::<Vec<_>>());
}

#[test]
fn the_phones_answers_to_its_heartbeats_are_not_reported() {
    let (mut driven, _) = Driven::linked();
    let [c2p, _, control, _] = driven.wires;

    assert!(driven
        .says(c2p, Kind::Business, &Packet::command(0x7000_0001))
        .is_empty());
    assert!(driven
        .says(control, Kind::Control, &Packet::command(0x0041))
        .is_empty());
}

#[test]
fn away_on_another_screen_it_reports_in_on_the_request_channel_only() {
    let (mut driven, _) = Driven::linked();
    driven.feed(Input::Above(Command::Leave));

    let (on_c2p, on_control) = driven.runs_to(SECOND * 9);

    assert_eq!(on_c2p, [SECOND * 3, SECOND * 6, SECOND * 9]);
    assert!(on_control.is_empty());
}

#[test]
fn told_to_fall_silent_it_sends_nothing_more_and_heeds_nothing() {
    let (mut driven, downlink) = Driven::linked();
    driven.runs_to(SECOND * 4);

    assert!(driven.feed(Input::Above(Command::FallSilent)).is_empty());

    assert_eq!(driven.car.next_wake(), None);
    let (on_c2p, on_control) = driven.runs_to(SECOND * 60);
    assert!(on_c2p.is_empty() && on_control.is_empty());
    let start = Packet::new(p2c::AUDIO_STOP, stop_body(Track::Music));
    assert!(driven.says(downlink, Kind::Business, &start).is_empty());
    assert!(driven.written(downlink, Kind::Business).is_empty());
    assert!(driven.feed(Input::Above(Command::HangUp)).is_empty());
}

#[test]
fn before_it_is_linked_and_after_it_hangs_up_it_has_nothing_to_report_in_on() {
    let boxed = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let mut idle = Strict::new(Car::new(boxed, Manner::default()));
    while idle.poll_output(Instant::ORIGIN).is_some() {}
    assert_eq!(idle.next_wake(), None);

    let (mut driven, _) = Driven::linked();
    assert!(driven.car.next_wake().is_some());
    driven.feed(Input::Above(Command::HangUp));
    assert_eq!(driven.car.next_wake(), None);
}

#[test]
fn while_a_handshake_is_left_unanswered_it_sends_no_heartbeat_on_that_connection() {
    let boxed = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let mut driven = Driven {
        car: Strict::new(Car::new(boxed, Manner::default())),
        conns: 0,
        now: Instant::ORIGIN,
        wires: [ConnId(0); 4],
    };
    driven.drain();

    // 请求通道已建立，手机始终不应答建链。
    let outputs = driven.feed(Input::Above(Command::Dial));
    let c2p = driven.connected(&outputs);
    assert_eq!(
        driven.written(c2p, Kind::Business).len(),
        1,
        "只有建链的一个包"
    );
    assert_eq!(driven.car.next_wake(), None);

    // 握手进行到控制端口阶段：请求通道上开始有心跳；控制连接上已发送视频配置而手机始终不应答，控制连接上没有心跳。
    driven.says(c2p, Kind::Business, &Packet::command(0x0001_0001));
    let outputs = driven.says(c2p, Kind::Business, &Packet::command(0x0001_0011));
    let downlink = driven.connected(&outputs);
    let outputs = driven.says(downlink, Kind::Business, &Packet::command(0x0002_0001));
    let control = driven.connected(&outputs);
    driven.written(c2p, Kind::Business);
    assert_eq!(
        driven.written(control, Kind::Control).len(),
        1,
        "只有视频配置"
    );
    driven.wires = [c2p, downlink, control, ConnId(0)];

    let (on_c2p, on_control) = driven.runs_to(SECOND * 7);

    assert_eq!(on_c2p, [SECOND * 3, SECOND * 6]);
    assert!(on_control.is_empty());
}

const MS: Duration = Duration::from_millis(1);

impl Driven {
    /// 时间推进 `by`，途中在车机要求唤醒的各个时刻逐一唤醒。返回途中的各项动作。
    fn passes(&mut self, by: Duration) -> Vec<Out> {
        let target = self.now + by;
        let mut seen = Vec::new();
        for _ in 0..10_000 {
            let Some(wake) = self.car.next_wake().filter(|wake| *wake <= target) else {
                self.now = target;
                return seen;
            };
            self.now = self.now.max(wake);
            seen.extend(self.feed(Input::Tick));
        }
        panic!("车机一直要求在同一时刻唤醒");
    }

    /// 上层要求请求一帧。
    fn pulls(&mut self) {
        assert!(self.feed(Input::Above(Command::Pull)).is_empty());
    }

    /// 车机在视频连接上待发送的请求的个数。
    fn asked(&mut self) -> usize {
        let [_, _, _, video] = self.wires;
        let written = self.written(video, Kind::Control);
        assert!(written
            .iter()
            .all(|packet| *packet == Packet::command(0x0072)));
        written.len()
    }

    /// 手机在视频连接上应答一帧；`frame` 为空时是空帧。
    fn answers(&mut self, frame: &[u8]) -> Vec<Event> {
        let [_, _, _, video] = self.wires;
        let mut bytes = BytesMut::new();
        business::pull::encode(frame, &mut bytes);
        events(self.feed(Input::Below(Notice::Data { conn: video, bytes })))
    }
}

/// 各项动作中被关闭的连接。
fn closed(outputs: &[Out]) -> Vec<ConnId> {
    let close = |output: &Out| match output {
        Output::Below(Request::Close { conn }) => Some(*conn),
        _ => None,
    };
    outputs.iter().filter_map(close).collect()
}

#[test]
fn an_empty_answer_is_not_a_picture_and_the_car_asks_again_after_a_short_wait() {
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    assert_eq!(driven.asked(), 1);

    // 空帧不上报，也不立即再次请求。
    assert_eq!(driven.answers(b""), []);
    assert_eq!(driven.asked(), 0);
    assert_eq!(driven.car.next_wake(), Some(driven.now + EMPTY_BACKOFF));
    assert!(driven.passes(EMPTY_BACKOFF - MS).is_empty());
    assert_eq!(driven.asked(), 0);

    // 等待已满：自行再次请求，无须上层要求。
    assert!(driven.passes(MS).is_empty());
    assert_eq!(driven.asked(), 1);

    // 得到一帧时上报，此后不自行请求。
    assert_eq!(
        driven.answers(b"frame"),
        [Event::Picture(Bytes::from_static(b"frame"))]
    );
    driven.passes(4 * EMPTY_BACKOFF);
    assert_eq!(driven.asked(), 0);
}

#[test]
fn every_request_answered_with_an_empty_frame_is_made_again() {
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    driven.pulls();
    assert_eq!(driven.asked(), 2);

    // 两个空帧先后到达：均在第一个空帧之后的等待已满时再次请求。
    assert_eq!(driven.answers(b""), []);
    driven.passes(EMPTY_BACKOFF / 3);
    assert_eq!(driven.answers(b""), []);
    assert_eq!(driven.asked(), 0);
    driven.passes(EMPTY_BACKOFF - EMPTY_BACKOFF / 3);
    assert_eq!(driven.asked(), 2);

    // 反复得到空帧时反复请求。
    for _ in 0..5 {
        assert_eq!(driven.answers(b""), []);
        assert_eq!(driven.answers(b""), []);
        driven.passes(EMPTY_BACKOFF);
        assert_eq!(driven.asked(), 2);
    }
}

#[test]
fn a_request_left_unanswered_for_its_patience_ends_the_visit() {
    let (mut driven, _) = Driven::linked();
    let wires = driven.wires;
    driven.pulls();

    // 其后发出的请求不推迟时限：时限自最早的一个尚未应答的请求起计。
    let outputs = driven.passes(PATIENCE / 2);
    driven.pulls();
    assert_eq!(closed(&outputs), []);
    let outputs = driven.passes(PATIENCE / 2 - MS);
    assert_eq!(closed(&outputs), []);
    let outputs = driven.passes(MS);

    assert_eq!(closed(&outputs), wires);
    assert_eq!(events(outputs), [Event::Ended]);
    assert_eq!(driven.car.next_wake(), None);
}

#[test]
fn any_answer_even_an_empty_one_gives_the_next_request_its_full_patience() {
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    driven.passes(PATIENCE - MS);

    // 时限到达之前一毫秒得到空帧：再次请求之后重新计时。
    assert_eq!(driven.answers(b""), []);
    let outputs = driven.passes(EMPTY_BACKOFF);
    assert_eq!(driven.asked(), 2, "此前的请求与再次发出的请求");
    let asked_again = driven.now;
    assert_eq!(closed(&outputs), []);
    let outputs = driven.passes(PATIENCE - MS);
    assert_eq!(closed(&outputs), []);
    assert_eq!(events(driven.passes(MS)), [Event::Ended]);
    assert_eq!(driven.now, asked_again + PATIENCE);

    // 两个请求中只有一个得到应答：另一个自该应答起计时。
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    driven.pulls();
    driven.passes(PATIENCE / 2);
    assert_eq!(driven.answers(b"frame").len(), 1);
    assert_eq!(closed(&driven.passes(PATIENCE - MS)), []);
    assert_eq!(events(driven.passes(MS)), [Event::Ended]);

    // 每个请求均已得到一帧：没有在等待的请求，不计时。
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    assert_eq!(driven.answers(b"frame").len(), 1);
    assert_eq!(closed(&driven.passes(3 * PATIENCE)), []);
}

#[test]
fn a_car_with_its_own_patience_gives_up_at_that_time() {
    let patience = Duration::from_secs(4);
    let mut driven = Driven::idle(Manner {
        patience,
        ..Manner::default()
    });
    driven.link();

    driven.pulls();
    assert_eq!(closed(&driven.passes(patience - MS)), []);
    assert_eq!(events(driven.passes(MS)), [Event::Ended]);
}

#[test]
fn requests_made_before_it_went_to_another_screen_are_forgotten() {
    let (mut driven, _) = Driven::linked();
    driven.pulls();
    assert_eq!(driven.answers(b""), []);
    driven.pulls();

    // 切换到其他界面：视频连接已关闭，此前的请求不再等待应答，也不再重发。
    driven.feed(Input::Above(Command::Leave));
    let outputs = driven.passes(3 * PATIENCE);

    assert_eq!(closed(&outputs), []);
    assert_eq!(events(outputs), []);
}

#[test]
fn a_request_made_before_the_video_connection_is_up_waits_from_the_moment_it_is_sent() {
    let mut driven = Driven::idle(Manner::default());
    // 握手尚未开始时上层即要求一帧：请求先行记下，其间不计时。
    driven.pulls();
    assert_eq!(driven.car.next_wake(), None);
    driven.now = driven.now + PATIENCE * 2;
    driven.link();
    let sent = driven.now;

    assert_eq!(driven.asked(), 1, "视频连接建立时发出记下的请求");
    assert_eq!(closed(&driven.passes(PATIENCE - MS)), []);
    assert_eq!(events(driven.passes(MS)), [Event::Ended]);
    assert_eq!(driven.now, sent + PATIENCE);
}
