//! 把页面显示的内容写成网页。
//!
//! 网页不使用脚本：首页每隔 [`REFRESH`] 秒由浏览器重新打开一次，操作以表单提交。样式不写在网页之内，
//! 由浏览器另行取得（[`STYLE`]）。设定页（[`settings`]）供使用者填写内容，不自动重新打开：
//! 重新打开会清除尚未提交的内容。运行日志页（[`journal`]）与首页一样自动重新打开。
//! 写入网页的文字一律转义（[`escape`]）：转接盒的名称由使用者设定，对端的名称来自对端，
//! 运行日志中有对端报告的内容。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;

use box_types::Instant;

use crate::page::{
    Flaw, Pairing, View, FORGET, HOME, JOURNAL, MOST_JOURNAL, MOST_NAME_BYTES, NAME, PAIR, PIN,
    PIN_DIGITS, SETTINGS, SHEET, UNPAIR,
};

/// 浏览器重新打开页面的间隔，以秒计。
pub const REFRESH: u32 = 5;

/// 页面的样式。
pub const STYLE: &str =
    "body{font-family:system-ui,sans-serif;max-width:32rem;margin:0 auto;padding:1rem;\
line-height:1.6;color:#1c1c1e;background:#f2f2f7}h1{font-size:1.4rem}\
section{background:#fff;border-radius:.75rem;padding:.75rem 1rem;margin:1rem 0}\
h2{font-size:1rem;margin:0 0 .25rem;color:#6e6e73}p{margin:.25rem 0}\
button{font-size:1rem;width:100%;padding:.6rem;margin:.5rem 0 .25rem;border:0;border-radius:.6rem;\
color:#fff;background:#0a84ff}button.grave{background:#d70015}\
input{font:inherit;color:inherit;background:transparent;width:100%;box-sizing:border-box;\
padding:.5rem;margin:.25rem 0;border:1px solid #c7c7cc;border-radius:.6rem}\
a{color:#0a84ff}.flaw{color:#d70015}footer{font-size:.85rem;color:#6e6e73}\
pre{font-size:.8rem;line-height:1.5;margin:.5rem 0;white-space:pre-wrap;word-break:break-all}\
@media (prefers-color-scheme:dark){body{color:#f2f2f7;background:#000}section{background:#1c1c1e}\
h2,footer{color:#98989d}input{border-color:#48484a}}";

/// 把文字转义为可以写入网页正文与属性的形式。
pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// 自 `now` 至 `until` 剩余的时长，写成文字。已过该时刻时为零。
pub fn remaining(until: Instant, now: Instant) -> String {
    let seconds = until.saturating_duration_since(now).as_secs();
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds} 秒"),
        (minutes, seconds) => format!("{minutes} 分 {seconds} 秒"),
    }
}

/// 提交到 `action` 的一个按钮。
fn button(action: &str, label: &str) -> String {
    format!("<form method=\"post\" action=\"{action}\"><button>{label}</button></form>")
}

/// 配对一栏。`name` 是已转义的转接盒名称。
fn pairing(view: &View, name: &str, now: Instant) -> String {
    let choose = format!("请在手机的「设置」→「蓝牙」中选择「{name}」。");
    let mut section = String::from("<section><h2>蓝牙配对</h2>");
    match view.pairing {
        Pairing::Unavailable => {
            section.push_str("<p>本设备不具备蓝牙，或蓝牙此刻不可用，无法以蓝牙配对。</p>");
        }
        Pairing::Closed => {
            section.push_str(&format!("<p>开始配对之后，{choose}</p>"));
            section.push_str(&button(PAIR, "开始配对"));
        }
        Pairing::Open { until } => {
            let left = remaining(until, now);
            section.push_str(&format!(
                "<p>配对窗口已开启，将在 {left}后关闭。{choose}</p>"
            ));
            section.push_str(&button(UNPAIR, "结束配对"));
        }
    }
    if let Some(peer) = &view.bonded {
        section.push_str(&format!("<p>最近一次配对：{}</p>", escape(peer)));
    }
    section.push_str("</section>");
    section
}

/// 网页的开头，至正文中的标题为止。`name` 是已转义的转接盒名称；`refresh` 为真时浏览器每隔
/// [`REFRESH`] 秒重新打开一次。
fn head(name: &str, refresh: bool) -> String {
    let refresh = match refresh {
        true => format!("<meta http-equiv=\"refresh\" content=\"{REFRESH}\">\n"),
        false => String::new(),
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         {refresh}<title>{name}</title>\n\
         <link rel=\"stylesheet\" href=\"{SHEET}\">\n</head>\n<body>\n<h1>{name}</h1>\n"
    )
}

