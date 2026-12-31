//! 配置页与转接盒其余部分之间的一层：把转接盒的状态交给配置页显示，把使用者在页面上提出的操作交给办理它的一层。
//!
//! 下方并排有四道边界：转接盒的命令与事件、配置页的命令与事件、配对的边界（`box_types::bonding`）、
//! 面板的边界（`box_types::panel`）。
//! 上方并排有两道边界：转接盒的命令与事件，原样通过，[`Steward`] 按其中的事件修改状态一栏
//! 显示的内容（由构造时给出的函数办理）；朝运行环境的边界（[`Environment`]），运行环境经它给出运行日志新增的各行，
//! 本层经它报告使用者提出的更改。
//!
//! 配对窗口：使用者在页面上要求开始配对、或按了一次面板的按键时开启，在下列情形之一关闭——经过构造时给出的时长（[`Window`]，
//! 至多 [`WINDOW`]）；完成了一次配对；
//! 使用者要求结束；提供配对的一层不再可用。窗口何时关闭由本层决定，提供配对的一层只执行开启与关闭。
//!
//! 设定要求时（[`Window::unprompted`]），窗口另在一种情形下自行开启：提供配对的一层第一次报告可用，
//! 而它此前报告没有任何设备与本机保持配对。此后再次变为可用时不再自行开启；它没有报告过台数时同样不开启。
//!
//! 窗口开启期间使用者再按一次按键时，窗口自此刻起重新计时，不向提供配对的一层重复要求；
//! 提供配对的一层不可用、或有更改在办理时，按键不作处理。
//!
//! 面板的指示灯：窗口开启期间闪烁；完成一次配对之后常亮 [`GLOW`]，其间窗口再次开启时改为闪烁；其余时间熄灭。
//! 只在应当显示的状态有变化时向面板提出要求。
//!
//! 提供配对的一层是否可用以它自身的报告为准：得知可用之前按不可用处理，页面相应地显示无法配对，
//! 使用者的要求不予办理。设备不具备相应的硬件时，该层从不报告，无须另行告知本层。
//!
//! 更改名称、更改配对口令与忘记已配对的手机：这些内容在组装转接盒时给出，更改之后须重新组装方能生效，
//! 本层与其下各层均无从办理。使用者提出其中一项时，本层关闭配对窗口，要求页面说明转接盒即将重新启动，
//! 经过 [`SETTLE`] 之后向上报告该项更改，此后不再办理任何操作：运行环境保存更改的内容并重新组装转接盒。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::time::Duration;

use box_types::bonding::{self, Bonding};
use box_types::panel::{Light, Panel, Pressed};
use box_types::{Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

use crate::page::{self, Change, Pairing, Summary, View};

/// 配对窗口开启的时长的上限，也是没有另行给出时的时长。
pub const WINDOW: Duration = Duration::from_secs(180);
/// 配对窗口开启的时长的下限。
pub const SHORTEST_WINDOW: Duration = Duration::from_secs(60);
/// 完成一次配对之后，面板的指示灯常亮的时长。
pub const GLOW: Duration = Duration::from_secs(5);
/// 对端的名称至多显示的字符数。
pub const MOST_NAME: usize = 64;
/// 使用者提出一项更改之后，经过该时长才向上报告：提交的应答与浏览器随后打开的首页先行送达，
/// 使用者因此看到转接盒即将重新启动的说明。
pub const SETTLE: Duration = Duration::from_secs(1);

/// 配对窗口的设定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// 窗口开启的时长。在 [`SHORTEST_WINDOW`] 与 [`WINDOW`] 之外时取其中较近的一端。
    pub lasts: Duration,
    /// 提供配对的一层第一次可用而没有任何设备与本机保持配对时，窗口自行开启。
    pub unprompted: bool,
}

impl Default for Window {
    fn default() -> Self {
        Window {
            lasts: WINDOW,
            unprompted: false,
        }
    }
}

/// 朝运行环境的边界：运行环境给出运行日志新增的各行，本层原样交给配置页；本层报告使用者提出的更改，
/// 由运行环境办理。
pub type Environment = Control<Vec<String>, Change>;

/// 下方的边界：自左至右是转接盒的命令与事件、配置页的命令与事件、配对的边界、面板的边界。
type Below<C, E> =
    Both<Control<C, E>, Both<Control<page::Command, page::Event>, Both<Bonding, Panel>>>;
/// 上方的边界：自左至右是转接盒的命令与事件、朝运行环境的边界。
type Above<C, E> = Both<Control<C, E>, Environment>;
/// 一项动作。
type Act<C, E> = Output<Below<C, E>, Above<C, E>, Infallible>;

