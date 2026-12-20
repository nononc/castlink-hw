//! 虚拟 CarLife 车机：按车机一侧的行为实现的对端，供仿真与用例使用，不用于设备。
//!
//! 它被要求出现时，依次连接转接盒上的六个端口；六条连接均建立之后，在命令通道上给出协议的版本。手机答复版本相符
//! 之后，它给出自身的统计信息、设备信息与连接的方式，并报告显示区域的大小；要求内容加密时，待手机交来密钥并
//! 声明准备就绪之后才报告。手机告知画面的大小之后，它要求开始发送画面。
//!
//! 协议的主版本为 1 时，它处理画面的方式与保存参数集的车机相同：第一帧须以参数集开头，其中的参数集被保存；
//! 它需要从关键帧恢复时（界面切换之后返回），只接受以不依赖此前各帧的片开头的帧，并在其前补上保存的参数集，
//! 其余的帧一概丢弃。其他版本时，它只从以参数集开头的帧开始或恢复解码，不带参数集的关键帧一概丢弃。
//! 上报的关键帧一律以参数集开头。
//!
//! 它只凭画面通道判断手机是否仍在：版本相符 [`WATCH_AFTER`] 之后，每隔 [`WATCH_EVERY`] 查看一次，
//! 连续三次查看之间画面通道上均没有任何数据到达时，断开全部连接。
//!
//! 它失去或重新取得声音的焦点时（上层以媒体的声音不能或可以播放下达），要求手机停止或继续播放媒体的声音。
//! 三条声音通道上的开始、数据与停止各上报一次。它读取停止的消息时只读包头：该消息带有正文时，其后的字节
//! 无从解读，全部连接随即断开。手机要求录音时上报一次；录到的声音由上层交来，在语音通道上发送。
//!
//! 它按包头中的长度准备缓冲，长度超出缓冲时断开：一帧画面至多 [`MOST_PICTURE`]，一包声音须小于
//! [`MOST_SOUND`]，声明一路声音的格式的消息至多 [`MOST_FORMAT`]。内容加密生效时，包头中的是密文的长度。
//!
//! 封包、消息的正文与内容加密的编解码与扮演手机的一侧共用（各有对照参照字节的用例）；连接的顺序、每一步
//! 发送的内容与对画面的处理另行实现，不借用扮演手机一侧的代码：两侧使用同一段代码时，两侧共有的错误
//! 无法由用例发现。
//!
//! 内容加密所用的公钥以一个公开的质数为模数：解密的指数可由公开的数值算出，其中没有需要保密的内容。
//!
//! 各步的先后与对各条消息的处理参照 Apollo-DuerOS 中车机一侧的实现写成，认证的一步参照 CastLink 的
//! `Sources/Simulation/VirtualCarLifeCar.swift`。见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

mod awaiting;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase, Turn};
use box_model::peer::{CarCommand, CarEvent};
use box_model::video::Size;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};
use bytes::{Bytes, BytesMut};
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams};
use crypto_bigint::{BoxedUint, Odd};

use crate::auth;
use crate::cipher::{Cipher, KEY};
use crate::key as exchange;
use crate::message::{
    self, car, key, phone, Action, Contact, Contacts, Device, Encoder, Feature, Matched, Module,
    Pcm, Pressed, Sound, Spot, Version,
};
use crate::sink::Medium;
use crate::wire::{self, Channel, Decoder, Message};

pub use awaiting::Awaiting;

/// 版本相符之后，经过该时长才开始查看画面通道上是否有数据到达。
pub const WATCH_AFTER: Duration = Duration::from_secs(5);
/// 查看画面通道的间隔。
pub const WATCH_EVERY: Duration = Duration::from_secs(1);
/// 一包声音的字节数须小于该值。
pub const MOST_SOUND: usize = 100 * 1024;
/// 声明一路声音的格式的消息的字节数上限：车机为它准备的缓冲的大小。
pub const MOST_FORMAT: usize = 120;
/// 一帧画面的字节数上限。
pub const MOST_PICTURE: usize = 1920 * 1080 * 3 / 2;

