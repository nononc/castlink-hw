//! 两个接收端同时接收投屏：主接收端决定计划，旁观的接收端观看同一路画面。
//!
//! 转接盒可以同时设有两种接收端，例如车机与浏览器。会话只面对一个接收端：[`Together`] 位于二者之上，
//! 下方左边是主接收端，右边是旁观的接收端，上方只有一个接收端的边界。
//!
//! 一次投屏由其中一方决定计划：向上报告的是它的能力，会话的要求下达给它，它的报告向上传递。
//!
//! - 主接收端的对端在场时，由它决定计划。
//! - 旁观的接收端的对端同时在场时，它观看同一路画面。计划中的画面在它可以显示的范围之内时
//!   （编码方式是它报告过的一种，大小不超过构造时给出的上限），向它下达只有画面与触控的计划，
//!   此后画面的配置与每一帧画面同时交给它，主接收端在先；它在投屏期间到来时，另把最近一份画面的配置
//!   交给它，并向上请求一个关键帧。画面不在它可以显示的范围之内时，它不接收；计划改变之后不在该范围
//!   之内时，它被要求停止。
//! - 旁观的接收端观看期间，它的输入与它对关键帧的请求向上传递，其余的报告不向上传递；它结束时不向上报告。
//!   它的触点的编号加上 [`APART`]：两个接收端上同时按下的手指互不混淆。
//! - 触控以主接收端为先。主接收端上有手指按下期间，旁观的接收端新按下的手指不向上传递，直到抬起为止；
//!   它此前按下而尚未抬起的手指在主接收端的手指按下时被取消。它不再观看而投屏仍在进行时，它尚未抬起的
//!   手指同样被取消：内容源一侧因此不留有不再抬起的手指。
//! - 主接收端的对端不在场时，由旁观的接收端决定计划：它独自接收。
//! - 决定计划的一方更换时，正在进行的投屏到此结束，下一次投屏按新的一方的能力开始：
//!   - 旁观的接收端独自接收期间主接收端的对端到来：计划已下达的，旁观的接收端被要求停止，向上报告结束
//!     （[`EndReason::Superseded`]），随即报告主接收端的能力；计划尚未下达的，只报告主接收端的能力，
//!     旁观的接收端的能力继续保留，计划下达时它观看。
//!   - 主接收端报告结束：向上报告。正在观看的旁观的接收端被要求停止，它再次报告能力时由它决定计划；
//!     没有在观看而对端在场的，随即向上报告它的能力。
//! - 会话要求停止时，已开始的各个接收端均被要求停止，此后各自须再次报告能力。此前由主接收端决定计划的，
//!   它在 [`RETURN`] 之内保有优先：其间旁观的接收端报告的能力予以保留，不向上报告；主接收端在此期间
//!   报告结束、或期限已过时，才向上报告。投屏因此不因一次重新开始而改由旁观的接收端决定计划。
//! - 没有决定计划的一方时，会话的要求无处下达，予以丢弃；计划尚未下达时到达的内容同样丢弃。
//!
//! 旁观的接收端的对端不在场时，每一项内容只多出一次判断：没有内容被复制，也没有定时的唤醒。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::mem;
use core::time::Duration;

use box_model::audio::PerLane;
use box_model::capability::{Plan, SinkOffer};
use box_model::endpoint::{Content, Feedback, SinkEnd, SinkNotice, SinkRequest};
use box_model::input::{Input as Entered, InputKinds, Phase, Point, Touch};
use box_model::status::EndReason;
use box_model::video::{Size, VideoConfig};
use box_types::{Both, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

/// 会话要求停止之后，此前决定计划的主接收端在这段时间之内保有优先。
pub const RETURN: Duration = Duration::from_secs(10);

/// 旁观的接收端观看期间，它的触点的编号加上该值。两个接收端各自的编号均小于该值时互不重复。
pub const APART: u8 = 0x80;

/// 下方的两个接收端之一。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// 主接收端。
    Main,
    /// 旁观的接收端。
    Aside,
}

/// 使两个接收端同时接收的一层。
pub struct Together {
    outputs: VecDeque<OutputOf<Together>>,
    /// 旁观的接收端可以显示的画面的上限。
    largest: Size,
    /// 旁观的接收端最近报告的能力，此后它既没有报告结束，也没有被要求停止。
    aside: Option<SinkOffer>,
    /// 决定计划的一方：它的能力已向上报告，此后它既没有报告结束，也没有被要求停止。
    leading: Option<Side>,
    /// 会话下达的计划。
    plan: Option<Plan>,
    /// 该计划之下最近一份画面的配置。
    config: Option<VideoConfig>,
    /// 旁观的接收端已按正在进行的计划开始：由它决定计划时按该计划，否则按只有画面与触控的计划观看。
    started: bool,
    /// 主接收端保有优先的期限。
    awaited: Option<Instant>,
    /// 正在处理的一项输入使旁观的接收端在投屏期间开始观看：处理结束之前向上请求一个关键帧。
    behind: bool,
    /// 主接收端上处于按下状态的各个触点的编号。
    pressed: Vec<u8>,
    /// 旁观的接收端观看期间按下、已向上传递而尚未抬起的各个触点：它报告的编号与最近的位置。
    held: Vec<(u8, Point)>,
}

impl Together {
    /// 旁观的接收端可以显示大小不超过 `largest` 的画面。
    pub fn new(largest: Size) -> Self {
        Together {
            outputs: VecDeque::new(),
            largest,
            aside: None,
            leading: None,
            plan: None,
            config: None,
            started: false,
            awaited: None,
            behind: false,
            pressed: Vec::new(),
            held: Vec::new(),
        }
    }

    /// 决定计划的一方。
    pub fn leading(&self) -> Option<Side> {
        self.leading
    }

    /// 旁观的接收端是否正在观看主接收端决定的画面。
    pub fn watching(&self) -> bool {
        self.started && self.leading == Some(Side::Main)
    }

    fn ask(&mut self, side: Side, request: SinkRequest) {
        let request = match side {
            Side::Main => Either::Left(request),
            Side::Aside => Either::Right(request),
        };
        self.outputs.push_back(Output::Below(request));
    }

    fn report(&mut self, notice: SinkNotice) {
        self.outputs.push_back(Output::Above(notice));
    }

    /// 没有决定计划的一方、主接收端也不保有优先时，旁观的接收端在场的，由它决定计划：它的能力向上报告。
    fn promote(&mut self) {
        if self.leading.is_some() || self.awaited.is_some() {
            return;
        }
        if let Some(offer) = self.aside.clone() {
            self.leading = Some(Side::Aside);
            self.report(SinkNotice::Offer(offer));
        }
    }

    /// 保有优先的期限已过：旁观的接收端保留的能力向上报告。
    fn expire(&mut self, now: Instant) {
        if self.awaited.is_some_and(|until| until <= now) {
            self.awaited = None;
            self.promote();
        }
    }

    /// 要求旁观的接收端停止：此后它须再次报告能力。
    fn dismiss(&mut self, reason: EndReason) {
        self.ask(Side::Aside, SinkRequest::Stop(reason));
        (self.aside, self.started) = (None, false);
    }

