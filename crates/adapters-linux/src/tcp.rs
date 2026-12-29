use std::collections::{BTreeMap, VecDeque};
use std::io::{self, IoSlice, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr};

use box_ports::Port;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Pool, Segments, Supply};
use mio::net::{TcpListener, TcpStream};
use mio::{Interest, Registry, Token};
use socket2::SockRef;

/// 一次读取至多取得的字节数，也是读缓冲块的大小。
const CHUNK: usize = 64 * 1024;
/// 一次向状态机索取的字节数上限。
const BUDGET: usize = 64 * 1024;
/// 每条连接上，已交给操作系统而操作系统尚未发出的字节数达到该值时，操作系统不再接收数据
/// （`TCP_NOTSENT_LOWAT`）。
///
/// 取值为一次向状态机索取的字节数：码率为 20 Mbit/s 时相当于约 26 毫秒的数据。该限制只计尚未发出的字节，
/// 已发出而未被确认的字节仍由拥塞窗口决定，链路可用的吞吐因此不受它限制：尚未发出的字节不足该值的一半时
/// 套接字即可再次写入，大于该值的一帧分为多次交给操作系统。
pub const MOST_UNSENT: u32 = 64 * 1024;
/// 一次交给操作系统的段数上限，其余各段留待下一次。状态机交出的一条消息通常是协议头与载荷两三段。
const MOST_SLICES: usize = 16;
/// 全部套接字登记时使用的标记：事件只用于唤醒等待，不据此区分套接字。
const WAKE: Token = Token(0);
/// 已要求关闭、对端尚未关闭的连接的保留数量上限。超出时最早的一条被立即关闭。
pub const MOST_LINGERING: usize = 32;

/// 一条已建立的连接。
struct Conn {
    stream: TcpStream,
    /// 已向状态机取得、操作系统尚未接收的数据。
    unsent: Segments,
    /// 状态机已要求关闭：到达的字节不再报告，`unsent` 发完之后结束发送方向。
    closing: bool,
    /// 发送方向已结束，等待对端关闭。
    finished: bool,
}

/// 端口此刻持有的套接字数量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    /// 监听中的端口。
    pub listeners: usize,
    /// 尚未得知结果的出站连接。
    pub connecting: usize,
    /// 已建立、状态机尚未要求关闭的连接。
    pub open: usize,
    /// 状态机已要求关闭、对端尚未关闭的连接。
    pub lingering: usize,
}

/// 以非阻塞的 TCP 套接字提供字节流边界。
///
/// - 监听的端口绑定在全部本机地址上；端口无法绑定时 panic。用于选配功能的端口（[`Tcp::optional`]）
///   无法绑定时不 panic，只记下原因供查询（[`Tcp::refused`]）：选配功能不可用不应当使转接盒无法运行。
/// - 每条连接上，交给操作系统的数据立即发出，不等待此前发出的数据被确认（`TCP_NODELAY`）：
///   状态机每次交出的是完整的报文，推迟发送只会增加画面、触控与应答的时延。
/// - 每条连接上，操作系统至多保留 [`MOST_UNSENT`] 字节尚未发出的数据，此后不再接收，端口也不再向状态机索取：
///   链路的吞吐低于状态机产生数据的速率时，积压留在状态机内，由状态机按自身的策略丢弃，
///   而不是在操作系统的发送缓冲中越积越多、使送达的时延不断增长。
/// - 状态机要求关闭一条连接时，此前已取得的数据先发完，然后结束发送方向；此后不再有该连接的报告。
///   套接字保留到对端关闭为止，其间到达的字节读出后丢弃：尚有未读的字节时关闭套接字，操作系统会复位连接，
///   对端可能因此无法收到已发出的数据。这样保留的连接至多 [`MOST_LINGERING`] 条。
/// - 对端关闭连接或连接出错时，报告连接已关闭。
/// - 报告在询问时成批生成、逐项交付。状态机要求关闭一条连接时，该连接已生成而尚未交付的报告一并丢弃；
///   不再监听一个端口时，该端口上已接受而尚未报告的连接随即关闭，不再报告。
pub struct Tcp {
    registry: Registry,
    listeners: BTreeMap<u16, TcpListener>,
    /// 尚未得知结果的出站连接。
    connecting: Vec<(ConnectRequest, TcpStream)>,
    conns: BTreeMap<ConnId, Conn>,
    next_conn: u32,
    notices: VecDeque<Notice>,
    pool: Pool,
    /// 读取时所用的缓冲区：读到的字节随后抄入 `pool` 中的块。
    scratch: Box<[u8]>,
    /// 用于选配功能：监听的端口无法绑定时不 panic。
    optional: bool,
    /// 用于选配功能时，未能监听的各个端口及其原因。
    refused: Vec<(u16, io::Error)>,
}

