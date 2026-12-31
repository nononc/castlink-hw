//! 运行日志：运行一台受监督的转接盒，其间留意它的状态、会话上报的事件、它对车机与手机的了解、
//! 手机打开的各路声音，逐项交给调用方。
//!
//! 何时投屏由监督器决定。转接盒可以带有配置页，旁边可以并排有公布服务的状态机。各项内容可以写成文字（[`lines`]）：
//! 指示灯、配置页与命令行读取的是同一份状态，文字只是其中一种呈现。
//!
//! 转接盒带有配置页时，交给调用方的每一件事同时记入它的运行日志（[`Watched::note`]）：设备没有屏幕与串口，
//! 使用者以浏览器查看的与写到标准输出的是同样的各行。

use box_model::audio::{Format, Lane};
use box_model::capability::Plan;
use box_model::status::{EndReason, Liveness, Progress};
use box_model::video::Codec;
use box_ports::{Port, Reactor};
use box_types::bonding::Bonding;
use box_types::panel::Panel;
use box_types::{Both, Boundary, Control, Either, Instant, Machine, Never, NoticeOf, RequestOf};
use link_lockdown::device::Preflight;
use proto_carplay::audio::Codec as Coding;
use proto_carplay::receiver::Receiver;
use proto_carplay::streams::{Microphone, Opened};

use crate::cable::{self, Tethered};
use crate::console::{Change, Consoled, Managed};
use crate::discovery::{self, Discoverable};
use crate::driver::Driver;
use crate::facing::{Facing, Hosting, Telling};
use crate::session::{Assembled, Event, Origin, Side};
use crate::supervisor::{self, Phase, Status, Supervised};