/// 连续多少次查看之间画面通道上没有数据到达时断开。
const STRIKES: u8 = 3;
/// 手机发来的一条消息的正文的字节数上限。
const MOST_INBOUND: usize = MOST_PICTURE + 4096;
const CHANNELS: usize = Channel::ALL.len();

/// 内容加密所用的公钥的模数：一个公开的 1024 位质数。
const MODULUS: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
     020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
     4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
     EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF";
/// 公钥写成车机交给手机的文本：模数是 [`MODULUS`]，指数是 65537。
const PUBLIC_KEY: &str = "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQD//////////8kP2qIhaMI0xMZi\
     i4DcHNEpAk4IimfMdAILvqY7E5siUUoIeY40BN3vlRmzzTpDGzArCm3yXxQ3T+E1\
     bW1RwkXkhbV2Yl5+xvRMQummN+1rC/9ctvQGt+3uOGv7Womfpa6fJBF8Sx/mSShm\
     UezmU4H//////////wIDAQAB";
/// 解密的指数：公钥的指数对模数减一的逆元。模数是质数，该指数可由公开的数值算出。
const INVERSE: &str = "AC3F53C0AC3F53C08748639333678944782203AC59C7C09BFB3BD1C56D5AE9F6\
     246A429D16A2DA7EFCB31380B66DC9D88A9B87EFB2E6C0C04A68AB5BCEF8AA61\
     8D1DBB1525B91D3E69C48D945A1BBAB1A32EACD70940183F2E93638EB622CF1F\
     086A6E3D716DA83D92810183C25DC9D8E8E085F819ADE002587DA782587DA781";

fn place(channel: Channel) -> usize {
    usize::from(channel.number()) - 1
}

/// 十六进制文本所表示的字节。
fn bytes(hex: &str) -> Vec<u8> {
    let digits: Vec<u32> = hex.chars().filter_map(|digit| digit.to_digit(16)).collect();
    let pair = |pair: &[u32]| pair.iter().fold(0, |byte, digit| byte << 4 | *digit);
    digits
        .chunks(2)
        .map(|digits| u8::try_from(pair(digits)).unwrap_or_default())
        .collect()
}

/// 虚拟车机的公钥，写成车机交给手机的文本。
pub fn public_key() -> String {
    String::from(PUBLIC_KEY)
}

/// 手机交来的文本中的密钥：车机把还原所得的字节当作一段文本保存，使用时取该文本的字节。
/// 文本不是 base64、密文与公钥的模数不等长、填充不合规则、或还原所得不是 16 个字符的文本时没有结果。
pub fn unseal(text: &str) -> Option<[u8; KEY]> {
    let sealed = exchange::decode(text, exchange::MOST_TEXT)?;
    let plain = unsealed(&sealed)?;
    let text = core::str::from_utf8(&plain).ok()?;
    <[u8; KEY]>::try_from(text.as_bytes()).ok()
}

/// 还原手机以 [`public_key`] 加密的内容。密文与模数不等长、或填充不合规则时没有结果。
fn unsealed(sealed: &[u8]) -> Option<Vec<u8>> {
    let modulus = bytes(MODULUS);
    // 密文须与模数等长：省去了高位的零的密文不予还原。
    if sealed.len() != modulus.len() {
        return None;
    }
    let bits = u32::try_from(modulus.len() * 8).ok()?;
    let modulus = BoxedUint::from_be_slice(&modulus, bits).ok()?;
    let params = BoxedMontyParams::new_vartime(Odd::new(modulus).into_option()?);
    let precision = params.bits_precision();
    let number = BoxedUint::from_be_slice(sealed, precision).ok()?;
    let inverse = BoxedUint::from_be_slice(&bytes(INVERSE), precision).ok()?;
    let raised = BoxedMontyForm::new(number, &params)
        .pow(&inverse)
        .retrieve()
        .to_be_bytes();
    // 还原所得与模数等长：`00 02`、不含零的填充、`00`，然后是明文。填充不少于 8 个字节的规则不另行检查：
    // 明文须是 16 个字符的密钥，填充因而必为 109 个字节。
    let [0, 2, rest @ ..] = &*raised else {
        return None;
    };
    let end = rest.iter().position(|byte| *byte == 0)?;
    rest.get(end + 1..).map(<[u8]>::to_vec)
}

