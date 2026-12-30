//! BlueZ 上的蓝牙后端：以 D-Bus 调用 `bluetoothd`，为 `ble-central` 提供中心一侧的后端（[`central`]），
//! 把经典蓝牙上的配件通道作为字节流的端口提供（[`channel`]），并提供蓝牙配对的端口（[`bonding`]）。
//! 另有射频的端口（[`radio`]）：它不经 `bluetoothd`，直接与蓝牙控制器往来。
//!
//! D-Bus 的消息编解码与认证握手取自 zbus（`core` 特性，不带连接、不带异步运行时），套接字的读写由本 crate 进行，
//! 因此这条连接可以和其余套接字一样放进反应器的等待里。真实的蓝牙经本机的 `bluetoothd` 进行。

pub mod bonding;
mod calls;
pub mod central;
pub mod channel;
pub mod dbus;
pub mod radio;
