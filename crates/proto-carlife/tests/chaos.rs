//! 扮演手机的会话状态机与虚拟车机由一段直接传递字节的链路相连，其间随机地发生各种意外：
//! 字节被丢弃或换成任意的内容，连接被断开，车机发来合乎格式而不合时宜的消息，会话与车机上的人做任意的事。
//! 两台状态机内部的条件始终成立，扮演手机的一侧的各项动作合乎约定；意外停止之后，车机重新接入即可投屏。

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use box_model::audio::{AudioFrame, Duck, Format, Lane, PerLane};
use box_model::capability::{Plan, SinkOffer, VideoPlan};
use box_model::endpoint::{Content, Feedback, SinkNotice, SinkRequest};
use box_model::input::{InputKinds, Key, Phase, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::status::EndReason;
use box_model::video::{Codec, Size, VideoConfig, VideoFrame};
use box_sim::{sweep, Rng};
use box_types::stream::{ConnId, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Strict, Top};
use bytes::{Bytes, BytesMut};
use proto_carlife::head_unit::{public_key, HeadUnit, Manner};
use proto_carlife::message::{
    self, car, Action, Contact, Contacts, Device, Encoder, Feature, FrameRate, Module, Pressed,
    Spot, Version,
};
use proto_carlife::sink::{Medium, Settings, Sink};
use proto_carlife::wire::{self, from_car, Channel, Decoder};

const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
const OTHER_SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x42, 0x00, 0x28, 0, 0, 0, 1, 0x68, 0xCE];
const BOXED: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

fn pick<T: Copy>(rng: &mut Rng, among: &[T]) -> T {
    among[rng.below(among.len() as u64) as usize]
}

fn random_bytes(rng: &mut Rng, most: u64) -> Vec<u8> {
    let length = rng.below(most + 1) as usize;
    rng.bytes(length)
}

fn random_text(rng: &mut Rng) -> String {
    let length = rng.below(12) as usize;
    (0..length)
        .map(|_| char::from(b'a' + rng.below(26) as u8))
        .collect()
}

fn format(rng: &mut Rng) -> Format {
    Format {
        sample_rate: pick(rng, &[8_000, 16_000, 44_100, 48_000]),
        channels: pick(rng, &[1, 2]),
    }
}

/// 任意的计划：不一定取自车机的能力。
fn any_plan(rng: &mut Rng) -> Plan {
    let wanted = |rng: &mut Rng| (rng.below(4) > 0).then(|| format(rng));
    let (width, height) = pick(rng, &[(1280, 720), (800, 480), (1920, 1080)]);
    Plan {
        video: (rng.below(8) > 0).then_some(VideoPlan {
            codec: Codec::H264,
            size: Size { width, height },
            frame_rate: 30,
        }),
        audio: PerLane {
            media: wanted(rng),
            guidance: wanted(rng),
            voice: wanted(rng),
            call: wanted(rng),
        },
        microphone: match rng.below(3) {
            0 => Vec::new(),
            _ => vec![Format {
                sample_rate: 16_000,
                channels: 1,
            }],
        },
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 取自车机的能力的计划：各项均取其中的第一种。
fn plan_from(offer: &SinkOffer) -> Plan {
    let video = offer.video.as_ref().expect("CarLife 的车机总有屏幕");
    let first = |formats: &Vec<Format>| formats.first().copied();
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: video.sizes[0],
            frame_rate: video.max_frame_rate,
        }),
        audio: PerLane {
            media: first(&offer.audio.media),
            guidance: first(&offer.audio.guidance),
            voice: first(&offer.audio.voice),
            call: first(&offer.audio.call),
        },
        microphone: offer.microphone.clone(),
        inputs: offer.inputs,
    }
}

fn unit(kind: u8, len: usize) -> Bytes {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    Bytes::from(data)
}

fn frame(keyframe: bool, data: Bytes) -> Content {
    Content::Video(VideoFrame {
        data,
        keyframe,
        received: Instant::ORIGIN,
    })
}

fn sets(sets: &'static [u8]) -> Content {
    Content::VideoConfig(VideoConfig {
        codec: Codec::H264,
        parameter_sets: Bytes::from_static(sets),
    })
}

fn spot(rng: &mut Rng) -> Spot {
    Spot {
        x: rng.below(4000) as i32 - 1000,
        y: rng.below(4000) as i32 - 1000,
    }
}