/// 虚拟车机的各项做法。各台车机在这些方面各不相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manner {
    /// 显示区域的大小。
    pub screen: Size,
    /// 协议的版本。
    pub version: Version,
    /// 与转接盒之间的连接所经的介质。
    pub medium: Medium,
    /// 功能表中麦克风一项的取值：0 表示可以使用车机的麦克风。
    pub microphone: i32,
    /// 功能表中声音的传送方式一项的取值：0 表示经本协议的声音通道。
    pub sound_path: i32,
    /// 要求内容加密。
    pub encrypts: bool,
    /// 认证的挑战；不要求认证时没有。
    pub challenge: Option<String>,
    /// 以全部触点的写法报告触控；否则以一个动作码加一至两个触点的写法报告。
    pub contacts: bool,
    /// 不答复手机对各项功能的询问。手机从功能表得知车机要求内容加密：与 `encrypts` 同时为真时，
    /// 手机无从得知，车机将一直等待密钥。
    pub silent_about_features: bool,
}

impl Default for Manner {
    fn default() -> Self {
        Manner {
            screen: Size {
                width: 1280,
                height: 720,
            },
            version: Version { major: 1, minor: 0 },
            medium: Medium::Network,
            microphone: 0,
            sound_path: 0,
            encrypts: false,
            challenge: None,
            contacts: false,
            silent_about_features: false,
        }
    }
}

/// 一条连接的收发状态。
struct Conn {
    id: ConnId,
    decoder: Decoder,
    outbox: Segments,
}

/// 包头中的长度为 `length` 的一条消息是否在车机为它准备的缓冲之内。
fn fits(channel: Channel, id: u32, length: usize) -> bool {
    match (channel, Sound::on(channel)) {
        (Channel::Video, _) => length <= MOST_PICTURE,
        (_, Some(ids)) if id == ids.data => length < MOST_SOUND,
        (_, Some(ids)) if id == ids.start => length <= MOST_FORMAT,
        _ => true,
    }
}

/// 对画面的处理：与保存参数集的车机相同。
#[derive(Default)]
struct Decoding {
    /// 第一帧中保存的参数集。尚未见到以参数集开头的帧时没有。
    sets: Option<Bytes>,
    /// 需要从关键帧恢复：只接受以不依赖此前各帧的片开头的帧。
    reset: bool,
    /// 界面不在显示投屏：到达的帧不解码。
    pausing: bool,
}

/// 一次连接的进度。
#[derive(Default)]
struct Link {
    conns: [Option<Conn>; CHANNELS],
    /// 已发起而尚未建立的连接数。
    dialing: usize,
    /// 版本已相符。
    matched: bool,
    /// 手机的设备信息。
    phone: Option<Device>,
    /// 已向手机报告显示区域的大小。
    asked: bool,
    cipher: Option<Cipher>,
    /// 手机告知的画面的大小。
    picture: Option<Size>,
    decoding: Decoding,
    /// 下一次查看画面通道的时刻。
    watch: Option<Instant>,
    /// 上一次查看之后画面通道上有数据到达。
    seen: bool,
    /// 连续没有数据到达的查看次数。
    strikes: u8,
    /// 正在录音。
    recording: bool,
    /// 处于按下状态的各个触点：编号与位置，依按下的先后。
    contacts: Vec<Contact>,
}

/// 虚拟 CarLife 车机。
pub struct HeadUnit {
    boxed: IpAddr,
    manner: Manner,
    outputs: VecDeque<OutputOf<HeadUnit>>,
    link: Link,
}

impl HeadUnit {
    /// `boxed` 是转接盒的地址。
    pub fn new(boxed: IpAddr, manner: Manner) -> Self {
        HeadUnit {
            boxed,
            manner,
            outputs: VecDeque::new(),
            link: Link::default(),
        }
    }

    /// 内容加密是否已经生效。
    pub fn sealed(&self) -> bool {
        self.link.cipher.is_some()
    }

    /// 手机在设备信息中报告的内容。尚未收到时没有。
    pub fn phone(&self) -> Option<&Device> {
        self.link.phone.as_ref()
    }

