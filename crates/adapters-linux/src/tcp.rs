use std::collections::{BTreeMap, VecDeque};
use std::io::{self, IoSlice, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr};
use std::rc::Rc;

use box_ports::Port;
use box_types::stream::{ConnId, ConnectRequest, Notice, Request, Streams};
use box_types::{Pool, Segments, Supply};
use mio::net::{TcpListener, TcpStream};
use mio::Interest;
use socket2::SockRef;

use crate::reactor::{Hub, Watch};

/// 一次读取至多取得的字节数，也是读缓冲块的大小。
const CHUNK: usize = box_types::stream::MAX_READ;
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
/// 已要求关闭、对端尚未关闭的连接的保留数量上限。超出时最早的一条被立即关闭。
pub const MOST_LINGERING: usize = 32;

/// 一条已建立的连接。
struct Conn {
    stream: TcpStream,
    /// 套接字的动静：据此决定是否尝试读取与写入。
    watch: Watch,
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
/// - 每个套接字各自登记：只有等待得知有动静的套接字才被尝试，尝试到操作系统表示暂无可做的事为止。
///   没有报告可给时，有动静的套接字均已读空。
/// - 报告在询问时成批生成、逐项交付。状态机要求关闭一条连接时，该连接已生成而尚未交付的报告一并丢弃；
///   不再监听一个端口时，该端口上已接受而尚未报告的连接随即关闭，不再报告。
pub struct Tcp {
    hub: Rc<Hub>,
    listeners: BTreeMap<u16, (TcpListener, Watch)>,
    /// 尚未得知结果的出站连接。
    connecting: Vec<(ConnectRequest, TcpStream, Watch)>,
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
    pub(crate) fn new(hub: Rc<Hub>) -> Self {
        Tcp {
            hub,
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
    fn adopt(&mut self, stream: TcpStream, watch: Watch) -> ConnId {
        let conn = ConnId(self.next_conn);
        self.next_conn += 1;
        let conn_state = Conn {
            stream,
            watch,
            unsent: Segments::new(),
            closing: false,
            finished: false,
        };
        self.conns.insert(conn, conn_state);
        conn
    }

    /// 接受有动静的各个监听端口上已到达的连接，直到操作系统表示已无连接可接受。
    fn accept(&mut self) {
        let mut accepted = Vec::new();
        for (port, (listener, watch)) in &self.listeners {
            while watch.readable() {
                watch.attempt();
                match listener.accept() {
                    Ok((stream, from)) => {
                        if let Ok((stream, watch)) = enlist(&self.hub, stream) {
                            accepted.push((*port, stream, watch, from));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => watch.drained(),
                    // 该连接在被接受之前已由对端放弃，或调用被信号打断：其后的连接仍可接受。
                    Err(error) if passing(&error) => {}
                    // 此刻无法接受：留待下一次被询问时再试。
                    Err(_) => break,
                }
            }
        }
        for (port, stream, watch, from) in accepted {
            let conn = self.adopt(stream, watch);
            self.notices
                .push_back(Notice::Accepted { port, conn, from });
        }
    }

    /// 查看有动静的各条出站连接是否已有结果。
    fn connect(&mut self) {
        if !self.connecting.iter().any(|(.., watch)| watch.writable()) {
            return;
        }
        let pending = std::mem::take(&mut self.connecting);
        for (request, stream, watch) in pending {
            if !watch.writable() {
                self.connecting.push((request, stream, watch));
                continue;
            }
            watch.attempt();
            match established(&stream) {
                None => {
                    // 有结果时操作系统报告该套接字可写或出错。
                    watch.blocked();
                    self.connecting.push((request, stream, watch));
                }
                Some(true) => {
                    let conn = self.adopt(stream, watch);
                    self.notices.push_back(Notice::Connected { request, conn });
                }
                Some(false) => self.notices.push_back(Notice::ConnectFailed { request }),
            }
        }
    }

    /// 有动静的每条连接读取一次已到达的字节，至多 [`CHUNK`] 字节。对端已关闭或连接出错的，报告关闭并移除。
    /// 状态机已要求关闭的连接上，读到的字节丢弃，对端关闭时不再报告；丢弃过字节时返回 `true`：
    /// 这样的连接上可能还有字节，而本次读取没有生成报告。
    ///
    /// 每次只读取一段：各条连接轮流读取，已读取而尚未交付的数据不超过每条连接一段。
    /// 一条连接在操作系统表示暂无可读之前，每次都再被读取。
    ///
    /// 字节先读入一块反复使用的缓冲区，读到的再抄入缓冲池的块中：没有字节到达的连接不占用块，
    /// 每次读取之前也不必把一整段内存清零；到达的各段数据在块中依次排列，很短的数据不各占一个块。
    fn read(&mut self) -> bool {
        let mut discarded = false;
        let mut gone = Vec::new();
        for (id, conn) in &mut self.conns {
            if !conn.watch.readable() {
                continue;
            }
            conn.watch.attempt();
            match conn.stream.read(&mut self.scratch) {
                Ok(0) => gone.push((*id, conn.closing)),
                Ok(_) if conn.closing => discarded = true,
                Ok(len) => {
                    let read = self.scratch.get(..len).unwrap_or_default();
                    let buffer = self.pool.reserve(read.len());
                    buffer.extend_from_slice(read);
                    let bytes = buffer.split();
                    self.notices.push_back(Notice::Data { conn: *id, bytes });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => conn.watch.drained(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => gone.push((*id, conn.closing)),
            }
        }
        for (id, closing) in gone {
            self.conns.remove(&id);
            if !closing {
                self.notices.push_back(Notice::Closed { conn: id });
            }
        }
        discarded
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
fn enlist(hub: &Rc<Hub>, mut stream: TcpStream) -> io::Result<(TcpStream, Watch)> {
    stream.set_nodelay(true)?;
    SockRef::from(&stream).set_tcp_notsent_lowat(MOST_UNSENT)?;
    let watch = hub.watch(&mut stream, Interest::READABLE | Interest::WRITABLE)?;
    Ok((stream, watch))
}

/// 接受连接时的这些错误只涉及队列中的一条连接或本次调用，其后的连接仍可接受。
fn passing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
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
    /// 操作系统暂不接收之后，等待得知套接字可写之前不再尝试。
    fn flush(&mut self) -> bool {
        while !self.unsent.is_empty() && self.watch.writable() {
            let mut slices = [IoSlice::new(&[]); MOST_SLICES];
            let parts = self.unsent.parts();
            for (slice, part) in slices.iter_mut().zip(parts) {
                *slice = IoSlice::new(part);
            }
            let filled = slices.get(..parts.len()).unwrap_or(&slices);
            self.watch.attempt();
            match self.stream.write_vectored(filled) {
                Ok(0) => return false,
                Ok(written) => self.unsent.advance(written),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.watch.blocked(),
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
                    let watch = self.hub.watch(&mut listener, Interest::READABLE)?;
                    Ok((listener, watch))
                });
                match listening {
                    Ok(listening) => {
                        self.listeners.insert(port, listening);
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
                    TcpStream::connect(to).and_then(|stream| enlist(&self.hub, stream));
                match connecting {
                    Ok((stream, watch)) => self.connecting.push((request, stream, watch)),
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
        loop {
            if let Some(notice) = self.notices.pop_front() {
                return Some(notice);
            }
            self.accept();
            self.connect();
            let discarded = self.read();
            if self.notices.is_empty() && !discarded {
                return None;
            }
        }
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
                conn.watch.revisit();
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
    use std::time::Duration;

    use box_ports::{Port, Reactor as _};
    use box_types::stream::{ConnectRequest, Request};
    use socket2::SockRef;

    use super::MOST_UNSENT;
    use crate::Reactor;

    #[test]
    fn connections_accepted_and_made_alike_send_without_delay_and_bound_what_is_unsent() {
        let mut reactor = Reactor::new().expect("可以创建反应器");
        let mut tcp = reactor.streams().expect("可以创建端口");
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

        let deadline = reactor.now() + Duration::from_secs(30);
        while tcp.conns.len() < 2 {
            assert!(reactor.now() < deadline, "两条连接应当建立");
            while tcp.poll().is_some() {}
            reactor.wait(Some(deadline));
        }

        for conn in tcp.conns.values() {
            assert!(conn.stream.nodelay().expect("可以读取该选项"));
            let unsent = SockRef::from(&conn.stream).tcp_notsent_lowat();
            assert_eq!(unsent.expect("可以读取该选项"), MOST_UNSENT);
        }
    }
}