/// 车机在 `channel` 上可能发出的一条消息：消息号与正文。格式大多合乎协议，时机与取值任意。
fn stray(rng: &mut Rng, channel: Channel) -> (u32, Vec<u8>) {
    match channel {
        Channel::Command => match rng.below(18) {
            0 | 1 => {
                let major = pick(rng, &[1, 1, 1, 3, 4, 2]);
                (car::VERSION, Version { major, minor: 0 }.encode().to_vec())
            }
            2 => {
                let device = Device {
                    model: random_text(rng),
                    ..Device::default()
                };
                (car::DEVICE, device.encode().to_vec())
            }
            3 => (car::STATISTICS, message::with_text("statistics").to_vec()),
            4 => {
                let challenge = pick(rng, &["2.0;q1w2e3", "2.0;", "no version", ""]);
                (car::CHALLENGE, message::with_text(challenge).to_vec())
            }
            5 => (car::VERDICT, message::with_flag(rng.below(2) == 0).to_vec()),
            6 => (car::AUTHENTICATED, Vec::new()),
            7 | 8 => {
                let names = [
                    Feature::MICROPHONE,
                    Feature::SOUND_PATH,
                    Feature::MEDIA_RATE,
                    Feature::ENCRYPTION,
                    "FOCUS_UI",
                ];
                let mut listed = Vec::new();
                for name in names {
                    if rng.below(2) == 0 {
                        let value = rng.below(3) as i32;
                        listed.push(Feature { name, value });
                    }
                }
                (car::FEATURES, Feature::encode_list(&listed).to_vec())
            }
            9 => {
                let text = match rng.below(3) {
                    0 => random_text(rng),
                    _ => public_key(),
                };
                (car::PUBLIC_KEY, message::with_text(&text).to_vec())
            }
            10 => (car::KEY_RECEIVED, Vec::new()),
            11 => {
                let module = Module {
                    module: rng.below(9) as u32,
                    status: rng.below(4) as u32,
                };
                (car::MODULE, module.encode().to_vec())
            }
            12 | 13 => {
                let sizes = [
                    (1280, 720),
                    (1280, 720),
                    (800, 480),
                    (1919, 719),
                    (8, 8),
                    (70_000, 720),
                ];
                let (width, height) = pick(rng, &sizes);
                let screen = Encoder {
                    width,
                    height,
                    frame_rate: pick(rng, &[0, 0, 25, 300]),
                };
                (car::ENCODER, screen.encode().to_vec())
            }
            14 => (car::START, Vec::new()),
            15 => (car::PAUSE, Vec::new()),
            16 => (car::RESET, Vec::new()),
            _ => {
                let wanted = FrameRate(rng.below(60) as u32);
                (car::FRAME_RATE, wanted.encode().to_vec())
            }
        },
        Channel::Voice => (car::MICROPHONE, random_bytes(rng, 700)),
        Channel::Touch => match rng.below(6) {
            0 | 1 => {
                let code = pick(rng, &[0, 1, 2, 3, 5, 6, 0x105, 0x106, 0x906, 77]);
                let action = Action {
                    code,
                    first: (rng.below(6) > 0).then(|| spot(rng)),
                    second: (rng.below(2) > 0).then(|| spot(rng)),
                };
                (car::ACTION, action.encode().to_vec())
            }
            2 => {
                let code = pick(rng, &[0, 1, 2, 3, 5, 6, 0x105, 0x106, 0x906]);
                let contacts: Vec<Contact> = (0..rng.below(5))
                    .map(|_| Contact {
                        id: rng.below(12) as u8,
                        x: rng.below(2000) as u16,
                        y: rng.below(2000) as u16,
                    })
                    .collect();
                let all = Contacts::new(code, &contacts);
                (car::CONTACTS, all.encode().to_vec())
            }
            3 | 4 => {
                let ids = [
                    car::DOWN,
                    car::UP,
                    car::MOVE,
                    car::CLICK,
                    car::DOUBLE_CLICK,
                    car::LONG_PRESS,
                    car::BEGIN,
                ];
                (pick(rng, &ids), spot(rng).encode().to_vec())
            }
            _ => {
                let pressed = Pressed(rng.below(0x24) as u32);
                (car::KEY, pressed.encode().to_vec())
            }
        },
        Channel::Video | Channel::Media | Channel::Guidance => {
            let id = u32::from(channel.number()) << 16 | 0x8000 | rng.below(16) as u32;
            (id, random_bytes(rng, 40))
        }
    }
}