    /// 正在进行的投屏到此结束：计划与画面的配置作废，已开始的旁观的接收端被要求停止。
    /// 记录的各个触点随之作废：内容源同样结束，不必逐一取消。
    fn conclude(&mut self, reason: EndReason) {
        (self.plan, self.config) = (None, None);
        self.pressed.clear();
        self.held.clear();
        if self.started {
            self.dismiss(reason);
        }
    }

    /// 取消旁观的接收端尚未抬起的各个触点：逐一向上报告取消。
    fn release(&mut self) {
        // 记录所占的空间留待此后按下的触点使用。
        let mut held = mem::take(&mut self.held);
        for (pointer, point) in held.drain(..) {
            let touch = Touch {
                pointer: pointer | APART,
                phase: Phase::Cancelled,
                point,
            };
            self.report(SinkNotice::Feedback(Feedback::Input(Entered::Touch(touch))));
        }
        self.held = held;
    }

    /// 主接收端上的一个触点有变化：记下它是否处于按下状态。它处于按下状态时，旁观的接收端尚未抬起的
    /// 各个触点被取消，先于该项变化向上报告。
    fn touched(&mut self, touch: Touch) {
        self.pressed.retain(|pointer| *pointer != touch.pointer);
        if matches!(touch.phase, Phase::Began | Phase::Moved) {
            self.pressed.push(touch.pointer);
            self.release();
        }
    }

    /// 旁观的接收端观看 `plan` 时向它下达的计划：只有画面与触控。画面不在它可以显示的范围之内时没有。
    fn view(&self, plan: &Plan) -> Option<Plan> {
        let (video, offer) = (plan.video?, self.aside.as_ref()?);
        let wanted = offer.video.as_ref()?;
        let shown = wanted.codecs.contains(&video.codec)
            && video.size.width <= self.largest.width
            && video.size.height <= self.largest.height;
        shown.then(|| Plan {
            video: Some(video),
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds {
                touch: plan.inputs.touch && offer.inputs.touch,
                keys: false,
                rotary: false,
            },
        })
    }

    /// 主接收端决定计划期间，使旁观的接收端与正在进行的计划相符：画面在它可以显示的范围之内时，
    /// 它按只有画面与触控的计划观看，此前没有在观看的另得到最近一份画面的配置，并记下须向上请求
    /// 一个关键帧（画面尚未开始时不必）；画面不在该范围之内而它此前在观看时，它被要求停止。
    fn accompany(&mut self) {
        let viewed = self.plan.as_ref().and_then(|plan| self.view(plan));
        match viewed {
            Some(viewed) => {
                self.ask(Side::Aside, SinkRequest::Start(viewed));
                let joined = !mem::replace(&mut self.started, true);
                if let Some(config) = self.config.clone().filter(|_| joined) {
                    self.ask(
                        Side::Aside,
                        SinkRequest::Content(Content::VideoConfig(config)),
                    );
                    self.behind = true;
                }
            }
            // 投屏仍在进行：它尚未抬起的手指先被取消。
            None if self.started => {
                self.release();
                self.dismiss(EndReason::NegotiationFailed);
            }
            None => {}
        }
    }

    /// 旁观的接收端的一项回馈向上传递时的内容；不向上传递时没有。它没有在观看时一概不传递。
    ///
    /// 触点：主接收端上没有手指按下时新按下的予以接纳，此后它的移动、抬起与取消向上传递；
    /// 没有被接纳的触点，以及已被取消的触点，其后的变化不传递。
    fn relayed(&mut self, feedback: Feedback) -> Option<Feedback> {
        if !self.watching() {
            return None;
        }
        match feedback {
            Feedback::Input(Entered::Touch(mut touch)) => {
                let known = |(pointer, _): &(u8, Point)| *pointer == touch.pointer;
                let before = self.held.len();
                self.held.retain(|held| !known(held));
                let held = self.held.len() < before;
                match touch.phase {
                    Phase::Began if self.pressed.is_empty() => {
                        self.held.push((touch.pointer, touch.point));
                    }
                    Phase::Moved if held => self.held.push((touch.pointer, touch.point)),
                    Phase::Ended | Phase::Cancelled if held => {}
                    _ => return None,
                }
                touch.pointer |= APART;
                Some(Feedback::Input(Entered::Touch(touch)))
            }
            Feedback::Input(_) | Feedback::KeyframeNeeded => Some(feedback),
            _ => None,
        }
    }

    /// 主接收端报告了一件事。
    fn main_reported(&mut self, notice: SinkNotice) {
        match notice {
            SinkNotice::Offer(offer) => {
                self.awaited = None;
                if self.leading == Some(Side::Aside) && self.plan.is_some() {
                    // 旁观的接收端独自接收的投屏到此结束。
                    self.conclude(EndReason::Superseded);
                    self.report(SinkNotice::Ended(EndReason::Superseded));
                }
                self.leading = Some(Side::Main);
                self.report(SinkNotice::Offer(offer));
            }
            SinkNotice::Ended(reason) => {
                if self.leading == Some(Side::Main) {
                    self.leading = None;
                    self.conclude(reason);
                    self.report(SinkNotice::Ended(reason));
                } else {
                    // 保有优先的主接收端的对端已离开：不再等待它。
                    self.awaited = None;
                }
                self.promote();
            }
            notice if self.leading == Some(Side::Main) => {
                if let SinkNotice::Feedback(Feedback::Input(Entered::Touch(touch))) = &notice {
                    self.touched(*touch);
                }
                self.report(notice);
            }
            _ => {}
        }
    }

    /// 旁观的接收端报告了一件事。
    fn aside_reported(&mut self, notice: SinkNotice) {
        let leads = self.leading == Some(Side::Aside);
        match notice {
            SinkNotice::Offer(offer) => {
                self.aside = Some(offer.clone());
                match self.leading {
                    Some(Side::Aside) => self.report(SinkNotice::Offer(offer)),
                    Some(Side::Main) => self.accompany(),
                    None => self.promote(),
                }
            }
            SinkNotice::Ended(reason) => {
                // 它观看的投屏仍在进行：它尚未抬起的手指被取消。
                self.release();
                (self.aside, self.started) = (None, false);
                if leads {
                    self.leading = None;
                    (self.plan, self.config) = (None, None);
                    self.report(SinkNotice::Ended(reason));
                }
            }
            notice if leads => self.report(notice),
            SinkNotice::Feedback(feedback) => {
                if let Some(relayed) = self.relayed(feedback) {
                    self.report(SinkNotice::Feedback(relayed));
                }
            }
            _ => {}
        }
    }