    fn report(&mut self, event: CarEvent) {
        self.outputs.push_back(Output::Above(event));
    }

    fn connected(&self) -> bool {
        self.link.conns.iter().all(Option::is_some)
    }

    fn channel_of(&self, id: ConnId) -> Option<Channel> {
        Channel::ALL.into_iter().find(|channel| {
            let conn = self
                .link
                .conns
                .get(place(*channel))
                .and_then(Option::as_ref);
            conn.is_some_and(|conn| conn.id == id)
        })
    }

    /// 在 `channel` 上发送一条消息。内容加密生效之后，长度不为零的正文加密。
    fn send(&mut self, channel: Channel, id: u32, stamp: u32, body: &[u8]) {
        let Link { conns, cipher, .. } = &mut self.link;
        let Some(conn) = conns.get_mut(place(channel)).and_then(Option::as_mut) else {
            return;
        };
        let mut wire = BytesMut::new();
        let written = match cipher.as_ref().filter(|_| !body.is_empty()) {
            Some(cipher) => {
                let mut sealed = BytesMut::new();
                cipher.seal(body, &mut sealed);
                wire::encode(channel, id, stamp, &sealed, &mut wire)
            }
            None => wire::encode(channel, id, stamp, body, &mut wire),
        };
        if written.is_ok() {
            conn.outbox.push(wire.freeze());
        }
    }

    fn command(&mut self, id: u32, body: &[u8]) {
        self.send(Channel::Command, id, 0, body);
    }

    /// 断开全部连接。此前六条连接均已建立时，上报一次连接断开。
    fn hang_up(&mut self) {
        let was = self.connected();
        let ended = core::mem::take(&mut self.link);
        for conn in ended.conns.into_iter().flatten() {
            let close = Request::Close { conn: conn.id };
            self.outputs.push_back(Output::Below(close));
        }
        if was {
            self.report(CarEvent::Gone);
        }
    }

    /// 依次连接 `boxed` 上的六个端口。已在连接或已连接时不重复连接。
    fn arrive_at(&mut self, boxed: IpAddr) {
        if self.link.dialing > 0 || self.link.conns.iter().any(Option::is_some) {
            return;
        }
        self.link.dialing = CHANNELS;
        for channel in Channel::ALL {
            let to = SocketAddr::new(boxed, self.manner.medium.port(channel));
            let request = ConnectRequest(u32::from(channel.number()));
            self.outputs
                .push_back(Output::Below(Request::Connect { request, to }));
        }
    }

    /// 一条连接已建立。六条均建立之后给出协议的版本。
    fn dialed(&mut self, request: ConnectRequest, id: ConnId) {
        let channel = Channel::ALL
            .into_iter()
            .find(|channel| u32::from(channel.number()) == request.0);
        let (Some(channel), true) = (channel, self.link.dialing > 0) else {
            let close = Request::Close { conn: id };
            return self.outputs.push_back(Output::Below(close));
        };
        self.link.dialing -= 1;
        if let Some(slot) = self.link.conns.get_mut(place(channel)) {
            *slot = Some(Conn {
                id,
                decoder: Decoder::new(channel, MOST_INBOUND),
                outbox: Segments::new(),
            });
        }
        if self.connected() {
            let version = self.manner.version.encode();
            self.command(car::VERSION, &version);
        }
    }

    /// 报告显示区域的大小：要求手机准备画面。
    fn ask_picture(&mut self) {
        if !core::mem::replace(&mut self.link.asked, true) {
            let screen = Encoder {
                width: u32::from(self.manner.screen.width),
                height: u32::from(self.manner.screen.height),
                frame_rate: 0,
            };
            self.command(car::ENCODER, &screen.encode());
        }
    }

    /// 认证通过或不要求认证之后：不要求内容加密时，随即报告显示区域的大小。
    fn proceed(&mut self) {
        if !self.manner.encrypts {
            self.ask_picture();
        }
    }