/// 车机的各项做法，各个种子各不相同。
fn manner(rng: &mut Rng, medium: Medium) -> Manner {
    let encrypts = rng.below(3) == 0;
    Manner {
        version: Version {
            major: pick(rng, &[1, 1, 3, 4]),
            minor: 0,
        },
        medium,
        microphone: pick(rng, &[0, 0, 1]),
        sound_path: pick(rng, &[0, 0, 1]),
        encrypts,
        challenge: (rng.below(4) == 0).then(|| String::from("2.0;q1w2e3")),
        contacts: rng.below(2) == 0,
        // 手机从功能表得知车机要求内容加密：要求加密的车机总是答复。
        silent_about_features: !encrypts && rng.below(6) == 0,
        ..Manner::default()
    }
}

/// 两台状态机之间的一条连接。两端使用同一个编号。
struct Pipe {
    conn: ConnId,
    /// 所承载的通道。连接的不是本协议的端口时没有。
    channel: Option<Channel>,
    /// 车机一侧的一端仍然打开。
    car: bool,
    /// 核对手机一侧发出的字节是否为完整的消息。其间丢弃过字节之后不再核对。
    decoder: Option<Decoder>,
}

/// 由随机数驱动的一次经过。
struct World {
    sink: Strict<Sink>,
    car: Strict<HeadUnit>,
    to_sink: VecDeque<InputOf<Sink>>,
    to_car: VecDeque<InputOf<HeadUnit>>,
    rng: Rng,
    now: Instant,
    next: u32,
    pipes: Vec<Pipe>,
    /// 已断开而手机一侧尚未得知的各条连接：其间手机一侧仍可能要求关闭它们。
    closing: Vec<ConnId>,
    /// 每一千步之中发生意外的步数。
    mischief: u64,
    /// 已向上层报告能力，此后尚未结束：最近一次报告的能力。
    offered: Option<SinkOffer>,
    /// 会话已按车机的能力下达计划。
    planned: bool,
    /// 车机需要一个关键帧。
    wanting: bool,
    /// 参数集已交给接收端。
    configured: bool,
    /// 车机收到的画面帧数。
    pictures: usize,
    /// 车机已离开，尚未被要求再次出现。
    gone: bool,
    seed: u64,
    step: usize,
}

