//! 各个用例文件共用的部分：现生成的身份、握手的往来、记录的加密与解密，以及驱动状态机的几种器材。
#![allow(dead_code)]

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use box_model::audio::PerLane;
use box_model::capability::{Plan, VideoPlan};
use box_model::endpoint::{Content, Feedback, SourceNotice, SourceRequest};
use box_model::input::InputKinds;
use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::{Codec, Size};
use box_types::machine::{LaneOf, NoticeOf, RequestOf, Supply};
use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::{Input, InputOf, Instant, Job, Machine, Output, Segments, Strict, Top};
use bytes::BytesMut;
use proto_androidauto::message::{
    self, control, media, sensing, stream, AudioConfig, Choice, Config, Offer, Open, Screen,
    Service, Services, Start, Status, Unit, Version, Wanted, RATE_THIRTY,
};
use proto_androidauto::phone::{self, Phone};
use proto_androidauto::secure::forged::Forged;
use proto_androidauto::secure::record::{Opening, Rejected, Sealing, TAG};
use proto_androidauto::secure::{Identity, Keys, Outcome, Session, Suite, Work, Worked};
use proto_androidauto::source::{self, channel, Source, Task, MEDIA, SPEECH};
use proto_androidauto::tunnel::Tunnel;
use proto_androidauto::wire::{Message, CONTROL};

/// 车机一侧的身份：由固定的种子现生成，各条用例共用。私钥是 2048 位，与实际出示的证书相同。
pub fn car_forged() -> &'static Forged {
    static FORGED: OnceLock<Forged> = OnceLock::new();
    FORGED.get_or_init(|| Forged::new([0xC0; 32], 2048, "castlink car").expect("生成身份"))
}

/// 手机一侧的身份，私钥同样是 2048 位。
pub fn phone_forged() -> &'static Forged {
    static FORGED: OnceLock<Forged> = OnceLock::new();
    FORGED.get_or_init(|| Forged::new([0xA0; 32], 2048, "castlink phone").expect("生成身份"))
}

/// 不以握手为题的用例所用的身份：私钥是可用的最短的 1024 位，生成与签名均快得多。
fn light(slot: &'static OnceLock<Identity>, seed: u8, organization: &str) -> Identity {
    let forge = || {
        let forged = Forged::new([seed; 32], 1024, organization).expect("生成身份");
        forged.identity().expect("身份可用")
    };
    slot.get_or_init(forge).clone()
}

/// 车机一侧的身份。
pub fn car_identity() -> Identity {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    light(&IDENTITY, 0xC1, "castlink car")
}

/// 手机一侧的身份。
pub fn phone_identity() -> Identity {
    static IDENTITY: OnceLock<Identity> = OnceLock::new();
    light(&IDENTITY, 0xA1, "castlink phone")
}

/// 第 `index` 步所用的种子。
pub fn seed(index: u8) -> [u8; 32] {
    [index; 32]
}

/// 握手中的一方进行到何处。
pub enum End {
    Going(Box<Session>),
    Done(Box<Keys>),
    Failed(String),
}

impl End {
    pub fn of(worked: Worked) -> (End, Vec<u8>) {
        let end = match worked.outcome {
            Outcome::Pending(session) => End::Going(session),
            Outcome::Established(keys) => End::Done(keys),
            Outcome::Failed(why) => End::Failed(why),
        };
        (end, worked.outgoing)
    }

    pub fn keys(self) -> Box<Keys> {
        match self {
            End::Done(keys) => keys,
            End::Going(_) => panic!("握手尚未完成"),
            End::Failed(why) => panic!("握手失败：{why}"),
        }
    }
}

/// 车机与手机两侧均由本 crate 握手。返回双方进行到何处，以及依次往来的各段字节（车机发出的在前）。
pub fn shake(car: &[Suite], phone: &[Suite], seeds: u8) -> (End, End, Vec<Vec<u8>>) {
    shake_as((car_identity(), car), (phone_identity(), phone), seeds)
}