impl Tcp {
    pub(crate) fn new(registry: Registry) -> Self {
        Tcp {
            registry,
            listeners: BTreeMap::new(),
            connecting: Vec::new(),
            conns: BTreeMap::new(),
            next_conn: 0,
            notices: VecDeque::new(),
            pool: Pool::new(CHUNK),
            scratch: vec![0; CHUNK].into_boxed_slice(),
            optional: false,
            refused: Vec::new(),
        }
    }

    /// 该端口用于选配功能：监听的端口无法绑定时不 panic，原因记下供查询（[`Tcp::refused`]），
    /// 此后该端口上没有连接。
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// 用于选配功能时，未能监听的各个端口及其原因。
    pub fn refused(&self) -> &[(u16, io::Error)] {
        &self.refused
    }

    /// 登记一条新建立的连接，返回它的编号。
    fn adopt(&mut self, stream: TcpStream) -> ConnId {
        let conn = ConnId(self.next_conn);
        self.next_conn += 1;
        let conn_state = Conn {
            stream,
            unsent: Segments::new(),
            closing: false,
            finished: false,
        };
        self.conns.insert(conn, conn_state);
        conn
    }

    /// 接受各个监听端口上已到达的连接。
    fn accept(&mut self) {
        let mut accepted = Vec::new();
        for (port, listener) in &self.listeners {
            while let Ok((stream, from)) = listener.accept() {
                if let Ok(stream) = enlist(&self.registry, stream) {
                    accepted.push((*port, stream, from));
                }
            }
        }
        for (port, stream, from) in accepted {
            let conn = self.adopt(stream);
            self.notices
                .push_back(Notice::Accepted { port, conn, from });
        }
    }

    /// 查看各条出站连接是否已有结果。
    fn connect(&mut self) {
        let pending = std::mem::take(&mut self.connecting);
        for (request, stream) in pending {
            match established(&stream) {
                None => self.connecting.push((request, stream)),
                Some(true) => {
                    let conn = self.adopt(stream);
                    self.notices.push_back(Notice::Connected { request, conn });
                }
                Some(false) => self.notices.push_back(Notice::ConnectFailed { request }),
            }
        }
    }

    /// 每条连接读取一次已到达的字节，至多 [`CHUNK`] 字节。对端已关闭或连接出错的，报告关闭并移除。
    /// 状态机已要求关闭的连接上，读到的字节丢弃，对端关闭时不再报告。
    ///
    /// 每次只读取一段：各条连接轮流读取，已读取而尚未交付的数据不超过每条连接一段。
    ///
    /// 字节先读入一块反复使用的缓冲区，读到的再抄入缓冲池的块中：没有字节到达的连接不占用块，
    /// 每次读取之前也不必把一整段内存清零；到达的各段数据在块中依次排列，很短的数据不各占一个块。
    fn read(&mut self) {
        let mut gone = Vec::new();
        for (id, conn) in &mut self.conns {
            match conn.stream.read(&mut self.scratch) {
                Ok(0) => gone.push((*id, conn.closing)),
                Ok(_) if conn.closing => {}
                Ok(len) => {
                    let read = self.scratch.get(..len).unwrap_or_default();
                    let buffer = self.pool.reserve(read.len());
                    buffer.extend_from_slice(read);
                    let bytes = buffer.split();
                    self.notices.push_back(Notice::Data { conn: *id, bytes });
                }
                Err(error) if retry(&error) => {}
                Err(_) => gone.push((*id, conn.closing)),
            }
        }
        for (id, closing) in gone {
            self.conns.remove(&id);
            if !closing {
                self.notices.push_back(Notice::Closed { conn: id });
            }
        }
    }

