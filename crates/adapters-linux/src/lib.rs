//! Linux 上的端口：以操作系统的套接字提供字节流与数据报，以文件提供存放处，以内核的邻居表提供邻居。
//!
//! [`Reactor`] 给出单调时刻，并等待套接字有动静；[`Tcp`] 以非阻塞的 TCP 套接字提供字节流边界，
//! [`Udp`] 以非阻塞的 UDP 套接字提供数据报边界。
//! 这两种端口的每个套接字各自登记在反应器的等待中：等待结束时记下哪些套接字有动静，端口被询问时只尝试这些套接字，
//! 直到操作系统表示暂无可做的事。端口因此经 [`box_ports::Reactor::wait`] 得知套接字的动静；
//! 没有动静的套接字不产生系统调用，一次唤醒的开销与持有的套接字数量无关。
//!
//! [`Arp`] 提供邻居的边界：每次被询问时读取邻居表，即内核给出的 `/proc/net/arp` 或格式相同的文件。
//!
//! [`Wireless`] 提供无线网络客户端的边界：经 wpa_supplicant 的控制接口加入热点，网关取自内核的路由表。
//!
//! [`panel::Panel`] 提供面板的边界：按键取自内核的输入设备，指示灯是内核的 LED 类设备。
//!
//! 不由本 crate 提供的端口（例如经 D-Bus 与守护进程往来的蓝牙端口）经 [`Outlet`] 取得反应器的时钟，
//! 并使反应器的等待被它们自行打开的套接字唤醒。
//!
//! [`gadget::Gadget`] 以 FunctionFS 提供 USB 功能的边界：设备经 USB 线缆接入主机时，主机看到的一个接口。
//!
//! [`storage`] 以一个目录中的文件提供存放处所需的文件系统原语。[`entropy`] 给出操作系统的随机字节。

use std::fs::File;
use std::io::{self, Read};

mod arp;
pub mod gadget;
pub mod panel;
mod reactor;
pub mod storage;
mod tcp;
mod udp;
mod wireless;

pub use arp::Arp;
pub use reactor::{Outlet, Reactor};
pub use tcp::{Census, Tcp, MOST_LINGERING, MOST_UNSENT};
pub use udp::Udp;
pub use wireless::Wireless;

/// 取自操作系统的 `N` 个随机字节，可用作密钥与种子。
pub fn entropy<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}