/// 同 [`shake`]，双方各自出示给出的身份。
pub fn shake_as(
    (car_identity, car): (Identity, &[Suite]),
    (phone_identity, phone): (Identity, &[Suite]),
    seeds: u8,
) -> (End, End, Vec<Vec<u8>>) {
    let mut next = (seeds..).map(seed);
    let mut seed = || next.next().expect("种子");
    let mut exchanged = Vec::new();
    let (mut car_end, mut bytes) = End::of(Work::begin(seed(), car_identity, car).run());
    let mut phone_end = None;
    loop {
        exchanged.push(bytes.clone());
        let work = match phone_end.take() {
            None => Work::accept(seed(), phone_identity.clone(), phone, bytes),
            Some(End::Going(session)) => Work::advance(seed(), session, bytes),
            Some(end) => return (car_end, end, exchanged),
        };
        let (end, reply) = End::of(work.run());
        exchanged.push(reply.clone());
        let finished = !matches!(end, End::Going(_));
        phone_end = Some(end);
        let End::Going(session) = car_end else {
            return (car_end, phone_end.expect("已有"), exchanged);
        };
        (car_end, bytes) = End::of(Work::advance(seed(), session, reply).run());
        if finished || !matches!(car_end, End::Going(_)) {
            return (car_end, phone_end.expect("已有"), exchanged);
        }
    }
}

/// 握手完成之后双方的密钥：车机的在前。
pub fn keys(car: &[Suite], phone: &[Suite]) -> (Box<Keys>, Box<Keys>) {
    let (car, phone, _) = shake(car, phone, 1);
    (car.keys(), phone.keys())
}

/// 把 `plain` 加密为一条记录。
pub fn sealed(sealing: &mut Sealing, plain: &[u8]) -> Vec<u8> {
    let before = sealing.before();
    let mut record = vec![0; before + plain.len() + TAG];
    record[before..before + plain.len()].copy_from_slice(plain);
    sealing.seal(&mut record).expect("可以加密");
    record
}

/// 解开一条记录，返回其中的明文。
pub fn opened(opening: &mut Opening, record: &[u8]) -> Result<Vec<u8>, Rejected> {
    let mut record = record.to_vec();
    let range = opening.open(&mut record)?;
    Ok(record[range].to_vec())
}

/// 转接盒一侧的设定：监听，报告车辆行驶期间的各项限制。
pub fn settings() -> source::Settings {
    source::Settings {
        seed: [0x51; 32],
        identity: car_identity(),
        suites: Vec::new(),
        name: String::from("转接盒"),
        unit: Unit::default(),
        width_mm: 0,
        right_hand_drive: false,
        parked: false,
        dial: None,
    }
}

/// 虚拟手机的设定：`boxed` 是转接盒的地址。
pub fn phone_settings(boxed: IpAddr) -> phone::Settings {
    phone::Settings {
        seed: [0x52; 32],
        identity: phone_identity(),
        suites: Vec::new(),
        name: String::from("虚拟手机"),
        to: SocketAddr::new(boxed, source::PORT),
    }
}

/// 用例中转接盒的地址。
pub const BOXED: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

/// 场景中的计划：1280×720、每秒 30 帧，媒体与播报两路声音，麦克风，三种输入。
pub fn plan() -> Plan {
    Plan {
        video: Some(VideoPlan {
            codec: Codec::H264,
            size: Size {
                width: 1280,
                height: 720,
            },
            frame_rate: 30,
        }),
        audio: PerLane {
            media: Some(MEDIA),
            guidance: Some(SPEECH),
            voice: None,
            call: None,
        },
        microphone: vec![SPEECH],
        inputs: InputKinds {
            touch: true,
            keys: true,
            rotary: true,
        },
    }
}

