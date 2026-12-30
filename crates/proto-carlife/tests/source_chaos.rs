//! 扮演车机的会话状态机与虚拟手机由直接传递字节与数据报的链路相连，其间随机地发生各种意外：
//! 字节被丢弃或换成任意的内容，数据报丢失、重复或来自别处，连接无法建立或被断开，手机发来合乎格式而
//! 不合时宜的消息，会话与手机上的人做任意的事。两台状态机内部的条件始终成立，扮演车机的一侧的各项动作
//! 合乎约定；意外停止之后，手机重新接入即可投屏。

use std::collections::{BTreeSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_entropy::{Entropy, Random};
use box_model::audio::{Format, Lane, MicrophoneAudio, PerLane};
use box_model::capability::{MicrophoneAccepted, Plan, Sizes, SourceOffer, VideoPlan};
use box_model::display::Presence;
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::{Input as Entered, InputKinds, Key, Phase, Point, Ratio, Touch, Turn};
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::status::EndReason;
use box_model::video::{Codec, Size};
use box_sim::{sweep, Rng};
use box_types::datagram;
use box_types::stream::{ConnId, Notice, Request};
use box_types::{
    Either, Input, InputOf, Instant, Job, Machine, Output, OutputOf, Segments, Strict, Top,
};
use bytes::{Bytes, BytesMut};
use proto_carlife::beacon;
use proto_carlife::key::{self, Private};
use proto_carlife::message::{self, phone, Device, Encoder, Matched, Module, Pcm, Sound};
use proto_carlife::phone::{Manner, Phone};
use proto_carlife::sink::Medium;
use proto_carlife::source::{Settings, Source, LEAST_SIDE};
use proto_carlife::wire::{self, from_car, Channel, Decoder};

const SETS: [u8; 14] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE];
const BOXED: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
/// 虚拟手机的地址。
const PHONE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
/// 另一台主机的地址：其上没有手机在等待连接。
const ELSEWHERE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99));
/// 可向手机要求的画面的上限。
const LARGEST: Size = Size {
    width: 1920,
    height: 1080,
};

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

/// 由仿真的随机数给出的随机字节。
struct Drawn<'a>(&'a mut Rng);

impl Random for Drawn<'_> {
    fn fill(&mut self, out: &mut [u8]) {
        out.copy_from_slice(&self.0.bytes(out.len()));
    }
}

/// 转接盒一侧内容加密所用的私钥：生成一次，各个种子共用。
fn private() -> Private {
    static PRIVATE: OnceLock<Private> = OnceLock::new();
    let generate = || Private::generate(&mut Entropy::new([7; 32])).expect("私钥可以生成");
    PRIVATE.get_or_init(generate).clone()
}

fn unit(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, kind];
    data.extend((0..len).map(|offset| (offset % 250) as u8 + 1));
    data
}