/// 配置页与转接盒其余部分之间的一层。`C` 是转接盒的命令，`E` 是它的事件。
pub struct Steward<C, E> {
    outputs: VecDeque<Act<C, E>>,
    /// 按转接盒的一项事件修改状态一栏显示的内容。
    depict: fn(&E, &mut Summary),
    /// 页面此刻应当显示的内容。
    view: View,
    /// 提供配对的一层是否可用。
    usable: bool,
    /// 配对窗口开启的时长。
    lasts: Duration,
    /// 配对窗口是否可以自行开启：设定要求，且提供配对的一层尚未报告过可用。
    unprompted: bool,
    /// 提供配对的一层最近一次报告的、与本机保持配对的设备的台数。
    bonds: Option<usize>,
    /// 配对窗口开启期间，它关闭的时刻。
    until: Option<Instant>,
    /// 完成一次配对之后，面板的指示灯常亮到该时刻。
    glowing: Option<Instant>,
    /// 最近一次要求面板的指示灯处于的状态。
    lit: Light,
    /// 使用者提出、尚未向上报告的更改，以及向上报告它的时刻。
    settling: Option<(Change, Instant)>,
    /// 已有一项更改向上报告。
    reported: bool,
    /// 最近一次交给配置页的内容。
    shown: View,
}

impl<C, E> Steward<C, E> {
    /// `name` 是转接盒的名称，`pin` 是配对口令，手机不经口令配对时没有；`depict` 按转接盒的一项事件
    /// 修改状态一栏显示的内容，该事件与状态无关时不作修改。
    pub fn new(name: &str, pin: Option<&str>, depict: fn(&E, &mut Summary)) -> Self {
        let view = View {
            name: String::from(name),
            status: Summary::default(),
            pairing: Pairing::Unavailable,
            bonded: None,
            caution: None,
            pin: pin.map(String::from),
            applying: false,
        };
        Steward {
            outputs: VecDeque::new(),
            depict,
            shown: view.clone(),
            view,
            usable: false,
            lasts: WINDOW,
            unprompted: false,
            bonds: None,
            until: None,
            glowing: None,
            lit: Light::Dark,
            settling: None,
            reported: false,
        }
    }

    /// 采用配对窗口的设定 `window`。
    pub fn windowed(mut self, window: Window) -> Self {
        self.lasts = window.lasts.clamp(SHORTEST_WINDOW, WINDOW);
        self.unprompted = window.unprompted;
        self
    }

    /// 页面的配对一栏另行显示一句提醒 `caution`。
    pub fn cautioned(mut self, caution: &str) -> Self {
        self.view.caution = Some(String::from(caution));
        self.shown = self.view.clone();
        self
    }

    /// 是否有更改在办理：使用者已提出，运行环境尚未重新组装转接盒。
    fn applying(&self) -> bool {
        self.settling.is_some() || self.reported
    }

    /// 页面此刻应当显示的内容。
    pub fn view(&self) -> &View {
        &self.view
    }

    /// 配对一栏此刻应当显示的内容。
    fn pairing(&self) -> Pairing {
        match (self.usable, self.until) {
            (false, _) => Pairing::Unavailable,
            (true, None) => Pairing::Closed,
            (true, Some(until)) => Pairing::Open { until },
        }
    }

    /// 面板的指示灯此刻应当处于的状态。
    fn light(&self) -> Light {
        match (self.until, self.glowing) {
            (Some(_), _) => Light::Blinking,
            (None, Some(_)) => Light::Steady,
            (None, None) => Light::Dark,
        }
    }

    fn ask(&mut self, request: bonding::Request) {
        let request = Either::Right(Either::Right(Either::Left(request)));
        self.outputs.push_back(Output::Below(request));
    }

    /// 开启配对窗口。
    fn open(&mut self, now: Instant) {
        self.until = Some(now + self.lasts);
        self.ask(bonding::Request::Open);
    }

    /// 配对窗口开启时关闭它。
    fn close(&mut self) {
        if self.until.take().is_some() {
            self.ask(bonding::Request::Close);
        }
    }

    /// 使用者在页面上提出了一项操作。已有一项更改在办理时，其后的操作一概不予办理。
    fn asked(&mut self, now: Instant, event: page::Event) {
        if self.applying() {
            return;
        }
        match event {
            page::Event::Pair if self.usable && self.until.is_none() => self.open(now),
            page::Event::Pair => {}
            page::Event::Unpair => self.close(),
            page::Event::Change(change) => {
                // 转接盒即将重新组装：提供配对的一层不应留在可被发现的状态。
                self.close();
                self.settling = Some((change, now + SETTLE));
            }
        }
    }

