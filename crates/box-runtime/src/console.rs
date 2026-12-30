//! 配置页：使用者以浏览器打开的网页显示受监督的转接盒此刻的状态，并可在页面上开启配对窗口、
//! 更改名称与配对口令、忘记已配对的手机。
//!
//! 组装（[`consoled`]）：受监督的转接盒旁并排有配置页（服务一侧的状态机之上是配置页的状态机）与提供配对的一层，
//! 三者之上是 `box_console::steward::Steward`：它把转接盒的状态交给配置页显示，把使用者在页面上提出的操作
//! 转给提供配对的一层，并决定配对窗口何时关闭。上方并排有监督器的命令与事件（原样通过）与朝运行环境的边界：
//! 运行环境经它给出运行日志新增的各行，页面上因此可以查看；转接盒经它报告使用者提出的更改。
//!
//! 名称、配对口令与已配对的手机在组装时给出：使用者提出更改时，状态机只向上报告
//! （`box_console::page::Change`），由运行环境保存更改的内容并重新组装转接盒。
//!
//! 下方在转接盒的各个端口之后依次多出：配置页所用的字节流、提供配对的一层的端口。
//!
//! 设备不具备配对所用的硬件时，提供配对的一层以缺席的一层（`box_types::Missing`）代替，下方相应的一处
//! 没有边界。缺席的一层从不报告自身可用，页面因此显示无法配对：设备是否具备该硬件只在组装处给出一次，
//! 配置页与其余各层均不另行得知。

use box_console::page::Page;
use box_console::steward::{Environment, Steward};
use box_types::bonding::Bonding;
use box_types::{Beside, Both, Control, Machine, Stack};
use link_http::server::Server;

use crate::journal::{ended, phase};
use crate::supervisor::{Command, Event};

/// 使用者在配置页上提出的一项更改。
pub use box_console::page::Change;
/// 名称与配对口令可用与否的判断，以及其中的上限：配置文件给出的取值按同样的规则核对。
pub use box_console::page::{name, pin, MOST_NAME_BYTES, PIN_DIGITS};

/// 配置页：服务一侧的状态机之上是配置页的状态机。
pub type Paged = Stack<Server, Page>;

/// 带有配置页的转接盒。`M` 是受监督的转接盒，`B` 是提供配对的一层。
pub type Consoled<M, B> = Stack<Beside<M, Beside<Paged, B>>, Steward<Command, Event>>;

/// 带有配置页的转接盒上方的边界：自左至右是监督器的命令与事件、朝运行环境的边界。
pub type Managed = Both<Control<Command, Event>, Environment>;

/// 配置页上显示的内容中由组装处给出的各项。
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
    /// 转接盒的名称。
    pub name: &'a str,
    /// 配对口令。手机不经口令配对时没有。
    pub pin: Option<&'a str>,
}

/// 监督器上报的事件中的状态，写成页面上的各行：所处的阶段；有过结束时，最近一次结束的原因。
fn status(event: &Event) -> Option<Vec<String>> {
    match event {
        Event::Status(status) => {
            let ended = status.ended.map(|(reason, origin)| ended(reason, origin));
            Some(Vec::from_iter(
                [Some(phase(status)), ended].into_iter().flatten(),
            ))
        }
        Event::Session(_) => None,
    }
}

/// 为受监督的转接盒 `machine` 加上配置页。`shown` 是页面上显示的名称与配对口令（手机不经口令配对时没有）；`port` 是配置页监听的端口，
/// 没有给出时不提供配置页；`bonding` 是提供配对的一层，设备不具备相应的硬件时给出 `box_types::Missing`。
pub fn consoled<M, B>(machine: M, shown: Shown, port: Option<u16>, bonding: B) -> Consoled<M, B>
where
    M: Machine<Up = Control<Command, Event>>,
    B: Machine<Up = Bonding>,
{
    let steward = Steward::new(shown.name, shown.pin, status);
    let paged = Stack::new(Server::new(port), Page::new(steward.view().clone()));
    Stack::new(Beside::new(machine, Beside::new(paged, bonding)), steward)
}
