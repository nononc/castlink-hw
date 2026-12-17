//! 低功耗蓝牙上的属性：一台设备（外设）在一个服务下提供若干特征，另一台设备（中心）与之建立连接，
//! 向特征写入，订阅特征的通知。
//!
//! 两端各是一道边界：[`Central`] 与 [`Peripheral`]。同一时刻一端至多与一台对端保持连接。

use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;

use bytes::{Bytes, BytesMut};

use crate::machine::Boundary;

/// 写入或推送的一段的字节数上限。
pub const MAX_VALUE: usize = 512;

/// 服务或特征的标识。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uuid(pub u128);

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Uuid({:032x})", self.0)
    }
}

/// 服务下的一条特征。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Characteristic {
    pub uuid: Uuid,
    /// 是否可以订阅它的通知。
    pub notifies: bool,
    /// 是否可以向它写入。
    pub writes: bool,
}

/// 中心一侧的边界。下层是蓝牙，上层是向外设读写的一方。没有可拉取的通道。
pub enum Central {}

impl Boundary for Central {
    type Request = central::Request;
    type Notice = central::Notice;
    type Lane = Infallible;
}

/// 外设一侧的边界。下层是蓝牙，上层是提供特征的一方。没有可拉取的通道。
pub enum Peripheral {}

impl Boundary for Peripheral {
    type Request = peripheral::Request;
    type Notice = peripheral::Notice;
    type Lane = Infallible;
}

pub mod central {
    use super::{Bytes, BytesMut, Characteristic, Uuid, Vec};

    /// 上层向蓝牙提出的要求。
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Request {
        /// 查找一台正在广播 `service` 的外设并与之建立连接。未找到时持续查找，直到 [`Request::Disconnect`]。
        Connect { service: Uuid },
        /// 订阅一条特征的通知。订阅成功时报告 [`Notice::Subscribed`]。
        Subscribe { characteristic: Uuid },
        /// 向一条特征写入一段，长度不超过连接建立时报告的上限。外设接收之后报告 [`Notice::Written`]，此前不得再次写入。
        Write { characteristic: Uuid, value: Bytes },
        /// 断开；仍在查找时停止查找。此后不再有报告。
        Disconnect,
    }

    /// 蓝牙向上层报告的事。
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Notice {
        /// 已与一台外设建立连接。`characteristics` 是所查找的服务下的特征，`limit` 是单次写入的字节数上限。
        Connected {
            characteristics: Vec<Characteristic>,
            limit: usize,
        },
        /// [`Request::Subscribe`] 已成功。
        Subscribed,
        /// [`Request::Write`] 写入的一段已被外设接收。
        Written,
        /// 已订阅通知的特征推送的一段，不超过 [`MAX_VALUE`](super::MAX_VALUE) 字节。
        Notified {
            characteristic: Uuid,
            value: BytesMut,
        },
        /// 连接已断开。需要再次连接时须重新提出 [`Request::Connect`]。
        Disconnected(Ending),
    }

    /// 连接断开的原因。
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Ending {
        /// 外设断开，信号丢失，或订阅通知、写入未能成功。
        Lost,
        /// 外设要求先配对，而配对没有完成。
        Unpaired,
    }
}

pub mod peripheral {
    use super::{Bytes, BytesMut, Characteristic, Uuid, Vec};

    /// 上层向蓝牙提出的要求。
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Request {
        /// 提供一个服务及其下属的特征，开始广播，等待中心接入。
        Serve {
            service: Uuid,
            characteristics: Vec<Characteristic>,
        },
        /// 从一条特征向已连接的中心推送一段，不超过 [`MAX_VALUE`](super::MAX_VALUE) 字节。
        /// 中心没有订阅该特征的通知时，该段被丢弃。
        Notify { characteristic: Uuid, value: Bytes },
        /// 断开已连接的中心。此后不再有该连接的报告；广播不受影响。
        Disconnect,
    }

    /// 蓝牙向上层报告的事。
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Notice {
        /// 一台中心已接入。
        Connected,
        /// 中心订阅了一条特征的通知。
        Subscribed { characteristic: Uuid },
        /// 中心向一条特征写入了一段。
        Written {
            characteristic: Uuid,
            value: BytesMut,
        },
        /// 中心已断开，或信号丢失。
        Disconnected,
    }
}