/// 转接盒按 [`plan`] 答复的各项服务中与虚拟手机有关的内容，由用例扮演转接盒时给出。
pub fn services() -> Services {
    let audio = |rate, channels| AudioConfig {
        rate,
        bits: 16,
        channels,
    };
    let video = message::VideoConfig {
        tier: 2,
        rate: RATE_THIRTY,
        margin_width: 0,
        margin_height: 0,
        density: 210,
    };
    let offers = [
        (channel::VIDEO, Offer::Video(vec![video])),
        (
            channel::MEDIA,
            Offer::Audio {
                stream: stream::MEDIA,
                formats: vec![audio(48_000, 2)],
            },
        ),
        (
            channel::GUIDANCE,
            Offer::Audio {
                stream: stream::GUIDANCE,
                formats: vec![audio(16_000, 1)],
            },
        ),
        (
            channel::INPUT,
            Offer::Input {
                keys: vec![3, 4],
                screen: Some(Screen {
                    width: 1280,
                    height: 720,
                }),
            },
        ),
        (
            channel::SENSORS,
            Offer::Sensors(vec![sensing::DRIVING, sensing::NIGHT]),
        ),
        (channel::MICROPHONE, Offer::Microphone(audio(16_000, 1))),
    ];
    Services {
        services: offers
            .into_iter()
            .map(|(channel, offer)| Service { channel, offer })
            .collect(),
        unit: Unit::default(),
        right_hand_drive: false,
        name: String::from("转接盒"),
    }
}

/// 一段画面数据：8 字节的时间戳，其后是一个首字节为 `kind` 的单元。
pub fn picture(kind: u8, len: usize) -> Vec<u8> {
    let mut data = vec![0; 8];
    data.extend([0, 0, 0, 1, kind]);
    data.extend((0..len).map(|index| index as u8));
    data
}

/// 手机答复的版本。
pub fn version() -> Version {
    Version { major: 1, minor: 7 }
}

/// 一段时间之内唤醒次数的上限：各条用例经过的时间至多数十秒，正常的唤醒远少于此。
const MOST_TURNS: u32 = 100_000;

/// 直接驱动的一台状态机：用例扮演连接的另一端，逐条消息往来。
pub struct Driven<M: Machine<Down = Streams, Job = Task> = Source> {
    pub machine: Strict<M>,
    pub now: Instant,
    pub conn: ConnId,
    /// 用例一侧的连接。
    pub peer: Tunnel,
    /// 状态机向上层的报告，依先后。
    pub notices: Vec<NoticeOf<M::Up>>,
    /// 状态机向下层提出的要求，依先后。
    pub asked: Vec<Request>,
    /// 用例一侧收到的消息，依先后。
    pub heard: Vec<Message>,
    /// 交出而尚未执行的计算。
    pub jobs: VecDeque<Task>,
    /// 为真时交出的计算留待用例执行（[`Driven::work`]）。
    pub held: bool,
    seeds: u8,
}

