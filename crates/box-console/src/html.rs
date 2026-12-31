//! 把页面显示的内容写成网页。
//!
//! 三张网页（[`home`]、[`settings`]、[`journal`]）共用同一外壳：顶部是转接盒的名称与通往三页的导航。
//! 样式不写在网页之内，由浏览器另行取得（[`STYLE`]）；图形是写在网页之内的 SVG，网页不引用本机以外的任何资源。
//!
//! 网页不依赖脚本：操作以表单提交；浏览器不运行脚本时，状态页与运行日志页每隔 [`REFRESH`] 秒由浏览器
//! 重新打开一次。设定页供使用者填写内容，不自动重新打开：重新打开会清除尚未提交的内容。
//!
//! 浏览器运行脚本时（[`SCRIPT`]，同样另行取得），页面不再整页重新打开：
//!
//! - 状态页定时取得一份数据（[`state`]），其中是状态一栏与配对一栏写成的网页片段，脚本只替换有变化的一栏；
//!   配对窗口剩余的时长由脚本逐秒更新；开始与结束配对由脚本提交；前后两份数据的差别写成一行提示。
//! - 运行日志页定时取得此后新增的各行（[`lines`]），逐行加入，可以暂停。
//! - 设定页在填写时核对内容，不可用时说明并禁用提交的按钮。
//!
//! 片段由同一组函数写出，脚本不自行拼写网页：运行日志的各行由脚本作为文字加入，不作为网页解析。
//!
//! 写入网页的文字一律转义（[`escape`]）：转接盒的名称由使用者设定，对端的名称来自对端，
//! 运行日志中有对端报告的内容。写入数据的文字另按数据的写法转义（[`quote`]）。

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use core::fmt::Write;

use box_types::Instant;

use crate::page::{
    Flaw, Glyph, Pairing, Summary, Tone, View, FORGET, HOME, JOURNAL, MOST_JOURNAL,
    MOST_NAME_BYTES, NAME, PAIR, PIN, PIN_DIGITS, PROGRAM, SETTINGS, SHEET, UNPAIR,
};

/// 浏览器不运行脚本时重新打开页面的间隔，以秒计。
pub const REFRESH: u32 = 5;

/// 页面的样式。
pub const STYLE: &str = include_str!("style.css");

/// 页面的脚本。
pub const SCRIPT: &str = include_str!("script.js");

const BOX: &str =
    "<rect x=\"3\" y=\"7\" width=\"18\" height=\"10\" rx=\"3\"/><path d=\"M7 12h.01M11 12h6\"/>";
const PULSE: &str = "<path d=\"M3 12h4l3-8 4 16 3-8h4\"/>";
const SLIDERS: &str = "<path d=\"M4 6h10M18 6h2M4 12h2M10 12h10M4 18h8M16 18h4\"/>\
<circle cx=\"16\" cy=\"6\" r=\"2\"/><circle cx=\"8\" cy=\"12\" r=\"2\"/><circle cx=\"14\" cy=\"18\" r=\"2\"/>";
const LIST: &str = "<path d=\"M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01\"/>";
const PHONE: &str =
    "<rect x=\"7\" y=\"2\" width=\"10\" height=\"20\" rx=\"2\"/><path d=\"M11 18h2\"/>";
const CAR: &str = "<path d=\"M5 11l1.5-4.6A2 2 0 0 1 8.4 5h7.2a2 2 0 0 1 1.9 1.4L19 11\"/>\
<rect x=\"3\" y=\"11\" width=\"18\" height=\"6\" rx=\"2\"/><path d=\"M6 17v2M18 17v2M7 14h.01M17 14h.01\"/>";
const PICTURE: &str =
    "<rect x=\"2\" y=\"4\" width=\"20\" height=\"13\" rx=\"2\"/><path d=\"M8 21h8M12 17v4\"/>";