    /// 已要求关闭、对端尚未关闭的连接超出上限时，立即关闭其中最早的。
    fn trim(&mut self) {
        let lingering = |conns: &BTreeMap<ConnId, Conn>| {
            let closing = conns.iter().filter(|(_, conn)| conn.closing);
            closing.map(|(id, _)| *id).collect::<Vec<ConnId>>()
        };
        let lingering = lingering(&self.conns);
        let excess = lingering.len().saturating_sub(MOST_LINGERING);
        for id in lingering.into_iter().take(excess) {
            self.conns.remove(&id);
        }
    }

    /// 丢弃已生成而尚未交付的报告中属于连接 `conn` 的各项。
    fn forget(&mut self, conn: ConnId) {
        self.notices.retain(|notice| match notice {
            Notice::Accepted { conn: on, .. }
            | Notice::Connected { conn: on, .. }
            | Notice::Data { conn: on, .. }
            | Notice::Closed { conn: on } => *on != conn,
            Notice::ConnectFailed { .. } => true,
        });
    }

    /// 此刻持有的套接字数量。
    pub fn census(&self) -> Census {
        let lingering = self.conns.values().filter(|conn| conn.closing).count();
        Census {
            listeners: self.listeners.len(),
            connecting: self.connecting.len(),
            open: self.conns.len() - lingering,
            lingering,
        }
    }
}

/// 使一条连接的套接字立即发出交给它的数据、至多保留 [`MOST_UNSENT`] 字节尚未发出的数据，并登记它：
/// 它有动静时唤醒等待。
fn enlist(registry: &Registry, mut stream: TcpStream) -> io::Result<TcpStream> {
    stream.set_nodelay(true)?;
    SockRef::from(&stream).set_tcp_notsent_lowat(MOST_UNSENT)?;
    registry.register(&mut stream, WAKE, Interest::READABLE | Interest::WRITABLE)?;
    Ok(stream)
}

/// 操作系统表示此刻暂无可做的事，或调用被信号打断：稍后再试。
fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

/// 出站连接是否已建立：`None` 表示尚无结果。
fn established(stream: &TcpStream) -> Option<bool> {
    if !matches!(stream.take_error(), Ok(None)) {
        return Some(false);
    }
    match stream.peer_addr() {
        Ok(_) => Some(true),
        Err(error) if error.kind() == io::ErrorKind::NotConnected => None,
        Err(_) => Some(false),
    }
}

impl Conn {
    /// 发送 `unsent`；已要求关闭且已发完时，结束发送方向。连接出错时返回 `false`。
    fn advance(&mut self) -> bool {
        if !self.flush() {
            return false;
        }
        if self.closing && !self.finished && self.unsent.is_empty() {
            self.finished = true;
            return self.stream.shutdown(Shutdown::Write).is_ok();
        }
        true
    }

    /// 把 `unsent` 交给操作系统，直到发完或操作系统暂不接收。连接出错时返回 `false`。
    /// 每次交出至多 [`MOST_SLICES`] 段，各段的位置列在栈上，不为此分配内存。
    fn flush(&mut self) -> bool {
        while !self.unsent.is_empty() {
            let mut slices = [IoSlice::new(&[]); MOST_SLICES];
            let parts = self.unsent.parts();
            for (slice, part) in slices.iter_mut().zip(parts) {
                *slice = IoSlice::new(part);
            }
            let filled = slices.get(..parts.len()).unwrap_or(&slices);
            match self.stream.write_vectored(filled) {
                Ok(0) => return false,
                Ok(written) => self.unsent.advance(written),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if retry(&error) => return true,
                Err(_) => return false,
            }
        }
        true
    }
}

