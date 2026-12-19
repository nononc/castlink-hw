//! 蓝牙的各个端口所处的环境：反应器的时钟与等待，以及系统总线。
//!
//! 蓝牙经系统的 `bluetoothd` 使用，与它的往来经系统总线进行（见 `ble_bluez`）。配件通道的端口与蓝牙配对的端口
//! 各自与总线建立连接，各有一份 [`SystemBus`]：连接的套接字、`bluetoothd` 交来的套接字均登记到反应器的等待中，
//! 时刻与按时结束等待取自同一个反应器。

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use adapters_linux::Outlet;
use ble_bluez::dbus::Dbus;
use ble_bluez::{bonding, channel};
use box_types::Instant;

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