    /// 手机答复版本相符：给出统计信息、设备信息与连接的方式，然后认证或继续。
    fn matched(&mut self, now: Instant) {
        self.link.matched = true;
        self.link.watch = Some(now + WATCH_AFTER);
        self.link.seen = true;
        self.command(car::STATISTICS, &message::with_text("virtual"));
        let own = Device {
            os: String::from("Android"),
            manufacturer: String::from("Example"),
            model: String::from("Head Unit"),
            ..Device::default()
        };
        self.command(car::DEVICE, &own.encode());
        let connection = Module {
            module: Module::CONNECTION,
            status: self.manner.medium.kind(),
        };
        self.command(car::MODULE, &connection.encode());
        if self.manner.challenge.is_none() {
            self.proceed();
        }
    }

    /// 手机的设备信息到达：要求认证时给出挑战。
    fn introduced(&mut self, body: &[u8]) {
        let Ok(device) = Device::parse(body) else {
            return self.hang_up();
        };
        self.link.phone = Some(device);
        if let Some(challenge) = self.manner.challenge.clone() {
            self.command(car::CHALLENGE, &message::with_text(&challenge));
        }
    }

    /// 手机对挑战的应答：与按手机的设备信息算出的应答相同时通过。
    fn answered(&mut self, body: &[u8]) {
        let expected = self.link.phone.as_ref().and_then(|phone| {
            let challenge = self.manner.challenge.as_deref()?;
            auth::answer(&phone.brand, &phone.model, &phone.sdk, challenge).ok()
        });
        let passed = expected.is_some() && message::text(body).ok() == expected.as_deref();
        self.command(car::VERDICT, &message::with_flag(passed));
        if !passed {
            self.hang_up();
        }
    }

    /// 手机询问各项功能。
    fn features(&mut self) {
        if self.manner.silent_about_features {
            return;
        }
        let listed = [
            (Feature::MICROPHONE, self.manner.microphone),
            (Feature::SOUND_PATH, self.manner.sound_path),
            (Feature::MEDIA_RATE, 0),
            (Feature::ENCRYPTION, i32::from(self.manner.encrypts)),
            ("FOCUS_UI", 0),
        ];
        let listed = listed.map(|(name, value)| Feature { name, value });
        self.command(car::FEATURES, &Feature::encode_list(&listed));
    }

    /// 手机交来以公钥加密的密钥。还原所得不是 16 个字符的文本时，车机与手机所持的不是同一把密钥，
    /// 此处直接断开。密钥就绪之后内容加密随即生效。
    fn keyed(&mut self, body: &[u8]) {
        match message::text(body).ok().and_then(unseal) {
            Some(key) => {
                self.link.cipher = Some(Cipher::new(&key));
                self.command(car::KEY_RECEIVED, &[]);
            }
            None => self.hang_up(),
        }
    }

    /// 手机告知画面的大小：上报一次，并要求开始发送画面。
    fn began(&mut self, body: &[u8]) {
        let Ok(told) = Encoder::parse(body) else {
            return self.hang_up();
        };
        let (Ok(width), Ok(height)) = (u16::try_from(told.width), u16::try_from(told.height))
        else {
            return self.hang_up();
        };
        let size = Size { width, height };
        self.link.picture = Some(size);
        self.report(CarEvent::Began { size });
        self.command(car::START, &[]);
    }

    /// 命令通道上手机发来一条消息。
    fn commanded(&mut self, now: Instant, id: u32, body: &[u8]) {
        match id {
            phone::MATCH => match Matched::parse(body) {
                Ok(Matched(true)) if !self.link.matched => self.matched(now),
                _ => self.hang_up(),
            },
            _ if !self.link.matched => {}
            phone::DEVICE => self.introduced(body),
            phone::ANSWER => self.answered(body),
            phone::VERDICT_SEEN => {
                self.command(car::AUTHENTICATED, &[]);
                self.proceed();
            }
            phone::FEATURES_WANTED => self.features(),
            phone::PUBLIC_KEY_WANTED => {
                let text = public_key();
                self.command(car::PUBLIC_KEY, &message::with_text(&text));
            }
            phone::KEY => self.keyed(body),
            phone::CIPHER_READY => self.ask_picture(),
            phone::ENCODER_READY => self.began(body),
            phone::MICROPHONE_START | phone::MICROPHONE_WAKE => {
                if self.manner.microphone == 0 && !self.link.recording {
                    self.link.recording = true;
                    self.report(CarEvent::Listening(true));
                }
            }
            phone::MICROPHONE_END => {
                if core::mem::take(&mut self.link.recording) {
                    self.report(CarEvent::Listening(false));
                }
            }
            phone::EXIT => {
                self.report(CarEvent::Ended);
                self.hang_up();
            }
            _ => {}
        }
    }

