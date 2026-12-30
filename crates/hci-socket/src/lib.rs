//! Linux 上直接与蓝牙控制器往来的两种套接字：收发 HCI 命令与事件的原始套接字，以及内核的蓝牙管理接口。
//!
//! 这两种套接字的地址、过滤器与连接列表在标准库与所用的系统调用封装中均没有安全的写法。
//! 本 crate 只包含这三条系统调用（绑定、设置过滤器、取连接列表），各自以字节数组与内核交换内容，
//! 数组的构造与解析均为安全代码；除此之外的读写经标准库进行。使用方的逻辑不在本 crate 之内。
//!
//! 套接字自创建起即不阻塞，并在执行其他程序时关闭。每次读取恰取得一个包，每次写入恰发出一个包。
//! 原始套接字只收到 [`Raw::open`] 指定的各种事件；发出更改链路与控制器设置的命令须有 `CAP_NET_RAW`，没有时写入
//! 以「不允许的操作」出错。管理接口的套接字无须权限即可打开，没有 `CAP_NET_ADMIN` 时更改设置的命令
//! 由内核以「没有权限」的状态应答。

#![allow(unsafe_code)]

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};

use rustix::net::{socket_with, AddressFamily, Protocol, SocketFlags, SocketType};

/// 一个 HCI 包的长度上限，以字节计：读取所用的缓冲区不小于该值时，包不被截断。
pub const PACKET: usize = 260;
/// [`Raw::links`] 一次至多列出的连接数：超出的连接不在结果之中。
pub const LINKS: usize = 16;

/// 蓝牙套接字上 HCI 一层的协议号。
const BTPROTO_HCI: u32 = 1;
/// 套接字选项所在的层与过滤器的选项名。
const SOL_HCI: libc::c_int = 0;
const HCI_FILTER: libc::c_int = 2;
/// 两种通道：原始的命令与事件，以及管理接口。
const CHANNEL_RAW: u16 = 0;
const CHANNEL_CONTROL: u16 = 3;
/// 管理接口的套接字不绑定到某一个控制器。
const NO_CONTROLLER: u16 = 0xFFFF;
/// 包的种类中，事件的编号。
const EVENT_PACKET: u32 = 4;
/// 连接列表中每条连接所占的字节数，与列表开头的字节数。
const LINK: usize = 16;
const LISTED: usize = 4;
/// 连接的种类中经典的数据连接与低功耗连接的编号，以及连接的状态中已建立的编号。
const ACL: u8 = 1;
const LE: u8 = 0x80;
const CONNECTED: u16 = 1;

/// 一条连接的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 经典蓝牙的数据连接。
    Classic,
    /// 低功耗连接。
    LowEnergy,
}

/// 取连接列表的请求号：方向为读、类别 `H`、序号 212、参数为一个整数。
/// 方向所在的位随处理器的体系结构而不同。
#[cfg(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
))]
const GET_LINKS: u32 = 0x4004_48D4;
#[cfg(not(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
const GET_LINKS: u32 = 0x8004_48D4;

/// 套接字的地址：地址族、控制器的编号与通道，各两个字节，按本机的字节序。
fn address(controller: u16, channel: u16) -> [u8; 6] {
    let mut address = [0; 6];
    let family = libc::AF_BLUETOOTH as u16;
    let fields = [family, controller, channel];
    for (slot, field) in address.as_chunks_mut::<2>().0.iter_mut().zip(fields) {
        slot.copy_from_slice(&field.to_ne_bytes());
    }
    address
}

/// 过滤器：只接收事件，且只接收 `events` 中的各种事件。依次是包的种类的位图、事件的位图（两个字），
/// 各四个字节，按本机的字节序；其后是不加限定的操作码与补齐。编号不小于 64 的事件不在位图之内，不予接收。
fn filter(events: &[u8]) -> [u8; 16] {
    let mut masks = [0u32; 2];
    for event in events {
        if let Some(mask) = masks.get_mut(usize::from(event >> 5)) {
            *mask |= 1 << (event & 31);
        }
    }
    let mut filter = [0; 16];
    let words = [1 << EVENT_PACKET, masks[0], masks[1]];
    for (slot, word) in filter.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        slot.copy_from_slice(&word.to_ne_bytes());
    }
    filter
}