/// 把 `view` 写成首页。`now` 是此刻，用于计算配对窗口剩余的时长。
///
/// 上层正在办理一项更改期间，页面只说明转接盒即将重新启动。
pub fn render(view: &View, now: Instant) -> String {
    let name = escape(&view.name);
    let head = head(&name, true);
    let foot = format!("<footer>本页每 {REFRESH} 秒自动更新。</footer>\n</body>\n</html>\n");
    if view.applying {
        return format!(
            "{head}<section><h2>状态</h2><p>正在应用新的设定，转接盒即将重新启动。\
             本页稍后自动恢复。</p></section>\n{foot}"
        );
    }
    let mut status = String::new();
    for line in &view.status {
        status.push_str(&format!("<p>{}</p>", escape(line)));
    }
    let pairing = pairing(view, &name, now);
    let settings = match view.pin {
        Some(_) => "更改名称与配对口令，或忘记已配对的手机",
        None => "更改名称",
    };
    format!(
        "{head}<section><h2>状态</h2>{status}</section>\n{pairing}\n\
         <section><h2>设定</h2><p><a href=\"{SETTINGS}\">{settings}</a></p></section>\n\
         <section><h2>运行日志</h2><p><a href=\"{JOURNAL}\">查看运行期间得知的事</a></p>\
         </section>\n{foot}"
    )
}

/// 把运行日志写成网页：`lines` 是最近的各行与各自给出的时刻，最早的在前；网页中最新的在前，
/// 每行之前是它给出的时刻，自转接盒本次启动起以秒计。`name` 是转接盒的名称。
pub fn journal(name: &str, lines: &VecDeque<(Instant, String)>) -> String {
    let head = head(&escape(name), true);
    let mut listed = String::new();
    for (at, line) in lines.iter().rev() {
        let at = at.since_origin();
        let (seconds, tenths) = (at.as_secs(), at.subsec_millis() / 100);
        listed.push_str(&format!("[{seconds:>6}.{tenths} 秒] {}\n", escape(line)));
    }
    format!(
        "{head}<p><a href=\"{HOME}\">返回</a></p>\n\
         <section><h2>运行日志</h2><p>最新的在前，至多保留最近 {MOST_JOURNAL} 行；\
         每行之前是自转接盒本次启动起经过的时长。</p>\n<pre>{listed}</pre></section>\n\
         <footer>本页每 {REFRESH} 秒自动更新。</footer>\n</body>\n</html>\n"
    )
}

/// 把 `view` 写成设定页：更改名称、更改配对口令与忘记已配对的手机三栏；手机不经口令配对时只有名称一栏。
/// 上一次填写的内容不可用时，`flaw` 指出是哪一项，页面相应地说明原因。
pub fn settings(view: &View, flaw: Option<Flaw>) -> String {
    let name = escape(&view.name);
    let head = head(&name, false);
    let (least, most) = (PIN_DIGITS.start(), PIN_DIGITS.end());
    let flaw = match flaw {
        None => String::new(),
        Some(Flaw::Name) => format!(
            "<p class=\"flaw\">名称不可用：不能为空，至多 {MOST_NAME_BYTES} 个字节\
             （一个汉字占 3 个字节），不能含有控制字符。</p>\n"
        ),
        Some(Flaw::Pin) => {
            format!("<p class=\"flaw\">口令不可用：须为 {least} 至 {most} 位数字。</p>\n")
        }
    };
    let paired = match &view.pin {
        Some(pin) => format!(
            "<section><h2>配对口令</h2><p>手机首次连接转接盒时须输入的口令。\
             当前的口令：<strong>{pin}</strong></p>\
             <form method=\"post\" action=\"{PIN}\"><input name=\"pin\" inputmode=\"numeric\" \
             pattern=\"[0-9]{{{least},{most}}}\" maxlength=\"{most}\" \
             placeholder=\"{least} 至 {most} 位数字\" required autocomplete=\"off\">\
             <button>更改口令</button></form></section>\n\
             <section><h2>已配对的手机</h2><p>忘记之后，每部手机须重新输入口令方可连接。</p>\
             <form method=\"post\" action=\"{FORGET}\"><button class=\"grave\">\
             忘记全部已配对的手机</button></form></section>\n",
            pin = escape(pin)
        ),
        None => String::new(),
    };
    format!(
        "{head}<p><a href=\"{HOME}\">返回</a></p>\n{flaw}\
         <section><h2>名称</h2><p>手机上显示的名称，也是本页的标题。</p>\
         <form method=\"post\" action=\"{NAME}\"><input name=\"name\" value=\"{name}\" \
         maxlength=\"{MOST_NAME_BYTES}\" required autocomplete=\"off\">\
         <button>更改名称</button></form></section>\n{paired}\
         <footer>更改之后转接盒重新启动，正在进行的投屏随之中断。</footer>\n</body>\n</html>\n"
    )
}