impl Port<Streams> for Tcp {
    fn request(&mut self, request: Request) {
        match request {
            Request::Listen { port } => {
                let address = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port);
                let listening = TcpListener::bind(address).and_then(|mut listener| {
                    self.registry
                        .register(&mut listener, WAKE, Interest::READABLE)?;
                    Ok(listener)
                });
                match listening {
                    Ok(listener) => {
                        self.listeners.insert(port, listener);
                    }
                    Err(error) if self.optional => self.refused.push((port, error)),
                    Err(error) => panic!("无法监听端口 {port}：{error}"),
                }
            }
            Request::Unlisten { port } => {
                self.listeners.remove(&port);
                // 该端口上已接受而尚未报告的连接：状态机无从得知这些连接，因而无从要求关闭，由端口关闭。
                let unreported = |notice: &Notice| match notice {
                    Notice::Accepted { port: at, conn, .. } if *at == port => Some(*conn),
                    _ => None,
                };
                let unreported: Vec<ConnId> = self.notices.iter().filter_map(unreported).collect();
                for conn in unreported {
                    self.conns.remove(&conn);
                    self.forget(conn);
                }
            }
            Request::Connect { request, to } => {
                let connecting =
                    TcpStream::connect(to).and_then(|stream| enlist(&self.registry, stream));
                match connecting {
                    Ok(stream) => self.connecting.push((request, stream)),
                    Err(_) => self.notices.push_back(Notice::ConnectFailed { request }),
                }
            }
            Request::Close { conn } => {
                self.forget(conn);
                let Some(state) = self.conns.get_mut(&conn) else {
                    return;
                };
                state.closing = true;
                if !state.advance() {
                    self.conns.remove(&conn);
                }
                self.trim();
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        if self.notices.is_empty() {
            self.accept();
            self.connect();
            self.read();
        }
        self.notices.pop_front()
    }

    fn pull(&mut self, supply: &mut dyn Supply<ConnId>) -> bool {
        let mut pulled = false;
        let mut failed = Vec::new();
        for (id, conn) in &mut self.conns {
            let mut alive = conn.advance();
            if alive && conn.unsent.is_empty() && !conn.closing {
                supply.pull(*id, BUDGET, &mut conn.unsent);
                pulled |= !conn.unsent.is_empty();
                alive = conn.advance();
            }
            // 出错的连接：已要求关闭的直接移除，其余的留待读取时报告关闭。
            if !alive && conn.closing {
                failed.push(*id);
            } else if !alive {
                conn.unsent.clear();
                let _ = conn.stream.shutdown(Shutdown::Both);
            }
        }
        for id in failed {
            self.conns.remove(&id);
        }
        pulled
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    use box_ports::Port;
    use box_types::stream::{ConnectRequest, Request};
    use mio::Poll;
    use socket2::SockRef;

    use super::{Tcp, MOST_UNSENT};

    #[test]
    fn connections_accepted_and_made_alike_send_without_delay_and_bound_what_is_unsent() {
        let poll = Poll::new().expect("可以创建");
        let mut tcp = Tcp::new(poll.registry().try_clone().expect("可以复制"));
        // 对端是标准库的套接字：一个被端口连接，一个连接端口。
        let listening = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
        let to = listening.local_addr().expect("有地址");
        let request = ConnectRequest(1);
        tcp.request(Request::Connect { request, to });
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("可以绑定");
        let port = probe.local_addr().expect("有地址").port();
        drop(probe);
        tcp.request(Request::Listen { port });
        let dialed = TcpStream::connect(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port));
        let _dialed = dialed.expect("可以连接");

        let deadline = Instant::now() + Duration::from_secs(30);
        while tcp.conns.len() < 2 {
            assert!(Instant::now() < deadline, "两条连接应当建立");
            while tcp.poll().is_some() {}
            thread::sleep(Duration::from_millis(1));
        }

        for conn in tcp.conns.values() {
            assert!(conn.stream.nodelay().expect("可以读取该选项"));
            let unsent = SockRef::from(&conn.stream).tcp_notsent_lowat();
            assert_eq!(unsent.expect("可以读取该选项"), MOST_UNSENT);
        }
    }
}