/// 任意的计划：不一定取自内容源的能力。
fn any_plan(rng: &mut Rng) -> Plan {
    let format = |rng: &mut Rng| Format {
        sample_rate: pick(rng, &[8_000, 16_000, 44_100, 48_000]),
        channels: pick(rng, &[1, 2]),
    };
    let wanted = |rng: &mut Rng| (rng.below(4) > 0).then(|| format(rng));
    let (width, height) = pick(rng, &[(1280, 720), (800, 480), (1919, 719), (0, 0)]);
    Plan {
        video: (rng.below(8) > 0).then_some(VideoPlan {
            codec: Codec::H264,
            size: Size { width, height },
            frame_rate: pick(rng, &[0, 30, 60]),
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

/// 会话通常要求的画面的大小。
const USUAL: Size = Size {
    width: 1280,
    height: 720,
};

/// 取自内容源的能力的计划：画面的大小为 `size`，各路声音取其中的第一种格式。
fn plan_from(offer: &SourceOffer, size: Size) -> Plan {
    let video = offer.video.as_ref().expect("CarLife 的手机总有画面");
    let Sizes::Within(bounds) = &video.sizes else {
        panic!("画面的大小应当以范围给出");
    };
    assert!(bounds.includes(size));
    let first = |formats: &Vec<Format>| formats.first().copied();
    let microphone = match &offer.microphone {
        MicrophoneAccepted::Listed(formats) => formats.clone(),
        MicrophoneAccepted::SameAsSpeech => Vec::new(),
    };
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size,
            frame_rate: video.max_frame_rate,
        }),
        audio: PerLane {
            media: first(&offer.audio.media),
            guidance: first(&offer.audio.guidance),
            voice: first(&offer.audio.voice),
            call: first(&offer.audio.call),
        },
        microphone,
        inputs: offer.inputs,
    }
}

/// 向上层报告的能力合乎约定。
fn well_formed(offer: &SourceOffer, which: &str) {
    let video = offer.video.as_ref().expect("CarLife 的手机总有画面");
    assert_eq!(video.codecs, [Codec::H264], "{which}");
    assert_eq!(video.max_frame_rate, 30, "{which}");
    let Sizes::Within(bounds) = &video.sizes else {
        panic!("{which}：画面的大小应当以范围给出");
    };
    assert!(bounds.even, "{which}");
    assert!(bounds.smallest.width >= LEAST_SIDE && bounds.smallest.height >= LEAST_SIDE);
    assert_eq!(bounds.largest, LARGEST, "{which}");
    for lane in [Lane::Media, Lane::Guidance, Lane::Voice] {
        let formats = offer.audio.get(lane);
        assert!(!formats.is_empty(), "{which}");
        assert!(formats.iter().all(|format| format.channels <= 2), "{which}");
    }
    assert!(offer.audio.call.is_empty(), "{which}");
    assert!(
        offer.inputs.touch && offer.inputs.keys && offer.inputs.rotary,
        "{which}"
    );
}

/// 手机在 `channel` 上可能发出的一条消息：消息号与正文。格式大多合乎协议，时机与取值任意。
fn stray(rng: &mut Rng, channel: Channel) -> (u32, Vec<u8>) {
    match channel {
        Channel::Command => match rng.below(16) {
            0 | 1 => {
                let matched = Matched(rng.below(4) > 0);
                (phone::MATCH, matched.encode().to_vec())
            }
            2 => {
                let device = Device {
                    model: random_text(rng),
                    ..Device::default()
                };
                (phone::DEVICE, device.encode().to_vec())
            }
            3 => (phone::FEATURES_WANTED, Vec::new()),
            4 => (phone::PUBLIC_KEY_WANTED, Vec::new()),
            5 | 6 => {
                // 一段任意的文字，或一把确由转接盒的公钥加密的密钥：后者使转接盒一侧的加密生效，
                // 而虚拟手机并不知情。
                let text = match rng.below(2) {
                    0 => random_text(rng),
                    _ => {
                        let public = private().public_text().expect("公钥可以写出");
                        let sealed = key::exchange(&public, &mut Drawn(rng));
                        sealed.expect("公钥可以使用").1
                    }
                };
                (phone::KEY, message::with_text(&text).to_vec())
            }
            7 => (phone::CIPHER_READY, Vec::new()),
            8 | 9 => {
                let sizes = [(1280, 720), (1280, 720), (800, 480), (0, 0), (70_000, 720)];
                let (width, height) = pick(rng, &sizes);
                let told = Encoder {
                    width,
                    height,
                    frame_rate: pick(rng, &[0, 30, 300]),
                };
                (phone::ENCODER_READY, told.encode().to_vec())
            }
            10 => {
                let ids = [
                    phone::MICROPHONE_START,
                    phone::MICROPHONE_WAKE,
                    phone::MICROPHONE_END,
                ];
                (pick(rng, &ids), Vec::new())
            }
            11 => (phone::EXIT, Vec::new()),
            12 => (
                pick(rng, &[phone::FOREGROUND, phone::BACKGROUND]),
                Vec::new(),
            ),
            13 => {
                let module = Module {
                    module: rng.below(9) as u32,
                    status: rng.below(4) as u32,
                };
                (phone::MODULES, Module::encode_list(&[module]).to_vec())
            }
            _ => (0x0001_0000 | rng.below(0x80) as u32, random_bytes(rng, 40)),
        },
        Channel::Video => match rng.below(5) {
            0 => (phone::HEARTBEAT, Vec::new()),
            1 => (phone::PICTURE, random_bytes(rng, 60)),
            2 => (phone::PICTURE, SETS.to_vec()),
            3 => (phone::PICTURE, [&SETS[..], &unit(0x65, 40)].concat()),
            _ => (phone::PICTURE, unit(pick(rng, &[0x65, 0x41]), 40)),
        },
        Channel::Media | Channel::Guidance | Channel::Voice => {
            let ids = Sound::on(channel).expect("该通道承载声音");
            match rng.below(6) {
                0 | 1 => {
                    let format = Pcm {
                        sample_rate: pick(rng, &[0, 16_000, 48_000, 4_000_000_000]),
                        channels: pick(rng, &[0, 1, 2, 300]),
                        bits: 16,
                    };
                    (ids.start, format.encode().to_vec())
                }
                // 声明格式的消息长于车机为它准备的缓冲。
                2 => (ids.start, vec![0x08; 200]),
                3 => {
                    let most = pick(rng, &[700, 700, 120_000]);
                    (ids.data, random_bytes(rng, most))
                }
                4 => (ids.stop, Vec::new()),
                _ => (ids.stop, random_bytes(rng, 8)),
            }
        }
        Channel::Touch => {
            let id = 0x0006_0000 | rng.below(16) as u32;
            (id, random_bytes(rng, 40))
        }
    }
}

/// 两台状态机之间的一条连接。两端使用同一个编号。
struct Pipe {
    conn: ConnId,
    channel: Channel,
    /// 手机一侧的一端仍然打开。
    phone: bool,
    /// 核对转接盒一侧发出的字节是否为完整的消息。其间丢弃过字节之后不再核对。
    decoder: Option<Decoder>,
}

/// 由随机数驱动的一次经过。
struct World {
    source: Strict<Source>,
    phone: Strict<Phone>,
    medium: Medium,
    to_source: VecDeque<InputOf<Source>>,
    to_phone: VecDeque<InputOf<Phone>>,
    rng: Rng,
    now: Instant,
    next: u32,
    pipes: Vec<Pipe>,
    /// 已断开而转接盒一侧尚未得知的各条连接：其间它仍可能要求关闭它们。
    closing: Vec<ConnId>,
    /// 已断开而手机一侧尚未得知的各条连接：其间它同样可能要求关闭它们。
    unaware: Vec<ConnId>,
    /// 虚拟手机输出的画面的大小：它不按转接盒报告的显示区域输出时，是它固定输出的大小。
    shows: Size,
    /// 手机正在其上等待连接的各个端口。
    listening: BTreeSet<u16>,
    /// 转接盒正在数据报端口上等待。
    bound: bool,
    /// 每一千步之中发生意外的步数。
    mischief: u64,
    /// 已向上层报告能力，此后尚未结束：最近一次报告的能力。
    offered: Option<SourceOffer>,
    /// 会话已按内容源的能力下达计划。
    planned: bool,
    /// 虚拟手机已得知计划，此后连接尚未断开。
    told: bool,
    /// 虚拟手机被要求离开，尚未被要求再次接入。
    left: bool,
    /// 上层收到的画面帧数。
    pictures: usize,
    seed: u64,
    step: usize,
}

impl World {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let medium = pick(&mut rng, &[Medium::Network, Medium::Multiplexed]);
        let settings = Settings {
            medium,
            contacts: rng.below(2) == 0,
            encrypts: rng.below(2) == 0,
            ..Settings::new(LARGEST)
        };
        let fixed = (rng.below(6) == 0).then_some(Size {
            width: 800,
            height: 480,
        });
        let manner = Manner {
            medium,
            size: fixed,
            lane: pick(&mut rng, &[Lane::Media, Lane::Guidance, Lane::Voice]),
            repeats: rng.below(2) == 0,
            seed: [seed as u8; 32],
            ..Manner::default()
        };
        let mischief = pick(&mut rng, &[0, 3, 30, 200]);
        let mut world = World {
            source: Strict::new(Source::new(settings, Some(private()))),
            phone: Strict::new(Phone::new(BOXED, manner)),
            medium,
            to_source: VecDeque::new(),
            to_phone: VecDeque::new(),
            rng,
            now: Instant::ORIGIN,
            next: 0,
            pipes: Vec::new(),
            closing: Vec::new(),
            unaware: Vec::new(),
            shows: fixed.unwrap_or(USUAL),
            listening: BTreeSet::new(),
            bound: false,
            mischief,
            offered: None,
            planned: false,
            told: false,
            left: true,
            pictures: 0,
            seed,
            step: 0,
        };
        world.settle();
        assert!(world.bound, "转接盒自构造起在数据报端口上等待");
        world
    }

    fn which(&self) -> String {
        format!("种子 {} 第 {} 步", self.seed, self.step)
    }

    /// 取尽两台状态机的各项动作并交付由此而来的各项输入，直至双方均无事可做。
    fn settle(&mut self) {
        let mut rounds = 0;
        loop {
            while let Some(output) = self.source.poll_output(self.now) {
                self.source_did(output);
            }
            while let Some(output) = self.phone.poll_output(self.now) {
                self.phone_did(output);
            }
            if let Some(input) = self.to_source.pop_front() {
                if let Input::Below(Either::Left(Notice::Closed { conn })) = &input {
                    self.closing.retain(|closing| closing != conn);
                }
                self.source.handle(self.now, input);
            } else if let Some(input) = self.to_phone.pop_front() {
                if let Input::Below(Either::Left(Notice::Closed { conn })) = &input {
                    self.unaware.retain(|unaware| unaware != conn);
                }
                self.phone.handle(self.now, input);
            } else {
                break;
            }
            rounds += 1;
            assert!(rounds < 10_000, "{}：双方的往来没有终止", self.which());
        }
    }

    /// 本次投屏已经结束：会话不再保留内容源的能力。
    fn forget(&mut self) {
        self.offered = None;
        self.planned = false;
    }

    fn source_did(&mut self, output: OutputOf<Source>) {
        let which = self.which();
        match output {
            Output::Above(SourceNotice::Offer(offer)) => {
                assert!(self.offered.is_none(), "{which}：一次连接只报告一次能力");
                well_formed(&offer, &which);
                self.offered = Some(offer);
                self.planned = false;
            }
            Output::Above(SourceNotice::Ended(_)) => {
                assert!(
                    self.offered.is_some(),
                    "{which}：没有报告过能力，却报告结束"
                );
                self.forget();
            }
            Output::Above(SourceNotice::Content(content)) => {
                assert!(
                    self.offered.is_some(),
                    "{which}：没有报告过能力，却报告内容"
                );
                if let Content::Video(frame) = content {
                    assert!(!frame.data.is_empty(), "{which}：报告的画面不应为空");
                    self.pictures += 1;
                }
            }
            Output::Above(SourceNotice::Liveness(_)) => {}
            // 交出的计算的结果排在此前已有的各项输入之后送回。
            Output::Job(job) => self.to_source.push_back(Input::Done(job.run())),
            Output::Below(Either::Left(Request::Connect { request, to })) => {
                assert!(
                    Channel::ALL
                        .into_iter()
                        .any(|channel| self.medium.port(channel) == to.port()),
                    "{which}：连接的应当是该介质上的端口"
                );
                // 该地址上没有手机在等待，或意外之一：连接无法建立。
                let waiting = to.ip() == PHONE && self.listening.contains(&to.port());
                if !waiting || (self.mishap() && self.rng.below(4) == 0) {
                    let failed = Notice::ConnectFailed { request };
                    let failed = Input::Below(Either::Left(failed));
                    return self.to_source.push_back(failed);
                }
                self.next += 1;
                let conn = ConnId(self.next);
                let channel = self.medium.channel(to.port()).expect("是该介质上的端口");
                self.pipes.push(Pipe {
                    conn,
                    channel,
                    phone: true,
                    decoder: Some(Decoder::new(channel, 8 << 20)),
                });
                let accepted = Notice::Accepted {
                    port: to.port(),
                    conn,
                    from: SocketAddr::new(BOXED, 40_000),
                };
                self.to_phone
                    .push_back(Input::Below(Either::Left(accepted)));
                let connected = Notice::Connected { request, conn };
                self.to_source
                    .push_back(Input::Below(Either::Left(connected)));
            }
            Output::Below(Either::Left(Request::Close { conn })) => {
                let index = self.pipes.iter().position(|pipe| pipe.conn == conn);
                match index {
                    Some(index) => {
                        if self.pipes.remove(index).phone {
                            self.tell_phone(conn);
                        }
                    }
                    None => assert!(
                        self.closing.contains(&conn),
                        "{which}：关闭的不是打开的连接"
                    ),
                }
            }
            Output::Below(Either::Right(datagram::Request::Bind { port })) => {
                assert_eq!(port, beacon::PORT, "{which}");
                assert!(!self.bound, "{which}：数据报端口只绑定一次");
                self.bound = true;
            }
            Output::Below(other) => panic!("{which}：扮演车机的一侧不应要求 {other:?}"),
        }
    }

    fn phone_did(&mut self, output: OutputOf<Phone>) {
        let which = self.which();
        match output {
            Output::Above(PhoneEvent::Planned { .. }) => self.told = true,
            Output::Above(PhoneEvent::Stopped | PhoneEvent::Gone) => self.told = false,
            Output::Above(_) => {}
            Output::Below(Either::Left(Request::Listen { port })) => {
                assert!(self.listening.insert(port), "{which}：端口不重复监听");
            }
            Output::Below(Either::Left(Request::Unlisten { port })) => {
                assert!(
                    self.listening.remove(&port),
                    "{which}：停止监听的须是监听中的端口"
                );
            }
            Output::Below(Either::Left(Request::Close { conn })) => {
                // 手机一侧关闭：转接盒一侧随即得知。
                match self.pipes.iter_mut().find(|pipe| pipe.conn == conn) {
                    Some(pipe) => {
                        pipe.phone = false;
                        self.sever(conn);
                    }
                    None => assert!(
                        self.unaware.contains(&conn),
                        "{which}：虚拟手机关闭的不是打开的连接"
                    ),
                }
            }
            Output::Below(Either::Right(datagram::Request::Send { port, to, payload })) => {
                assert_eq!(to, SocketAddr::new(BOXED, beacon::PORT), "{which}");
                // 意外之一：数据报丢失，或重复到达。
                let copies = match self.mishap() {
                    true => pick(&mut self.rng, &[0, 2]),
                    false => 1,
                };
                for _ in 0..copies {
                    self.call(SocketAddr::new(PHONE, port), &payload);
                }
            }
            Output::Below(Either::Right(
                datagram::Request::Bind { .. } | datagram::Request::Unbind { .. },
            )) => {}
            Output::Below(other) => panic!("{which}：虚拟手机不应要求 {other:?}"),
        }
    }

    /// 来自 `from` 的一个数据报到达转接盒等待的端口。
    fn call(&mut self, from: SocketAddr, payload: &[u8]) {
        let received = datagram::Notice::Received {
            port: beacon::PORT,
            from,
            payload: BytesMut::from(payload),
        };
        self.to_source
            .push_back(Input::Below(Either::Right(received)));
    }

    /// 手机一侧得知连接 `conn` 已断开。
    fn tell_phone(&mut self, conn: ConnId) {
        self.unaware.push(conn);
        let closed = Notice::Closed { conn };
        self.to_phone.push_back(Input::Below(Either::Left(closed)));
    }

    /// 连接 `conn` 断开：仍持有它的各端各得知一次。
    fn sever(&mut self, conn: ConnId) {
        let Some(index) = self.pipes.iter().position(|pipe| pipe.conn == conn) else {
            return;
        };
        if self.pipes.remove(index).phone {
            self.tell_phone(conn);
        }
        self.closing.push(conn);
        let closed = Notice::Closed { conn };
        self.to_source.push_back(Input::Below(Either::Left(closed)));
    }

    /// 本步是否发生意外。
    fn mishap(&mut self) -> bool {
        self.rng.below(1000) < self.mischief
    }

    fn some_pipe(&mut self) -> Option<usize> {
        let count = self.pipes.len() as u64;
        (count > 0).then(|| self.rng.below(count) as usize)
    }

    /// 转接盒一侧在第 `index` 条连接上待发送的字节送往手机：至多 `budget` 字节。返回送出的字节数。
    fn down(&mut self, index: usize, budget: usize, lose: bool) -> usize {
        let conn = self.pipes[index].conn;
        let mut out = Segments::new();
        let lane = Either::Left(conn);
        self.source
            .poll_transmit(self.now, lane, budget, &mut out, &mut Top);
        let which = self.which();
        let pipe = &mut self.pipes[index];
        let bytes = BytesMut::from(&out.parts().concat()[..]);
        if lose {
            pipe.decoder = None;
        } else if let Some(decoder) = pipe.decoder.as_mut() {
            // 包头不加密：不论内容加密是否生效，发出的均是完整的、由车机发出的、属于该通道的消息。
            decoder.push(bytes.clone());
            while let Some(message) = decoder.poll().expect("长度在上限之内") {
                assert_eq!(Channel::of(message.id), Some(pipe.channel), "{which}");
                assert!(from_car(message.id), "{which}");
            }
        }
        if pipe.phone && !lose && !bytes.is_empty() {
            let data = Notice::Data { conn, bytes };
            self.to_phone.push_back(Input::Below(Either::Left(data)));
        }
        self.settle();
        out.bytes()
    }

    /// 手机一侧在第 `index` 条连接上待发送的字节送往转接盒。返回送出的字节数。
    fn up(&mut self, index: usize, budget: usize, lose: bool) -> usize {
        let conn = self.pipes[index].conn;
        let mut out = Segments::new();
        let lane = Either::Left(conn);
        self.phone
            .poll_transmit(self.now, lane, budget, &mut out, &mut Top);
        if !lose && !out.is_empty() {
            let bytes = BytesMut::from(&out.parts().concat()[..]);
            let data = Notice::Data { conn, bytes };
            self.to_source.push_back(Input::Below(Either::Left(data)));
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
            let wakes = [self.source.next_wake(), self.phone.next_wake()];
            let wake = wakes.into_iter().flatten().min();
            let Some(wake) = wake.filter(|wake| *wake <= until) else {
                break;
            };
            self.now = self.now.max(wake);
            self.to_source.push_back(Input::Tick);
            self.to_phone.push_back(Input::Tick);
            self.settle();
            ticks += 1;
            assert!(ticks < 10_000, "{}：唤醒的时刻没有向后推移", self.which());
        }
        self.now = until;
    }

    fn request(&mut self, request: SourceRequest) {
        self.to_source.push_back(Input::Above(request));
        self.settle();
    }

    fn command(&mut self, command: PhoneCommand) {
        self.to_phone.push_back(Input::Above(command));
        self.settle();
    }

    /// 一项任意的回馈。
    fn feedback(&mut self) -> Feedback {
        let rng = &mut self.rng;
        match rng.below(10) {
            0..=3 => Feedback::Input(Entered::Touch(Touch {
                pointer: rng.below(4) as u8,
                phase: pick(
                    rng,
                    &[Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled],
                ),
                point: Point {
                    x: Ratio(rng.below(65_536) as u16),
                    y: Ratio(rng.below(65_536) as u16),
                },
            })),
            4 => Feedback::Input(Entered::Key {
                key: pick(rng, &[Key::Home, Key::Back, Key::Play, Key::Menu]),
                pressed: rng.below(2) == 0,
            }),
            5 => Feedback::Input(Entered::Rotary(pick(
                rng,
                &[Turn::Clockwise, Turn::CounterClockwise],
            ))),
            6 => Feedback::Presence(pick(rng, &[Presence::Hidden, Presence::Shown])),
            7 => Feedback::KeyframeNeeded,
            8 => Feedback::AudioOutput {
                lane: pick(rng, &Lane::ALL),
                available: rng.below(2) == 0,
            },
            _ => Feedback::Microphone(MicrophoneAudio {
                data: Bytes::from(random_bytes(rng, 640)),
                received: Instant::ORIGIN,
            }),
        }
    }

    /// 会话按约定行事：得知能力之后下达计划，其中画面的大小为 `size`；此后转来车机的回馈。
    fn session(&mut self, size: Size) {
        let Some(offer) = self.offered.clone() else {
            return;
        };
        if !self.planned {
            self.planned = true;
            return self.request(SourceRequest::Start(plan_from(&offer, size)));
        }
        let feedback = self.feedback();
        self.request(SourceRequest::Feedback(feedback));
    }

    /// 手机上的人做一件事。
    fn person(&mut self) {
        let command = match self.rng.below(10) {
            0 => PhoneCommand::Configure(SETS.to_vec()),
            1..=4 => {
                let keyframe = self.rng.below(5) == 0;
                let kind = if keyframe { 0x65 } else { 0x41 };
                let length = self.rng.below(3000) as usize + 1;
                PhoneCommand::Picture {
                    keyframe,
                    data: unit(kind, length),
                }
            }
            5 => PhoneCommand::SoundStart,
            6 => PhoneCommand::Sound(random_bytes(&mut self.rng, 4_000)),
            7 => PhoneCommand::SoundStop,
            8 => PhoneCommand::Listen(self.rng.below(2) == 0),
            _ => PhoneCommand::Quiet(30),
        };
        self.command(command);
    }

    /// 一件意外。
    fn mischief(&mut self) {
        match self.rng.below(12) {
            // 任意的字节出现在朝转接盒的一条连接上。
            0 => {
                if let Some(index) = self.some_pipe() {
                    let conn = self.pipes[index].conn;
                    let bytes = BytesMut::from(&random_bytes(&mut self.rng, 30)[..]);
                    let data = Notice::Data { conn, bytes };
                    self.to_source.push_back(Input::Below(Either::Left(data)));
                }
            }
            // 合乎格式而不合时宜的消息出现在朝转接盒的一条连接上。
            1..=3 => {
                if let Some(index) = self.some_pipe() {
                    let (conn, channel) = (self.pipes[index].conn, self.pipes[index].channel);
                    let (id, body) = stray(&mut self.rng, channel);
                    let mut bytes = BytesMut::new();
                    wire::encode(channel, id, 0, &body, &mut bytes).expect("可以容纳");
                    let data = Notice::Data { conn, bytes };
                    self.to_source.push_back(Input::Below(Either::Left(data)));
                }
            }
            // 任意的字节出现在朝手机的一条连接上。
            4 => {
                let index = self.some_pipe().filter(|index| self.pipes[*index].phone);
                if let Some(index) = index {
                    let conn = self.pipes[index].conn;
                    let bytes = BytesMut::from(&random_bytes(&mut self.rng, 30)[..]);
                    let data = Notice::Data { conn, bytes };
                    self.to_phone.push_back(Input::Below(Either::Left(data)));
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
            // 另一台主机发来数据报：其上没有手机在等待连接。或手机的数据报再次到达。
            8 => {
                let from = pick(&mut self.rng, &[ELSEWHERE, PHONE]);
                self.call(SocketAddr::new(from, beacon::LOCAL), &beacon::PAYLOAD);
            }
            // 会话要求停止：此后不再保留内容源的能力。
            9 => {
                self.forget();
                let stop = SourceRequest::Stop(EndReason::Requested);
                self.to_source.push_back(Input::Above(stop));
            }
            // 会话下达任意的计划或回馈，不论此刻有没有手机接入。
            10 => {
                let request = match self.rng.below(2) {
                    0 => SourceRequest::Start(any_plan(&mut self.rng)),
                    _ => SourceRequest::Feedback(self.feedback()),
                };
                self.to_source.push_back(Input::Above(request));
            }
            // 手机离开。
            _ => {
                self.left = true;
                self.to_phone.push_back(Input::Above(PhoneCommand::Leave));
            }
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
                // 虚拟手机只输出固定的大小时，它答复的与计划不同：本次投屏以协商失败结束。
                8..=11 => self.session(USUAL),
                12..=14 => self.person(),
                15..=18 => {
                    let by = pick(&mut self.rng, &[1, 30, 200, 900]);
                    self.pass(Duration::from_millis(by));
                }
                _ => {
                    if core::mem::take(&mut self.left) {
                        self.command(PhoneCommand::Join);
                    }
                }
            }
        }
    }

    /// 意外停止之后：手机离开并重新接入，会话按约定行事，计划中的画面取手机输出的大小；
    /// 手机在得知计划之后送出画面，直至上层收到画面。
    fn recover(&mut self) {
        self.step += 1;
        self.mischief = 0;
        self.command(PhoneCommand::Leave);
        self.exchange();
        // 此前遗留的连接各自断开。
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
        assert!(self.listening.is_empty(), "{}", self.which());

        self.pictures = 0;
        self.told = false;
        self.command(PhoneCommand::Join);
        for _ in 0..400 {
            self.exchange();
            self.session(self.shows);
            self.exchange();
            if self.told {
                self.command(PhoneCommand::Configure(SETS.to_vec()));
                self.command(PhoneCommand::Picture {
                    keyframe: true,
                    data: unit(0x65, 200),
                });
            }
            self.pass(Duration::from_millis(20));
            if self.pictures > 0 {
                return;
            }
        }
        panic!("{}：手机重新接入之后上层没有收到画面", self.which());
    }
}

#[test]
fn whatever_goes_wrong_between_them_both_hold_together_and_the_phone_can_come_again() {
    sweep(0..160, |seed| {
        let mut world = World::new(seed);
        world.run(1200);
        world.recover();
    });
}
