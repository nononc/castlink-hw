//! 转接盒的组装与驱动。
//!
//! - 组装：把各协议的状态机与会话接成一台状态机（现有 [`carplay_easyconn`]、[`carplay_carlife`]、
//!   [`androidauto_easyconn`]、[`androidauto_carlife`]、[`carlife_easyconn`] 与 [`replay_easyconn`]；
//!   朝手机的一侧见 [`carplay`]、[`androidauto`] 与 [`carlife_host`]，第一种的手机可以经配件通道邀请；
//!   朝车机的一侧见 [`easyconn`] 与 [`carlife`]，前者的车机可以经邀请接入）。组装的结果仍是不做 I/O 的状态机：下方是它用到的各个端口的
//!   边界的合并，上方是会话的命令与事件。同一台状态机既可以放入仿真，也可以接到真实的端口上。
//! - 线缆（[`cable`]）：车机经 USB 线缆接入时，复用通道与配对服务的设备一侧，各协议共用。
//! - 热点（[`hotspot`]）：转接盒自身提供的热点，同一份内容交给手机与车机。
//! - 发现（[`discovery`]）：在网络上公布服务的状态机与转接盒并排，手机据此找到转接盒。
//! - 浏览器接收端（[`browser`]）：与朝车机的一侧并排，二者同时接收：投屏按车机的要求进行，浏览器观看同一路画面。
//! - 配置页（[`console`]）：受监督的转接盒旁并排有配置页与提供配对的一层，使用者以浏览器查看状态、开启配对窗口。
//! - 射频（[`radio`]）：受监督的转接盒旁并排有管理其他无线电的一层，画面在送达期间要求它安静。
//! - 驱动（[`driver`]）：把一台状态机接到端口上运行。
//! - 运行日志（[`journal`]）：运行一台受监督的转接盒，把它的状态、会话的事件与它对车机、对手机的了解
//!   （[`facing`]）逐项交给调用方。
//! - 回放内容源（[`replay`]）：以一段事先编码的码流充当内容源，用于不需要手机的联调。
//! - 放映（[`presenter`]）：操作一部虚拟手机，把一段事先编码的码流连同声音投向转接盒，用于不需要真实手机的联调。
//! - 受邀的手机（[`invitee`]）：虚拟手机在配件通道上得到邀请之后才向转接盒发起连接。

pub mod androidauto;
pub mod androidauto_carlife;
pub mod androidauto_easyconn;
pub mod browser;
pub mod cable;
pub mod carlife;
pub mod carlife_easyconn;
pub mod carlife_host;
pub mod carplay;
pub mod carplay_carlife;
pub mod carplay_easyconn;
pub mod console;
pub mod discovery;
pub mod driver;
pub mod easyconn;
pub mod facing;
pub mod hotspot;
pub mod invitee;
pub mod journal;
pub mod presenter;
pub mod radio;
pub mod replay;
pub mod replay_easyconn;

/// 会话的命令与事件：组装所得的转接盒的上方边界。
pub use box_session as session;

/// 监督器：叠在组装所得的转接盒之上，自上电起决定何时投屏。
pub mod supervisor {
    pub use box_supervisor::hush::{Hush, LINGER};
    pub use box_supervisor::supervisor::{Command, Event, Phase, Status};
    pub use box_supervisor::{supervise, Policy, Supervised};
}