    /// 会话提出了一项要求。
    fn asked(&mut self, now: Instant, request: SinkRequest) {
        let Some(leading) = self.leading else {
            return;
        };
        match request {
            SinkRequest::Start(plan) => {
                // 画面没有变化时内容源不再给出配置：已有的一份继续有效。
                let before = self.plan.replace(plan.clone());
                if before.map(|before| before.video) != Some(plan.video) {
                    self.config = None;
                }
                self.ask(leading, SinkRequest::Start(plan));
                match leading {
                    Side::Main => self.accompany(),
                    Side::Aside => self.started = true,
                }
            }
            SinkRequest::Content(content) => {
                if self.plan.is_none() {
                    return;
                }
                if let Content::VideoConfig(config) = &content {
                    self.config = Some(config.clone());
                }
                let pictured = matches!(content, Content::VideoConfig(_) | Content::Video(_));
                if pictured && self.watching() {
                    self.ask(Side::Main, SinkRequest::Content(content.clone()));
                    self.ask(Side::Aside, SinkRequest::Content(content));
                } else {
                    self.ask(leading, SinkRequest::Content(content));
                }
            }
            SinkRequest::Stop(reason) => {
                self.leading = None;
                match leading {
                    Side::Main => {
                        self.ask(Side::Main, SinkRequest::Stop(reason));
                        self.awaited = Some(now + RETURN);
                        // 旁观的接收端只在已开始时被要求停止，否则它的能力继续保留。
                        self.conclude(reason);
                    }
                    // 决定计划的一方总被要求停止，计划尚未下达时同样如此。
                    Side::Aside => {
                        (self.plan, self.config) = (None, None);
                        self.dismiss(reason);
                    }
                }
            }
        }
    }
}