    /// 使用者按了一次面板的按键：配对窗口尚未开启时开启，已开启时自此刻起重新计时。
    /// 提供配对的一层不可用、或有更改在办理时不作处理。
    fn pressed(&mut self, now: Instant) {
        if !self.usable || self.applying() {
            return;
        }
        match self.until.is_some() {
            true => self.until = Some(now + self.lasts),
            false => self.open(now),
        }
    }

    /// 提出的更改到时向上报告。
    fn settle(&mut self, now: Instant) {
        if let Some((change, _)) = self.settling.take_if(|(_, at)| *at <= now) {
            self.outputs.push_back(Output::Above(Either::Right(change)));
            self.reported = true;
        }
    }

    fn told(&mut self, now: Instant, notice: bonding::Notice) {
        match notice {
            bonding::Notice::Usable(usable) => {
                self.usable = usable;
                if !usable {
                    // 提供配对的一层不再可用时，窗口已随之关闭，无须再要求。
                    self.until = None;
                } else if core::mem::take(&mut self.unprompted)
                    && self.bonds == Some(0)
                    && !self.applying()
                {
                    self.open(now);
                }
            }
            bonding::Notice::Bonds(count) => self.bonds = Some(count),
            bonding::Notice::Bonded { name } => {
                self.view.bonded = Some(name.chars().take(MOST_NAME).collect());
                self.close();
                self.glowing = Some(now + GLOW);
            }
        }
    }

    /// 应当显示的内容与最近一次交给配置页的不同时，交给配置页；面板的指示灯应当处于的状态
    /// 与最近一次要求的不同时，向面板提出要求。
    fn show(&mut self) {
        let light = self.light();
        if light != self.lit {
            self.lit = light;
            let light = Either::Right(Either::Right(Either::Right(light)));
            self.outputs.push_back(Output::Below(light));
        }
        self.view.pairing = self.pairing();
        self.view.applying = self.applying();
        if self.view != self.shown {
            self.shown = self.view.clone();
            let show = page::Command::Show(self.view.clone());
            let show = Either::Right(Either::Left(show));
            self.outputs.push_back(Output::Below(show));
        }
    }
}

impl<C, E> Machine for Steward<C, E> {
    type Down = Below<C, E>;
    type Up = Above<C, E>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Either::Left(event)) => {
                (self.depict)(&event, &mut self.view.status);
                self.outputs.push_back(Output::Above(Either::Left(event)));
            }
            Input::Below(Either::Right(Either::Left(event))) => self.asked(now, event),
            Input::Below(Either::Right(Either::Right(Either::Left(notice)))) => {
                self.told(now, notice);
            }
            Input::Below(Either::Right(Either::Right(Either::Right(Pressed)))) => {
                self.pressed(now);
            }
            Input::Above(Either::Left(command)) => {
                self.outputs.push_back(Output::Below(Either::Left(command)));
            }
            Input::Above(Either::Right(lines)) => {
                let note = Either::Right(Either::Left(page::Command::Note(lines)));
                self.outputs.push_back(Output::Below(note));
            }
            Input::Tick => {}
        }
        if self.until.is_some_and(|until| until <= now) {
            self.close();
        }
        if self.glowing.is_some_and(|until| until <= now) {
            self.glowing = None;
        }
        self.settle(now);
        self.show();
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        let settling = self.settling.as_ref().map(|(_, at)| *at);
        let wakes = [settling, self.until, self.glowing];
        wakes.into_iter().flatten().min()
    }

    /// 配对窗口只在提供配对的一层可用期间开启，办理更改期间不开启；页面上的配对一栏与配对窗口相符，
    /// 页面是否说明即将重新启动与是否有更改在办理相符；
    /// 交给配置页的内容与应当显示的一致；要求面板的指示灯处于的状态与应当处于的一致。核对时不分配内存：驱动每次调用之后均核对一次。
    fn check(&self) -> Result<(), String> {
        if self.until.is_some() && !self.usable {
            return Err(String::from("提供配对的一层不可用，配对窗口却开启"));
        }
        if self.until.is_some() && self.applying() {
            return Err(String::from("有更改在办理，配对窗口却开启"));
        }
        if self.view.pairing != self.pairing() {
            return Err(String::from("页面上的配对一栏与配对窗口不符"));
        }
        if self.view.applying != self.applying() {
            return Err(String::from("页面的说明与是否有更改在办理不符"));
        }
        if self.view != self.shown {
            return Err(String::from("交给配置页的内容与应当显示的不一致"));
        }
        if self.lit != self.light() {
            return Err(String::from("要求面板的指示灯处于的状态与应当处于的不一致"));
        }
        Ok(())
    }
}