    /// 画面通道上到达一条消息。正文为空的是心跳。
    fn pictured(&mut self, body: BytesMut) {
        self.link.seen = true;
        if body.is_empty() {
            return;
        }
        let body = body.freeze();
        if self.manner.version.major == 1 {
            self.decode_keeping(body);
        } else {
            self.decode_repeated(body);
        }
    }

    /// 每个关键帧均带有参数集的车机：只从以参数集开头、其后紧接不依赖此前各帧的片的帧开始或恢复解码。
    fn decode_repeated(&mut self, body: Bytes) {
        let kind = |at: usize| body.get(at + 4).map(|header| header & 0x1F);
        let decoding = &mut self.link.decoding;
        if decoding.pausing {
            return;
        }
        let slice = (kind(0) == Some(7)).then(|| starts(&body).nth(2)).flatten();
        let keyframe = slice.is_some_and(|slice| kind(slice) == Some(5));
        if keyframe {
            decoding.sets = slice.map(|slice| body.slice(..slice));
            decoding.reset = false;
        } else if decoding.reset || decoding.sets.is_none() || matches!(kind(0), Some(5 | 7)) {
            return;
        }
        self.report(CarEvent::Picture {
            keyframe,
            data: body.to_vec(),
        });
    }

    /// 保存参数集的车机。
    fn decode_keeping(&mut self, body: Bytes) {
        let kind = |at: usize| body.get(at + 4).map(|header| header & 0x1F);
        let decoding = &mut self.link.decoding;
        let mut sets_now = None;
        if decoding.sets.is_none() {
            // 第一帧须以序列参数集开头：其后第三个 4 字节的起始码之前是参数集。
            let slice = (kind(0) == Some(7)).then(|| starts(&body).nth(2)).flatten();
            let Some(slice) = slice else {
                return;
            };
            decoding.sets = Some(body.slice(..slice));
            sets_now = Some(slice);
            if kind(slice) != Some(5) {
                decoding.reset = true;
                return;
            }
        }
        if decoding.pausing {
            return;
        }
        let picture = match (sets_now, kind(0)) {
            (Some(_), _) => body.clone(),
            (None, Some(5)) => {
                let sets = decoding.sets.clone().unwrap_or_default();
                [&sets[..], &body[..]].concat().into()
            }
            (None, _) if decoding.reset => return,
            (None, _) => body.clone(),
        };
        decoding.reset = false;
        let keyframe = sets_now.is_some() || kind(0) == Some(5) || kind(0) == Some(7);
        self.report(CarEvent::Picture {
            keyframe,
            data: picture.to_vec(),
        });
    }

    /// 声音通道上到达一条消息。
    fn sounded(&mut self, channel: Channel, lane: Lane, id: u32, body: BytesMut) {
        let Some(ids) = Sound::on(channel) else {
            return;
        };
        if id == ids.start {
            let Ok(pcm) = Pcm::parse(&body) else {
                return self.hang_up();
            };
            let channels = u8::try_from(pcm.channels).unwrap_or(u8::MAX);
            self.report(CarEvent::SoundStarted {
                lane,
                format: Format {
                    sample_rate: pcm.sample_rate,
                    channels,
                },
            });
        } else if id == ids.data {
            self.report(CarEvent::Sound {
                lane,
                data: body.to_vec(),
            });
        } else if !body.is_empty() {
            // 开始与数据之外的消息只读包头：带有正文时，其后的字节无从解读。
            self.hang_up();
        } else if id == ids.stop {
            self.report(CarEvent::SoundStopped { lane });
        }
    }

