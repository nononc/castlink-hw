//! 配置页的状态机。
//!
//! 下方是问答的边界；上方是命令与事件：上层给出页面此刻显示的内容（[`Command::Show`]）
//! 与运行日志新增的各行（[`Command::Note`]），配置页上报使用者在页面上提出的操作（[`Event`]）。
//!
//! - 打开首页（[`HOME`]）：应答按此刻显示的内容写成的网页；网页的样式与脚本另行取得（[`SHEET`]、[`PROGRAM`]）。
//! - 脚本定时取得供它读取的数据：首页上随状态变化的部分（[`STATE`]）；运行日志中此后新增的各行
//!   （[`LINES`]，查询中的一项 `after` 是浏览器已有的各行之后的序号，没有给出时为零，不是数字时应答「请求有误」）。
//!   数据与网页受同样的限制：须以本机的地址打开，只显示上层给出的内容。
//! - 提交一项操作（[`PAIR`]、[`UNPAIR`]、[`FORGET`]）：该操作此刻可用时上报，随后要求浏览器回到首页，
//!   刷新页面因此不会重复提交。操作是否生效体现在上层随后给出的内容中。
//! - 打开设定页（[`SETTINGS`]）：其中是更改名称与配对口令的表单。填写的内容提交到 [`NAME`] 与 [`PIN`]：
//!   可用时（[`name`]、[`pin`]）上报并回到首页；不可用时应答「请求有误」，正文是指出原因的设定页，不上报。
//!   手机不经口令配对时（[`View::pin`] 没有给出），设定页上只有名称一栏，[`PIN`] 与 [`FORGET`] 应答「未找到」。
//! - 打开运行日志页（[`JOURNAL`]）：其中是上层给出的各行中最近的 [`MOST_JOURNAL`] 行，连同各自给出的时刻。
//!   设备没有屏幕与串口时，运行期间得知的事由此查看。
//! - 其余路径应答「未找到」；路径存在而方法不符时应答「方法不允许」。
//!
//! 更改名称、更改配对口令与忘记已配对的手机（[`Change`]）须重新组装转接盒方能生效，由上层办理。
//! 上层着手办理期间（[`View::applying`]），页面只说明转接盒即将重新启动，各项操作均不可用。
//!
//! 请求来自网络上的任意设备，以下两类不予办理，应答「禁止」：
//!
//! - 不以本机的地址打开的请求：`Host` 须为一个 IPv4 地址，其后可以有端口。别处的网页因此无法借一个解析到
//!   本机地址的域名读取或操作配置页。
//! - 并非出自本页的提交：`Origin` 存在时须与 `Host` 指向同一处，`Sec-Fetch-Site` 存在时须为同源。
//!   别处的网页因此无法代使用者提交操作。

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::ops::RangeInclusive;

use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};
use link_http::form::field;
use link_http::request::{Method, Request};
use link_http::response::{Response, Status};
use link_http::server::{Answer, Asked, Serving};

use crate::html::{home, journal, lines, settings, state, SCRIPT, STYLE};

/// 首页的路径。
pub const HOME: &str = "/";
/// 样式表的路径。
pub const SHEET: &str = "/style.css";
/// 脚本的路径。
pub const PROGRAM: &str = "/script.js";
/// 供脚本读取的数据的路径：首页上随状态变化的部分。
pub const STATE: &str = "/state";
/// 供脚本读取的数据的路径：运行日志中新增的各行。
pub const LINES: &str = "/lines";
/// 提交「开始配对」的路径。
pub const PAIR: &str = "/pair";
/// 提交「结束配对」的路径。
pub const UNPAIR: &str = "/unpair";
/// 设定页的路径。
pub const SETTINGS: &str = "/settings";
/// 提交新名称的路径；表单中的一项 `name` 是新的名称。
pub const NAME: &str = "/name";
/// 提交新配对口令的路径；表单中的一项 `pin` 是新的口令。
pub const PIN: &str = "/pin";
/// 提交「忘记已配对的手机」的路径。
pub const FORGET: &str = "/forget";
/// 运行日志页的路径。
pub const JOURNAL: &str = "/journal";

/// 运行日志至多保留的行数：超出时不再保留最早的各行。
pub const MOST_JOURNAL: usize = 100;
/// 运行日志的一行至多保留的字符数：超出的部分不保留。各行之中有对端报告的内容，长度不由转接盒决定。
pub const MOST_LINE: usize = 1000;

/// 名称的字节数上限：名称用作在网络上公布的服务名，其中一段至多 63 字节。
pub const MOST_NAME_BYTES: usize = 63;
/// 配对口令的位数。
pub const PIN_DIGITS: RangeInclusive<usize> = 4..=8;

/// 使用者填写的名称，可用时给出除去两端空白之后的名称：不为空，至多 [`MOST_NAME_BYTES`] 字节，
/// 不含控制字符。
pub fn name(given: &str) -> Option<String> {
    let name = given.trim();
    let fits = !name.is_empty() && name.len() <= MOST_NAME_BYTES;
    (fits && !name.chars().any(char::is_control)).then(|| String::from(name))
}