/// 转接盒运行期间得知的一件事。
#[derive(Clone, Copy)]
pub enum Seen<'a> {
    /// 会话上报的一项事件。
    Event(&'a Event),
    /// 转接盒的状态有变化：新的状态。
    Status(&'a Status),
    /// 新得知的内容，逐行说明。内容相同的行何时不重复给出，见 [`Noticed::notice`]。
    Told(&'a [String]),
    /// 使用者在配置页上提出了一项更改：运行环境保存更改的内容并重新组装转接盒。
    Asked(&'a Change),
}

/// 转接盒的状态，写成文字。
///
/// 暂缓与按要求停止期间另说明两侧是否已到：两侧的去留在这两个阶段同样引起状态的变化，
/// 写成的文字因此各不相同。
pub fn phase(status: &Status) -> String {
    let arrived = match (status.source, status.sink) {
        (false, false) => "车机与手机均未到",
        (true, false) => "手机已到，车机未到",
        (false, true) => "车机已到，手机未到",
        (true, true) => "车机与手机均已到齐",
    };
    match (status.phase, status.source, status.sink) {
        (Phase::Waiting, false, false) => "等待车机与手机".to_string(),
        (Phase::Waiting, true, false) => "等待车机".to_string(),
        (Phase::Waiting, false, true) => "等待手机".to_string(),
        (Phase::Waiting, true, true) => arrived.to_string(),
        (Phase::Projecting, _, _) if status.flowing => "正在投屏".to_string(),
        (Phase::Projecting, _, _) => "已开始投屏，等待画面".to_string(),
        (Phase::Resting(_), _, _) => {
            let failures = status.failures;
            format!("连续失败 {failures} 次，暂缓之后重试；{arrived}")
        }
        (Phase::Held, _, _) => format!("已按要求停止；{arrived}"),
    }
}

/// 一侧的对端：内容源一侧是手机，接收端一侧是车机。
fn peer(side: Side) -> &'static str {
    match side {
        Side::Source => "手机",
        Side::Sink => "车机",
    }
}

/// 一次投屏结束的原因，写成文字。`origin` 是结束的来源。
pub fn why(reason: EndReason, origin: Origin) -> String {
    let who = match origin {
        Origin::Side(side) => peer(side),
        Origin::Session => "转接盒",
    };
    match (reason, origin) {
        (EndReason::NegotiationFailed, _) => "手机与车机可用的内容没有交集".to_string(),
        (EndReason::Requested, Origin::Session) => "按要求停止".to_string(),
        (EndReason::Requested, _) => format!("{who}要求停止"),
        (EndReason::Superseded, _) => "车机接入，改按车机的要求重新开始".to_string(),
        (EndReason::PeerClosed, _) => format!("{who}断开了连接"),
        (EndReason::Timeout, _) => format!("{who}不再应答"),
        (EndReason::AuthenticationFailed, _) => format!("{who}未通过认证"),
        (EndReason::Internal, _) => format!("{who}一侧出错"),
    }
}

/// 一路声音或麦克风的格式，写成文字。
fn sound(format: Format) -> String {
    let channels = match format.channels {
        1 => "单声道".to_string(),
        2 => "双声道".to_string(),
        other => format!("{other} 声道"),
    };
    format!("{} Hz {channels}", format.sample_rate)
}

/// 各路声音的名称。
const LANES: [(Lane, &str); 4] = [
    (Lane::Media, "媒体"),
    (Lane::Guidance, "播报"),
    (Lane::Voice, "语音助手"),
    (Lane::Call, "通话"),
];

/// 手机打开的一路声音的名称：它对应的一路，以及流的种类的编号。
fn stream(opened: &Opened) -> String {
    let lanes = LANES.iter().filter(|(lane, _)| *lane == opened.lane);
    let lane = lanes.map(|(_, name)| *name).next().unwrap_or_default();
    format!("{lane}（流 {}）", opened.kind.number())
}

/// 手机打开的一路声音，写成一行文字：手机指定的格式，是否交给车机、解码为何种格式；它在该路上请求车机麦克风的
/// 声音时，另说明向车机索取的格式，或说明车机的麦克风没有可用的格式。
fn opened(opened: &Opened) -> String {
    let wire = Format {
        sample_rate: opened.wire.sample_rate,
        channels: opened.wire.channels,
    };
    let (coding, compressed) = match opened.wire.codec {
        Coding::Pcm => ("未压缩", false),
        Coding::Opus => ("Opus", true),
        Coding::AacLc => ("AAC-LC", true),
    };
    let delivered = match opened.forward {
        Some(_) if !compressed => String::new(),
        Some(format) => format!("，解码为 {}", sound(format)),
        None => "，不交给车机".to_string(),
    };
    let microphone = match opened.microphone {
        Microphone::Unasked => String::new(),
        Microphone::Asked(format) => {
            let coded = if compressed {
                "，编码之后送回"
            } else {
                ""
            };
            format!("；麦克风 {}{coded}", sound(format))
        }
        Microphone::Unusable => "；手机请求麦克风的声音，车机的麦克风没有可用的格式".to_string(),
    };
    let name = stream(opened);
    format!(
        "手机打开声音：{name}，{coding} {}{delivered}{microphone}",
        sound(wire)
    )
}

/// 手机打开的一路声音上已有包到达时，写成一行文字：该路的声音是否已开始交给车机。
fn arrived(opened: &Opened) -> Option<String> {
    let delivered = match (opened.delivered, opened.forward) {
        (true, _) => "并交给车机",
        (false, Some(_)) => "，尚未交给车机",
        (false, None) => "",
    };
    let line = format!("手机的声音开始到达{delivered}：{}", stream(opened));
    opened.arrived.then_some(line)
}

/// 车机麦克风的声音已开始在手机打开的一路声音上送回手机时，写成一行文字。
fn returned(opened: &Opened) -> Option<String> {
    let line = format!("车机麦克风的声音开始送回手机：{}", stream(opened));
    opened.returned.then_some(line)
}

/// 手机已打开的各路声音，写成文字，按打开的顺序：每一路一行；该路上已有包到达、车机麦克风的声音已开始
/// 在该路上送回手机时，各另有一行。
pub fn sounds(now: &[Opened]) -> Vec<String> {
    let lines = |sound| [Some(opened(sound)), arrived(sound), returned(sound)];
    now.iter().flat_map(lines).flatten().collect()
}

/// `news` 中此前没有给出过的各行：它们随即记入 `told`，此后不再给出。
fn unsaid(mut news: Vec<String>, told: &mut Vec<String>) -> Vec<String> {
    news.retain(|line| !told.contains(line));
    told.extend(news.iter().cloned());
    news
}

/// 画面的编码方式的名称。
fn codec(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "H.264",
        Codec::H265 => "H.265",
    }
}

/// 计划中的各路声音：各自的名称与格式。
fn lanes(plan: &Plan) -> impl Iterator<Item = (&'static str, Format)> + '_ {
    let planned = |(lane, name): &(Lane, &'static str)| Some((*name, (*plan.audio.get(*lane))?));
    LANES.iter().filter_map(planned)
}

/// 计划中的麦克风可用的各种格式，写成文字。
fn microphones(plan: &Plan) -> Vec<String> {
    plan.microphone.iter().copied().map(sound).collect()
}

/// 计划中的各种输入的名称。
fn inputs(plan: &Plan) -> Vec<&'static str> {
    let kinds = [
        (plan.inputs.touch, "触控"),
        (plan.inputs.keys, "按键"),
        (plan.inputs.rotary, "旋钮"),
    ];
    let planned = kinds
        .iter()
        .filter_map(|(planned, name)| planned.then_some(*name));
    planned.collect()
}

/// 一次投屏的计划，写成文字：画面、各路声音、麦克风与输入。
pub fn plan(plan: &Plan) -> String {
    let picture = plan.video.map_or("没有画面".to_string(), |video| {
        let (width, height) = (video.size.width, video.size.height);
        format!(
            "画面 {width}×{height}，每秒 {} 帧，{}",
            video.frame_rate,
            codec(video.codec)
        )
    });
    let planned = lanes(plan).map(|(name, format)| format!("{name} {}", sound(format)));
    let sounds = match planned.collect::<Vec<_>>() {
        none if none.is_empty() => "没有声音".to_string(),
        sounds => format!("声音：{}", sounds.join("、")),
    };
    let microphone = match microphones(plan) {
        none if none.is_empty() => "不使用麦克风".to_string(),
        formats => format!("麦克风：{}", formats.join("、")),
    };
    let inputs = match inputs(plan) {
        none if none.is_empty() => "没有输入".to_string(),
        kinds => format!("输入：{}", kinds.join("、")),
    };
    format!("{picture}；{sounds}；{microphone}；{inputs}")
}

/// 一次投屏的计划，写成各项的名称与取值：画面的大小、帧率与编码方式，各路声音，麦克风，输入。
/// 计划中没有的一项不列出。
pub fn facts(plan: &Plan) -> Vec<(String, String)> {
    let mut facts = Vec::new();
    let mut fact = |term: &str, value: String| facts.push((term.to_string(), value));
    if let Some(video) = plan.video {
        let (width, height) = (video.size.width, video.size.height);
        fact("画面", format!("{width} × {height}"));
        fact("帧率", format!("每秒 {} 帧", video.frame_rate));
        fact("编码", codec(video.codec).to_string());
    }
    let heard: Vec<&str> = lanes(plan).map(|(name, _)| name).collect();
    if !heard.is_empty() {
        fact("声音", heard.join("、"));
    }
    let microphones = microphones(plan);
    if !microphones.is_empty() {
        fact("麦克风", microphones.join("、"));
    }
    let inputs = inputs(plan);
    if !inputs.is_empty() {
        fact("输入", inputs.join("、"));
    }
    facts
}

/// 会话上报的一项事件，写成一行文字。两侧可否投屏的变化已体现在状态中，没有相应的一行。
pub fn event(event: &Event) -> Option<String> {
    let line = match event {
        Event::Ready { .. } => return None,
        Event::Started(planned) => format!("投屏开始：{}", plan(planned)),
        Event::Replanned(planned) => format!("投屏的内容有变化：{}", plan(planned)),
        Event::Liveness { side, liveness } => match liveness {
            Liveness::Alive => format!("{}恢复应答", peer(*side)),
            Liveness::Suspect => format!("{}迟迟没有应答", peer(*side)),
        },
        Event::Progress(Progress::FirstPicture) => "第一帧画面已交给车机".to_string(),
        Event::Ended { reason, origin } => format!("投屏结束：{}", why(*reason, *origin)),
    };
    Some(line)
}

/// 以一行文字说明转接盒的状态。
pub fn state(status: &Status) -> String {
    format!("状态：{}", phase(status))
}

/// 把得知的一件事写成若干行文字。两侧可否投屏的变化已体现在状态中，不另行写出。
pub fn lines(seen: Seen) -> Vec<String> {
    match seen {
        Seen::Event(told) => Vec::from_iter(event(told)),
        Seen::Status(status) => Vec::from([state(status)]),
        Seen::Told(lines) => lines.to_vec(),
        // 配对口令不写入日志。
        Seen::Asked(change) => {
            let what = match change {
                Change::Name(name) => format!("名称改为「{name}」"),
                Change::Pin(_) => "更改配对口令".to_string(),
                Change::Forget => "忘记已配对的手机".to_string(),
            };
            Vec::from([format!("配置页：{what}；重新启动")])
        }
    }
}

/// 公布服务的状态机上方的边界。
type Publishing = Control<discovery::Command, discovery::Event>;

/// 无法公布服务时给出的说明。
const UNPUBLISHED: &str = "服务无法公布：名称或附加说明不符合要求";

/// 可以留意的一台状态机：其中有一台受监督的转接盒。
pub trait Watched: Machine<Up: Boundary<Lane: Never>> {
    /// 转接盒的内容源。
    type Source: Hosting;
    /// 转接盒朝车机的一侧。
    type Car: Facing;

    /// 其中受监督的转接盒。
    fn supervised(&self) -> &Supervised<Self::Source, Self::Car>;

    /// 把它上报的一件事交给 `report`。
    fn tell(event: &NoticeOf<Self::Up>, report: &mut dyn FnMut(Seen));

    /// 把运行期间得知的一件事记入它的运行日志的命令：带有配置页时，页面上因此可以查看。
    /// 它没有运行日志，或该事写不成文字时没有。
    fn note(seen: Seen) -> Option<RequestOf<Self::Up>>;
}

impl<S, C> Watched for Supervised<S, C>
where
    S: Hosting,
    C: Facing,
    Supervised<S, C>: Machine<Up = Control<supervisor::Command, supervisor::Event>>,
{
    type Source = S;
    type Car = C;

    fn supervised(&self) -> &Supervised<S, C> {
        self
    }

    fn tell(event: &supervisor::Event, report: &mut dyn FnMut(Seen)) {
        match event {
            supervisor::Event::Session(event) => report(Seen::Event(event)),
            supervisor::Event::Status(status) => report(Seen::Status(status)),
        }
    }

    fn note(_: Seen) -> Option<supervisor::Command> {
        None
    }
}

impl<M, B, L> Watched for Consoled<M, B, L>
where
    M: Watched<Up = Control<supervisor::Command, supervisor::Event>>,
    B: Machine<Up = Bonding>,
    L: Machine<Up = Panel>,
    Consoled<M, B, L>: Machine<Up = Managed>,
{
    type Source = M::Source;
    type Car = M::Car;

    fn supervised(&self) -> &Supervised<M::Source, M::Car> {
        self.lower().left().supervised()
    }

    fn tell(event: &Either<supervisor::Event, Change>, report: &mut dyn FnMut(Seen)) {
        match event {
            Either::Left(event) => M::tell(event, report),
            Either::Right(change) => report(Seen::Asked(change)),
        }
    }

    fn note(seen: Seen) -> Option<RequestOf<Managed>> {
        let lines = lines(seen);
        (!lines.is_empty()).then_some(Either::Right(lines))
    }
}

impl<M> Watched for Discoverable<M>
where
    M: Watched,
    Discoverable<M>: Machine<Up = Both<M::Up, Publishing>>,
{
    type Source = M::Source;
    type Car = M::Car;

    fn supervised(&self) -> &Supervised<M::Source, M::Car> {
        self.left().supervised()
    }

    fn tell(event: &Either<NoticeOf<M::Up>, discovery::Event>, report: &mut dyn FnMut(Seen)) {
        match event {
            Either::Left(event) => M::tell(event, report),
            Either::Right(discovery::Event::Unusable) => {
                report(Seen::Told(&[UNPUBLISHED.to_string()]));
            }
        }
    }

    fn note(seen: Seen) -> Option<Either<RequestOf<M::Up>, discovery::Command>> {
        M::note(seen).map(Either::Left)
    }
}

/// 一台状态机对对端的了解的类型。
type KnownOf<T> = <T as Telling>::Known;

/// 留意转接盒 `M` 时所用的 [`Noticed`]：对车机与对手机的了解的类型分别取自它朝车机与朝手机的一侧。
pub type NoticedOf<M> = Noticed<
    KnownOf<<<M as Watched>::Car as Facing>::Sink>,
    KnownOf<<<M as Watched>::Source as Hosting>::Host>,
>;

/// 运行期间留意到的内容：转接盒对车机的了解（类型为 `K`）、对手机的了解（类型为 `P`），
/// 以及手机已打开的各路声音。
#[derive(Default)]
pub struct Noticed<K, P = ()> {
    known: K,
    /// 关于车机已经给出的各行。
    told: Vec<String>,
    phone: P,
    /// 关于手机已经给出的各行。
    introduced: Vec<String>,
    /// 至今开始过的投屏的次数。
    projections: u32,
    heard: Vec<Opened>,
    /// 本次投屏之内关于声音已经给出的各行。
    voiced: Vec<String>,
    /// 车机经 USB 线缆接入的次数。
    attachments: u32,
    preflight: Preflight,
    /// 车机本次接入之内关于配对服务已经给出的各行。
    checked: Vec<String>,
}

/// 一侧的了解有变化时，关于该侧的对端尚未给出的各行：`known` 是上一次查看时的了解，`told` 是已经给出的各行。
fn learned<T: Telling>(telling: &T, known: &mut T::Known, told: &mut Vec<String>) -> Vec<String> {
    if telling.known() == known {
        return Vec::new();
    }
    *known = telling.known().clone();
    unsaid(telling.told(known), told)
}

impl<K: Clone + PartialEq, P: Clone + PartialEq> Noticed<K, P> {
    /// 自上一次查看以来，关于车机与手机新得知的内容（见 [`Telling::told`]）、车机一侧的主机在配对服务上的核对
    /// （见 [`cable::describe`]）与手机已打开的各路声音的变化（见 [`sounds`]），逐行说明。
    /// 关于车机或手机的一行，内容相同的只给出一次；关于配对服务的一行，内容相同的在车机经线缆的一次接入之内
    /// 只给出一次；关于声音的一行，内容相同的在一次投屏之内只给出一次。
    ///
    /// 得知新的一次投屏已经开始时，该次查看不说明声音：已打开的各路声音自下一次查看起重新说明，
    /// 其时投屏开始的事件已经交给调用方。各项均没有变化时没有任何一行：只是逐项比较，不分配内存。
    pub fn notice<M>(&mut self, machine: &M) -> Vec<String>
    where
        M: Watched,
        <M::Car as Facing>::Sink: Telling<Known = K>,
        <M::Source as Hosting>::Host: Telling<Known = P>,
    {
        let assembled: &Assembled<M::Source, M::Car> = machine.supervised().lower();
        let (source, car) = (assembled.lower().left(), assembled.lower().right());
        let mut news = learned(car.sink(), &mut self.known, &mut self.told);
        news.append(&mut learned(
            source.host(),
            &mut self.phone,
            &mut self.introduced,
        ));
        if let Some(cable) = car.cable() {
            news.extend(self.preflight(cable));
        }
        let projections = assembled.upper().projections();
        if projections != self.projections {
            self.projections = projections;
            self.heard.clear();
            self.voiced.clear();
            return news;
        }
        if let Some(receiver) = source.receiver() {
            news.extend(self.sounds(receiver));
        }
        news
    }

    /// 主机在配对服务上的核对有进展时，关于配对服务在车机本次接入之内尚未给出的各行。
    fn preflight(&mut self, cable: &Tethered) -> Vec<String> {
        let attachments = cable.lower().attachments();
        if attachments != self.attachments {
            self.attachments = attachments;
            self.checked.clear();
        }
        let now = cable.upper().preflight();
        if now == self.preflight {
            return Vec::new();
        }
        self.preflight = now;
        unsaid(cable::describe(&now), &mut self.checked)
    }

    /// 手机已打开的各路声音有变化时，关于声音在本次投屏之内尚未给出的各行。
    fn sounds(&mut self, receiver: &Receiver) -> Vec<String> {
        if receiver.sounds().eq(self.heard.iter().copied()) {
            return Vec::new();
        }
        self.heard.clear();
        self.heard.extend(receiver.sounds());
        unsaid(sounds(&self.heard), &mut self.voiced)
    }
}

/// 运行到时刻 `until`，不给出时一直运行；其间监督器上报的状态、会话上报的事件，以及关于车机与手机
/// 新得知的内容、手机新打开的各路声音（见 [`Noticed`]），交给 `report`。
///
/// 使用者在配置页上提出更改时不再运行，返回该项更改：它须重新组装转接盒方能生效，由调用方办理。
/// 运行到 `until` 时没有。
pub fn watch<M, P, R>(
    driver: &mut Driver<M, P, R>,
    until: Option<Instant>,
    report: impl FnMut(Seen),
) -> Option<Change>
where
    M: Watched,
    P: Port<M::Down>,
    R: Reactor,
{
    watch_with(driver, until, |_| Vec::new(), report)
}

/// 同 [`watch`]，另在每一轮驱动之间以各个端口调用 `inspect`：它逐行说明端口新出现的故障
/// （例如须保留的内容未能保存），各行交给 `report`。没有新的故障时它不给出任何一行。
///
/// 端口的故障不经状态机上报：转接盒一直运行，没有结束的时刻，故障须在运行期间说明。
pub fn watch_with<M, P, R>(
    driver: &mut Driver<M, P, R>,
    until: Option<Instant>,
    mut inspect: impl FnMut(&P) -> Vec<String>,
    mut report: impl FnMut(Seen),
) -> Option<Change>
where
    M: Watched,
    P: Port<M::Down>,
    R: Reactor,
{
    let mut noticed = NoticedOf::<M>::default();
    loop {
        // 本轮得知的每一件事交给调用方，并记入转接盒的运行日志。
        let mut notes = Vec::new();
        let mut tell = |seen: Seen| {
            notes.extend(M::note(seen));
            report(seen);
        };
        let news = inspect(driver.ports());
        if !news.is_empty() {
            tell(Seen::Told(&news));
        }
        let news = noticed.notice(driver.machine());
        if !news.is_empty() {
            tell(Seen::Told(&news));
        }
        let mut asked = None;
        for event in driver.take_events() {
            M::tell(&event, &mut |seen| {
                if let Seen::Asked(change) = seen {
                    asked = Some(change.clone());
                }
                tell(seen);
            });
        }
        if asked.is_some() {
            return asked;
        }
        for note in notes {
            driver.command(note);
        }
        match until {
            Some(end) if driver.now() >= end => return None,
            Some(end) => driver.turn_until(end),
            None => driver.turn(),
        }
    }
}

#[cfg(test)]
mod tests {
    use box_model::video::Size;
    use box_types::Missing;

    use crate::console::{consoled, Shown, Window};
    use crate::discovery::discoverable;
    use crate::easyconn::Invited;
    use crate::replay::{Clip, Replay};
    use crate::replay_easyconn::player;
    use crate::supervisor::{supervise, Policy};
    use proto_easyconn::car::Car;
    use proto_easyconn::sink::{Settings, Sink};

    use super::*;

    /// 回放接入、亿连接出的转接盒，其上是监督器。
    type Playing = Supervised<Replay, Invited>;
    /// 带有配置页的转接盒；设备不具备配对所用的硬件。
    type WithPage = Consoled<Playing, Missing<Bonding>, Missing<Panel>>;

    fn playing() -> Playing {
        let stream = [
            &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0xAC][..],
            &[0, 0, 0, 1, 0x68, 0xEE, 0x3C],
            &[0, 0, 0, 1, 0x65, 0x88, 0x84],
        ]
        .concat();
        let size = Size {
            width: 1904,
            height: 672,
        };
        let clip = Clip::new(size, 25, &stream).expect("码流可用");
        let car = std::net::Ipv4Addr::new(192, 0, 2, 2).into();
        supervise(player(clip, car, "org.example.box"), Policy::default())
    }

    #[test]
    fn each_sound_the_phone_has_opened_is_told_in_a_line() {
        use proto_carplay::audio::Format as Wire;
        use proto_carplay::streams::Kind;

        let format = |sample_rate, channels| Format {
            sample_rate,
            channels,
        };
        let wire = |codec, sample_rate, channels| Wire {
            codec,
            sample_rate,
            channels,
        };
        let (speech, stereo) = (format(16_000, 1), format(48_000, 2));
        let music = Opened {
            kind: Kind::Main,
            lane: Lane::Media,
            wire: wire(Coding::Pcm, 48_000, 2),
            forward: Some(stereo),
            microphone: Microphone::Unasked,
            arrived: false,
            delivered: false,
            returned: false,
        };
        let call = Opened {
            kind: Kind::Main,
            lane: Lane::Call,
            wire: wire(Coding::Opus, 24_000, 1),
            forward: Some(speech),
            microphone: Microphone::Asked(speech),
            arrived: false,
            delivered: false,
            returned: false,
        };
        let prompt = Opened {
            kind: Kind::Alternate,
            lane: Lane::Guidance,
            wire: wire(Coding::Opus, 48_000, 1),
            forward: None,
            microphone: Microphone::Unasked,
            arrived: false,
            delivered: false,
            returned: false,
        };
        let nothing: [String; 0] = [];

        assert_eq!(sounds(&[]), nothing);
        assert_eq!(
            sounds(&[music]),
            ["手机打开声音：媒体（流 100），未压缩 48000 Hz 双声道"]
        );
        // 按打开的顺序，每一路一行。
        assert_eq!(
            sounds(&[prompt, call]),
            [
                "手机打开声音：播报（流 101），Opus 48000 Hz 单声道，不交给车机",
                "手机打开声音：通话（流 100），Opus 24000 Hz 单声道，解码为 16000 Hz 单声道；\
                 麦克风 16000 Hz 单声道，编码之后送回"
            ]
        );
        // 未压缩而不交给车机的、未压缩而使用麦克风的、转接盒不解码的格式、语音助手一路。
        let others = [
            (
                Opened {
                    wire: wire(Coding::Pcm, 44_100, 2),
                    forward: None,
                    ..music
                },
                "手机打开声音：媒体（流 100），未压缩 44100 Hz 双声道，不交给车机",
            ),
            (
                Opened {
                    wire: wire(Coding::Pcm, 16_000, 1),
                    ..call
                },
                "手机打开声音：通话（流 100），未压缩 16000 Hz 单声道；麦克风 16000 Hz 单声道",
            ),
            (
                Opened {
                    kind: Kind::MainHigh,
                    wire: wire(Coding::AacLc, 44_100, 2),
                    forward: None,
                    ..music
                },
                "手机打开声音：媒体（流 102），AAC-LC 44100 Hz 双声道，不交给车机",
            ),
            (
                Opened {
                    lane: Lane::Voice,
                    wire: wire(Coding::Opus, 24_000, 1),
                    forward: Some(format(24_000, 1)),
                    microphone: Microphone::Unasked,
                    ..call
                },
                "手机打开声音：语音助手（流 100），Opus 24000 Hz 单声道，解码为 24000 Hz 单声道",
            ),
            // 手机请求麦克风的声音，车机的麦克风没有可用的格式：未压缩的一路与 Opus 的一路。
            (
                Opened {
                    wire: wire(Coding::Pcm, 24_000, 1),
                    forward: Some(format(24_000, 1)),
                    microphone: Microphone::Unusable,
                    ..call
                },
                "手机打开声音：通话（流 100），未压缩 24000 Hz 单声道；\
                 手机请求麦克风的声音，车机的麦克风没有可用的格式",
            ),
            (
                Opened {
                    microphone: Microphone::Unusable,
                    ..call
                },
                "手机打开声音：通话（流 100），Opus 24000 Hz 单声道，解码为 16000 Hz 单声道；\
                 手机请求麦克风的声音，车机的麦克风没有可用的格式",
            ),
        ];
        for (sound, line) in others {
            assert_eq!(sounds(&[sound]), [line]);
        }
    }

    #[test]
    fn what_has_begun_on_a_stream_is_told_in_lines_of_its_own() {
        use proto_carplay::audio::Format as Wire;
        use proto_carplay::streams::Kind;

        let stereo = Format {
            sample_rate: 48_000,
            channels: 2,
        };
        let wire = Wire {
            codec: Coding::Pcm,
            sample_rate: 48_000,
            channels: 2,
        };
        let music = Opened {
            kind: Kind::Main,
            lane: Lane::Media,
            wire,
            forward: Some(stereo),
            microphone: Microphone::Unasked,
            arrived: false,
            delivered: false,
            returned: false,
        };
        let buffered = Opened {
            kind: Kind::MainHigh,
            forward: None,
            ..music
        };
        let opened = "手机打开声音：媒体（流 100），未压缩 48000 Hz 双声道";
        let unplayed = "手机打开声音：媒体（流 102），未压缩 48000 Hz 双声道，不交给车机";
        let arrived = |sound: Opened, delivered| Opened {
            arrived: true,
            delivered,
            ..sound
        };

        // 尚无包到达：只有打开的一行。
        assert_eq!(sounds(&[music]), [opened]);
        // 到达并已交给车机；到达而尚未交给车机（例如各包无法解码）。
        assert_eq!(
            sounds(&[arrived(music, true)]),
            [opened, "手机的声音开始到达并交给车机：媒体（流 100）"]
        );
        assert_eq!(
            sounds(&[arrived(music, false)]),
            [opened, "手机的声音开始到达，尚未交给车机：媒体（流 100）"]
        );
        // 不交给车机的一路：只说明到达。
        assert_eq!(
            sounds(&[arrived(buffered, false)]),
            [unplayed, "手机的声音开始到达：媒体（流 102）"]
        );
        // 车机麦克风的声音已开始在该路上送回手机：另有一行，排在该路的其余各行之后。
        let voiced = |sound: Opened| Opened {
            returned: true,
            ..sound
        };
        let returned = "车机麦克风的声音开始送回手机：媒体（流 100）";
        assert_eq!(sounds(&[voiced(music)]), [opened, returned]);
        assert_eq!(
            sounds(&[voiced(arrived(music, true))]),
            [
                opened,
                "手机的声音开始到达并交给车机：媒体（流 100）",
                returned
            ]
        );
        // 各路依次写出，每一路的各行相邻。
        assert_eq!(
            sounds(&[arrived(buffered, false), music, arrived(music, true)]),
            [
                unplayed,
                "手机的声音开始到达：媒体（流 102）",
                opened,
                opened,
                "手机的声音开始到达并交给车机：媒体（流 100）"
            ]
        );
    }

    #[test]
    fn a_line_given_before_is_not_given_again() {
        let lines =
            |words: &[&str]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
        let mut told = Vec::new();

        assert_eq!(unsaid(lines(&["甲", "乙"]), &mut told), ["甲", "乙"]);
        assert_eq!(unsaid(lines(&["乙", "丙", "甲"]), &mut told), ["丙"]);
        assert_eq!(unsaid(lines(&["丙"]), &mut told), [] as [&str; 0]);
        assert_eq!(unsaid(Vec::new(), &mut told), [] as [&str; 0]);
        assert_eq!(told, ["甲", "乙", "丙"]);
    }

    /// 经 `tell` 交给调用方的各项状态。
    fn statuses(tell: impl FnOnce(&mut dyn FnMut(Seen))) -> Vec<Status> {
        let mut seen = Vec::new();
        tell(&mut |told: Seen| match told {
            Seen::Status(status) => seen.push(*status),
            Seen::Event(_) | Seen::Told(_) | Seen::Asked(_) => panic!("只应当给出状态"),
        });
        seen
    }

    #[test]
    fn what_is_told_about_the_car_follows_the_settings_of_the_side_facing_it() {
        use proto_easyconn::capture::Config;
        use proto_easyconn::car::Medium;
        let wired = Settings {
            medium: Medium::Wired,
            max_frame_rate: 20,
            ..Settings::default()
        };
        let mut known = Car::default();
        known.configure(Config::h264(800, 480));

        let told = Sink::new(wired).told(&known);

        let concluded = told.last().expect("有结论");
        assert!(concluded.contains("每秒至多 20 帧"), "{concluded}");
        assert!(concluded.contains("6 秒没有数据时判定掉线"), "{concluded}");
    }

    #[test]
    fn a_box_with_a_page_is_watched_as_the_supervised_box_inside_it() {
        let status = Status {
            phase: Phase::Held,
            flowing: false,
            source: true,
            sink: false,
            ended: None,
            failures: 2,
        };
        let event = supervisor::Event::Status(status);

        let shown = Shown {
            name: "样机",
            pin: Some("3939"),
            caution: None,
        };
        let with_page: WithPage = consoled(
            playing(),
            shown,
            Some(80),
            Window::default(),
            Missing::new(),
            Missing::new(),
        );
        assert!(std::ptr::eq(
            with_page.supervised(),
            with_page.lower().left()
        ));
        let event = Either::Left(event);
        assert_eq!(statuses(|report| WithPage::tell(&event, report)), [status]);

        // 其旁并排有公布服务的状态机时同样如此。
        let found = discoverable(with_page, 7);
        assert!(std::ptr::eq(
            found.supervised(),
            found.left().lower().left()
        ));
        let event = Either::Left(event);
        let told = statuses(|report| Discoverable::<WithPage>::tell(&event, report));
        assert_eq!(told, [status]);
    }

    #[test]
    fn what_is_told_is_noted_only_by_a_box_that_has_a_page() {
        let told = ["第一行".to_string(), "第二行".to_string()];
        let seen = Seen::Told(&told);

        // 没有配置页：没有运行日志可记。
        assert_eq!(Playing::note(seen), None);
        assert_eq!(Discoverable::<Playing>::note(seen), None);
        // 带有配置页：记入的是写成文字的各行；旁边并排有公布服务的状态机时同样如此。
        assert_eq!(WithPage::note(seen), Some(Either::Right(told.to_vec())));
        let beside = Discoverable::<WithPage>::note(seen);
        assert_eq!(beside, Some(Either::Left(Either::Right(told.to_vec()))));
        // 写不成文字的事不记。
        let ready = Event::Ready {
            side: Side::Sink,
            ready: true,
        };
        assert_eq!(WithPage::note(Seen::Event(&ready)), None);
        assert_eq!(WithPage::note(Seen::Told(&[])), None);
    }

    /// 经 `tell` 交给调用方的各项更改。
    fn asked(tell: impl FnOnce(&mut dyn FnMut(Seen))) -> Vec<Change> {
        let mut changes = Vec::new();
        tell(&mut |seen: Seen| match seen {
            Seen::Asked(change) => changes.push(change.clone()),
            Seen::Event(_) | Seen::Status(_) | Seen::Told(_) => panic!("只应当给出更改"),
        });
        changes
    }

    #[test]
    fn a_change_asked_on_the_page_is_told_whatever_stands_beside_the_box() {
        let change = Change::Name("后排的屏".to_string());
        let expected = std::slice::from_ref(&change);

        let event = Either::Right(change.clone());
        assert_eq!(asked(|report| WithPage::tell(&event, report)), expected);
        let event = Either::Left(event);
        let told = asked(|report| Discoverable::<WithPage>::tell(&event, report));
        assert_eq!(told, expected);
    }

    #[test]
    fn a_change_is_written_in_one_line_that_does_not_give_the_pin_away() {
        let line = |change: Change| lines(Seen::Asked(&change));

        assert_eq!(
            line(Change::Name("后排的屏".to_string())),
            ["配置页：名称改为「后排的屏」；重新启动"]
        );
        assert_eq!(
            line(Change::Pin("2468".to_string())),
            ["配置页：更改配对口令；重新启动"]
        );
        assert_eq!(line(Change::Forget), ["配置页：忘记已配对的手机；重新启动"]);
    }

    #[test]
    fn a_service_that_cannot_be_published_is_told_in_one_line() {
        let mut lines: Vec<String> = Vec::new();
        let mut report = |seen: Seen| match seen {
            Seen::Told(told) => lines.extend(told.iter().cloned()),
            Seen::Event(_) | Seen::Status(_) | Seen::Asked(_) => panic!("只应当给出说明"),
        };
        let unusable = Either::Right(discovery::Event::Unusable);

        Discoverable::<Supervised<Replay, Invited>>::tell(&unusable, &mut report);

        assert_eq!(lines, [UNPUBLISHED]);
    }
}
