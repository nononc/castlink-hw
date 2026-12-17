//! 车机屏幕的状态。

/// 车机界面的明暗。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Day,
    Night,
}

/// 车机当前是否正在显示投屏的画面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Shown,
    Hidden,
}
