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

/// 套接字的创建，以及以字节数组与内核交换内容的三条系统调用。三条系统调用不限于蓝牙的套接字。
trait Kernel {
    /// 创建一个尚未绑定的套接字。
    fn socket(&self) -> io::Result<OwnedFd>;

    /// 把 `socket` 绑定到 `address`。
    fn bind(&self, socket: BorrowedFd<'_>, address: &[u8]) -> io::Result<()>;

    /// 把 `socket` 在 `level` 一层的选项 `option` 设置为 `value`。
    fn set(
        &self,
        socket: BorrowedFd<'_>,
        level: libc::c_int,
        option: libc::c_int,
        value: &[u8],
    ) -> io::Result<()>;

    /// 对 `socket` 提出编号为 `request` 的请求，内核自 `exchanged` 读取参数并向其中写入结果。
    ///
    /// # Safety
    ///
    /// `exchanged` 的长度不小于内核为该请求读写的范围。
    unsafe fn request(
        &self,
        socket: BorrowedFd<'_>,
        request: libc::Ioctl,
        exchanged: &mut [u8],
    ) -> io::Result<()>;
}

/// 运行中的内核：创建的是蓝牙 HCI 套接字。
struct Linux;

impl Kernel for Linux {
    fn socket(&self) -> io::Result<OwnedFd> {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let protocol = Protocol::from_raw(BTPROTO_HCI.try_into().map_err(io::Error::other)?);
        let family = AddressFamily::BLUETOOTH;
        socket_with(family, SocketType::RAW, flags, Some(protocol)).map_err(io::Error::from)
    }

    fn bind(&self, socket: BorrowedFd<'_>, address: &[u8]) -> io::Result<()> {
        // SAFETY: `socket` 是有效的描述符；`address` 在调用期间存活，给出的长度即它的长度，
        // 内核只读取该范围之内的字节，且不要求其对齐。
        let outcome = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                address.as_ptr().cast(),
                address.len() as libc::socklen_t,
            )
        };
        completed(outcome)
    }

    fn set(
        &self,
        socket: BorrowedFd<'_>,
        level: libc::c_int,
        option: libc::c_int,
        value: &[u8],
    ) -> io::Result<()> {
        // SAFETY: `socket` 是有效的描述符；`value` 在调用期间存活，给出的长度即它的长度，
        // 内核只读取该范围之内的字节，且不要求其对齐。
        let outcome = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                level,
                option,
                value.as_ptr().cast(),
                value.len() as libc::socklen_t,
            )
        };
        completed(outcome)
    }

    unsafe fn request(
        &self,
        socket: BorrowedFd<'_>,
        request: libc::Ioctl,
        exchanged: &mut [u8],
    ) -> io::Result<()> {
        // SAFETY: `socket` 是有效的描述符；`exchanged` 在调用期间存活并由本函数独占，
        // 调用方保证内核读写的范围不超出它的长度；内核不要求其对齐。
        let outcome = unsafe { libc::ioctl(socket.as_raw_fd(), request, exchanged.as_mut_ptr()) };
        completed(outcome)
    }
}

