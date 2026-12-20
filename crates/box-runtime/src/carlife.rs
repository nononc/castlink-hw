//! CarLife 接出时朝车机的一侧：转接盒对车机扮演手机。
//!
//! - 经网络传输时，车机自行连接转接盒上的六个端口：朝车机的一侧即 CarLife 扮演手机的状态机
//!   （[`Sink`]），下方是字节流，上方是接收端的边界。
//! - 经 USB 线缆传输时（[`wired`]），车机经 USB 上的复用通道连接转接盒上的端口：该状态机叠在复用通道的
//!   设备一侧之上，下方是 USB 功能，上方是接收端的边界。
//!
//! 两种传输方式下车机连接的端口不同，其余各项设定相同。

use box_types::Stack;
use link_usbmux::device::Device;
use proto_carlife::sink::Medium;

/// 对车机扮演手机的状态机及其设定。
pub use proto_carlife::sink::{Settings, Sink};

/// CarLife 扮演手机的状态机叠在 USB 上的复用通道的设备一侧之上。
pub type Wired = Stack<Device, Sink>;

/// 组装经 USB 线缆传输时朝车机的一侧。`settings` 是对车机扮演手机时的设定，其中连接所经的介质
/// 一律按复用通道对待：车机连接的端口随介质而定。
pub fn wired(settings: Settings) -> Wired {
    let settings = Settings {
        medium: Medium::Multiplexed,
        ..settings
    };
    Stack::new(Device::new(), Sink::new(settings))
}