/// 使用者填写的配对口令，可用时给出除去两端空白之后的口令：全部是数字，位数在 [`PIN_DIGITS`] 之内。
pub fn pin(given: &str) -> Option<String> {
    let pin = given.trim();
    let digits = pin.bytes().all(|byte| byte.is_ascii_digit());
    (digits && PIN_DIGITS.contains(&pin.len())).then(|| String::from(pin))
}

/// 配对一栏显示的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    /// 无法配对：设备不具备配对所用的硬件，或它此刻不可用。
    Unavailable,
    /// 可以开始配对：配对窗口尚未开启。
    Closed,
    /// 配对窗口已开启，到该时刻关闭。
    Open { until: Instant },
}

/// 状态的语义，页面以颜色区分。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    /// 没有在进行的事，也没有须留意的事。
    #[default]
    Idle,
    /// 正在进行，尚未完成。
    Busy,
    /// 正常。
    Good,
    /// 须留意。
    Warn,
    /// 出错。
    Bad,
}

/// 状态一栏中一方的图形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Phone,
    Car,
    Picture,
}

/// 状态一栏中的一方：页面上是一个带状态色的指示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Party {
    pub glyph: Glyph,
    /// 该方的名称。
    pub label: String,
    pub tone: Tone,
    /// 该方此刻的状态，写成几个字。
    pub text: String,
}

/// 状态一栏中成组展示的若干项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub title: String,
    /// 各项的名称与取值。
    pub facts: Vec<(String, String)>,
}

/// 状态一栏显示的内容。各项的文字、次序与颜色均由上层给出。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// 以一句话说明的状态。
    pub headline: String,
    pub tone: Tone,
    pub parties: Vec<Party>,
    pub groups: Vec<Group>,
    /// 最近一次结束的原因；尚未结束过时没有。
    pub ended: Option<String>,
}

/// 页面显示的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    /// 转接盒的名称：页面的标题，也是手机在蓝牙设置中看到的名称。
    pub name: String,
    pub status: Summary,
    pub pairing: Pairing,
    /// 最近一次完成配对的对端的名称。
    pub bonded: Option<String>,
    /// 配对口令：手机首次连接转接盒时须输入。手机不经口令配对时没有：页面上随之没有配对口令与已配对的
    /// 手机两栏。
    pub pin: Option<String>,
    /// 使用者提出的一项更改正在办理：转接盒即将重新启动，其间各项操作均不可用。
    pub applying: bool,
}

/// 使用者提出的一项更改。它须重新组装转接盒方能生效。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// 转接盒此后使用该名称。
    Name(String),
    /// 此后使用该配对口令。
    Pin(String),
    /// 忘记全部已配对的手机：此后每部手机须重新输入口令。
    Forget,
}

/// 上层下达的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 页面此后显示该内容。
    Show(View),
    /// 运行日志增加这些行。
    Note(Vec<String>),
}

/// 使用者在页面上提出的操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 开始配对。
    Pair,
    /// 结束配对。
    Unpair,
    /// 更改一项设定，或忘记已配对的手机。
    Change(Change),
}

/// 填写的内容不可用：设定页上相应地指出原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flaw {
    /// 填写的名称不可用（见 [`name`]）。
    Name,
    /// 填写的配对口令不可用（见 [`pin`]）。
    Pin,
}

/// 配置页的状态机。
pub struct Page {
    view: View,
    /// 运行日志中最近的各行与各自给出的时刻，最早的在前。
    journal: VecDeque<(Instant, String)>,
    /// 至此记入运行日志的行数：此后新增的第一行的序号。
    noted: u64,
    outputs: VecDeque<OutputOf<Page>>,
}