impl<M> Driven<M>
where
    M: Machine<Down = Streams, Job = Task>,
    Top: Supply<LaneOf<M::Up>>,
{
    fn around(machine: M) -> Driven<M> {
        let mut driven = Driven {
            machine: Strict::new(machine),
            now: Instant::ORIGIN,
            conn: ConnId(0),
            peer: Tunnel::new(),
            notices: Vec::new(),
            asked: Vec::new(),
            heard: Vec::new(),
            jobs: VecDeque::new(),
            held: false,
            seeds: 100,
        };
        driven.pump();
        driven
    }

    /// 取尽状态机的各项动作。返回是否有所得。
    fn drain(&mut self) -> bool {
        let mut progressed = false;
        while let Some(output) = self.machine.poll_output(self.now) {
            progressed = true;
            match output {
                Output::Below(request) => self.asked.push(request),
                Output::Above(notice) => self.notices.push(notice),
                Output::Job(job) => self.jobs.push_back(job),
            }
        }
        progressed
    }

    /// 取尽状态机的各项动作与待发送的字节，执行交出的计算，直至不再有所得。
    pub fn pump(&mut self) {
        loop {
            self.drain();
            let mut out = Segments::new();
            self.machine
                .poll_transmit(self.now, self.conn, usize::MAX, &mut out, &mut Top);
            for part in out.parts() {
                self.peer.push(BytesMut::from(&part[..]));
            }
            while let Some(message) = self.peer.receive().expect("状态机发出的帧合乎规则")
            {
                self.heard.push(message);
            }
            // 交付下一项输入之前，各项动作须已取尽。
            if self.drain() || !out.is_empty() {
                continue;
            }
            if self.held {
                return;
            }
            let Some(job) = self.jobs.pop_front() else {
                return;
            };
            self.machine.handle(self.now, Input::Done(job.run()));
        }
    }

    /// 执行一项留待用例执行的计算。
    pub fn work(&mut self) {
        let job = self.jobs.pop_front().expect("有交出的计算");
        self.machine.handle(self.now, Input::Done(job.run()));
        self.pump();
    }

    pub fn below(&mut self, notice: Notice) {
        self.machine.handle(self.now, Input::Below(notice));
        self.pump();
    }

    pub fn above(&mut self, request: RequestOf<M::Up>) {
        self.machine.handle(self.now, Input::Above(request));
        self.pump();
    }

    /// 连接的另一端关闭连接。
    pub fn hang_up(&mut self) {
        self.below(Notice::Closed { conn: self.conn });
    }

    /// 把用例一侧待发送的字节交给状态机。
    pub fn deliver(&mut self) {
        let mut out = Segments::new();
        self.peer.transmit(usize::MAX, &mut out);
        for part in out.parts() {
            let bytes = BytesMut::from(&part[..]);
            self.below(Notice::Data {
                conn: self.conn,
                bytes,
            });
        }
    }

    /// 连接上到达一段任意的字节。
    pub fn raw(&mut self, bytes: &[u8]) {
        self.below(Notice::Data {
            conn: self.conn,
            bytes: BytesMut::from(bytes),
        });
    }

    /// 用例一侧发出一条消息：握手完成之后加密。
    pub fn say(&mut self, channel: u8, id: u16, body: &[u8]) {
        self.peer.send(channel, false, id, &[body]);
        self.deliver();
    }

    /// 用例一侧发出一条属于各通道共有的一类的消息。
    pub fn say_shared(&mut self, channel: u8, id: u16, body: &[u8]) {
        self.peer.send(channel, true, id, &[body]);
        self.deliver();
    }

    /// 用例一侧发出一条不加密的消息。
    pub fn say_plain(&mut self, channel: u8, id: u16, body: &[u8]) {
        self.peer.send_plain(channel, id, &[body]);
        self.deliver();
    }

    /// 用例一侧至此收到的消息，取走。
    pub fn hear(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.heard)
    }

    /// 用例一侧至此收到的消息中，通道 `channel` 上消息号为 `id` 的各条的正文，取走全部消息。
    pub fn heard_on(&mut self, channel: u8, id: u16) -> Vec<Vec<u8>> {
        let on = |message: &Message| message.channel == channel && message.id == id;
        let bodies = self.heard.iter().filter(|message| on(message));
        let bodies = bodies.map(|message| message.body.to_vec()).collect();
        self.heard.clear();
        bodies
    }

    /// 状态机至此的报告，取走。
    pub fn reported(&mut self) -> Vec<NoticeOf<M::Up>> {
        std::mem::take(&mut self.notices)
    }

    /// 状态机至此向下层提出的要求，取走。
    pub fn requested(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.asked)
    }

    /// 状态机是否已要求关闭当前的连接。取走至此的全部要求。
    pub fn closed(&mut self) -> bool {
        let conn = self.conn;
        self.requested().contains(&Request::Close { conn })
    }

    /// 时间经过 `duration`：其间状态机要求的每一次唤醒均如期交付，此外不唤醒它。
    ///
    /// 运行环境只在状态机要求的时刻唤醒它：它没有要求的时刻上应当发生的事，在此同样不会发生。
    pub fn pass(&mut self, duration: Duration) {
        let until = self.now + duration;
        let mut turns = 0;
        while let Some(wake) = self.machine.next_wake().filter(|wake| *wake <= until) {
            self.now = self.now.max(wake);
            self.machine.handle(self.now, Input::Tick);
            self.pump();
            // 唤醒之后要求的时刻仍不晚于此刻时，状态机不会再有进展。
            turns += 1;
            assert!(turns < MOST_TURNS, "状态机反复要求在已到的时刻唤醒");
        }
        self.now = until;
    }

    fn seed(&mut self) -> [u8; 32] {
        self.seeds = self.seeds.wrapping_add(1);
        seed(self.seeds)
    }
}

/// 用例扮演手机。
impl Driven<Source> {
    pub fn new() -> Driven {
        Driven::with(settings())
    }