    /// 手机在某条连接上发来字节。
    fn data(&mut self, now: Instant, id: ConnId, bytes: BytesMut) {
        let Some(channel) = self.channel_of(id) else {
            return;
        };
        if let Some(conn) = self
            .link
            .conns
            .get_mut(place(channel))
            .and_then(Option::as_mut)
        {
            conn.decoder.push(bytes);
        }
        while self.channel_of(id) == Some(channel) {
            let conn = self.link.conns.get_mut(place(channel));
            let polled = conn
                .and_then(Option::as_mut)
                .map(|conn| conn.decoder.poll());
            let Some(Ok(Some(Message { id, mut body, .. }))) = polled else {
                if matches!(polled, Some(Err(_))) {
                    self.hang_up();
                }
                break;
            };
            if !fits(channel, id, body.len()) {
                self.hang_up();
                break;
            }
            if let Some(cipher) = self.link.cipher.as_ref().filter(|_| !body.is_empty()) {
                if cipher.open(&mut body).is_err() {
                    self.hang_up();
                    break;
                }
            }
            match channel {
                Channel::Command => self.commanded(now, id, &body),
                Channel::Video => self.pictured(body),
                Channel::Media => self.sounded(channel, Lane::Media, id, body),
                Channel::Guidance => self.sounded(channel, Lane::Guidance, id, body),
                Channel::Voice => self.sounded(channel, Lane::Voice, id, body),
                Channel::Touch => {}
            }
        }
    }

    /// 查看画面通道上是否有数据到达。
    fn watch(&mut self, now: Instant) {
        if !self.link.watch.is_some_and(|watch| now >= watch) {
            return;
        }
        self.link.watch = Some(now + WATCH_EVERY);
        if core::mem::take(&mut self.link.seen) {
            self.link.strikes = 0;
            return;
        }
        self.link.strikes += 1;
        if self.link.strikes >= STRIKES {
            self.hang_up();
        }
    }

    /// 一次触控。坐标以手机告知的画面中的像素计。
    fn tap(&mut self, pointer: u8, phase: Phase, x: u16, y: u16) {
        let contacts = &mut self.link.contacts;
        let index = contacts.iter().position(|contact| contact.id == pointer);
        let contact = Contact { id: pointer, x, y };
        let (kind, index) = match (phase, index) {
            (Phase::Began, None) => {
                contacts.push(contact);
                match contacts.len() {
                    1 => (Action::DOWN, 0),
                    others => (Action::ANOTHER_DOWN, others - 1),
                }
            }
            (Phase::Began | Phase::Moved, Some(index)) => {
                if let Some(slot) = contacts.get_mut(index) {
                    *slot = contact;
                }
                (Action::MOVE, 0)
            }
            (Phase::Ended, Some(index)) => {
                if let Some(slot) = contacts.get_mut(index) {
                    *slot = contact;
                }
                match contacts.len() {
                    1 => (Action::UP, 0),
                    _ => (Action::ANOTHER_UP, index),
                }
            }
            (Phase::Cancelled, Some(_)) => (Action::CANCEL, 0),
            (Phase::Moved | Phase::Ended | Phase::Cancelled, None) => return,
        };
        let code = kind | i32::try_from(index).unwrap_or_default() << 8;
        let body = if self.manner.contacts {
            Contacts::new(code, contacts).encode()
        } else {
            let spot = |contact: &Contact| Spot {
                x: i32::from(contact.x),
                y: i32::from(contact.y),
            };
            let action = Action {
                code,
                first: contacts.first().map(spot),
                second: contacts.get(1).map(spot),
            };
            action.encode()
        };
        match kind {
            Action::UP | Action::CANCEL => contacts.clear(),
            Action::ANOTHER_UP => {
                contacts.remove(index);
            }
            _ => {}
        }
        let id = if self.manner.contacts {
            car::CONTACTS
        } else {
            car::ACTION
        };
        self.send(Channel::Touch, id, 0, &body);
    }