/// 一条系统调用的结果：返回值不为零时是该线程最近一次的出错原因。
fn completed(outcome: libc::c_int) -> io::Result<()> {
    if outcome != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 经 `kernel` 创建一个套接字并绑定到 `controller` 的 `channel` 通道。
fn bound(kernel: &dyn Kernel, controller: u16, channel: u16) -> io::Result<File> {
    let socket = kernel.socket()?;
    kernel.bind(socket.as_fd(), &address(controller, channel))?;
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
        Raw::over(&Linux, controller, events)
    }

    /// 同 [`Raw::open`]，套接字经 `kernel` 创建、绑定并设置过滤器。
    fn over(kernel: &dyn Kernel, controller: u16, events: &[u8]) -> io::Result<Raw> {
        let socket = bound(kernel, controller, CHANNEL_RAW)?;
        kernel.set(socket.as_fd(), SOL_HCI, HCI_FILTER, &filter(events))?;
        Ok(Raw { socket, controller })
    }

    /// 该控制器上已建立的经典数据连接与低功耗连接的句柄与种类，至多 [`LINKS`] 条。
    pub fn links(&self) -> io::Result<Vec<(u16, Kind)>> {
        self.listed(&Linux)
    }

    /// 同 [`Raw::links`]，连接列表经 `kernel` 取得。
    fn listed(&self, kernel: &dyn Kernel) -> io::Result<Vec<(u16, Kind)>> {
        let mut list = [0u8; LISTED + LINKS * LINK];
        list[..2].copy_from_slice(&self.controller.to_ne_bytes());
        list[2..LISTED].copy_from_slice(&(LINKS as u16).to_ne_bytes());
        // SAFETY: `list` 的长度恰为开头的部分加上其中声明的连接数所占的字节：
        // 内核按声明的连接数读写，不超出该范围。
        unsafe { kernel.request(self.socket.as_fd(), GET_LINKS as libc::Ioctl, &mut list) }?;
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
        Management::over(&Linux)
    }

    /// 同 [`Management::open`]，套接字经 `kernel` 创建并绑定。
    fn over(kernel: &dyn Kernel) -> io::Result<Management> {
        let socket = bound(kernel, NO_CONTROLLER, CHANNEL_CONTROL)?;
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
    use std::cell::RefCell;
    use std::os::fd::RawFd;
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::UnixDatagram;

    use rustix::net::{socketpair, sockopt};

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

    /// 成对的两个套接字：不阻塞，每次读取恰取得一个包。
    fn pair() -> (File, File) {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let kind = SocketType::SEQPACKET;
        let (near, far) = socketpair(AddressFamily::UNIX, kind, flags, None).unwrap();
        (File::from(near), File::from(far))
    }

    /// 出错的原因在操作系统中的编号。
    fn reason<T>(outcome: io::Result<T>) -> Option<i32> {
        outcome.err().and_then(|error| error.raw_os_error())
    }

    /// 对内核的一次调用及其交来的内容。
    #[derive(Debug, PartialEq)]
    enum Call {
        Socket,
        Bind(Vec<u8>),
        Set(libc::c_int, libc::c_int, Vec<u8>),
        Request(libc::Ioctl, Vec<u8>),
    }

    /// 由用例扮演的内核：依次记录每一次调用，创建时交出成对套接字的一端，此后的调用须针对该套接字；
    /// 请求的结果是 `answer`。`refused` 给出次序与原因时，该次调用以该原因失败。
    struct Scripted {
        calls: RefCell<Vec<Call>>,
        socket: RefCell<Option<OwnedFd>>,
        created: RawFd,
        refused: Option<(usize, i32)>,
        answer: Vec<u8>,
    }

    impl Scripted {
        /// 扮演的内核，以及它交出的套接字的对端。
        fn new() -> (Scripted, File) {
            let (near, far) = pair();
            let kernel = Scripted {
                calls: RefCell::default(),
                created: near.as_raw_fd(),
                socket: RefCell::new(Some(near.into())),
                refused: None,
                answer: Vec::new(),
            };
            (kernel, far)
        }

        fn record(&self, call: Call) -> io::Result<()> {
            let mut calls = self.calls.borrow_mut();
            calls.push(call);
            match self.refused {
                Some((index, reason)) if index + 1 == calls.len() => {
                    Err(io::Error::from_raw_os_error(reason))
                }
                _ => Ok(()),
            }
        }

        fn on(&self, socket: BorrowedFd<'_>, call: Call) -> io::Result<()> {
            assert_eq!(socket.as_raw_fd(), self.created);
            self.record(call)
        }
    }

    impl Kernel for Scripted {
        fn socket(&self) -> io::Result<OwnedFd> {
            self.record(Call::Socket)?;
            Ok(self.socket.take().expect("套接字只创建一次"))
        }

        fn bind(&self, socket: BorrowedFd<'_>, address: &[u8]) -> io::Result<()> {
            self.on(socket, Call::Bind(address.to_vec()))
        }

        fn set(
            &self,
            socket: BorrowedFd<'_>,
            level: libc::c_int,
            option: libc::c_int,
            value: &[u8],
        ) -> io::Result<()> {
            self.on(socket, Call::Set(level, option, value.to_vec()))
        }

        unsafe fn request(
            &self,
            socket: BorrowedFd<'_>,
            request: libc::Ioctl,
            exchanged: &mut [u8],
        ) -> io::Result<()> {
            self.on(socket, Call::Request(request, exchanged.to_vec()))?;
            exchanged[..self.answer.len()].copy_from_slice(&self.answer);
            Ok(())
        }
    }

    /// `far` 的对端已经关闭：读取到达末尾，而不是「将会阻塞」。
    fn closed(mut far: File) -> bool {
        matches!(far.read(&mut [0; 1]), Ok(0))
    }

    #[test]
    fn a_raw_socket_is_bound_to_its_controller_and_then_given_the_filter() {
        let (kernel, mut far) = Scripted::new();
        let raw = Raw::over(&kernel, 7, &[0x03, 0x3E]).unwrap();
        let expected = [
            Call::Socket,
            Call::Bind(address(7, 0).to_vec()),
            Call::Set(0, 2, filter(&[0x03, 0x3E]).to_vec()),
        ];
        assert_eq!(*kernel.calls.borrow(), expected);

        raw.send(&[0x01, 0x03, 0x0C, 0x00]).unwrap();
        let mut packet = [0; PACKET];
        assert_eq!(far.read(&mut packet).unwrap(), 4);
        assert_eq!(packet[..4], [0x01, 0x03, 0x0C, 0x00]);
    }

    #[test]
    fn a_raw_socket_that_cannot_be_created_bound_or_filtered_is_not_opened() {
        for (index, refusal) in [libc::EAFNOSUPPORT, libc::ENODEV, libc::EPERM]
            .into_iter()
            .enumerate()
        {
            let (mut kernel, far) = Scripted::new();
            kernel.refused = Some((index, refusal));
            assert_eq!(reason(Raw::over(&kernel, 7, &[0x03])), Some(refusal));
            assert_eq!(kernel.calls.borrow().len(), index + 1);
            drop(kernel);
            assert!(closed(far));
        }
    }

    #[test]
    fn the_management_socket_is_bound_to_the_control_channel_of_no_controller() {
        let (kernel, mut far) = Scripted::new();
        let management = Management::over(&kernel).unwrap();
        let expected = [Call::Socket, Call::Bind(address(0xFFFF, 3).to_vec())];
        assert_eq!(*kernel.calls.borrow(), expected);

        management
            .send(&[0x01, 0x00, 0xFF, 0xFF, 0x00, 0x00])
            .unwrap();
        let mut packet = [0; PACKET];
        assert_eq!(far.read(&mut packet).unwrap(), 6);
        assert_eq!(packet[..6], [0x01, 0x00, 0xFF, 0xFF, 0x00, 0x00]);
    }

    #[test]
    fn a_management_socket_that_cannot_be_created_or_bound_is_not_opened() {
        for (index, refusal) in [libc::EAFNOSUPPORT, libc::EINVAL].into_iter().enumerate() {
            let (mut kernel, far) = Scripted::new();
            kernel.refused = Some((index, refusal));
            assert_eq!(reason(Management::over(&kernel)), Some(refusal));
            assert_eq!(kernel.calls.borrow().len(), index + 1);
            drop(kernel);
            assert!(closed(far));
        }
    }

    #[test]
    fn the_links_are_requested_for_the_controller_with_room_for_the_most_listed() {
        let (mut kernel, _far) = Scripted::new();
        kernel.answer = list(2, &[link(0x000F, 1, 1), link(0x0011, 0x80, 1)]);
        let raw = Raw::over(&kernel, 7, &[]).unwrap();
        let expected = [(0x000F, Kind::Classic), (0x0011, Kind::LowEnergy)];
        assert_eq!(raw.listed(&kernel).unwrap(), expected);

        let mut offered = 7u16.to_ne_bytes().to_vec();
        offered.extend(16u16.to_ne_bytes());
        offered.extend([0; 16 * 16]);
        let request = Call::Request(GET_LINKS as libc::Ioctl, offered);
        assert_eq!(kernel.calls.borrow().last(), Some(&request));
    }

    #[test]
    fn a_refused_request_for_the_links_is_an_error() {
        let (mut kernel, _far) = Scripted::new();
        kernel.answer = list(1, &[link(0x000F, 1, 1)]);
        kernel.refused = Some((3, libc::ENODEV));
        let raw = Raw::over(&kernel, 7, &[]).unwrap();
        assert_eq!(reason(raw.listed(&kernel)), Some(libc::ENODEV));
    }

    /// 架在成对套接字一端之上的读写：`recv`、`send` 与 `descriptor` 属于同一个套接字，`far` 是它的对端。
    fn exchanges(
        recv: &dyn Fn(&mut [u8]) -> io::Result<usize>,
        send: &dyn Fn(&[u8]) -> io::Result<()>,
        descriptor: BorrowedFd<'_>,
        mut far: File,
    ) {
        let mut packet = [0xEE; PACKET];
        let nothing = recv(&mut packet).map_err(|error| error.kind());
        assert_eq!(nothing, Err(io::ErrorKind::WouldBlock));

        far.write_all(&[0x04, 0x0E, 0x01, 0x00]).unwrap();
        far.write_all(&[0x04, 0x14, 0x02]).unwrap();
        assert_eq!(recv(&mut packet).unwrap(), 4);
        assert_eq!(packet[..5], [0x04, 0x0E, 0x01, 0x00, 0xEE]);
        assert_eq!(recv(&mut packet).unwrap(), 3);
        assert_eq!(packet[..3], [0x04, 0x14, 0x02]);

        far.write_all(&[1, 2, 3, 4, 5]).unwrap();
        let mut short = [0; 3];
        assert_eq!(recv(&mut short).unwrap(), 3);
        assert_eq!(short, [1, 2, 3]);
        let nothing = recv(&mut packet).map_err(|error| error.kind());
        assert_eq!(nothing, Err(io::ErrorKind::WouldBlock));

        send(&[0x01, 0x03, 0x08, 0x00]).unwrap();
        send(&[0x01, 0x01, 0x04]).unwrap();
        let mut same = File::from(descriptor.try_clone_to_owned().unwrap());
        same.write_all(&[9]).unwrap();
        for expected in [&[0x01, 0x03, 0x08, 0x00][..], &[0x01, 0x01, 0x04], &[9]] {
            let length = far.read(&mut packet).unwrap();
            assert_eq!(&packet[..length], expected);
        }
    }

    #[test]
    fn a_raw_socket_reads_and_writes_one_packet_at_a_time() {
        let (near, far) = pair();
        let raw = Raw {
            socket: near,
            controller: 0,
        };
        let recv = |packet: &mut [u8]| raw.recv(packet);
        exchanges(&recv, &|packet| raw.send(packet), raw.as_fd(), far);
    }

    #[test]
    fn the_management_socket_reads_and_writes_one_packet_at_a_time() {
        let (near, far) = pair();
        let management = Management { socket: near };
        let recv = |packet: &mut [u8]| management.recv(packet);
        let send = |packet: &[u8]| management.send(packet);
        exchanges(&recv, &send, management.as_fd(), far);
    }

    /// UNIX 域中一个抽象名字的地址的字节。
    fn named(name: &[u8]) -> Vec<u8> {
        let mut address = (libc::AF_UNIX as u16).to_ne_bytes().to_vec();
        address.push(0);
        address.extend(name);
        address
    }

    fn datagram() -> OwnedFd {
        socket_with(
            AddressFamily::UNIX,
            SocketType::DGRAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap()
    }

    #[test]
    fn binding_gives_the_socket_exactly_the_address_in_the_bytes() {
        let name = format!("hci-socket-bind-{}", std::process::id()).into_bytes();
        let socket = datagram();
        Linux.bind(socket.as_fd(), &named(&name)).unwrap();
        let local = UnixDatagram::from(socket).local_addr().unwrap();
        assert_eq!(local.as_abstract_name(), Some(&name[..]));
    }

    #[test]
    fn binding_reports_the_reason_the_kernel_gives() {
        let name = format!("hci-socket-taken-{}", std::process::id()).into_bytes();
        let first = datagram();
        Linux.bind(first.as_fd(), &named(&name)).unwrap();
        let again = Linux.bind(first.as_fd(), &named(b"hci-socket-another"));
        assert_eq!(reason(again), Some(libc::EINVAL));
        let second = datagram();
        let taken = Linux.bind(second.as_fd(), &named(&name));
        assert_eq!(reason(taken), Some(libc::EADDRINUSE));
    }

    fn udp() -> OwnedFd {
        socket_with(
            AddressFamily::INET,
            SocketType::DGRAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap()
    }

    #[test]
    fn setting_an_option_gives_the_kernel_the_layer_the_name_and_the_bytes() {
        let socket = udp();
        let hops = 77i32.to_ne_bytes();
        Linux
            .set(socket.as_fd(), libc::IPPROTO_IP, libc::IP_TTL, &hops)
            .unwrap();
        assert_eq!(sockopt::ip_ttl(&socket).unwrap(), 77);
    }

    #[test]
    fn setting_an_option_reports_the_reason_the_kernel_gives() {
        let socket = udp();
        let short = Linux.set(
            socket.as_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &[1, 0],
        );
        assert_eq!(reason(short), Some(libc::EINVAL));
        let unknown = Linux.set(socket.as_fd(), libc::SOL_SOCKET, 0x7FFF, &[1, 0, 0, 0]);
        assert_eq!(reason(unknown), Some(libc::ENOPROTOOPT));
    }

    #[test]
    fn a_request_is_answered_in_the_bytes_it_is_given() {
        let (near, mut far) = pair();
        far.write_all(&[1, 2, 3, 4, 5]).unwrap();
        let mut waiting = [0xFF; 4];
        // SAFETY: 该请求写入一个整数，`waiting` 的长度即一个整数的长度。
        unsafe { Linux.request(near.as_fd(), libc::FIONREAD as libc::Ioctl, &mut waiting) }
            .unwrap();
        assert_eq!(i32::from_ne_bytes(waiting), 5);
    }

    #[test]
    fn a_request_reports_the_reason_the_kernel_gives() {
        let null = File::open("/dev/null").unwrap();
        let mut waiting = [0xFF; 4];
        // SAFETY: 该请求写入一个整数，`waiting` 的长度即一个整数的长度。
        let outcome =
            unsafe { Linux.request(null.as_fd(), libc::FIONREAD as libc::Ioctl, &mut waiting) };
        assert_eq!(reason(outcome), Some(libc::ENOTTY));
        assert_eq!(waiting, [0xFF; 4]);
    }

    /// 经模拟器运行时该请求不到达内核，出错的原因因此随运行环境而不同。
    #[test]
    fn a_socket_that_is_not_a_bluetooth_socket_has_no_list_of_links() {
        let (near, _far) = pair();
        let raw = Raw {
            socket: near,
            controller: 0,
        };
        assert!(raw.links().is_err());
    }

    /// 运行环境可以没有蓝牙：此时打开出错；有蓝牙而没有该控制器时同样出错。两者均不得 panic。
    #[test]
    fn a_controller_that_does_not_exist_cannot_be_opened() {
        assert!(Raw::open(0xFFF0, &[0x14]).is_err());
    }

    /// 管理接口不绑定到控制器，打开无须权限：能否打开只取决于运行环境能否创建蓝牙的套接字。
    #[test]
    fn the_management_socket_opens_wherever_a_bluetooth_socket_can_be_created() {
        assert_eq!(reason(Management::open()), reason(Linux.socket()));
    }
}
