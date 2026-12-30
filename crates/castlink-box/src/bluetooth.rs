//! 蓝牙的各个端口所处的环境：反应器的时钟与等待，以及系统总线。
//!
//! 蓝牙经系统的 `bluetoothd` 使用，与它的往来经系统总线进行（见 `ble_bluez`）。配件通道的端口与蓝牙配对的端口
//! 各自与总线建立连接，各有一份 [`SystemBus`]：连接的套接字、`bluetoothd` 交来的套接字均登记到反应器的等待中，
//! 时刻与按时结束等待取自同一个反应器。
//!
//! 射频的端口不经 `bluetoothd`，直接与蓝牙控制器往来（[`Controllers`]）：它的两种套接字取自 `hci_socket`，
//! 同样登记到反应器的等待中。
//!
//! 最近一次经配件通道接入的手机保存在存放处（[`LAST_PHONE`]）：下一次运行中由本机连接手机时首先连接它。

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use adapters_linux::storage::Folder;
use adapters_linux::Outlet;
use ble_bluez::dbus::Dbus;
use ble_bluez::{bonding, channel, radio};
use box_ports::storage::{load, save, Disk};
use box_ports::Format;
use box_types::Instant;

/// 保存的设备（`bluetoothd` 的对象路径）的字节数上限。
pub const MOST_DEVICE_BYTES: usize = 128;

/// 最近一次经配件通道接入的手机：`bluetoothd` 中该设备的对象路径。使用者要求忘记手机之后没有。
pub const LAST_PHONE: Format<Option<String>> = Format {
    name: "bluetooth-last-phone",
    version: 1,
    encode: |device| device.clone().unwrap_or_default().into_bytes(),
    decode: |version, content| {
        if version != 1 || content.len() > MOST_DEVICE_BYTES {
            return None;
        }
        if content.is_empty() {
            return Some(None);
        }
        let plain = content.first() == Some(&b'/') && content.iter().all(u8::is_ascii_graphic);
        let device = String::from_utf8(content.to_vec()).ok()?;
        plain.then_some(Some(device))
    },
};

/// 上一次运行中最近接入的手机。没有保存过、已经忘记、或无法读回时没有：各台手机按原有的次序连接。
pub fn recalled(disk: &mut impl Disk) -> Option<String> {
    load(disk, &LAST_PHONE).ok().flatten().flatten()
}

/// 使用者要求忘记手机：保存过最近接入的手机时，把它清除。
pub fn forgotten(disk: &mut impl Disk) -> io::Result<()> {
    match disk.read(LAST_PHONE.name)? {
        Some(_) => save(disk, &LAST_PHONE, &None),
        None => Ok(()),
    }
}

/// 最近接入的手机之中已经保存的一台：它有变化时保存新的一台。
pub struct Remembered {
    folder: Folder,
    /// 已经保存、或已经试过保存的一台。
    phone: Option<String>,
}

impl Remembered {
    /// `phone` 是存放处 `folder` 中已经保存的一台。
    pub fn new(folder: Folder, phone: Option<&str>) -> Self {
        Remembered {
            folder,
            phone: phone.map(str::to_string),
        }
    }

    /// `last` 是此刻最近接入的手机：与已经保存的不同时保存它。未能保存时给出一行说明，
    /// 该台不再重试：转接盒继续运行，只是下一次运行中不首先连接它。没有变化时不占用堆。
    pub fn news(&mut self, last: Option<&str>) -> Vec<String> {
        let Some(last) = last.filter(|last| self.phone.as_deref() != Some(last)) else {
            return Vec::new();
        };
        self.phone = Some(last.to_string());
        match save(&mut self.folder, &LAST_PHONE, &self.phone) {
            Ok(()) => Vec::new(),
            Err(error) => vec![format!("最近接入的手机未能保存：{error}")],
        }
    }
}

/// 系统总线，以及反应器交给蓝牙端口的能力。
pub struct SystemBus {
    outlet: Outlet,
    /// 系统总线的套接字。
    socket: PathBuf,
}

impl SystemBus {
    /// 经 `socket` 处的系统总线与 `bluetoothd` 往来，等待与时刻取自 `outlet`。
    pub fn new(outlet: Outlet, socket: &Path) -> Self {
        SystemBus {
            outlet,
            socket: socket.to_path_buf(),
        }
    }

    /// 与总线建立一条连接，并把它的套接字登记到等待中。
    fn connect(&self) -> io::Result<Dbus> {
        let dbus = Dbus::connect(&self.socket)?;
        self.outlet.watch(dbus.as_fd())?;
        Ok(dbus)
    }
}

impl channel::Host for SystemBus {
    fn connect(&mut self) -> io::Result<Dbus> {
        SystemBus::connect(self)
    }

    fn now(&mut self) -> Instant {
        self.outlet.now()
    }

    fn recall(&mut self, at: Instant) {
        self.outlet.recall(at);
    }

    fn adopt(&mut self, socket: OwnedFd) -> io::Result<mio::net::UnixStream> {
        let socket = UnixStream::from(socket);
        socket.set_nonblocking(true)?;
        self.outlet.watch(socket.as_fd())?;
        Ok(mio::net::UnixStream::from_std(socket))
    }
}

impl bonding::Host for SystemBus {
    fn connect(&mut self) -> io::Result<Dbus> {
        SystemBus::connect(self)
    }

    fn now(&mut self) -> Instant {
        self.outlet.now()
    }

    fn recall(&mut self, at: Instant) {
        self.outlet.recall(at);
    }
}

/// 直接与蓝牙控制器往来的套接字，以及反应器交给射频端口的能力。
pub struct Controllers {
    outlet: Outlet,
}

impl Controllers {
    /// 等待与时刻取自 `outlet`。
    pub fn new(outlet: Outlet) -> Self {
        Controllers { outlet }
    }
}

/// 一个控制器的原始套接字。
pub struct Raw(hci_socket::Raw);

impl radio::Packets for Raw {
    fn recv(&mut self, packet: &mut [u8]) -> io::Result<usize> {
        self.0.recv(packet)
    }

    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        self.0.send(packet)
    }
}

impl radio::Controller for Raw {
    fn links(&mut self) -> io::Result<Vec<(u16, radio::Bearer)>> {
        let bearer = |(handle, kind)| match kind {
            hci_socket::Kind::Classic => (handle, radio::Bearer::Classic),
            hci_socket::Kind::LowEnergy => (handle, radio::Bearer::LowEnergy),
        };
        Ok(self.0.links()?.into_iter().map(bearer).collect())
    }
}

/// 内核的蓝牙管理接口的套接字。
pub struct Management(hci_socket::Management);

impl radio::Packets for Management {
    fn recv(&mut self, packet: &mut [u8]) -> io::Result<usize> {
        self.0.recv(packet)
    }

    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        self.0.send(packet)
    }
}

impl radio::Host for Controllers {
    type Controller = Raw;
    type Management = Management;

    fn controller(&mut self, adapter: u16, events: &[u8]) -> io::Result<Raw> {
        let socket = hci_socket::Raw::open(adapter, events)?;
        self.outlet.watch(socket.as_fd())?;
        Ok(Raw(socket))
    }

    fn management(&mut self) -> io::Result<Management> {
        let socket = hci_socket::Management::open()?;
        self.outlet.watch(socket.as_fd())?;
        Ok(Management(socket))
    }

    fn now(&mut self) -> Instant {
        self.outlet.now()
    }

    fn recall(&mut self, at: Instant) {
        self.outlet.recall(at);
    }
}