const BLUETOOTH: &str = "<path d=\"M7 7l10 10-5 5V2l5 5L7 17\"/>";
const CHECK: &str = "<path d=\"M5 12.5l4.5 4.5L19 7\"/>";
const DOTS: &str = "<path d=\"M6 12h.01M12 12h.01M18 12h.01\"/>";
const ALERT: &str = "<path d=\"M12 4l9 16H3zM12 10v4M12 17h.01\"/>";
const CLOCK: &str = "<circle cx=\"12\" cy=\"12\" r=\"9\"/><path d=\"M12 7v5l3 2\"/>";
const INFO: &str = "<circle cx=\"12\" cy=\"12\" r=\"9\"/><path d=\"M12 11v5M12 8h.01\"/>";
const KEY: &str = "<circle cx=\"8\" cy=\"15\" r=\"4\"/><path d=\"M11 12l8-8M16 7l3 3\"/>";
const TAG: &str = "<path d=\"M3 12V4h8l10 10-8 8z\"/><path d=\"M7.5 8.5h.01\"/>";

/// 一个图形。
fn icon(shape: &str) -> String {
    format!("<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\">{shape}</svg>")
}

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

/// 一种语义在样式中的名称。
fn tone(tone: Tone) -> &'static str {
    match tone {
        Tone::Idle => "t-idle",
        Tone::Busy => "t-busy",
        Tone::Good => "t-good",
        Tone::Warn => "t-warn",
        Tone::Bad => "t-bad",
    }
}

/// 提交到 `action` 的一个按钮；`class` 是按钮的样式。
fn button(action: &str, class: &str, label: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{action}\"><button class=\"{class}\">{label}</button></form>"
    )
}

/// 网页的开头，至正文开始为止。`name` 是已转义的转接盒名称；`here` 是本页的路径，导航中相应的一项
/// 标为当前页；`refresh` 为真时，不运行脚本的浏览器每隔 [`REFRESH`] 秒重新打开一次；`layout` 是正文的排布。
fn head(name: &str, here: &str, refresh: bool, layout: &str) -> String {
    let refresh = match refresh {
        true => {
            format!("<noscript><meta http-equiv=\"refresh\" content=\"{REFRESH}\"></noscript>\n")
        }
        false => String::new(),
    };
    let mut links = String::new();
    for (path, shape, label) in [
        (HOME, PULSE, "状态"),
        (SETTINGS, SLIDERS, "设定"),
        (JOURNAL, LIST, "运行日志"),
    ] {
        let current = match path == here {
            true => " aria-current=\"page\"",
            false => "",
        };
        let shape = icon(shape);
        links.push_str(&format!(
            "<a href=\"{path}\"{current}>{shape}<span>{label}</span></a>"
        ));
    }
    let (emblem, alert) = (icon(BOX), icon(ALERT));
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"color-scheme\" content=\"light dark\">\n\
         {refresh}<title>{name}</title>\n\
         <link rel=\"stylesheet\" href=\"{SHEET}\">\n\
         <script src=\"{PROGRAM}\" defer></script>\n</head>\n<body>\n\
         <header class=\"top\"><div class=\"wrap\"><div class=\"brand\">{emblem}<h1>{name}</h1></div>\
         <nav aria-label=\"页面\">{links}</nav></div></header>\n<main class=\"wrap {layout}\">\n\
         <p class=\"callout t-warn wide\" id=\"lost\" role=\"alert\">{alert}\
         <span>与转接盒的连接中断，正在重试。</span></p>\n"
    )
}

/// 网页的结尾。其中是脚本写出提示的一处。
const FOOT: &str =
    "</main>\n<div id=\"toast\" role=\"status\" aria-live=\"polite\"></div>\n</body>\n</html>\n";

/// 状态一栏：以一句话说明的状态，各方各自的指示，成组的各项，最近一次结束的原因。
fn status(status: &Summary) -> String {
    let lamp = icon(match status.tone {
        Tone::Idle | Tone::Busy => DOTS,
        Tone::Good => CHECK,
        Tone::Warn | Tone::Bad => ALERT,
    });
    let headline = match status.headline.as_str() {
        "" => String::from("正在启动"),
        headline => escape(headline),
    };
    let mut parties = String::new();
    for party in &status.parties {
        let shape = icon(match party.glyph {
            Glyph::Phone => PHONE,
            Glyph::Car => CAR,
            Glyph::Picture => PICTURE,
        });
        parties.push_str(&format!(
            "<li class=\"party {}\">{shape}<span class=\"who\">{}</span>\
             <span class=\"pill\">{}</span></li>",
            tone(party.tone),
            escape(&party.label),
            escape(&party.text)
        ));
    }
    if !parties.is_empty() {
        parties = format!("<ul class=\"parties\">{parties}</ul>");
    }
    let mut written = format!(
        "<section class=\"card\"><div class=\"hero\"><div class=\"lamp {}\">{lamp}</div>\
         <div><p class=\"eyebrow\">当前状态</p><h2>{headline}</h2></div></div>{parties}</section>\n",
        tone(status.tone)
    );
    for group in &status.groups {
        let mut facts = String::new();
        for (term, value) in &group.facts {
            let (term, value) = (escape(term), escape(value));
            facts.push_str(&format!("<div><dt>{term}</dt><dd>{value}</dd></div>"));
        }
        written.push_str(&format!(
            "<section class=\"card\"><h2>{}</h2><dl class=\"facts\">{facts}</dl></section>\n",
            escape(&group.title)
        ));
    }
    if let Some(ended) = &status.ended {
        let clock = icon(CLOCK);
        let ended = escape(ended);
        written.push_str(&format!(
            "<p class=\"ended\">{clock}<span>最近一次结束：{ended}</span></p>\n"
        ));
    }
    written
}