    pub fn with(settings: source::Settings) -> Driven {
        Driven::around(Source::new(settings))
    }

    pub fn feedback(&mut self, feedback: Feedback) {
        self.above(SourceRequest::Feedback(feedback));
    }

    /// 一部手机建立连接：此前的连接（如果有）由用例自行处置。
    pub fn connect(&mut self) {
        self.conn = ConnId(self.conn.0 + 1);
        self.peer = Tunnel::new();
        let from = SocketAddr::new(Ipv4Addr::new(192, 0, 2, 9).into(), 40_000);
        self.below(Notice::Accepted {
            port: source::PORT,
            conn: self.conn,
            from,
        });
    }

    /// 状态机至此报告的内容，取走全部报告。
    pub fn contents(&mut self) -> Vec<Content> {
        contents(self.reported())
    }

    /// 手机答复版本并完成握手：此后双方的消息均加密。握手完成的通知留在手机收到的消息中。
    pub fn shake_hands(&mut self) {
        let matching = version().answer(Version::MATCH);
        self.say_plain(CONTROL, control::VERSION_ANSWER, &matching);
        let mut session = None;
        loop {
            let flight = self.heard_on(CONTROL, control::HANDSHAKE).concat();
            assert!(!flight.is_empty(), "状态机应当送来握手的字节");
            let seed = self.seed();
            let work = match session.take() {
                None => Work::accept(seed, phone_identity(), &[], flight),
                Some(session) => Work::advance(seed, session, flight),
            };
            let (end, reply) = End::of(work.run());
            self.peer.send_plain(CONTROL, control::HANDSHAKE, &[&reply]);
            match end {
                End::Going(going) => session = Some(going),
                End::Done(keys) => {
                    // 握手的最后一段字节不加密：先写出，再启用密钥。
                    self.peer.secure(*keys);
                    return self.deliver();
                }
                End::Failed(why) => panic!("握手失败：{why}"),
            }
            self.deliver();
        }
    }

    /// 手机接入并完成握手。
    pub fn greet(&mut self) {
        self.connect();
        self.hear();
        self.shake_hands();
        let done = self.heard_on(CONTROL, control::AUTHENTICATED);
        assert_eq!(done, [Status::SUCCESS.write().to_vec()]);
    }

    /// 手机询问各项服务：状态机报告能力。
    pub fn ask(&mut self) {
        let wanted = Wanted {
            name: "Pixel".into(),
            label: "Android".into(),
        };
        self.say(CONTROL, control::SERVICES_WANTED, &wanted.write());
    }

    /// 会话下达计划：返回状态机答复手机的各项服务。
    pub fn start(&mut self, plan: Plan) -> Services {
        self.above(SourceRequest::Start(plan));
        let answers = self.heard_on(CONTROL, control::SERVICES);
        assert_eq!(answers.len(), 1, "计划下达之后应当答复各项服务");
        Services::read(&answers[0]).expect("答复合乎格式")
    }

    /// 手机打开一条通道。
    pub fn open(&mut self, channel: u8) {
        let open = Open {
            priority: 0,
            channel,
        };
        self.say_shared(channel, control::OPEN, &open.write());
    }

    /// 手机在一条通道上声明准备发送，并开始发送：本次发送的编号是 `session`。
    pub fn begin(&mut self, channel: u8, codec: u32, session: i32) {
        self.say(channel, media::SETUP, &Choice(codec).write());
        let start = Start { session, index: 0 };
        self.say(channel, media::START, &start.write());
    }

    /// 投屏已经开始：各条通道均已打开，画面的通道上已开始发送（编号 7）。
    /// 各项报告、各项要求与手机收到的消息均已取走。
    pub fn under_way() -> Driven {
        let mut driven = Driven::new();
        driven.greet();
        driven.ask();
        let services = driven.start(plan());
        for service in &services.services {
            driven.open(service.channel);
        }
        driven.begin(channel::VIDEO, message::codec::H264, 7);
        driven.reported();
        driven.hear();
        driven.requested();
        driven
    }

