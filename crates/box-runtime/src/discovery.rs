//! 让手机在网络上找到转接盒：在多播 DNS 上公布服务的状态机与转接盒并排运行。
//!
//! 并排之后（[`Discoverable`]），下方在转接盒的各个端口之后多出一个收发数据报的端口；上方的命令与事件中，
//! 转接盒的以 `Either::Left` 标记，公布服务的状态机的以 `Either::Right` 标记。
//!
//! 公布由运行环境以命令（[`Command::Publish`]）要求：其中给出转接盒在所处网络上的名称与地址，以及公布的服务。
//! 各协议的服务由各自的组装给出，例如 [`crate::carplay::service`]。没有公布的服务期间，
//! 该状态机不占用端口。

use box_types::Beside;
pub use link_mdns::responder::{Command, Event, Host, Responder, Service};

/// 可以被手机在网络上找到的转接盒。
pub type Discoverable<M> = Beside<M, Responder>;

/// 把公布服务的状态机与转接盒 `machine` 并排。`seed` 是应答时随机推迟所用的种子。
pub fn discoverable<M>(machine: M, seed: u64) -> Discoverable<M> {
    Beside::new(machine, Responder::new(seed))
}
