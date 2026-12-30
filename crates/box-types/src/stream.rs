//! 字节流：有序、可靠、双向的连接。

use core::net::SocketAddr;

use bytes::BytesMut;

use crate::machine::Boundary;

/// 字节流的边界。下层提供连接，上层使用连接；通道是连接。
pub enum Streams {}

impl Boundary for Streams {
    type Request = Request;
    type Notice = Notice;
    type Lane = ConnId;
}

/// 提供连接的一层一次读取至多取得的字节数：一份 [`Notice::Data`] 至多带有这样多的字节。
/// 读缓冲的块同样是该大小。
pub const MAX_READ: usize = 64 * 1024;

/// 连接编号。由提供连接的一层分配，只在收到它的状态机实例内有效，同一实例内不重复使用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnId(pub u32);

/// 主动连接的请求编号。由发起连接的一层自行选取，结果中原样带回。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectRequest(pub u32);

/// 使用连接的一层向提供连接的一层提出的要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// 开始在端口上接受入站连接。
    Listen { port: u16 },
    /// 停止在端口上接受入站连接。已建立的连接不受影响。
    Unlisten { port: u16 },
    /// 发起一条出站连接。结果以 [`Notice::Connected`] 或 [`Notice::ConnectFailed`] 返回。
    Connect {
        request: ConnectRequest,
        to: SocketAddr,
    },
    /// 关闭连接。已被拉取的字节先于关闭送达对端；此后不再有该连接的报告。
    Close { conn: ConnId },
}

/// 提供连接的一层向使用连接的一层报告的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// 监听的端口上建立了一条入站连接，`from` 是对端的地址。
    ///
    /// 对端没有网络地址的链路（一条线缆上只有一个对端）给出未指定地址加对端的端口。
    Accepted {
        port: u16,
        conn: ConnId,
        from: SocketAddr,
    },
    /// [`Request::Connect`] 请求的连接已建立。
    Connected {
        request: ConnectRequest,
        conn: ConnId,
    },
    /// [`Request::Connect`] 请求的连接未能建立。
    ConnectFailed { request: ConnectRequest },
    /// 连接上到达一段字节。缓冲区的所有权移交给上层，上层可以原地改写并继续传递。
    ///
    /// 提供方尽量使同一条连接上相邻的两段在内存中相连，上层因此可以用
    /// [`BytesMut::unsplit`] 把它们合并为一段而不复制。
    Data { conn: ConnId, bytes: BytesMut },
    /// 对端关闭了连接，或连接已失效。此后该编号不再有效。
    Closed { conn: ConnId },
}
