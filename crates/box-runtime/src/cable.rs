//! 经 USB 线缆接入车机时朝车机的一侧的下半部分：车机把转接盒当作一部以线缆接入的 iPhone。
//!
//! 车机一侧的主机在设备接入之后先在配对服务的端口上核对设备，通过之后主机上的程序才能连接设备上的其他端口。
//! 配对服务的设备一侧因此叠在复用通道的设备一侧之上（[`tethered`]）：下方是 USB 功能，上方是字节流，
//! 配对服务的端口由它占用，其余端口留给叠在其上的协议。各协议经线缆接出时共用此处的组装。

use box_types::usb::Interface;
use box_types::Stack;
use link_lockdown::key::PublicKey;

/// USB 功能向车机呈现的接口。
pub const INTERFACE: Interface = link_usbmux::device::INTERFACE;

/// 生成设备的公钥所需的随机字节数。
pub const KEY: usize = link_lockdown::key::MODULUS;

/// 复用通道的设备一侧，其上是配对服务的设备一侧。
pub type Tethered = Stack<link_usbmux::device::Device, link_lockdown::device::Device>;

/// 组装线缆上的设备一侧。`key` 是取自运行环境的随机字节：主机在配对时索取设备的公钥，公钥由这些字节生成。
/// 转接盒不建立加密的会话，没有与该公钥对应的私钥，公钥也无须保留到下一次运行。
pub fn tethered(key: [u8; KEY]) -> Tethered {
    let pairing = link_lockdown::device::Device::new(PublicKey::from_bytes(key));
    Stack::new(link_usbmux::device::Device::new(), pairing)
}