/// 上层正在办理一项更改期间，状态页上唯一的一栏。
fn applying() -> String {
    String::from(
        "<section class=\"card\"><div class=\"hero\"><div class=\"lamp t-busy\">\
         <div class=\"spin\"></div></div><div><p class=\"eyebrow\">当前状态</p>\
         <h2>正在应用新的设定</h2><p class=\"hint\">转接盒即将重新启动，正在进行的投屏随之中断。\
         本页稍后自动恢复。</p></div></div></section>\n",
    )
}

/// 配对一栏。
fn pairing(view: &View, now: Instant) -> String {
    let name = escape(&view.name);
    let choose = format!("请在手机的「设置」→「蓝牙」中选择「{name}」。");
    let title = icon(BLUETOOTH);
    let mut section = format!("<section class=\"card\"><h2>{title}蓝牙配对</h2>");
    match view.pairing {
        Pairing::Unavailable => {
            section.push_str(
                "<p class=\"hint\">本设备不具备蓝牙，或蓝牙此刻不可用，无法以蓝牙配对。</p>",
            );
        }
        Pairing::Closed => {
            section.push_str(&format!("<p class=\"hint\">开始配对之后，{choose}</p>"));
            section.push_str(&button(PAIR, "", "开始配对"));
        }
        Pairing::Open { until } => {
            let seconds = until.saturating_duration_since(now).as_secs();
            let left = remaining(until, now);
            section.push_str(&format!(
                "<p class=\"hint\">配对窗口已开启，将在以下时长之后关闭：</p>\
                 <strong class=\"count\" id=\"left\" data-left=\"{seconds}\">{left}</strong>\
                 <p class=\"hint\">{choose}</p>"
            ));
            section.push_str(&button(UNPAIR, "quiet", "结束配对"));
        }
    }
    if let Some(caution) = &view.caution {
        section.push_str(&format!(
            "<p class=\"callout t-warn\">{}<span>{}</span></p>",
            icon(ALERT),
            escape(caution)
        ));
    }
    if let Some(peer) = &view.bonded {
        section.push_str(&format!(
            "<p class=\"row\"><span>最近一次配对</span><b>{}</b></p>",
            escape(peer)
        ));
    }
    section.push_str("</section>\n");
    section
}

/// 状态页中随状态变化的两个部分：状态一栏与配对一栏。`now` 是此刻，用于计算配对窗口剩余的时长。
///
/// 上层正在办理一项更改期间，前者只说明转接盒即将重新启动，后者为空。
pub fn parts(view: &View, now: Instant) -> (String, String) {
    match view.applying {
        true => (applying(), String::new()),
        false => (status(&view.status), pairing(view, now)),
    }
}

/// 把 `view` 写成状态页。`now` 是此刻，用于计算配对窗口剩余的时长。
pub fn home(view: &View, now: Instant) -> String {
    let head = head(&escape(&view.name), HOME, true, "two");
    let (status, pairing) = parts(view, now);
    format!(
        "{head}<div class=\"part\" id=\"status\">\n{status}</div>\n\
         <div class=\"part\" id=\"pairing\">\n{pairing}</div>\n{FOOT}"
    )
}

