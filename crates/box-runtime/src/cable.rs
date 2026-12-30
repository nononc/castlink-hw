//! 经 USB 线缆接入车机时朝车机的一侧的下半部分：车机把转接盒当作一部以线缆接入的 iPhone。
//!
//! 车机一侧的主机在设备接入之后先在配对服务的端口上核对设备，通过之后主机上的程序才能连接设备上的其他端口。
//! 配对服务的设备一侧因此叠在复用通道的设备一侧之上（[`tethered`]）：下方是 USB 功能，上方是字节流，
//! 配对服务的端口由它占用，其余端口留给叠在其上的协议。各协议经线缆接出时共用此处的组装。
//!
//! 主机在配对服务上的核对没有完成时车机不会接入，其间转接盒对车机一无所知：核对进行到何处因此写入运行日志
//! （[`describe`]）。

use box_types::usb::Interface;
use box_types::Stack;
use link_lockdown::device::{Outcome, Preflight, Step};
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

/// 主机的请求所属的步骤的名称。
fn step(step: Step) -> &'static str {
    match step {
        Step::Type => "询问服务的类型",
        Step::Session => "开始会话",
        Step::Version => "读取系统的版本",
        Step::HostId => "写入主机的标识",
        Step::Key => "读取设备的公钥",
        Step::Pair => "配对",
        Step::Validate => "核对配对",
        Step::Other => "其他请求",
    }
}

/// 车机一侧的主机在配对服务上的核对进行到 `preflight` 时的各行说明：主机开始核对，它最近的请求属于哪一步，
/// 以及核对如何结束。主机尚未在配对服务的端口上提出请求时没有任何一行。
pub fn describe(preflight: &Preflight) -> Vec<String> {
    if preflight.round == 0 {
        return Vec::new();
    }
    let mut lines = Vec::from(["配对服务：车机一侧的主机开始核对转接盒".to_string()]);
    if let Some(reached) = preflight.reached {
        lines.push(format!("配对服务：主机进行到「{}」", step(reached)));
    }
    let outcome = preflight.outcome.map(|outcome| match outcome {
        Outcome::Passed => "配对服务：核对通过，转接盒接受了主机的配对或会话",
        Outcome::Left => "配对服务：主机在核对通过之前断开了连接",
        Outcome::Refused => "配对服务：主机的请求无法读出，或主机不取走应答，转接盒关闭了连接",
    });
    lines.extend(outcome.map(str::to_string));
    lines
}