impl World {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let settings = Settings {
            medium: pick(&mut rng, &[Medium::Network, Medium::Multiplexed]),
            backlog: Duration::from_millis(pick(&mut rng, &[0, 100, 250])),
            sound_backlog: pick(&mut rng, &[0, 2, 50]),
            ..Settings::new([seed as u8; 32])
        };
        let manner = manner(&mut rng, settings.medium);
        let mischief = pick(&mut rng, &[0, 3, 30, 200]);
        let mut world = World {
            sink: Strict::new(Sink::new(settings)),
            car: Strict::new(HeadUnit::new(BOXED, manner)),
            to_sink: VecDeque::new(),
            to_car: VecDeque::new(),
            rng,
            now: Instant::ORIGIN,
            next: 0,
            pipes: Vec::new(),
            closing: Vec::new(),
            mischief,
            offered: None,
            planned: false,
            wanting: false,
            configured: false,
            pictures: 0,
            gone: true,
            seed,
            step: 0,
        };
        world.settle();
        world
    }

    fn which(&self) -> String {
        format!("种子 {} 第 {} 步", self.seed, self.step)
    }

    fn medium(&self) -> Medium {
        self.sink.inner().settings().medium
    }

    /// 取尽两台状态机的各项动作并交付由此而来的各项输入，直至双方均无事可做。
    fn settle(&mut self) {
        let mut rounds = 0;
        loop {
            while let Some(output) = self.sink.poll_output(self.now) {
                self.sink_did(output);
            }
            while let Some(output) = self.car.poll_output(self.now) {
                self.car_did(output);
            }
            if let Some(input) = self.to_sink.pop_front() {
                if let Input::Below(Notice::Closed { conn }) = &input {
                    self.closing.retain(|closing| closing != conn);
                }
                self.sink.handle(self.now, input);
            } else if let Some(input) = self.to_car.pop_front() {
                self.car.handle(self.now, input);
            } else {
                break;
            }
            rounds += 1;
            assert!(rounds < 10_000, "{}：双方的往来没有终止", self.which());
        }
    }

    fn sink_did(&mut self, output: OutputOf<Sink>) {
        let which = self.which();
        match output {
            Output::Above(SinkNotice::Offer(offer)) => {
                well_formed(&offer, &which);
                self.offered = Some(offer);
                self.planned = false;
            }
            Output::Above(SinkNotice::Ended(_)) => {
                assert!(
                    self.offered.is_some(),
                    "{which}：没有报告过能力，却报告结束"
                );
                self.forget();
            }
            Output::Above(SinkNotice::Feedback(Feedback::KeyframeNeeded)) => self.wanting = true,
            Output::Above(_) => {}
            Output::Below(Request::Close { conn }) => {
                let index = self.pipes.iter().position(|pipe| pipe.conn == conn);
                match index {
                    Some(index) => {
                        if self.pipes.remove(index).car {
                            self.to_car.push_back(Input::Below(Notice::Closed { conn }));
                        }
                    }
                    None => assert!(
                        self.closing.contains(&conn),
                        "{which}：关闭的不是打开的连接"
                    ),
                }
            }
            Output::Below(Request::Listen { .. }) => {
                assert_eq!(self.step, 0, "{which}：端口只在开始时打开");
            }
            Output::Below(other) => panic!("{which}：扮演手机的一侧不应要求 {other:?}"),
            Output::Job(never) => match never {},
        }
    }

    /// 本次投屏已经结束：会话不再保留接收端的能力。
    fn forget(&mut self) {
        self.offered = None;
        self.planned = false;
        self.wanting = false;
        self.configured = false;
    }

    fn car_did(&mut self, output: OutputOf<HeadUnit>) {
        match output {
            Output::Above(CarEvent::Picture { .. }) => self.pictures += 1,
            Output::Above(CarEvent::Gone) => self.gone = true,
            Output::Above(_) => {}
            Output::Below(Request::Connect { request, to }) => {
                // 意外之一：连接无法建立。
                if self.mishap() && self.rng.below(4) == 0 {
                    let failed = Notice::ConnectFailed { request };
                    return self.to_car.push_back(Input::Below(failed));
                }
                let conn = self.open(to.port(), true);
                let connected = Notice::Connected { request, conn };
                self.to_car.push_back(Input::Below(connected));
            }
            Output::Below(Request::Close { conn }) => {
                // 车机一侧关闭：手机一侧随即得知。
                if let Some(pipe) = self.pipes.iter_mut().find(|pipe| pipe.conn == conn) {
                    pipe.car = false;
                }
                self.sever(conn);
            }
            Output::Below(other) => panic!("{}：车机不应要求 {other:?}", self.which()),
            Output::Job(never) => match never {},
        }
    }

    /// 在手机一侧的 `port` 上建立一条连接。
    fn open(&mut self, port: u16, car: bool) -> ConnId {
        self.next += 1;
        let conn = ConnId(self.next);
        let channel = self.medium().channel(port);
        self.pipes.push(Pipe {
            conn,
            channel,
            car,
            decoder: channel.map(|channel| Decoder::new(channel, 8 << 20)),
        });
        let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0);
        let accepted = Notice::Accepted { port, conn, from };
        self.to_sink.push_back(Input::Below(accepted));
        conn
    }

    /// 连接 `conn` 断开：仍持有它的各端各得知一次。
    fn sever(&mut self, conn: ConnId) {
        let Some(index) = self.pipes.iter().position(|pipe| pipe.conn == conn) else {
            return;
        };
        if self.pipes.remove(index).car {
            self.to_car.push_back(Input::Below(Notice::Closed { conn }));
        }
        self.closing.push(conn);
        self.to_sink
            .push_back(Input::Below(Notice::Closed { conn }));
    }

    /// 本步是否发生意外。
    fn mishap(&mut self) -> bool {
        self.rng.below(1000) < self.mischief
    }

    fn some_pipe(&mut self) -> Option<usize> {
        let count = self.pipes.len() as u64;
        (count > 0).then(|| self.rng.below(count) as usize)
    }

    /// 手机一侧在第 `index` 条连接上待发送的字节送往车机：至多 `budget` 字节。返回送出的字节数。
    fn down(&mut self, index: usize, budget: usize, lose: bool) -> usize {
        let conn = self.pipes[index].conn;
        let mut out = Segments::new();
        self.sink
            .poll_transmit(self.now, conn, budget, &mut out, &mut Top);
        let which = self.which();
        let pipe = &mut self.pipes[index];
        let bytes = BytesMut::from(&out.parts().concat()[..]);
        if lose {
            pipe.decoder = None;
        } else if let Some(decoder) = pipe.decoder.as_mut() {
            let channel = pipe.channel.expect("有解码器的连接承载一条通道");
            decoder.push(bytes.clone());
            while let Some(message) = decoder.poll().expect("长度在上限之内") {
                assert_eq!(Channel::of(message.id), Some(channel), "{which}");
                assert!(!from_car(message.id), "{which}");
            }
        }
        if pipe.car && !lose && !bytes.is_empty() {
            let data = Notice::Data { conn, bytes };
            self.to_car.push_back(Input::Below(data));
        }
        self.settle();
        out.bytes()
    }

    /// 车机一侧在第 `index` 条连接上待发送的字节送往手机。返回送出的字节数。
    fn up(&mut self, index: usize, budget: usize, lose: bool) -> usize {
        let conn = self.pipes[index].conn;
        let mut out = Segments::new();
        self.car
            .poll_transmit(self.now, conn, budget, &mut out, &mut Top);
        if !lose && !out.is_empty() {
            let bytes = BytesMut::from(&out.parts().concat()[..]);
            let data = Notice::Data { conn, bytes };
            self.to_sink.push_back(Input::Below(data));
        }
        self.settle();
        out.bytes()
    }

    /// 各条连接上两个方向待发送的字节逐一送达，直至无可发送。
    fn exchange(&mut self) {
        let mut rounds = 0;
        loop {
            let mut moved = 0;
            let conns: Vec<ConnId> = self.pipes.iter().map(|pipe| pipe.conn).collect();
            for conn in conns {
                let budget = pick(&mut self.rng, &[3, 200, 5_000, usize::MAX]);
                for downward in [true, false] {
                    // 往来之中连接可能已被关闭。
                    let index = self.pipes.iter().position(|pipe| pipe.conn == conn);
                    moved += match (index, downward) {
                        (Some(index), true) => self.down(index, budget, false),
                        (Some(index), false) => self.up(index, budget, false),
                        (None, _) => 0,
                    };
                }
            }
            if moved == 0 {
                break;
            }
            rounds += 1;
            assert!(rounds < 100_000, "{}：字节的往来没有终止", self.which());
        }
    }

    fn pass(&mut self, by: Duration) {
        let until = self.now + by;
        let mut ticks = 0;
        loop {
            let wakes = [self.sink.next_wake(), self.car.next_wake()];
            let wake = wakes.into_iter().flatten().min();
            let Some(wake) = wake.filter(|wake| *wake <= until) else {
                break;
            };
            self.now = self.now.max(wake);
            self.to_sink.push_back(Input::Tick);
            self.to_car.push_back(Input::Tick);
            self.settle();
            ticks += 1;
            assert!(ticks < 10_000, "{}：唤醒的时刻没有向后推移", self.which());
        }
        self.now = until;
    }

    fn request(&mut self, request: SinkRequest) {
        self.to_sink.push_back(Input::Above(request));
        self.settle();
    }

    fn command(&mut self, command: CarCommand) {
        self.to_car.push_back(Input::Above(command));
        self.settle();
    }

    /// 会话按约定行事：得知能力之后下达计划，此后交来参数集与画面、声音。
    fn session(&mut self) {
        let Some(offer) = self.offered.clone() else {
            return;
        };
        if !self.planned {
            self.planned = true;
            self.wanting = true;
            return self.request(SinkRequest::Start(plan_from(&offer)));
        }
        if !self.configured {
            self.configured = true;
            return self.request(SinkRequest::Content(sets(&SETS)));
        }
        let content = match self.rng.below(10) {
            0..=5 => {
                let keyframe = core::mem::take(&mut self.wanting) || self.rng.below(20) == 0;
                let kind = if keyframe { 0x65 } else { 0x41 };
                let length = self.rng.below(3000) as usize + 1;
                frame(keyframe, unit(kind, length))
            }
            6 => Content::AudioStart {
                lane: pick(&mut self.rng, &Lane::ALL),
                format: format(&mut self.rng),
            },
            7 | 8 => {
                let most = pick(&mut self.rng, &[400, 4_000, 200_000]);
                Content::Audio(AudioFrame {
                    lane: pick(&mut self.rng, &Lane::ALL),
                    data: Bytes::from(random_bytes(&mut self.rng, most)),
                    received: Instant::ORIGIN,
                })
            }
            _ => match self.rng.below(5) {
                0 => Content::AudioStop {
                    lane: pick(&mut self.rng, &Lane::ALL),
                },
                1 | 2 => Content::MicrophoneOpen {
                    format: Format {
                        sample_rate: 16_000,
                        channels: 1,
                    },
                },
                3 => Content::MicrophoneClose,
                _ => Content::Duck(Duck {
                    percent: pick(&mut self.rng, &[20, 100]),
                    ramp: Duration::from_millis(200),
                }),
            },
        };
        self.request(SinkRequest::Content(content));
    }

    /// 车机上的人做一件事。
    fn person(&mut self) {
        let command = match self.rng.below(9) {
            0..=2 => CarCommand::Tap {
                pointer: self.rng.below(3) as u8,
                phase: pick(
                    &mut self.rng,
                    &[Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled],
                ),
                x: self.rng.below(1280) as u16,
                y: self.rng.below(720) as u16,
            },
            3 => CarCommand::Press {
                key: pick(&mut self.rng, &[Key::Home, Key::Back, Key::Play, Key::Menu]),
                pressed: self.rng.below(2) == 0,
            },
            4 => CarCommand::Turn(pick(
                &mut self.rng,
                &[Turn::Clockwise, Turn::CounterClockwise],
            )),
            5 => CarCommand::Hide(self.rng.below(2) == 0),
            6 => CarCommand::Busy {
                lane: pick(&mut self.rng, &Lane::ALL),
                busy: self.rng.below(2) == 0,
            },
            _ => CarCommand::Speak(random_bytes(&mut self.rng, 640)),
        };
        self.command(command);
    }

    /// 一件意外。
    fn mischief(&mut self) {
        match self.rng.below(12) {
            // 任意的字节出现在朝手机的一条连接上。
            0 => {
                if let Some(index) = self.some_pipe() {
                    let conn = self.pipes[index].conn;
                    let bytes = BytesMut::from(&random_bytes(&mut self.rng, 30)[..]);
                    let data = Notice::Data { conn, bytes };
                    self.to_sink.push_back(Input::Below(data));
                }
            }
            // 合乎格式而不合时宜的消息出现在朝手机的一条连接上。
            1..=3 => {
                let carried = self.some_pipe().and_then(|index| {
                    let pipe = &self.pipes[index];
                    pipe.channel.map(|channel| (pipe.conn, channel))
                });
                if let Some((conn, channel)) = carried {
                    let (id, body) = stray(&mut self.rng, channel);
                    let mut bytes = BytesMut::new();
                    wire::encode(channel, id, 0, &body, &mut bytes).expect("可以容纳");
                    let data = Notice::Data { conn, bytes };
                    self.to_sink.push_back(Input::Below(data));
                }
            }
            // 任意的字节出现在朝车机的一条连接上。
            4 => {
                let index = self.some_pipe().filter(|index| self.pipes[*index].car);
                if let Some(index) = index {
                    let conn = self.pipes[index].conn;
                    let bytes = BytesMut::from(&random_bytes(&mut self.rng, 30)[..]);
                    let data = Notice::Data { conn, bytes };
                    self.to_car.push_back(Input::Below(data));
                }
            }
            // 途中的字节丢失。
            5 | 6 => {
                if let Some(index) = self.some_pipe() {
                    match self.rng.below(2) {
                        0 => self.down(index, 64, true),
                        _ => self.up(index, 64, true),
                    };
                }
            }
            // 一条连接断开。
            7 => {
                if let Some(index) = self.some_pipe() {
                    let conn = self.pipes[index].conn;
                    self.sever(conn);
                }
            }
            // 另有一方连接到手机的某个端口：车机之外的来客，或不属于本协议的端口。
            8 => {
                let channel = pick(&mut self.rng, &Channel::ALL);
                let port = match self.rng.below(3) {
                    0 => 5000,
                    _ => self.medium().port(channel),
                };
                self.open(port, false);
            }
            // 会话要求停止：此后不再保留接收端的能力。
            9 => {
                self.forget();
                let stop = SinkRequest::Stop(EndReason::Requested);
                self.to_sink.push_back(Input::Above(stop));
            }
            // 会话下达任意的计划或内容。
            10 => {
                let request = match self.rng.below(4) {
                    0 => SinkRequest::Start(any_plan(&mut self.rng)),
                    1 => SinkRequest::Content(sets(pick(
                        &mut self.rng,
                        &[&SETS[..], &OTHER_SETS[..], &[]],
                    ))),
                    2 => {
                        let garbage = Bytes::from(random_bytes(&mut self.rng, 40));
                        SinkRequest::Content(frame(self.rng.below(2) == 0, garbage))
                    }
                    _ => SinkRequest::Content(frame(true, unit(0x41, 20))),
                };
                self.to_sink.push_back(Input::Above(request));
            }
            // 车机离开。
            _ => self.to_car.push_back(Input::Above(CarCommand::Leave)),
        }
        self.settle();
    }

    fn run(&mut self, steps: usize) {
        for step in 1..=steps {
            self.step = step;
            if self.mishap() {
                self.mischief();
                continue;
            }
            match self.rng.below(20) {
                0..=7 => self.exchange(),
                8..=12 => self.session(),
                13 | 14 => self.person(),
                15..=18 => {
                    let by = pick(&mut self.rng, &[1, 30, 200, 900]);
                    self.pass(Duration::from_millis(by));
                }
                _ => {
                    if core::mem::take(&mut self.gone) {
                        self.command(CarCommand::Arrive);
                    }
                }
            }
        }
    }

    /// 意外停止之后：车机离开并重新接入，会话按约定行事，直至车机收到画面。
    fn recover(&mut self) {
        self.step += 1;
        self.mischief = 0;
        self.command(CarCommand::Leave);
        // 此前遗留的连接各自断开，手机一侧告别之后的等待到期。
        let stale: Vec<ConnId> = self.pipes.iter().map(|pipe| pipe.conn).collect();
        for conn in stale {
            self.sever(conn);
        }
        self.settle();
        self.pass(Duration::from_secs(3));
        assert!(
            self.pipes.is_empty(),
            "{}：双方断开之后不应留有连接",
            self.which()
        );
        assert!(self.offered.is_none(), "{}", self.which());

        self.pictures = 0;
        self.gone = false;
        self.command(CarCommand::Arrive);
        for _ in 0..400 {
            self.exchange();
            self.session();
            self.exchange();
            self.pass(Duration::from_millis(20));
            if self.pictures > 0 {
                return;
            }
        }
        panic!("{}：车机重新接入之后没有收到画面", self.which());
    }
}

/// 向上层报告的能力合乎约定。
fn well_formed(offer: &SinkOffer, which: &str) {
    let video = offer.video.as_ref().expect("CarLife 的车机总有屏幕");
    assert_eq!(video.codecs, [Codec::H264], "{which}");
    assert!((1..=30).contains(&video.max_frame_rate), "{which}");
    assert!(!video.sizes.is_empty(), "{which}");
    for (index, size) in video.sizes.iter().enumerate() {
        assert!(size.width >= 16 && size.height >= 16, "{which}");
        assert!(
            !video.sizes[..index].contains(size),
            "{which}：各种大小各不相同"
        );
    }
    for lane in Lane::ALL {
        let formats = offer.audio.get(lane);
        assert!(formats.iter().all(|format| format.channels <= 2), "{which}");
    }
    assert!(offer.microphone.len() <= 1, "{which}");
    assert!(
        offer.inputs.touch && offer.inputs.keys && offer.inputs.rotary,
        "{which}"
    );
}

#[test]
fn whatever_goes_wrong_between_them_both_hold_together_and_the_car_can_come_again() {
    sweep(0..160, |seed| {
        let mut world = World::new(seed);
        world.run(1200);
        world.recover();
    });
}