/// 把文字写成数据中的一段文字，连同两端的引号。
///
/// 引号、反斜线与控制字符按数据的写法转义；尖括号、`&` 与两种行分隔符同样以编号写出，
/// 数据即使被当作网页或脚本解析，其中也没有标记。
pub fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(quoted, "\\u{:04x}", u32::from(character));
            }
            control if control.is_control() => {
                let _ = write!(quoted, "\\u{:04x}", u32::from(control));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// 把 `view` 写成供脚本读取的数据：转接盒的名称，是否有更改在办理，配对一栏的情形
/// （`none`、`closed` 或 `open`）与配对窗口剩余的秒数，最近一次完成配对的对端的名称，
/// 以及状态页中随状态变化的两个部分（[`parts`]）。
pub fn state(view: &View, now: Instant) -> String {
    let (pairing, left) = match view.pairing {
        Pairing::Unavailable => ("none", 0),
        Pairing::Closed => ("closed", 0),
        Pairing::Open { until } => ("open", until.saturating_duration_since(now).as_secs()),
    };
    let bonded = match &view.bonded {
        Some(peer) => quote(peer),
        None => String::from("null"),
    };
    let (status, pair) = parts(view, now);
    format!(
        "{{\"name\":{},\"applying\":{},\"pairing\":\"{pairing}\",\"left\":{left},\
         \"bonded\":{bonded},\"status\":{},\"pair\":{}}}",
        quote(&view.name),
        view.applying,
        quote(&status),
        quote(&pair)
    )
}

/// 把运行日志中序号不小于 `after` 的各行写成供脚本读取的数据：`lines` 是最近的各行与各自给出的时刻，
/// 最早的在前；`next` 是此后新增的第一行的序号。数据中依次是给出的第一行的序号、`next`，
/// 以及各行的时刻（见 [`tenths`]）与文字，最早的在前。
///
/// `after` 大于 `next` 时给出全部各行：转接盒重新组装之后序号重新计起，浏览器持有的序号属于此前的运行日志。
pub fn lines(lines: &VecDeque<(Instant, String)>, next: u64, after: u64) -> String {
    let oldest = next.saturating_sub(lines.len() as u64);
    let from = match after > next {
        true => oldest,
        false => after.max(oldest),
    };
    let skipped = usize::try_from(from - oldest).unwrap_or(usize::MAX);
    let mut listed = String::new();
    for (at, line) in lines.iter().skip(skipped) {
        if !listed.is_empty() {
            listed.push(',');
        }
        let _ = write!(listed, "[{},{}]", tenths(*at), quote(line));
    }
    format!("{{\"from\":{from},\"next\":{next},\"lines\":[{listed}]}}")
}

/// 运行日志中的一行给出的时刻，自转接盒本次启动起以十分之一秒计。
pub fn tenths(at: Instant) -> u64 {
    let at = at.since_origin();
    at.as_secs() * 10 + u64::from(at.subsec_millis() / 100)
}

/// 把运行日志写成网页：`lines` 是最近的各行与各自给出的时刻，最早的在前；网页中最新的在前，
/// 每行之前是它给出的时刻，自转接盒本次启动起以秒计。`name` 是转接盒的名称；`next` 是此后新增的
/// 第一行的序号。
pub fn journal(name: &str, lines: &VecDeque<(Instant, String)>, next: u64) -> String {
    let head = head(&escape(name), JOURNAL, true, "");
    let mut listed = String::new();
    for (at, line) in lines.iter().rev() {
        let at = tenths(*at);
        let (seconds, tenth) = (at / 10, at % 10);
        listed.push_str(&format!(
            "<li><b>{seconds}.{tenth}</b><span>{}</span></li>\n",
            escape(line)
        ));
    }
    let empty = match lines.is_empty() {
        true => "<p class=\"empty\" id=\"empty\">尚无内容。</p>\n",
        false => "",
    };
    let (title, count) = (icon(LIST), lines.len());
    format!(
        "{head}<section class=\"card\"><div class=\"bar\"><h2>{title}运行日志</h2>\
         <span class=\"tag\" id=\"count\">{count} 行</span>\
         <button type=\"button\" class=\"quiet js-only\" id=\"pause\">暂停更新</button></div>\n\
         <p class=\"hint\">最新的在前，至多保留最近 {MOST_JOURNAL} 行；\
         每行之前是自转接盒本次启动起经过的时长，以秒计。</p>\n\
         <ol id=\"lines\" data-next=\"{next}\" data-most=\"{MOST_JOURNAL}\">\n{listed}</ol>\n{empty}\
         </section>\n{FOOT}"
    )
}

/// 一栏之下的说明。`id` 是它的标识；`flawed` 为真时说明的是上一次填写的内容不可用的原因。
fn note(id: &str, flawed: bool, text: &str) -> String {
    let class = match flawed {
        true => "note flaw",
        false => "note",
    };
    format!("<p class=\"{class}\" id=\"{id}\"><span>{text}</span></p>")
}

/// 把 `view` 写成设定页：更改名称、更改配对口令与忘记已配对的手机三栏；手机不经口令配对时只有名称一栏。
/// 上一次填写的内容不可用时，`flaw` 指出是哪一项，相应的一栏说明原因。
pub fn settings(view: &View, flaw: Option<Flaw>) -> String {
    let name = escape(&view.name);
    let head = head(&name, SETTINGS, false, "even");
    let (least, most) = (PIN_DIGITS.start(), PIN_DIGITS.end());
    let invalid = " aria-invalid=\"true\"";
    let (named, name_invalid) = match flaw {
        Some(Flaw::Name) => (
            format!(
                "名称不可用：不能为空，至多 {MOST_NAME_BYTES} 个字节\
                 （一个汉字占 3 个字节），不能含有控制字符。"
            ),
            invalid,
        ),
        _ => (
            format!("至多 {MOST_NAME_BYTES} 个字节，一个汉字占 3 个字节。"),
            "",
        ),
    };
    let named = note("name-note", flaw == Some(Flaw::Name), &named);
    let (pinned, pin_invalid) = match flaw {
        Some(Flaw::Pin) => (
            format!("口令不可用：须为 {least} 至 {most} 位数字。"),
            invalid,
        ),
        _ => (format!("{least} 至 {most} 位数字。"), ""),
    };
    let pinned = note("pin-note", flaw == Some(Flaw::Pin), &pinned);
    let (info, tag, key, phone, alert) =
        (icon(INFO), icon(TAG), icon(KEY), icon(PHONE), icon(ALERT));
    let paired = match &view.pin {
        Some(pin) => format!(
            "<section class=\"card\"><h2>{key}配对口令</h2>\
             <p class=\"hint\">手机首次连接转接盒时须输入的口令。当前的口令：</p>\
             <strong class=\"pin\">{pin}</strong>\
             <form method=\"post\" action=\"{PIN}\"><label for=\"pin\">新的口令</label>\
             <input id=\"pin\" name=\"pin\" inputmode=\"numeric\" \
             pattern=\"[0-9]{{{least},{most}}}\" maxlength=\"{most}\" \
             required autocomplete=\"off\" aria-describedby=\"pin-note\"{pin_invalid}>{pinned}\
             <button>更改口令</button></form></section>\n\
             <section class=\"card wide\"><h2>{phone}已配对的手机</h2>\
             <p class=\"hint\">忘记之后，每部手机须重新输入口令方可连接。</p>\
             <details><summary><span class=\"shut\">忘记全部已配对的手机</span>\
             <span class=\"open\">取消</span></summary>\
             <div class=\"confirm\"><p>{alert}<span>此项操作无法撤销。确认之后转接盒重新启动，\
             全部手机须重新配对。</span></p>\
             <form method=\"post\" action=\"{FORGET}\"><button class=\"grave\">\
             确认忘记全部已配对的手机</button></form></div></details></section>\n",
            pin = escape(pin)
        ),
        None => String::new(),
    };
    format!(
        "{head}<p class=\"callout t-busy wide\">{info}<span>更改之后转接盒重新启动，\
         正在进行的投屏随之中断。</span></p>\n\
         <section class=\"card\"><h2>{tag}名称</h2>\
         <p class=\"hint\">手机上显示的名称，也是本页的标题。</p>\
         <form method=\"post\" action=\"{NAME}\"><label for=\"name\">新的名称</label>\
         <input id=\"name\" name=\"name\" value=\"{name}\" \
         maxlength=\"{MOST_NAME_BYTES}\" required autocomplete=\"off\" \
         aria-describedby=\"name-note\"{name_invalid}>{named}\
         <button>更改名称</button></form></section>\n{paired}{FOOT}"
    )
}