    /// 状态机在通道 `channel` 上答复的配置。
    pub fn configs(&mut self, channel: u8) -> Vec<Config> {
        let bodies = self.heard_on(channel, media::CONFIG);
        let configs = bodies.iter().map(|body| Config::read(body));
        configs.map(|config| config.expect("合乎格式")).collect()
    }
}

/// 用例扮演转接盒。
impl Driven<Phone> {
    /// 虚拟手机接到接入的命令，连接随即建立。
    pub fn joining() -> Driven<Phone> {
        let mut driven = Driven::around(Phone::new(phone_settings(BOXED)));
        driven.above(PhoneCommand::Join);
        let requested = driven.requested();
        let to = SocketAddr::new(BOXED, source::PORT);
        let request = box_types::ConnectRequest(1);
        assert_eq!(requested, [Request::Connect { request, to }]);
        driven.conn = ConnId(1);
        let conn = driven.conn;
        driven.below(Notice::Connected { request, conn });
        driven
    }

    /// 转接盒报告版本并发起握手，直至握手完成：此后用例一侧的消息均加密。握手完成的通知尚未发出。
    pub fn shake_hands(&mut self) {
        self.say_plain(CONTROL, control::VERSION, &source::VERSION.request());
        let answers = self.heard_on(CONTROL, control::VERSION_ANSWER);
        assert_eq!(answers, [source::VERSION.answer(Version::MATCH).to_vec()]);
        let work = Work::begin(self.seed(), car_identity(), &[]);
        let (mut end, hello) = End::of(work.run());
        self.say_plain(CONTROL, control::HANDSHAKE, &hello);
        loop {
            let flight = self.heard_on(CONTROL, control::HANDSHAKE).concat();
            assert!(!flight.is_empty(), "虚拟手机应当送来握手的字节");
            let End::Going(session) = end else {
                panic!("握手应当尚未完成");
            };
            let (next, reply) = End::of(Work::advance(self.seed(), session, flight).run());
            match next {
                End::Done(keys) => return self.peer.secure(*keys),
                End::Failed(why) => panic!("握手失败：{why}"),
                going => end = going,
            }
            self.say_plain(CONTROL, control::HANDSHAKE, &reply);
        }
    }

    /// 握手完成之后告知虚拟手机：它随即询问各项服务。返回它的询问。
    pub fn authenticate(&mut self) -> Wanted {
        self.say_plain(CONTROL, control::AUTHENTICATED, &Status::SUCCESS.write());
        let asked = self.heard_on(CONTROL, control::SERVICES_WANTED);
        assert_eq!(asked.len(), 1, "握手完成之后应当询问各项服务");
        Wanted::read(&asked[0]).expect("合乎格式")
    }

    /// 答复各项服务。返回虚拟手机随即要求打开的各条通道。
    pub fn serve(&mut self, services: &Services) -> Vec<u8> {
        self.say(CONTROL, control::SERVICES, &services.write());
        let opens = self.hear().into_iter().map(|message| {
            assert!(message.shared && message.sealed && message.id == control::OPEN);
            let open = Open {
                priority: 0,
                channel: message.channel,
            };
            assert_eq!(Open::read(&message.body), Ok(open));
            message.channel
        });
        opens.collect()
    }

    /// 告知虚拟手机一条通道已经打开。
    pub fn opened(&mut self, channel: u8) {
        self.say_shared(channel, control::OPENED, &Status::SUCCESS.write());
    }

    /// 答复一条通道的配置：未确认的段数上限是 `unacked`。
    pub fn configure(&mut self, channel: u8, unacked: u32) {
        let config = Config {
            ready: true,
            unacked,
            indices: vec![0],
        };
        self.say(channel, media::CONFIG, &config.write());
    }

    /// 握手已经完成，各项服务（[`services`]）已经答复，各条通道均已打开，其上的配置均已答复：
    /// 画面的未确认段数上限是 1，声音与麦克风的是 10。至此的事件、要求与用例一侧收到的消息均已取走。
    pub fn running() -> Driven<Phone> {
        let mut driven = Driven::joining();
        driven.shake_hands();
        driven.authenticate();
        for channel in driven.serve(&services()) {
            driven.opened(channel);
        }
        driven.configure(channel::VIDEO, 1);
        for channel in [channel::MEDIA, channel::GUIDANCE, channel::MICROPHONE] {
            driven.configure(channel, 10);
        }
        driven.reported();
        driven.hear();
        driven.requested();
        driven
    }
}