/// 内核填写的连接列表 `list` 中，已建立的经典数据连接与低功耗连接的句柄与种类。列表开头是控制器的编号与连接数，
/// 其后每条连接依次是句柄、对端的地址、种类、方向、状态与链路的模式；各个整数按本机的字节序。
/// 声明的连接数超出列表的实际长度时，只取实际到齐的各条。
fn established(list: &[u8]) -> Vec<(u16, Kind)> {
    let count = match list {
        [_, _, low, high, ..] => usize::from(u16::from_ne_bytes([*low, *high])),
        _ => 0,
    };
    let (links, _) = list.get(LISTED..).unwrap_or_default().as_chunks::<LINK>();
    let handle = |link: &[u8; LINK]| {
        let [low, high, _, _, _, _, _, _, kind, _, state_low, state_high, ..] = *link;
        let state = u16::from_ne_bytes([state_low, state_high]);
        let kind = match kind {
            ACL => Kind::Classic,
            LE => Kind::LowEnergy,
            _ => return None,
        };
        (state == CONNECTED).then_some((u16::from_ne_bytes([low, high]), kind))
    };
    links.iter().take(count).filter_map(handle).collect()
}

/// 创建一个蓝牙 HCI 套接字并绑定到 `controller` 的 `channel` 通道。
fn bound(controller: u16, channel: u16) -> io::Result<File> {
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    let protocol = Protocol::from_raw(BTPROTO_HCI.try_into().map_err(io::Error::other)?);
    let socket: OwnedFd = socket_with(
        AddressFamily::BLUETOOTH,
        SocketType::RAW,
        flags,
        Some(protocol),
    )?;
    let address = address(controller, channel);
    // SAFETY: `socket` 是本函数持有的有效描述符；`address` 在调用期间存活，给出的长度即它的长度，
    // 内核只读取该范围之内的字节，且不要求其对齐。
    let outcome = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            address.as_ptr().cast(),
            address.len() as libc::socklen_t,
        )
    };
    if outcome != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(socket))
}

/// 收发 HCI 命令与事件的原始套接字，绑定到一个控制器。
pub struct Raw {
    socket: File,
    controller: u16,
}

impl Raw {
    /// 打开编号为 `controller` 的控制器的原始套接字，此后只接收 `events` 中的各种事件（事件的编号须小于 64）。
    /// 该控制器不存在时出错。
    pub fn open(controller: u16, events: &[u8]) -> io::Result<Raw> {
        let socket = bound(controller, CHANNEL_RAW)?;
        let filter = filter(events);
        // SAFETY: `socket` 是有效的描述符；`filter` 在调用期间存活，给出的长度即它的长度，
        // 内核只读取该范围之内的字节，且不要求其对齐。
        let outcome = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                SOL_HCI,
                HCI_FILTER,
                filter.as_ptr().cast(),
                filter.len() as libc::socklen_t,
            )
        };
        if outcome != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Raw { socket, controller })
    }

    /// 该控制器上已建立的经典数据连接与低功耗连接的句柄与种类，至多 [`LINKS`] 条。
    pub fn links(&self) -> io::Result<Vec<(u16, Kind)>> {
        let mut list = [0u8; LISTED + LINKS * LINK];
        list[..2].copy_from_slice(&self.controller.to_ne_bytes());
        list[2..LISTED].copy_from_slice(&(LINKS as u16).to_ne_bytes());
        // SAFETY: `socket` 是有效的描述符；`list` 在调用期间存活并由本函数独占，其长度恰为开头的部分
        // 加上其中声明的连接数所占的字节：内核按声明的连接数读写，不超出该范围，且不要求其对齐。
        let outcome = unsafe {
            libc::ioctl(
                self.socket.as_raw_fd(),
                GET_LINKS as libc::Ioctl,
                list.as_mut_ptr(),
            )
        };
        if outcome != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(established(&list))
    }

    /// 读取一个包，写入 `packet` 的开头，返回它的长度；包长于 `packet` 时超出的部分被丢弃。
    /// 此刻没有包时以「将会阻塞」出错；控制器被移除之后出错。
    pub fn recv(&self, packet: &mut [u8]) -> io::Result<usize> {
        (&self.socket).read(packet)
    }

    /// 发出一个包。没有所需的权限、控制器没有启用或已被移除时出错。
    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        (&self.socket).write(packet).map(|_| ())
    }
}