impl Machine for Together {
    type Down = Both<SinkEnd, SinkEnd>;
    type Up = SinkEnd;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(notice)) => self.main_reported(notice),
            Input::Below(Either::Right(notice)) => self.aside_reported(notice),
            Input::Above(request) => self.asked(now, request),
            Input::Tick => {}
        }
        // 期限在该项输入处理之后才核对：与期限同时到达的要求出自尚不知道旁观的接收端的会话，
        // 不是对它提出的；同时到达的主接收端的能力仍然优先。
        self.expire(now);
        if mem::take(&mut self.behind) {
            self.report(SinkNotice::Feedback(Feedback::KeyframeNeeded));
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    /// 旁观的接收端有保留的能力而主接收端保有优先时，期限到达时须把该能力向上报告。
    fn next_wake(&self) -> Option<Instant> {
        self.awaited.filter(|_| self.aside.is_some())
    }

    fn check(&self) -> Result<(), String> {
        let broken = match self.leading {
            Some(Side::Aside) if self.aside.is_none() => "旁观的接收端决定计划，它的对端却不在场",
            Some(Side::Aside) if self.plan.is_some() != self.started => {
                "旁观的接收端决定计划，它是否已开始却与计划是否已下达不符"
            }
            Some(_) if self.awaited.is_some() => "已有决定计划的一方，主接收端却仍保有优先",
            None if self.plan.is_some() => "没有决定计划的一方，却有计划",
            None if self.aside.is_some() && self.awaited.is_none() => {
                "没有决定计划的一方，主接收端也不保有优先，却有保留的能力"
            }
            _ if self.config.is_some() && self.plan.is_none() => "没有计划，却有画面的配置",
            _ if self.started && (self.aside.is_none() || self.plan.is_none()) => {
                "旁观的接收端已开始，它的对端却不在场，或没有计划"
            }
            _ if self.behind => "尚未向上请求关键帧",
            _ if !self.pressed.is_empty() && self.leading != Some(Side::Main) => {
                "主接收端没有决定计划，却记录有它按下的手指"
            }
            _ if !self.held.is_empty() && !(self.watching() && self.pressed.is_empty()) => {
                "旁观的接收端没有在观看，或主接收端上有手指按下，却记录有它尚未抬起的手指"
            }
            _ => return Ok(()),
        };
        Err(String::from(broken))
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use box_model::audio::{AudioFrame, Format, Lane};
    use box_model::capability::{VideoPlan, VideoWanted};
    use box_model::display::Appearance;
    use box_model::input::{Key, Ratio};
    use box_model::status::{Liveness, Progress};
    use box_model::video::{Codec, VideoFrame};
    use box_types::Strict;
    use bytes::Bytes;

    use super::*;

    /// 旁观的接收端可以显示的画面的上限。
    const LARGEST: Size = Size {
        width: 1920,
        height: 1080,
    };
    /// 主接收端要求的画面大小。
    const WIDE: Size = Size {
        width: 1904,
        height: 672,
    };
    /// 旁观的接收端独自接收时要求的画面大小。
    const SMALL: Size = Size {
        width: 1280,
        height: 720,
    };
    const STEREO: Format = Format {
        sample_rate: 48_000,
        channels: 2,
    };
    const MONO: Format = Format {
        sample_rate: 16_000,
        channels: 1,
    };

    fn together() -> Strict<Together> {
        let mut machine = Strict::new(Together::new(LARGEST));
        assert!(machine.poll_output(Instant::ORIGIN).is_none());
        machine
    }

    /// 在给定的时刻交付一项输入，返回由此产生的动作。
    fn feed_at(
        machine: &mut Strict<Together>,
        at: Duration,
        input: InputOf<Together>,
    ) -> Vec<String> {
        let now = Instant::from_origin(at);
        machine.handle(now, input);
        let mut seen = Vec::new();
        while let Some(output) = machine.poll_output(now) {
            seen.push(format!("{output:?}"));
        }
        seen
    }

    /// 交付一项输入，返回由此产生的动作。
    fn feed(machine: &mut Strict<Together>, input: InputOf<Together>) -> Vec<String> {
        feed_at(machine, Duration::ZERO, input)
    }

    /// 一份能力：画面为 `size`，可解码 `codecs`；媒体声音一种格式；有触控与按键。
    fn offer(size: Size, codecs: &[Codec]) -> SinkOffer {
        SinkOffer {
            video: Some(VideoWanted {
                codecs: codecs.to_vec(),
                sizes: vec![size],
                max_frame_rate: 30,
            }),
            audio: PerLane {
                media: vec![STEREO],
                ..PerLane::default()
            },
            microphone: Vec::new(),
            inputs: InputKinds {
                touch: true,
                keys: true,
                rotary: false,
            },
        }
    }

    /// 主接收端的能力。
    fn car() -> SinkOffer {
        offer(WIDE, &[Codec::H264, Codec::H265])
    }

    /// 旁观的接收端的能力：只可解码 H.264，只有触控。
    fn viewer() -> SinkOffer {
        let mut offer = offer(SMALL, &[Codec::H264]);
        offer.inputs.keys = false;
        offer
    }

    /// 一份计划：画面为 `size`，编码方式为 `codec`；有媒体声音、麦克风、触控与按键。
    fn plan(size: Size, codec: Codec) -> Plan {
        Plan {
            video: Some(VideoPlan {
                codec,
                size,
                frame_rate: 30,
            }),
            audio: PerLane {
                media: Some(STEREO),
                ..PerLane::default()
            },
            microphone: vec![MONO],
            inputs: InputKinds {
                touch: true,
                keys: true,
                rotary: false,
            },
        }
    }

    /// 观看 `size` 的画面时下达给旁观的接收端的计划：只有画面与触控。
    fn viewed(size: Size) -> Plan {
        Plan {
            video: Some(VideoPlan {
                codec: Codec::H264,
                size,
                frame_rate: 30,
            }),
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds {
                touch: true,
                keys: false,
                rotary: false,
            },
        }
    }

    fn main(notice: SinkNotice) -> InputOf<Together> {
        Input::Below(Either::Left(notice))
    }

    fn aside(notice: SinkNotice) -> InputOf<Together> {
        Input::Below(Either::Right(notice))
    }

    fn start(plan: Plan) -> InputOf<Together> {
        Input::Above(SinkRequest::Start(plan))
    }

    fn stop() -> InputOf<Together> {
        Input::Above(SinkRequest::Stop(EndReason::Requested))
    }

    fn given(content: Content) -> InputOf<Together> {
        Input::Above(SinkRequest::Content(content))
    }

    /// 一份画面的配置，以 `mark` 区分彼此。
    fn config_of(mark: u8) -> Content {
        Content::VideoConfig(VideoConfig {
            codec: Codec::H264,
            parameter_sets: Bytes::copy_from_slice(&[0, 0, 0, 1, mark]),
        })
    }

    fn config() -> Content {
        config_of(0x67)
    }

    fn picture() -> Content {
        Content::Video(VideoFrame {
            data: Bytes::from_static(b"\0\0\0\x01frame"),
            keyframe: false,
            received: Instant::ORIGIN,
        })
    }

    fn sound() -> Content {
        Content::Audio(AudioFrame {
            lane: Lane::Media,
            data: Bytes::from_static(&[0; 4]),
            received: Instant::ORIGIN,
        })
    }

    /// 画面正中的一点。
    const MIDDLE: Point = Point {
        x: Ratio(u16::MAX / 2),
        y: Ratio(u16::MAX / 2),
    };

    /// 画面的左下角。
    const CORNER: Point = Point {
        x: Ratio(0),
        y: Ratio(u16::MAX),
    };

    /// 编号为 `pointer` 的触点的一次变化，位于画面正中。
    fn touch(pointer: u8, phase: Phase) -> SinkNotice {
        touch_at(pointer, phase, MIDDLE)
    }

    /// 编号为 `pointer` 的触点的一次变化，位于 `point`。
    fn touch_at(pointer: u8, phase: Phase, point: Point) -> SinkNotice {
        SinkNotice::Feedback(Feedback::Input(Entered::Touch(Touch {
            pointer,
            phase,
            point,
        })))
    }

    fn key() -> SinkNotice {
        SinkNotice::Feedback(Feedback::Input(Entered::Key {
            key: Key::Home,
            pressed: true,
        }))
    }

    fn keyframe() -> SinkNotice {
        SinkNotice::Feedback(Feedback::KeyframeNeeded)
    }

    fn ended() -> SinkNotice {
        SinkNotice::Ended(EndReason::PeerClosed)
    }

    /// 向上报告时的动作。
    fn up(notice: SinkNotice) -> String {
        let passed: OutputOf<Together> = Output::Above(notice);
        format!("{passed:?}")
    }

    /// 下达给主接收端时的动作。
    fn to_main(request: SinkRequest) -> String {
        let passed: OutputOf<Together> = Output::Below(Either::Left(request));
        format!("{passed:?}")
    }

    /// 下达给旁观的接收端时的动作。
    fn to_aside(request: SinkRequest) -> String {
        let passed: OutputOf<Together> = Output::Below(Either::Right(request));
        format!("{passed:?}")
    }

    fn content(content: Content) -> SinkRequest {
        SinkRequest::Content(content)
    }

    const NOTHING: [&str; 0] = [];

    /// 主接收端决定计划，计划已下达，画面的配置已到达；旁观的接收端不在场。
    fn projecting() -> Strict<Together> {
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, start(plan(WIDE, Codec::H264)));
        feed(&mut machine, given(config()));
        machine
    }

    /// 同 [`projecting`]，旁观的接收端正在观看。
    fn watched() -> Strict<Together> {
        let mut machine = projecting();
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert!(machine.inner().watching());
        machine
    }

    /// 旁观的接收端独自接收，计划已下达，画面的配置已到达。
    fn alone() -> Strict<Together> {
        let mut machine = together();
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        feed(&mut machine, start(plan(SMALL, Codec::H264)));
        feed(&mut machine, given(config()));
        machine
    }

    #[test]
    fn the_main_side_decides_the_plan_and_gets_what_the_session_asks() {
        let mut machine = together();
        assert_eq!(machine.inner().leading(), None);
        // 没有决定计划的一方：无处下达。
        assert_eq!(feed(&mut machine, start(plan(WIDE, Codec::H264))), NOTHING);

        assert_eq!(
            feed(&mut machine, main(SinkNotice::Offer(car()))),
            [up(SinkNotice::Offer(car()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Main));
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [to_main(SinkRequest::Start(wide))]
        );
        for item in [config(), picture(), sound()] {
            assert_eq!(
                feed(&mut machine, given(item.clone())),
                [to_main(content(item))]
            );
        }
        // 它的报告向上传递，触点的编号不变；它再次报告能力时同样向上报告。
        let progress = || SinkNotice::Progress(Progress::FirstPicture);
        let pressed = touch(3, Phase::Began);
        for notice in [pressed, key(), keyframe(), progress()] {
            assert_eq!(feed(&mut machine, main(notice.clone())), [up(notice)]);
        }
        assert_eq!(
            feed(&mut machine, main(SinkNotice::Offer(car()))),
            [up(SinkNotice::Offer(car()))]
        );
        assert!(!machine.inner().watching());
        assert_eq!(machine.next_wake(), None);
    }

    #[test]
    fn content_that_comes_before_any_plan_is_dropped() {
        for first in [
            main(SinkNotice::Offer(car())),
            aside(SinkNotice::Offer(viewer())),
        ] {
            let mut machine = together();
            feed(&mut machine, first);
            for item in [config(), picture(), sound()] {
                assert_eq!(feed(&mut machine, given(item)), NOTHING);
            }
        }
    }

    #[test]
    fn an_aside_that_comes_during_projection_watches_the_same_picture() {
        let mut machine = projecting();

        // 它得到只有画面与触控的计划、最近一份画面的配置；另向上请求一个关键帧。它的能力不向上报告。
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [
                to_aside(SinkRequest::Start(viewed(WIDE))),
                to_aside(content(config())),
                up(keyframe()),
            ]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Main));
        assert!(machine.inner().watching());

        // 此后画面的配置与每一帧画面同时交给二者，主接收端在先；声音只交给主接收端。
        for item in [picture(), config()] {
            assert_eq!(
                feed(&mut machine, given(item.clone())),
                [to_main(content(item.clone())), to_aside(content(item))]
            );
        }
        assert_eq!(
            feed(&mut machine, given(sound())),
            [to_main(content(sound()))]
        );

        // 它在观看期间再次报告能力：按该能力得出的计划再次下达，不重复交付配置，也不再请求关键帧。
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [to_aside(SinkRequest::Start(viewed(WIDE)))]
        );
    }

    #[test]
    fn an_aside_that_joins_gets_the_latest_config_of_the_picture_in_progress() {
        // 它得到的是最近的一份，而不是最早的一份。
        let mut machine = projecting();
        feed(&mut machine, given(config_of(0x27)));
        let joined = feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(joined[1], to_aside(content(config_of(0x27))));

        // 计划改变而画面没有变化：内容源不再给出配置，已有的一份继续有效。
        let mut machine = projecting();
        let mut quieter = plan(WIDE, Codec::H264);
        quieter.audio = PerLane::default();
        feed(&mut machine, start(quieter));
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [
                to_aside(SinkRequest::Start(viewed(WIDE))),
                to_aside(content(config())),
                up(keyframe()),
            ]
        );

        // 计划改变而画面有变化：此前的配置作废，新的配置到达时交给二者。画面尚未开始，不必请求关键帧。
        let mut machine = projecting();
        feed(&mut machine, start(plan(SMALL, Codec::H264)));
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [to_aside(SinkRequest::Start(viewed(SMALL)))]
        );
        assert_eq!(
            feed(&mut machine, given(config_of(0x27))),
            [
                to_main(content(config_of(0x27))),
                to_aside(content(config_of(0x27))),
            ]
        );

        // 新的计划中没有画面，其后的计划中又有：此前的配置同样作废。
        let mut machine = projecting();
        let blank = Plan {
            video: None,
            ..plan(WIDE, Codec::H264)
        };
        feed(&mut machine, start(blank));
        feed(&mut machine, start(plan(WIDE, Codec::H264)));
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [to_aside(SinkRequest::Start(viewed(WIDE)))]
        );
    }

    #[test]
    fn an_aside_that_is_there_before_the_plan_watches_from_its_start() {
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));

        // 计划尚未下达：旁观的接收端的能力予以记录，不向上报告。
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            NOTHING
        );
        assert!(!machine.inner().watching());

        // 计划下达时二者一同开始。画面尚未开始：不必请求关键帧。
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [
                to_main(SinkRequest::Start(wide)),
                to_aside(SinkRequest::Start(viewed(WIDE))),
            ]
        );
        assert!(machine.inner().watching());
    }

    #[test]
    fn the_plan_given_to_a_watching_aside_has_only_the_picture_and_the_touch_both_sides_have() {
        // 计划中没有触控时，旁观的接收端的计划中同样没有。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        let mut untouched = plan(WIDE, Codec::H264);
        untouched.inputs.touch = false;
        let mut seen = viewed(WIDE);
        seen.inputs.touch = false;
        assert_eq!(
            feed(&mut machine, start(untouched.clone())),
            [
                to_main(SinkRequest::Start(untouched)),
                to_aside(SinkRequest::Start(seen)),
            ]
        );

        // 旁观的接收端没有触控时同样没有。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        let mut fingerless = viewer();
        fingerless.inputs.touch = false;
        feed(&mut machine, aside(SinkNotice::Offer(fingerless)));
        let mut seen = viewed(WIDE);
        seen.inputs.touch = false;
        let sent = feed(&mut machine, start(plan(WIDE, Codec::H264)));
        assert_eq!(sent[1], to_aside(SinkRequest::Start(seen)));
    }

    #[test]
    fn a_picture_the_aside_cannot_show_is_not_given_to_it() {
        let taller = Size {
            width: LARGEST.width,
            height: LARGEST.height + 2,
        };
        let wider = Size {
            width: LARGEST.width + 2,
            height: LARGEST.height,
        };
        let without_picture = Plan {
            video: None,
            ..plan(WIDE, Codec::H264)
        };
        let beyond = [
            // 编码方式不是它报告过的一种。
            plan(WIDE, Codec::H265),
            // 大小超出它可以显示的上限。
            plan(taller, Codec::H264),
            plan(wider, Codec::H264),
            // 计划中没有画面。
            without_picture,
        ];
        for beyond in beyond {
            let mut machine = together();
            feed(&mut machine, main(SinkNotice::Offer(car())));
            feed(&mut machine, aside(SinkNotice::Offer(viewer())));
            assert_eq!(
                feed(&mut machine, start(beyond.clone())),
                [to_main(SinkRequest::Start(beyond))]
            );
            assert!(!machine.inner().watching());
            assert_eq!(
                feed(&mut machine, given(sound())),
                [to_main(content(sound()))]
            );
            // 它的报告不向上传递。
            assert_eq!(feed(&mut machine, aside(touch(0, Phase::Began))), NOTHING);
            assert_eq!(feed(&mut machine, aside(keyframe())), NOTHING);
        }

        // 恰为上限的大小可以显示。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        let sent = feed(&mut machine, start(plan(LARGEST, Codec::H264)));
        assert_eq!(sent[1], to_aside(SinkRequest::Start(viewed(LARGEST))));

        // 没有屏幕的旁观的接收端不观看。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        let blind = SinkOffer {
            video: None,
            ..viewer()
        };
        feed(&mut machine, aside(SinkNotice::Offer(blind)));
        assert_eq!(feed(&mut machine, start(plan(WIDE, Codec::H264))).len(), 1);
    }

    #[test]
    fn a_watching_aside_passes_up_its_input_and_its_requests_for_keyframes_and_nothing_else() {
        let mut machine = watched();

        // 触点自按下至抬起或取消向上传递，编号加上 `APART`，其余不变；按键原样传递。
        for phases in [
            [Phase::Began, Phase::Moved, Phase::Ended],
            [Phase::Began, Phase::Began, Phase::Cancelled],
        ] {
            for phase in phases {
                assert_eq!(
                    feed(&mut machine, aside(touch(2, phase))),
                    [up(touch(2 + APART, phase))]
                );
            }
        }
        assert_eq!(APART, 128);
        // 没有按下过的触点，其移动、抬起与取消不传递。
        for phase in [Phase::Moved, Phase::Ended, Phase::Cancelled] {
            assert_eq!(feed(&mut machine, aside(touch(2, phase))), NOTHING);
        }
        assert_eq!(feed(&mut machine, aside(key())), [up(key())]);
        assert_eq!(feed(&mut machine, aside(keyframe())), [up(keyframe())]);
        let silent = [
            SinkNotice::Progress(Progress::FirstPicture),
            SinkNotice::Liveness(Liveness::Suspect),
            SinkNotice::Feedback(Feedback::Appearance(Appearance::Night)),
        ];
        for notice in silent {
            assert_eq!(feed(&mut machine, aside(notice)), NOTHING);
        }

        // 它结束时不向上报告；此后画面只交给主接收端，它的报告不再向上传递。
        assert_eq!(feed(&mut machine, aside(ended())), NOTHING);
        assert!(!machine.inner().watching());
        assert_eq!(
            feed(&mut machine, given(picture())),
            [to_main(content(picture()))]
        );
        assert_eq!(feed(&mut machine, aside(touch(2, Phase::Began))), NOTHING);
        assert_eq!(feed(&mut machine, aside(keyframe())), NOTHING);
        assert_eq!(machine.inner().leading(), Some(Side::Main));
    }

    #[test]
    fn a_change_of_plan_reaches_a_watching_aside_or_stops_it() {
        // 新的计划仍在它可以显示的范围之内：按新的计划观看。
        let mut machine = watched();
        let smaller = plan(SMALL, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(smaller.clone())),
            [
                to_main(SinkRequest::Start(smaller)),
                to_aside(SinkRequest::Start(viewed(SMALL))),
            ]
        );
        assert!(machine.inner().watching());

        // 新的计划超出范围：它被要求停止，此后须再次报告能力才观看。
        let coded = plan(WIDE, Codec::H265);
        assert_eq!(
            feed(&mut machine, start(coded.clone())),
            [
                to_main(SinkRequest::Start(coded)),
                to_aside(SinkRequest::Stop(EndReason::NegotiationFailed)),
            ]
        );
        assert!(!machine.inner().watching());
        assert_eq!(
            feed(&mut machine, given(picture())),
            [to_main(content(picture()))]
        );
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [to_main(SinkRequest::Start(wide))]
        );
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [to_aside(SinkRequest::Start(viewed(WIDE)))]
        );
    }

    #[test]
    fn fingers_an_aside_still_holds_when_it_stops_watching_are_cancelled() {
        let cancelled = |pointer: u8| up(touch(pointer + APART, Phase::Cancelled));

        // 它在观看期间按下两根手指，抬起其中一根；计划改变，画面超出它可以显示的范围：
        // 尚未抬起的一根先被取消，然后它被要求停止。
        let mut machine = watched();
        for pointer in [1, 4] {
            feed(&mut machine, aside(touch(pointer, Phase::Began)));
        }
        feed(&mut machine, aside(touch(1, Phase::Ended)));
        let coded = plan(WIDE, Codec::H265);
        assert_eq!(
            feed(&mut machine, start(coded.clone())),
            [
                to_main(SinkRequest::Start(coded)),
                cancelled(4),
                to_aside(SinkRequest::Stop(EndReason::NegotiationFailed)),
            ]
        );
        // 它随后报告的该手指的变化不再传递。
        for phase in [Phase::Moved, Phase::Cancelled, Phase::Ended, Phase::Began] {
            assert_eq!(feed(&mut machine, aside(touch(4, phase))), NOTHING);
        }

        // 它在观看期间结束：尚未抬起的手指被取消，它的结束不向上报告。
        let mut machine = watched();
        feed(&mut machine, aside(touch(1, Phase::Began)));
        feed(&mut machine, aside(touch(1, Phase::Moved)));
        assert_eq!(feed(&mut machine, aside(ended())), [cancelled(1)]);
        // 它再次观看时，此前的手指已不在按下状态。
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(feed(&mut machine, aside(touch(1, Phase::Ended))), NOTHING);

        // 投屏结束时不逐一取消：内容源同样结束。
        let mut machine = watched();
        feed(&mut machine, aside(touch(1, Phase::Began)));
        assert_eq!(
            feed(&mut machine, stop()),
            [
                to_main(SinkRequest::Stop(EndReason::Requested)),
                to_aside(SinkRequest::Stop(EndReason::Requested)),
            ]
        );
        let mut machine = watched();
        feed(&mut machine, aside(touch(1, Phase::Began)));
        assert_eq!(
            feed(&mut machine, main(ended())),
            [
                to_aside(SinkRequest::Stop(EndReason::PeerClosed)),
                up(ended())
            ]
        );
    }

    #[test]
    fn while_the_main_side_is_touched_the_touches_of_the_aside_are_not_passed_up() {
        let cancelled = |pointer: u8| up(touch(pointer + APART, Phase::Cancelled));
        let mut machine = watched();
        for pointer in [1, 4] {
            feed(&mut machine, aside(touch(pointer, Phase::Began)));
        }

        // 其中一根移到了画面的左下角。
        assert_eq!(
            feed(&mut machine, aside(touch_at(4, Phase::Moved, CORNER))),
            [up(touch_at(4 + APART, Phase::Moved, CORNER))]
        );

        // 主接收端上有手指按下：旁观的接收端尚未抬起的手指先被取消，各在它最近的位置，然后才是该手指的按下。
        assert_eq!(
            feed(&mut machine, main(touch(0, Phase::Began))),
            [
                cancelled(1),
                up(touch_at(4 + APART, Phase::Cancelled, CORNER)),
                up(touch(0, Phase::Began)),
            ]
        );
        // 被取消的手指此后的变化不传递；其间新按下的手指直到抬起为止同样不传递。
        for (pointer, phase) in [
            (1, Phase::Moved),
            (1, Phase::Ended),
            (5, Phase::Began),
            (5, Phase::Moved),
        ] {
            assert_eq!(feed(&mut machine, aside(touch(pointer, phase))), NOTHING);
        }
        // 主接收端的触控向上传递，编号不变。
        assert_eq!(
            feed(&mut machine, main(touch(0, Phase::Moved))),
            [up(touch(0, Phase::Moved))]
        );
        // 它的两根手指先后按下：全部抬起之前，旁观的接收端的触控不传递。
        feed(&mut machine, main(touch(1, Phase::Began)));
        feed(&mut machine, main(touch(0, Phase::Ended)));
        assert_eq!(feed(&mut machine, aside(touch(6, Phase::Began))), NOTHING);
        assert_eq!(
            feed(&mut machine, main(touch(1, Phase::Cancelled))),
            [up(touch(1, Phase::Cancelled))]
        );
        // 其间按下的手指没有被接纳：它此后的变化仍不传递；此后新按下的手指向上传递。
        for pointer in [5, 6] {
            assert_eq!(
                feed(&mut machine, aside(touch(pointer, Phase::Ended))),
                NOTHING
            );
        }
        assert_eq!(
            feed(&mut machine, aside(touch(7, Phase::Began))),
            [up(touch(7 + APART, Phase::Began))]
        );

        // 没有见到按下而只见到移动的手指同样视为按下。
        assert_eq!(
            feed(&mut machine, main(touch(2, Phase::Moved))),
            [cancelled(7), up(touch(2, Phase::Moved))]
        );
        assert_eq!(feed(&mut machine, aside(touch(8, Phase::Began))), NOTHING);
        // 按键与对关键帧的请求不受影响。
        assert_eq!(feed(&mut machine, aside(key())), [up(key())]);
        assert_eq!(feed(&mut machine, aside(keyframe())), [up(keyframe())]);

        // 主接收端的手指尚未抬起时投屏重新开始：此前按下的手指不再计入。
        feed(&mut machine, stop());
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        feed(&mut machine, start(plan(WIDE, Codec::H264)));
        assert_eq!(
            feed(&mut machine, aside(touch(1, Phase::Began))),
            [up(touch(1 + APART, Phase::Began))]
        );
    }

    #[test]
    fn alone_the_aside_decides_the_plan_and_gets_everything() {
        let mut machine = together();

        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));
        let small = plan(SMALL, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(small.clone())),
            [to_aside(SinkRequest::Start(small))]
        );
        for item in [config(), picture(), sound()] {
            assert_eq!(
                feed(&mut machine, given(item.clone())),
                [to_aside(content(item))]
            );
        }
        // 它的报告全部向上传递，触点的编号不变。
        let progress = || SinkNotice::Progress(Progress::FirstPicture);
        let pressed = touch(2, Phase::Began);
        for notice in [pressed, keyframe(), progress(), SinkNotice::Offer(viewer())] {
            assert_eq!(feed(&mut machine, aside(notice.clone())), [up(notice)]);
        }
        assert!(!machine.inner().watching());
        // 主接收端的对端不在场：它的报告不向上传递。
        assert_eq!(feed(&mut machine, main(keyframe())), NOTHING);

        // 它结束时向上报告；此后会话的要求无处下达。
        assert_eq!(feed(&mut machine, aside(ended())), [up(ended())]);
        assert_eq!(machine.inner().leading(), None);
        assert_eq!(feed(&mut machine, start(plan(SMALL, Codec::H264))), NOTHING);
        assert_eq!(feed(&mut machine, given(picture())), NOTHING);
    }

    #[test]
    fn a_main_side_that_comes_while_the_aside_is_alone_ends_that_projection_and_decides_the_next() {
        let superseded = || SinkNotice::Ended(EndReason::Superseded);

        // 计划已下达：旁观的接收端被要求停止，向上报告结束，随即报告主接收端的能力。
        let mut machine = alone();
        assert_eq!(
            feed(&mut machine, main(SinkNotice::Offer(car()))),
            [
                to_aside(SinkRequest::Stop(EndReason::Superseded)),
                up(superseded()),
                up(SinkNotice::Offer(car())),
            ]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Main));
        // 先前的计划已经作废：新的计划下达之前，内容无处下达。
        assert_eq!(feed(&mut machine, given(picture())), NOTHING);
        // 旁观的接收端再次报告能力之后，在新的计划下达时观看；此前的配置不交给它。
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            NOTHING
        );
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [
                to_main(SinkRequest::Start(wide)),
                to_aside(SinkRequest::Start(viewed(WIDE))),
            ]
        );
        assert_eq!(
            feed(&mut machine, given(picture())),
            [to_main(content(picture())), to_aside(content(picture()))]
        );

        // 它没有再次报告能力时，新的计划只下达给主接收端。
        let mut machine = alone();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [to_main(SinkRequest::Start(wide))]
        );

        // 计划尚未下达：没有投屏可以结束，只报告主接收端的能力；旁观的接收端的能力继续保留。
        let mut machine = together();
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(
            feed(&mut machine, main(SinkNotice::Offer(car()))),
            [up(SinkNotice::Offer(car()))]
        );
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(wide.clone())),
            [
                to_main(SinkRequest::Start(wide)),
                to_aside(SinkRequest::Start(viewed(WIDE))),
            ]
        );
    }

    #[test]
    fn when_the_main_side_ends_the_aside_decides_the_next_projection() {
        // 旁观的接收端正在观看：它被要求停止，再次报告能力时由它决定计划。
        let mut machine = watched();
        assert_eq!(
            feed(&mut machine, main(ended())),
            [
                to_aside(SinkRequest::Stop(EndReason::PeerClosed)),
                up(ended())
            ]
        );
        assert_eq!(machine.inner().leading(), None);
        assert!(!machine.inner().watching());
        assert_eq!(feed(&mut machine, given(picture())), NOTHING);
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));
        // 新的计划全部下达给它；此前的配置已经作废。
        let small = plan(SMALL, Codec::H264);
        assert_eq!(
            feed(&mut machine, start(small.clone())),
            [to_aside(SinkRequest::Start(small))]
        );
        assert_eq!(
            feed(&mut machine, given(sound())),
            [to_aside(content(sound()))]
        );

        // 它的对端在场而没有在观看（画面不在它可以显示的范围之内）：不被要求停止，随即向上报告它的能力。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        feed(&mut machine, start(plan(WIDE, Codec::H265)));
        assert_eq!(
            feed(&mut machine, main(ended())),
            [up(ended()), up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));

        // 它的对端不在场：只向上报告结束；此后到来时独自接收。
        let mut machine = projecting();
        assert_eq!(feed(&mut machine, main(ended())), [up(ended())]);
        assert_eq!(machine.inner().leading(), None);
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [up(SinkNotice::Offer(viewer()))]
        );

        // 主接收端的对端不在场时报告的结束不向上报告。
        let mut machine = alone();
        assert_eq!(feed(&mut machine, main(ended())), NOTHING);
        assert_eq!(machine.inner().leading(), Some(Side::Aside));
    }

    #[test]
    fn a_stop_reaches_every_side_that_started_and_the_main_side_keeps_its_priority_for_a_while() {
        let mut machine = watched();

        assert_eq!(
            feed(&mut machine, stop()),
            [
                to_main(SinkRequest::Stop(EndReason::Requested)),
                to_aside(SinkRequest::Stop(EndReason::Requested)),
            ]
        );
        assert_eq!(machine.inner().leading(), None);
        assert!(!machine.inner().watching());
        // 没有保留的能力：不必唤醒。
        assert_eq!(machine.next_wake(), None);

        // 旁观的接收端先再次报告能力：予以保留，不向上报告。
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            NOTHING
        );
        assert_eq!(machine.next_wake(), Some(Instant::from_origin(RETURN)));
        // 主接收端在期限之内再次报告能力：仍由它决定计划，旁观的接收端在计划下达时观看。
        let again = RETURN - Duration::from_millis(1);
        assert_eq!(
            feed_at(&mut machine, again, main(SinkNotice::Offer(car()))),
            [up(SinkNotice::Offer(car()))]
        );
        assert_eq!(machine.next_wake(), None);
        let wide = plan(WIDE, Codec::H264);
        assert_eq!(
            feed_at(&mut machine, again, start(wide.clone())),
            [
                to_main(SinkRequest::Start(wide)),
                to_aside(SinkRequest::Start(viewed(WIDE))),
            ]
        );
        assert_eq!(RETURN, Duration::from_secs(10));
    }

    #[test]
    fn once_the_priority_of_the_main_side_is_over_the_aside_decides_the_plan() {
        // 期限已过：保留的能力向上报告。
        let mut machine = watched();
        feed(&mut machine, stop());
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        let early = RETURN - Duration::from_millis(1);
        assert_eq!(feed_at(&mut machine, early, Input::Tick), NOTHING);
        assert_eq!(
            feed_at(&mut machine, RETURN, Input::Tick),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));
        assert_eq!(machine.next_wake(), None);

        // 主接收端在此期间报告结束：不再等待它。
        let mut machine = watched();
        feed(&mut machine, stop());
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(
            feed(&mut machine, main(ended())),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));

        // 期限已过之后才到来的旁观的接收端随即决定计划。
        let mut machine = projecting();
        feed(&mut machine, stop());
        assert_eq!(
            feed_at(&mut machine, RETURN, aside(SinkNotice::Offer(viewer()))),
            [up(SinkNotice::Offer(viewer()))]
        );

        // 保留的能力所属的对端在期限之内结束：不再保留，期限到达时没有可报告的。
        let mut machine = watched();
        feed(&mut machine, stop());
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(feed(&mut machine, aside(ended())), NOTHING);
        assert_eq!(machine.next_wake(), None);
        assert_eq!(feed_at(&mut machine, RETURN, Input::Tick), NOTHING);
        assert_eq!(machine.inner().leading(), None);
    }

    #[test]
    fn what_arrives_just_as_the_priority_runs_out_is_dealt_with_before_the_aside_is_reported() {
        // 主接收端保有优先，旁观的接收端的能力予以保留。
        let held = || {
            let mut machine = watched();
            feed(&mut machine, stop());
            feed(&mut machine, aside(SinkNotice::Offer(viewer())));
            machine
        };

        // 会话要求停止：该项要求提出时会话尚不知道旁观的接收端，它不被要求停止，它的能力随后向上报告。
        let mut machine = held();
        assert_eq!(
            feed_at(&mut machine, RETURN, stop()),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Aside));

        // 会话下达的计划与内容同样不是给它的。
        let mut machine = held();
        assert_eq!(
            feed_at(&mut machine, RETURN, start(plan(SMALL, Codec::H264))),
            [up(SinkNotice::Offer(viewer()))]
        );
        assert_eq!(feed_at(&mut machine, RETURN, given(picture())), NOTHING);

        // 主接收端恰在此时再次报告能力：仍由它决定计划，旁观的接收端的能力不向上报告。
        let mut machine = held();
        assert_eq!(
            feed_at(&mut machine, RETURN, main(SinkNotice::Offer(car()))),
            [up(SinkNotice::Offer(car()))]
        );
        assert_eq!(machine.inner().leading(), Some(Side::Main));
    }

    #[test]
    fn an_aside_that_had_not_started_keeps_its_offer_through_a_stop() {
        // 画面不在它可以显示的范围之内：它没有开始，会话要求停止时不被要求停止。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        feed(&mut machine, start(plan(WIDE, Codec::H265)));

        assert_eq!(
            feed(&mut machine, stop()),
            [to_main(SinkRequest::Stop(EndReason::Requested))]
        );
        // 它的能力继续保留：主接收端的期限已过时向上报告。
        assert_eq!(machine.next_wake(), Some(Instant::from_origin(RETURN)));
        assert_eq!(
            feed_at(&mut machine, RETURN, Input::Tick),
            [up(SinkNotice::Offer(viewer()))]
        );

        // 计划尚未下达时同样如此。
        let mut machine = together();
        feed(&mut machine, main(SinkNotice::Offer(car())));
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(
            feed(&mut machine, stop()),
            [to_main(SinkRequest::Stop(EndReason::Requested))]
        );
        assert_eq!(machine.next_wake(), Some(Instant::from_origin(RETURN)));
    }

    #[test]
    fn a_stop_reaches_an_aside_that_decides_the_plan_and_it_keeps_no_priority() {
        let mut machine = alone();

        assert_eq!(
            feed(&mut machine, stop()),
            [to_aside(SinkRequest::Stop(EndReason::Requested))]
        );
        assert_eq!(machine.inner().leading(), None);
        assert_eq!(machine.next_wake(), None);
        // 此后的内容无处下达；它再次报告能力时随即决定计划。
        assert_eq!(feed(&mut machine, given(picture())), NOTHING);
        assert_eq!(
            feed(&mut machine, aside(SinkNotice::Offer(viewer()))),
            [up(SinkNotice::Offer(viewer()))]
        );

        // 计划尚未下达时同样被要求停止。
        let mut machine = together();
        feed(&mut machine, aside(SinkNotice::Offer(viewer())));
        assert_eq!(
            feed(&mut machine, stop()),
            [to_aside(SinkRequest::Stop(EndReason::Requested))]
        );

        // 没有决定计划的一方时，停止的要求无处下达。
        assert_eq!(feed(&mut machine, stop()), NOTHING);
    }

    #[test]
    fn states_that_contradict_themselves_do_not_pass_the_check() {
        // 主接收端决定计划，画面的配置已到达，旁观的接收端正在观看。
        let watched = || {
            let mut machine = Together::new(LARGEST);
            machine.leading = Some(Side::Main);
            machine.aside = Some(viewer());
            machine.plan = Some(plan(WIDE, Codec::H264));
            machine.config = Some(VideoConfig {
                codec: Codec::H264,
                parameter_sets: Bytes::new(),
            });
            machine.started = true;
            machine
        };
        assert_eq!(watched().check(), Ok(()));
        // 各种自相矛盾的状态，每一种只违反一条。
        let broken: [fn(&mut Together); 14] = [
            // 旁观的接收端决定计划，它的对端却不在场。
            |machine| {
                (machine.leading, machine.aside, machine.started) =
                    (Some(Side::Aside), None, false);
                (machine.plan, machine.config) = (None, None);
            },
            // 它决定计划，计划已下达，它却没有开始。
            |machine| (machine.leading, machine.started) = (Some(Side::Aside), false),
            // 已有决定计划的一方，主接收端却仍保有优先。
            |machine| machine.awaited = Some(Instant::ORIGIN),
            // 没有决定计划的一方，却有计划。
            |machine| {
                (machine.leading, machine.aside, machine.started) = (None, None, false);
                machine.config = None;
            },
            // 没有决定计划的一方，主接收端也不保有优先，却有保留的能力。
            |machine| {
                (machine.leading, machine.plan, machine.config) = (None, None, None);
                machine.started = false;
            },
            // 没有计划，却有画面的配置。
            |machine| (machine.plan, machine.started) = (None, false),
            // 旁观的接收端已开始，却没有计划。
            |machine| (machine.plan, machine.config) = (None, None),
            // 旁观的接收端已开始，它的对端却不在场。
            |machine| machine.aside = None,
            // 没有决定计划的一方，旁观的接收端却已开始：同样没有计划。
            |machine| {
                (machine.leading, machine.plan, machine.config) = (None, None, None);
                machine.awaited = Some(Instant::ORIGIN);
            },
            |machine| machine.behind = true,
            // 主接收端没有决定计划，却记录有它按下的手指。
            |machine| {
                (machine.leading, machine.aside, machine.started) = (None, None, false);
                (machine.plan, machine.config) = (None, None);
                machine.pressed = vec![0];
            },
            |machine| {
                (machine.leading, machine.started) = (Some(Side::Aside), true);
                machine.pressed = vec![0];
            },
            // 旁观的接收端没有在观看，却记录有它尚未抬起的手指。
            |machine| {
                machine.started = false;
                machine.held = vec![(1, MIDDLE)];
            },
            // 主接收端上有手指按下，却记录有旁观的接收端尚未抬起的手指。
            |machine| {
                machine.pressed = vec![0];
                machine.held = vec![(1, MIDDLE)];
            },
        ];
        for (index, spoil) in broken.iter().enumerate() {
            let mut machine = watched();
            spoil(&mut machine);
            assert!(machine.check().is_err(), "第 {index} 种");
        }

        // 与之相近而并不矛盾的各种状态。
        let sound: [fn(&mut Together); 7] = [
            // 旁观的接收端的对端不在场。
            |machine| (machine.aside, machine.started) = (None, false),
            // 它的对端在场而没有在观看。
            |machine| machine.started = false,
            // 由它决定计划。
            |machine| machine.leading = Some(Side::Aside),
            // 没有决定计划的一方，主接收端保有优先，它的能力予以保留。
            |machine| {
                (machine.leading, machine.plan, machine.config) = (None, None, None);
                (machine.started, machine.awaited) = (false, Some(Instant::ORIGIN));
            },
            // 两个对端均不在场。
            |machine| {
                (machine.leading, machine.aside, machine.started) = (None, None, false);
                (machine.plan, machine.config) = (None, None);
            },
            // 主接收端上有手指按下。
            |machine| machine.pressed = vec![0],
            // 旁观的接收端有尚未抬起的手指。
            |machine| machine.held = vec![(1, MIDDLE)],
        ];
        for (index, arrange) in sound.iter().enumerate() {
            let mut machine = watched();
            arrange(&mut machine);
            assert_eq!(machine.check(), Ok(()), "第 {index} 种");
        }
    }
}