/// 各项报告中的内容。
fn contents(notices: Vec<SourceNotice>) -> Vec<Content> {
    let contents = notices.into_iter().filter_map(|notice| match notice {
        SourceNotice::Content(content) => Some(content),
        _ => None,
    });
    contents.collect()
}

/// 转接盒一侧的状态机与虚拟手机相接：两者之间的连接由用例转交。
pub struct Paired {
    pub source: Strict<Source>,
    pub phone: Strict<Phone>,
    pub now: Instant,
    /// 转接盒一侧向上层的报告，依先后。
    pub notices: Vec<SourceNotice>,
    /// 虚拟手机观察到的事件，依先后。
    pub events: Vec<PhoneEvent>,
    /// 两者之间的连接。
    pub conn: Option<ConnId>,
    /// 为真时虚拟手机的连接请求一概失败。
    pub unreachable: bool,
    /// 为真时虚拟手机交出的计算留待用例执行（[`Paired::work`]）。
    pub held: bool,
    /// 虚拟手机交出而尚未执行的计算。
    pub jobs: VecDeque<Task>,
    conns: u32,
    source_jobs: VecDeque<Task>,
    source_asked: VecDeque<Request>,
    phone_asked: VecDeque<Request>,
}

impl Paired {
    pub fn new() -> Paired {
        Paired::with(settings(), phone_settings(BOXED))
    }

    pub fn with(source: source::Settings, phone: phone::Settings) -> Paired {
        let mut paired = Paired {
            source: Strict::named("转接盒", Source::new(source)),
            phone: Strict::named("手机", Phone::new(phone)),
            now: Instant::ORIGIN,
            notices: Vec::new(),
            events: Vec::new(),
            conn: None,
            unreachable: false,
            held: false,
            jobs: VecDeque::new(),
            conns: 0,
            source_jobs: VecDeque::new(),
            source_asked: VecDeque::new(),
            phone_asked: VecDeque::new(),
        };
        paired.settle();
        paired
    }

    /// 虚拟手机已接入，计划已下达：各条通道均已打开。至此的报告与事件均已取走。
    pub fn joined(plan: Plan) -> Paired {
        let mut paired = Paired::new();
        paired.command(PhoneCommand::Join);
        paired.request(SourceRequest::Start(plan));
        paired.reported();
        paired.seen();
        paired
    }

    fn drain(&mut self) {
        while let Some(output) = self.source.poll_output(self.now) {
            match output {
                Output::Above(notice) => self.notices.push(notice),
                Output::Below(request) => self.source_asked.push_back(request),
                Output::Job(job) => self.source_jobs.push_back(job),
            }
        }
        while let Some(output) = self.phone.poll_output(self.now) {
            match output {
                Output::Above(event) => self.events.push(event),
                Output::Below(request) => self.phone_asked.push_back(request),
                Output::Job(job) => self.jobs.push_back(job),
            }
        }
    }

    fn feed_source(&mut self, input: InputOf<Source>) {
        self.drain();
        self.source.handle(self.now, input);
    }

    fn feed_phone(&mut self, input: InputOf<Phone>) {
        self.drain();
        self.phone.handle(self.now, input);
    }

    /// 一侧要求下层做的事：建立或关闭两者之间的连接。`by_phone` 指明提出要求的一侧。
    fn asked(&mut self, request: Request, by_phone: bool) {
        match request {
            Request::Connect { request, .. } if self.unreachable => {
                self.feed_phone(Input::Below(Notice::ConnectFailed { request }));
            }
            Request::Connect { request, to } => {
                self.conns += 1;
                let conn = ConnId(self.conns);
                self.conn = Some(conn);
                let from = SocketAddr::new(Ipv4Addr::new(192, 0, 2, 9).into(), 40_000);
                let port = to.port();
                self.feed_source(Input::Below(Notice::Accepted { port, conn, from }));
                self.feed_phone(Input::Below(Notice::Connected { request, conn }));
            }
            Request::Close { conn } if self.conn == Some(conn) => {
                self.conn = None;
                if by_phone {
                    self.feed_source(Input::Below(Notice::Closed { conn }));
                } else {
                    self.feed_phone(Input::Below(Notice::Closed { conn }));
                }
            }
            _ => {}
        }
    }