impl AsFd for Raw {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

/// 内核的蓝牙管理接口的套接字。命令与事件的格式由使用方掌握。
pub struct Management {
    socket: File,
}

impl Management {
    /// 打开管理接口的套接字。
    pub fn open() -> io::Result<Management> {
        let socket = bound(NO_CONTROLLER, CHANNEL_CONTROL)?;
        Ok(Management { socket })
    }

    /// 读取一个包，写入 `packet` 的开头，返回它的长度；包长于 `packet` 时超出的部分被丢弃。
    /// 此刻没有包时以「将会阻塞」出错。
    pub fn recv(&self, packet: &mut [u8]) -> io::Result<usize> {
        (&self.socket).read(packet)
    }

    /// 发出一条命令。
    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        (&self.socket).write(packet).map(|_| ())
    }
}

impl AsFd for Management {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条连接在列表中的字节。
    fn link(handle: u16, kind: u8, state: u16) -> Vec<u8> {
        let mut link = handle.to_ne_bytes().to_vec();
        link.extend([0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, kind, 1]);
        link.extend(state.to_ne_bytes());
        link.extend(0u32.to_ne_bytes());
        link
    }

    /// 连接列表：声明 `count` 条，其后是 `links`。
    fn list(count: u16, links: &[Vec<u8>]) -> Vec<u8> {
        let mut list = 0u16.to_ne_bytes().to_vec();
        list.extend(count.to_ne_bytes());
        list.extend(links.concat());
        list
    }

    #[test]
    fn the_address_names_the_family_the_controller_and_the_channel() {
        let mut expected = 31u16.to_ne_bytes().to_vec();
        expected.extend(7u16.to_ne_bytes());
        expected.extend(3u16.to_ne_bytes());
        assert_eq!(address(7, 3).to_vec(), expected);
    }

    #[test]
    fn the_filter_admits_only_events_and_only_the_ones_named() {
        let mut expected = (1u32 << 4).to_ne_bytes().to_vec();
        expected.extend(((1u32 << 3) | (1 << 5) | (1 << 20)).to_ne_bytes());
        expected.extend((1u32 << (0x3E - 32)).to_ne_bytes());
        expected.extend([0; 4]);
        assert_eq!(filter(&[0x03, 0x05, 0x14, 0x3E]).to_vec(), expected);
    }

    #[test]
    fn an_event_outside_the_bitmap_is_not_admitted() {
        assert_eq!(filter(&[0x40, 0xFF]), filter(&[]));
    }

    #[test]
    fn only_established_classic_data_links_and_low_energy_links_are_listed() {
        let links = [
            link(0x000F, 1, 1),
            // 同步连接，以及尚未建立的两种连接。
            link(0x0010, 0, 1),
            link(0x0011, 0x80, 1),
            link(0x0012, 1, 5),
            link(0x0013, 0x80, 5),
            link(0x0E01, 1, 1),
        ];
        let expected = [
            (0x000F, Kind::Classic),
            (0x0011, Kind::LowEnergy),
            (0x0E01, Kind::Classic),
        ];
        assert_eq!(established(&list(6, &links)), expected);
    }

    #[test]
    fn links_beyond_the_declared_count_are_not_listed() {
        let links = [link(1, 1, 1), link(2, 1, 1)];
        assert_eq!(established(&list(1, &links)), [(1, Kind::Classic)]);
    }

    #[test]
    fn a_list_shorter_than_it_declares_yields_the_links_that_are_whole() {
        let mut short = list(3, &[link(1, 1, 1), link(2, 1, 1)]);
        short.truncate(short.len() - 1);
        assert_eq!(established(&short), [(1, Kind::Classic)]);
        assert_eq!(established(&[0, 0, 9]), []);
        assert_eq!(established(&[]), []);
    }

    #[test]
    fn the_request_for_the_list_of_links_is_the_one_the_kernel_defines() {
        let read: u32 = 2;
        let shift = if cfg!(target_arch = "powerpc") {
            29
        } else {
            30
        };
        assert_eq!(
            GET_LINKS,
            (read << shift) | (4 << 16) | (u32::from(b'H') << 8) | 212
        );
    }

    /// 运行环境可以没有蓝牙：此时打开出错；有蓝牙而没有该控制器时同样出错。两者均不得 panic。
    #[test]
    fn a_controller_that_does_not_exist_cannot_be_opened() {
        assert!(Raw::open(0xFFF0, &[0x14]).is_err());
    }
}
