//! Linux 上的端口：以操作系统的套接字提供字节流与数据报，以文件提供存放处。
//!
//! [`Reactor`] 给出单调时刻，并等待套接字有动静；[`Tcp`] 以非阻塞的 TCP 套接字提供字节流边界，
//! [`Udp`] 以非阻塞的 UDP 套接字提供数据报边界。
//! 套接字只用于等待时的唤醒：每次被询问时，端口对它持有的各个套接字逐一尝试，直到操作系统表示暂无可做的事。
//!
//! [`storage`] 以一个目录中的文件提供存放处所需的文件系统原语。[`entropy`] 给出操作系统的随机字节。

use std::fs::File;
use std::io::{self, Read};

mod reactor;
pub mod storage;
mod tcp;
mod udp;

pub use reactor::Reactor;
pub use tcp::{Census, Tcp, MOST_LINGERING};
pub use udp::Udp;

/// 取自操作系统的 `N` 个随机字节，可用作密钥与种子。
pub fn entropy<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}
