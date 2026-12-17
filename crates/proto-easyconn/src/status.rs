//! 车机状态通知：车机在请求通道上发送 [`crate::command::c2p::CAR_STATUS`]，正文是 JSON，每一项表示一种状态；
//! 手机应答「命令号加一」，不应答时车机记录一次发送失败。
//!
//! 此处只读取其中两种：声音焦点（`audioFocusChange`），以及投屏应用在车机上处于前台还是后台（`runStatus`）。
//!
//! 车机界面的明暗另有一条命令（[`crate::command::c2p::NIGHT_MODE`]），正文同样是 JSON，应答方式相同。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnCarStatus.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::format;

use bytes::Bytes;
use serde_json::Value;

/// 车机一侧声音焦点的变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// 获得焦点。
    Gained,
    /// 永久失去：车机切换到了其他音源（收音机、车机自身的音乐）。车机为手机创建的播放器被停止，
    /// 焦点不会自行归还，直到手机重新声明一条音轨。
    LostPermanently,
    /// 短暂失去（车机自身的播报、来电）。车机立即静音，焦点恢复时自行恢复播放。
    LostTransiently,
    /// 音量被压低，播放不中断。
    Ducked,
}

impl Focus {
    /// 线上的编号对应的变化。获得焦点有三种编号（长期、短暂、压低其他声音），均视为获得焦点。
    pub fn from_number(number: i64) -> Option<Focus> {
        match number {
            4144 | 4146 | 4148 => Some(Focus::Gained),
            4145 => Some(Focus::LostPermanently),
            4147 => Some(Focus::LostTransiently),
            4149 => Some(Focus::Ducked),
            _ => None,
        }
    }

    /// 在线上的编号。
    pub fn number(self) -> u16 {
        match self {
            Focus::Gained => 4144,
            Focus::LostPermanently => 4145,
            Focus::LostTransiently => 4147,
            Focus::Ducked => 4149,
        }
    }
}

/// 正文中某一项的编号。正文不是 JSON 对象、没有该项或该项不是整数时为 `None`。
fn number(body: &[u8], key: &str) -> Option<i64> {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    fields.get(key)?.as_i64()
}

/// 状态通知中声音焦点的变化。没有该项或编号无法识别时为 `None`。
pub fn focus(body: &[u8]) -> Option<Focus> {
    Focus::from_number(number(body, "audioFocusChange")?)
}

/// 报告声音焦点变化的状态通知的正文。
pub fn focus_body(focus: Focus) -> Bytes {
    Bytes::from(format!(r#"{{"audioFocusChange":{}}}"#, focus.number()))
}

/// 车机的投屏应用处于前台还是后台。
///
/// 驾驶员在车机上切换到其他界面时，投屏应用退到后台：车机先关闭视频端口的连接，再关闭控制端口的连接，保留业务端口的
/// 两条连接，随后报告一次后台；回到投屏页面时先报告前台，再重新建立控制端口与视频端口的连接。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    Foreground,
    Background,
}

impl Run {
    /// 线上的编号对应的状态。
    pub fn from_number(number: i64) -> Option<Run> {
        match number {
            4176 => Some(Run::Foreground),
            4177 => Some(Run::Background),
            _ => None,
        }
    }

    /// 在线上的编号。
    pub fn number(self) -> u16 {
        match self {
            Run::Foreground => 4176,
            Run::Background => 4177,
        }
    }
}

/// 状态通知中的前后台状态。没有该项或编号无法识别时为 `None`。
pub fn run(body: &[u8]) -> Option<Run> {
    Run::from_number(number(body, "runStatus")?)
}

/// 报告前后台状态的状态通知的正文。
pub fn run_body(run: Run) -> Bytes {
    Bytes::from(format!(r#"{{"runStatus":{}}}"#, run.number()))
}

/// 明暗通知中车机的界面是否为夜间的样式。正文不是 JSON 对象、没有该项或该项不是布尔值时为 `None`。
pub fn night(body: &[u8]) -> Option<bool> {
    let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    fields.get("night")?.as_bool()
}

/// 明暗通知的正文。
pub fn night_body(night: bool) -> Bytes {
    Bytes::from(format!(r#"{{"night":{night}}}"#))
}