/// 请求是否以本机的地址打开：`Host` 恰有一个，是一个 IPv4 地址，其后可以有端口。
fn addressed(request: &Request) -> bool {
    let mut hosts = request.headers.iter().filter(|(name, _)| name == "host");
    let (Some((_, host)), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let address = match host.split_once(':') {
        Some((address, port)) if port.parse::<u16>().is_ok() => address,
        Some(_) => return false,
        None => host,
    };
    address.parse::<Ipv4Addr>().is_ok()
}

/// 提交是否出自本页。
fn own(request: &Request) -> bool {
    let host = request.header("host");
    let origin = request.header("origin");
    let here = origin.is_none_or(|origin| origin.strip_prefix("http://") == host);
    let site = request.header("sec-fetch-site");
    here && site.is_none_or(|site| site == "same-origin")
}

/// 查询中给出的序号：浏览器已有的各行之后的序号。没有给出时为零；不是数字时没有。
fn after(query: &str) -> Option<u64> {
    match field(query.as_bytes(), "after") {
        Some(after) => after.parse().ok(),
        None => Some(0),
    }
}

impl Page {
    /// `view` 是页面起初显示的内容。
    pub fn new(view: View) -> Self {
        Page {
            view,
            journal: VecDeque::new(),
            noted: 0,
            outputs: VecDeque::new(),
        }
    }

    /// 运行日志增加一行：超出字符数上限的部分不保留；行数超出上限时不再保留最早的一行。
    fn note(&mut self, now: Instant, mut line: String) {
        if let Some((end, _)) = line.char_indices().nth(MOST_LINE) {
            line.truncate(end);
        }
        if self.journal.len() >= MOST_JOURNAL {
            self.journal.pop_front();
        }
        self.journal.push_back((now, line));
        self.noted += 1;
    }

    /// 页面此刻显示的内容。
    pub fn view(&self) -> &View {
        &self.view
    }

    /// 办理一项提交：并非出自本页时不予办理；操作此刻可用（`available`）时上报，随后要求浏览器回到首页。
    /// 上层正在办理一项更改期间，各项操作均不可用。
    fn submit(&mut self, request: &Request, event: Event, available: bool) -> Response {
        if !own(request) {
            return Response::bare(Status::Forbidden);
        }
        if available && !self.view.applying {
            self.outputs.push_back(Output::Above(event));
        }
        Response::see(HOME)
    }

    /// 办理一项填写了内容的提交：并非出自本页时不予办理；表单中名为 `item` 的一项经 `read` 读出，
    /// 可用时上报并要求浏览器回到首页，不可用时应答指出原因 `flaw` 的设定页。
    fn fill(
        &mut self,
        request: &Request,
        item: &str,
        read: fn(&str) -> Option<Change>,
        flaw: Flaw,
    ) -> Response {
        if !own(request) {
            return Response::bare(Status::Forbidden);
        }
        if self.view.applying {
            return Response::see(HOME);
        }
        let filled = field(&request.body, item);
        match filled.as_deref().and_then(read) {
            Some(change) => {
                self.outputs.push_back(Output::Above(Event::Change(change)));
                Response::see(HOME)
            }
            None => Response {
                status: Status::BadRequest,
                ..Response::page(settings(&self.view, Some(flaw)))
            },
        }
    }

    fn answer(&mut self, now: Instant, request: &Request) -> Response {
        if !addressed(request) {
            return Response::bare(Status::Forbidden);
        }
        let (path, query) = match request.target.split_once('?') {
            Some((path, query)) => (path, query),
            None => (request.target.as_str(), ""),
        };
        match (request.method, path) {
            (Method::Get, HOME) => Response::page(home(&self.view, now)),
            (Method::Get, SHEET) => Response::sheet(STYLE),
            (Method::Get, PROGRAM) => Response::script(SCRIPT),
            (Method::Get, STATE) => Response::data(state(&self.view, now)),
            (Method::Get, LINES) => match after(query) {
                Some(after) => Response::data(lines(&self.journal, self.noted, after)),
                None => Response::bare(Status::BadRequest),
            },
            (Method::Post, PAIR) => {
                let available = self.view.pairing == Pairing::Closed;
                self.submit(request, Event::Pair, available)
            }
            (Method::Post, UNPAIR) => {
                let available = matches!(self.view.pairing, Pairing::Open { .. });
                self.submit(request, Event::Unpair, available)
            }
            // 上层正在办理一项更改期间没有设定可改：回到首页。
            (Method::Get, SETTINGS) if self.view.applying => Response::see(HOME),
            (Method::Get, SETTINGS) => Response::page(settings(&self.view, None)),
            (Method::Get, JOURNAL) => {
                Response::page(journal(&self.view.name, &self.journal, self.noted))
            }
            (Method::Post, NAME) => {
                let read = |given: &str| name(given).map(Change::Name);
                self.fill(request, "name", read, Flaw::Name)
            }
            // 手机不经口令配对时没有这两项操作。
            (_, PIN | FORGET) if self.view.pin.is_none() => Response::bare(Status::NotFound),
            (Method::Post, PIN) => {
                let read = |given: &str| pin(given).map(Change::Pin);
                self.fill(request, "pin", read, Flaw::Pin)
            }
            (Method::Post, FORGET) => self.submit(request, Event::Change(Change::Forget), true),
            (
                _,
                HOME | SHEET | PROGRAM | STATE | LINES | PAIR | UNPAIR | SETTINGS | NAME | PIN
                | FORGET | JOURNAL,
            ) => Response::bare(Status::MethodNotAllowed),
            _ => Response::bare(Status::NotFound),
        }
    }
}

impl Machine for Page {
    type Down = Serving;
    type Up = Control<Command, Event>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(Asked { exchange, request }) => {
                let response = self.answer(now, &request);
                let answer = Answer { exchange, response };
                self.outputs.push_back(Output::Below(answer));
            }
            Input::Above(Command::Show(view)) => self.view = view,
            Input::Above(Command::Note(lines)) => {
                for line in lines {
                    self.note(now, line);
                }
            }
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}