    /// 一次按键：按下时发送一条消息，抬起时不发送。
    fn press(&mut self, pressed: Key) {
        let code = match pressed {
            Key::Home => key::HOME,
            Key::Back => key::BACK,
            Key::Select => key::SELECT,
            Key::Left => key::LEFT,
            Key::Right => key::RIGHT,
            Key::Up => key::UP,
            Key::Down => key::DOWN,
            Key::VolumeUp => key::VOLUME_UP,
            Key::VolumeDown => key::VOLUME_DOWN,
            Key::Mute => key::MUTE,
            Key::Play => key::PLAY,
            Key::Stop => key::STOP,
            Key::Next => key::NEXT_TRACK,
            Key::Previous => key::PREVIOUS_TRACK,
            Key::Voice => key::VOICE,
            Key::Call => key::CALL,
            Key::HangUp => key::HANG_UP,
            _ => return,
        };
        self.send(Channel::Touch, car::KEY, 0, &Pressed(code).encode());
    }

    /// 上层下达一条命令。连接尚未全部建立时，除出现之外的命令不予理会。
    fn ordered(&mut self, command: CarCommand) {
        if command == CarCommand::Arrive {
            return self.arrive_at(self.boxed);
        }
        if !self.connected() {
            return;
        }
        match command {
            CarCommand::Tap {
                pointer,
                phase,
                x,
                y,
            } => self.tap(pointer, phase, x, y),
            CarCommand::Press { key, pressed: true } => self.press(key),
            CarCommand::Turn(turn) => {
                let code = match turn {
                    Turn::Clockwise => key::NEXT_ITEM,
                    Turn::CounterClockwise => key::PREVIOUS_ITEM,
                };
                self.send(Channel::Touch, car::KEY, 0, &Pressed(code).encode());
            }
            CarCommand::Hide(true) => {
                self.link.decoding.pausing = true;
                self.command(car::PAUSE, &[]);
            }
            CarCommand::Hide(false) => {
                if core::mem::take(&mut self.link.decoding.pausing) {
                    self.link.decoding.reset = true;
                }
                self.command(car::START, &[]);
            }
            CarCommand::Speak(voice) => {
                if self.link.recording {
                    self.send(Channel::Voice, car::MICROPHONE, 0, &voice);
                }
            }
            // 车机失去或重新取得声音的焦点：要求手机停止或继续播放媒体的声音。
            CarCommand::Busy {
                lane: Lane::Media,
                busy,
            } => {
                let status = if busy { Module::IDLE } else { Module::RUNNING };
                let music = Module {
                    module: Module::MUSIC,
                    status,
                };
                self.command(car::MODULE, &music.encode());
            }
            CarCommand::Leave => self.hang_up(),
            CarCommand::Arrive
            | CarCommand::Press { pressed: false, .. }
            | CarCommand::Dark(_)
            | CarCommand::Hold(_)
            | CarCommand::Busy { .. } => {}
        }
    }
}

/// 数据中各个 4 字节起始码的位置。
fn starts(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    data.windows(4)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 0, 1])
        .map(|(at, _)| at)
}

impl Machine for HeadUnit {
    type Down = Streams;
    type Up = Control<CarCommand, CarEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Notice::Connected { request, conn }) => self.dialed(request, conn),
            Input::Below(Notice::ConnectFailed { .. }) => {
                self.link.dialing = self.link.dialing.saturating_sub(1);
                self.hang_up();
            }
            Input::Below(Notice::Data { conn, bytes }) => self.data(now, conn, bytes),
            Input::Below(Notice::Closed { conn }) => {
                if let Some(channel) = self.channel_of(conn) {
                    let was = self.connected();
                    if let Some(slot) = self.link.conns.get_mut(place(channel)) {
                        *slot = None;
                    }
                    self.hang_up();
                    if was {
                        self.report(CarEvent::Gone);
                    }
                }
            }
            Input::Below(Notice::Accepted { conn, .. }) => {
                let close = Request::Close { conn };
                self.outputs.push_back(Output::Below(close));
            }
            Input::Above(command) => self.ordered(command),
            Input::Tick => {}
        }
        self.watch(now);
    }

    fn next_wake(&self) -> Option<Instant> {
        self.link.watch
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        _above: &mut dyn Supply<Infallible>,
    ) {
        let conns = self.link.conns.iter_mut().flatten();
        for conn in conns.filter(|conn| conn.id == lane) {
            conn.outbox.transfer(budget, out);
        }
    }
}
