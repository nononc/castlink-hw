//! 配置页：使用者以浏览器打开的网页显示受监督的转接盒此刻的状态，并可在页面上开启配对窗口、
//! 更改名称与配对口令、忘记已配对的手机。
//!
//! 组装（[`consoled`]）：受监督的转接盒旁并排有配置页（服务一侧的状态机之上是配置页的状态机）、提供配对的一层
//! 与管理面板的一层，四者之上是 `box_console::steward::Steward`：它把转接盒的状态交给配置页显示，把使用者在页面上提出的操作
//! 转给提供配对的一层，并决定配对窗口何时关闭；使用者按面板的按键时同样开启配对窗口，
//! 面板的指示灯随窗口与配对的完成而变。上方并排有监督器的命令与事件（原样通过）与朝运行环境的边界：
//! 运行环境经它给出运行日志新增的各行，页面上因此可以查看；转接盒经它报告使用者提出的更改。
//!
//! 名称、配对口令与已配对的手机在组装时给出：使用者提出更改时，状态机只向上报告
//! （`box_console::page::Change`），由运行环境保存更改的内容并重新组装转接盒。
//!
//! 下方在转接盒的各个端口之后依次多出：配置页所用的字节流、提供配对的一层的端口、管理面板的一层的端口。
//!
//! 设备不具备配对所用的硬件时，提供配对的一层以缺席的一层（`box_types::Missing`）代替，下方相应的一处
//! 没有边界；设备没有面板时，管理面板的一层同样以缺席的一层代替。缺席的一层从不报告自身可用，页面因此显示无法配对：设备是否具备该硬件只在组装处给出一次，
//! 配置页与其余各层均不另行得知。

use box_console::page::{Glyph, Group, Page, Party, Summary, Tone};
use box_console::steward::{Environment, Steward};
use box_types::bonding::Bonding;
use box_types::panel::Panel;
use box_types::{Beside, Both, Control, Machine, Stack};
use link_http::server::Server;

use crate::journal::{facts, phase, why};
use crate::session;
use crate::supervisor::{Command, Event, Phase};

/// 使用者在配置页上提出的一项更改。
pub use box_console::page::Change;
/// 名称与配对口令可用与否的判断，以及其中的上限：配置文件给出的取值按同样的规则核对。
pub use box_console::page::{name, pin, MOST_NAME_BYTES, PIN_DIGITS};
/// 配对窗口的设定，以及窗口开启的时长的两端：配置文件给出的取值按同样的界限核对。
pub use box_console::steward::{Window, SHORTEST_WINDOW, WINDOW};

/// 配置页：服务一侧的状态机之上是配置页的状态机。
pub type Paged = Stack<Server, Page>;

/// 带有配置页的转接盒。`M` 是受监督的转接盒，`B` 是提供配对的一层，`L` 是管理面板的一层。
pub type Consoled<M, B, L> = Stack<Beside<M, Beside<Paged, Beside<B, L>>>, Steward<Command, Event>>;

/// 带有配置页的转接盒上方的边界：自左至右是监督器的命令与事件、朝运行环境的边界。
pub type Managed = Both<Control<Command, Event>, Environment>;

/// 配置页上显示的内容中由组装处给出的各项。
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
    /// 转接盒的名称。
    pub name: &'a str,
    /// 配对口令。手机不经口令配对时没有。
    pub pin: Option<&'a str>,
    /// 配对一栏中另行显示的一句提醒。没有须提醒的事项时没有。
    pub caution: Option<&'a str>,
}

/// 状态一栏中的一方。
fn party(glyph: Glyph, label: &str, tone: Tone, text: &str) -> Party {
    Party {
        glyph,
        label: label.to_string(),
        tone,
        text: text.to_string(),
    }
}

/// 一侧的对端是否已经可以投屏，写成该方的指示。
fn arrived(glyph: Glyph, label: &str, ready: bool) -> Party {
    match ready {
        true => party(glyph, label, Tone::Good, "已就绪"),
        false => party(glyph, label, Tone::Idle, "未接入"),
    }
}

/// 按监督器上报的一项事件修改页面上状态一栏显示的内容。
///
/// 状态有变化时：以一句话说明的状态与写到运行日志的相同（`journal::phase`）；手机、车机与投屏三方各有一个指示；
/// 有过结束时，另有最近一次结束的原因。计划确定或改变时，成组列出它的各项（`journal::facts`）；
/// 投屏结束时不再列出。
fn depict(event: &Event, shown: &mut Summary) {
    match event {
        Event::Status(status) => {
            let (tone, casting) = match status.phase {
                Phase::Projecting if status.flowing => (Tone::Good, "画面在送达"),
                Phase::Projecting => (Tone::Busy, "等待画面"),
                Phase::Waiting => (Tone::Idle, "未开始"),
                Phase::Resting(_) => (Tone::Warn, "暂缓重试"),
                Phase::Held => (Tone::Idle, "已停止"),
            };
            shown.headline = phase(status);
            shown.tone = tone;
            shown.parties = Vec::from([
                arrived(Glyph::Phone, "手机", status.source),
                arrived(Glyph::Car, "车机", status.sink),
                party(Glyph::Picture, "投屏", tone, casting),
            ]);
            shown.ended = status.ended.map(|(reason, origin)| why(reason, origin));
        }
        Event::Session(session::Event::Started(plan) | session::Event::Replanned(plan)) => {
            shown.groups = Vec::from([Group {
                title: "本次投屏".to_string(),
                facts: facts(plan),
            }]);
        }
        Event::Session(session::Event::Ended { .. }) => shown.groups.clear(),
        Event::Session(_) => {}
    }
}

/// 为受监督的转接盒 `machine` 加上配置页。`shown` 是页面上显示的名称与配对口令（手机不经口令配对时没有）；`port` 是配置页监听的端口，
/// 没有给出时不提供配置页；`window` 是配对窗口的设定；`bonding` 是提供配对的一层，`panel` 是管理面板的一层，
/// 设备不具备相应的硬件时各给出 `box_types::Missing`。
pub fn consoled<M, B, L>(
    machine: M,
    shown: Shown,
    port: Option<u16>,
    window: Window,
    bonding: B,
    panel: L,
) -> Consoled<M, B, L>
where
    M: Machine<Up = Control<Command, Event>>,
    B: Machine<Up = Bonding>,
    L: Machine<Up = Panel>,
{
    let steward = Steward::new(shown.name, shown.pin, depict).windowed(window);
    let steward = match shown.caution {
        Some(caution) => steward.cautioned(caution),
        None => steward,
    };
    let paged = Stack::new(Server::new(port), Page::new(steward.view().clone()));
    let fitted = Beside::new(paged, Beside::new(bonding, panel));
    Stack::new(Beside::new(machine, fitted), steward)
}