    /// 转交两者之间的字节，执行交出的计算与各项要求，直至双方均无事可做。
    pub fn settle(&mut self) {
        loop {
            self.drain();
            if let Some(conn) = self.conn {
                let mut out = Segments::new();
                self.source
                    .poll_transmit(self.now, conn, usize::MAX, &mut out, &mut Top);
                let mut back = Segments::new();
                self.phone
                    .poll_transmit(self.now, conn, usize::MAX, &mut back, &mut Top);
                if !out.is_empty() || !back.is_empty() {
                    for part in out.parts() {
                        let bytes = BytesMut::from(&part[..]);
                        self.feed_phone(Input::Below(Notice::Data { conn, bytes }));
                    }
                    for part in back.parts() {
                        let bytes = BytesMut::from(&part[..]);
                        self.feed_source(Input::Below(Notice::Data { conn, bytes }));
                    }
                    continue;
                }
            }
            let held = self.held;
            // 交出的计算随即执行，先于下层其后的报告：运行环境即是如此。
            if let Some(job) = self.source_jobs.pop_front() {
                self.feed_source(Input::Done(job.run()));
            } else if let Some(job) = self.jobs.pop_front_if(|_| !held) {
                self.feed_phone(Input::Done(job.run()));
            } else if let Some(request) = self.source_asked.pop_front() {
                self.asked(request, false);
            } else if let Some(request) = self.phone_asked.pop_front() {
                self.asked(request, true);
            } else {
                return;
            }
        }
    }

    /// 执行虚拟手机交出的一项留待执行的计算。
    pub fn work(&mut self) {
        let job = self.jobs.pop_front().expect("有交出的计算");
        self.feed_phone(Input::Done(job.run()));
        self.settle();
    }

    pub fn command(&mut self, command: PhoneCommand) {
        self.feed_phone(Input::Above(command));
        self.settle();
    }

    pub fn request(&mut self, request: SourceRequest) {
        self.feed_source(Input::Above(request));
        self.settle();
    }

    pub fn feedback(&mut self, feedback: Feedback) {
        self.request(SourceRequest::Feedback(feedback));
    }

    /// 连接上到达虚拟手机的一段任意的字节。
    pub fn garbage(&mut self, bytes: &[u8]) {
        let conn = self.conn.expect("有连接");
        let bytes = BytesMut::from(bytes);
        self.feed_phone(Input::Below(Notice::Data { conn, bytes }));
        self.settle();
    }

    /// 虚拟手机至此观察到的事件，取走。
    pub fn seen(&mut self) -> Vec<PhoneEvent> {
        std::mem::take(&mut self.events)
    }

    /// 转接盒一侧至此的报告，取走。
    pub fn reported(&mut self) -> Vec<SourceNotice> {
        std::mem::take(&mut self.notices)
    }

    /// 转接盒一侧至此报告的内容，取走全部报告。
    pub fn contents(&mut self) -> Vec<Content> {
        contents(self.reported())
    }

    /// 时间经过 `duration`：其间双方要求的每一次唤醒均如期交付，此外不唤醒它们。
    pub fn pass(&mut self, duration: Duration) {
        let until = self.now + duration;
        let mut turns = 0;
        loop {
            turns += 1;
            assert!(turns < MOST_TURNS, "状态机反复要求在已到的时刻唤醒");
            let wakes = [self.source.next_wake(), self.phone.next_wake()];
            let next = wakes.into_iter().flatten().min();
            let Some(next) = next.filter(|at| *at <= until) else {
                self.now = until;
                return;
            };
            self.now = next.max(self.now);
            // 只唤醒所要求的时刻已到的一方。
            let [source, phone] = wakes.map(|wake| wake.is_some_and(|at| at <= self.now));
            if source {
                self.feed_source(Input::Tick);
            }
            if phone {
                self.feed_phone(Input::Tick);
            }
            self.settle();
        }
    }
}
