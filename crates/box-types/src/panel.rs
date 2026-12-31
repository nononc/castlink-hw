//! 面板：设备外壳上供使用者操作与查看的部分，一个按键与一盏指示灯。
//!
//! 管理面板的一层在下，决定按键的用途与指示灯的含义的一层在上。下层只报告按键被按了一次，
//! 按下与抬起的配对、抖动的消除由下层完成；上层只表达指示灯应当处于三种状态中的哪一种，
//! 不得知是哪一盏灯、以何种节奏闪烁。
//!
//! 同一种状态可以重复要求，下层的结果相同。下层无法执行时（例如设备不具备指示灯）不作处理；
//! 设备不具备按键时没有任何报告。

use core::convert::Infallible;

use crate::machine::Boundary;

/// 面板的边界。没有可拉取的通道。
pub enum Panel {}

impl Boundary for Panel {
    type Request = Light;
    type Notice = Pressed;
    type Lane = Infallible;
}

/// 向管理面板的一层提出的要求：指示灯应当处于的状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Light {
    /// 熄灭。
    #[default]
    Dark,
    /// 闪烁。
    Blinking,
    /// 常亮。
    Steady,
}

/// 管理面板的一层报告的事：按键被按下并抬起了一次。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pressed;
