use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::rc::Rc;

use box_ports::Port;
use box_types::datagram::{Datagrams, Notice, Request, MAX_PAYLOAD};
use box_types::{Pool, Supply};
use bytes::BytesMut;
use mio::net::UdpSocket;
use mio::Interest;
use socket2::SockRef;

use crate::reactor::{Hub, Watch};

/// 一个端口对象尚未取走的报告。
type Inbox = Rc<RefCell<VecDeque<Notice>>>;

/// 一个本地端口上的套接字。
struct Bound {
    socket: UdpSocket,
    /// 套接字的动静：据此决定是否尝试读取。
    watch: Watch,
    /// 绑定该端口的各个端口对象各自的收件处，先绑定的在前。
    holders: Vec<Inbox>,
    /// 该端口已加入的多播组。
    groups: Vec<IpAddr>,
}

impl Bound {
    /// 收件处为 `inbox` 的端口对象是否绑定了该端口。
    fn held_by(&self, inbox: &Inbox) -> bool {
        self.holders.iter().any(|holder| Rc::ptr_eq(holder, inbox))
    }
}

/// 同一个反应器给出的各个数据报端口共用的套接字：每个本地端口只有一个套接字。
pub(crate) struct Sockets {
    hub: Rc<Hub>,
    bound: BTreeMap<u16, Bound>,
    pool: Pool,
    /// 读取时所用的缓冲区：读到的数据报随后抄入 `pool` 中的块。
    scratch: Box<[u8]>,
    /// 多播经该本机地址所在的接口收发。没有指定时由操作系统选取接口。
    pub(crate) interface: Option<Ipv4Addr>,
}

impl Sockets {
    pub(crate) fn new(hub: Rc<Hub>) -> Self {
        Sockets {
            hub,
            bound: BTreeMap::new(),
            pool: Pool::new(MAX_PAYLOAD),
            scratch: vec![0; MAX_PAYLOAD].into_boxed_slice(),
            interface: None,
        }
    }

    /// 在本地端口上建立套接字，并登记它：它有动静时唤醒等待。
    fn open(&self, port: u16) -> io::Result<(UdpSocket, Watch)> {
        let address = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port);
        let mut socket = UdpSocket::bind(address)?;
        let watch = self.hub.watch(&mut socket, Interest::READABLE)?;
        Ok((socket, watch))
    }

    /// 有动静的每个本地端口读取一个已到达的数据报，绑定该端口的各个端口对象各得一份。
    /// 一个本地端口在操作系统表示暂无数据报之前，每次都再被读取。
    ///
    /// 数据报先读入一块反复使用的缓冲区，读到的再抄入缓冲池的块中：没有数据报到达的端口不占用块，
    /// 每次读取之前也不必把一整段内存清零；很短的数据报不各占一个块。
    fn read(&mut self) {
        for (port, bound) in &self.bound {
            if !bound.watch.readable() {
                continue;
            }
            bound.watch.attempt();
            let (len, from) = match bound.socket.recv_from(&mut self.scratch) {
                Ok(read) => read,
                Err(error) => {
                    // 读取出错时该端口本次没有可交付的内容，下一次被询问时再试。
                    if error.kind() == io::ErrorKind::WouldBlock {
                        bound.watch.drained();
                    }
                    continue;
                }
            };
            let read = self.scratch.get(..len).unwrap_or_default();
            let buffer = self.pool.reserve(read.len());
            buffer.extend_from_slice(read);
            let payload = buffer.split();
            let deliver = |holder: &Inbox, payload| {
                let notice = Notice::Received {
                    port: *port,
                    from,
                    payload,
                };
                holder.borrow_mut().push_back(notice);
            };
            // 先绑定的一个得到读出的缓冲区，其余各得一份副本。
            let mut holders = bound.holders.iter();
            let first = holders.next();
            for holder in holders {
                deliver(holder, BytesMut::from(&payload[..]));
            }
            if let Some(first) = first {
                deliver(first, payload);
            }
        }
    }
}

/// 以非阻塞的 UDP 套接字提供数据报边界。
///
/// - 本地端口绑定在全部本机地址上；端口无法绑定时 panic。
/// - 取自同一个反应器的各个端口对象可以各自绑定同一个本地端口：该端口只有一个套接字，到达它的每一个数据报，
///   它们各得一份；各自只能从自身绑定的端口发出。最后一个解除绑定时套接字才关闭。
/// - 数据报不排队等待发出：操作系统暂不接收、目的地址无法到达或本地端口未绑定时，该数据报被丢弃，
///   与途中丢失相同。
/// - 每次被询问时，等待得知有动静的各个本地端口各读取一个已到达的数据报，各端口因此轮流交付；
///   没有报告可给时，有动静的本地端口均已读空。
/// - 多播组按本地端口加入；无法加入时 panic。发往多播组的数据报以 255 为存活跳数：
///   链路本地的多播协议要求如此，接收方据此确认数据报未经转发。
/// - 反应器指定了多播所经的本机地址时（`Reactor::multicast_via`），多播组经该地址所在的接口加入，
///   发往多播组的数据报自该接口发出；没有指定时由操作系统按路由选取接口，没有通往多播地址的路由时无法选取。
pub struct Udp {
    sockets: Rc<RefCell<Sockets>>,
    inbox: Inbox,
}

impl Udp {
    pub(crate) fn new(sockets: &Rc<RefCell<Sockets>>) -> Self {
        Udp {
            sockets: Rc::clone(sockets),
            inbox: Inbox::default(),
        }
    }

    /// 该端口对象此刻已绑定的本地端口的数量。
    pub fn bound(&self) -> usize {
        let sockets = self.sockets.borrow();
        let held = |bound: &&Bound| bound.held_by(&self.inbox);
        sockets.bound.values().filter(held).count()
    }

    /// 解除该端口对象对本地端口 `port` 的绑定；不再有任何绑定时关闭套接字。
    fn release(&mut self, port: u16) {
        let mut sockets = self.sockets.borrow_mut();
        let Some(bound) = sockets.bound.get_mut(&port) else {
            return;
        };
        bound
            .holders
            .retain(|holder| !Rc::ptr_eq(holder, &self.inbox));
        if bound.holders.is_empty() {
            sockets.bound.remove(&port);
        }
    }
}

impl Drop for Udp {
    /// 端口对象不再使用时，它绑定的各个本地端口随之解除。
    fn drop(&mut self) {
        let ports: Vec<u16> = self.sockets.borrow().bound.keys().copied().collect();
        for port in ports {
            self.release(port);
        }
    }
}

impl Port<Datagrams> for Udp {
    fn request(&mut self, request: Request) {
        match request {
            Request::Bind { port } => {
                let mut sockets = self.sockets.borrow_mut();
                let held = sockets.bound.get(&port);
                assert!(
                    !held.is_some_and(|bound| bound.held_by(&self.inbox)),
                    "无法绑定端口 {port}：已经绑定"
                );
                if held.is_none() {
                    let (socket, watch) = match sockets.open(port) {
                        Ok(opened) => opened,
                        Err(error) => panic!("无法绑定端口 {port}：{error}"),
                    };
                    let fresh = Bound {
                        socket,
                        watch,
                        holders: Vec::new(),
                        groups: Vec::new(),
                    };
                    sockets.bound.insert(port, fresh);
                }
                if let Some(bound) = sockets.bound.get_mut(&port) {
                    bound.holders.push(Rc::clone(&self.inbox));
                }
            }
            Request::Unbind { port } => self.release(port),
            Request::Join { port, group } => {
                let mut sockets = self.sockets.borrow_mut();
                let interface = sockets.interface;
                let held = sockets.bound.get_mut(&port);
                let Some(bound) = held.filter(|bound| bound.held_by(&self.inbox)) else {
                    return;
                };
                if bound.groups.contains(&group) {
                    return;
                }
                let socket = &bound.socket;
                let joined = match group {
                    IpAddr::V4(group) => socket
                        .join_multicast_v4(&group, &interface.unwrap_or(Ipv4Addr::UNSPECIFIED))
                        .and_then(|()| socket.set_multicast_ttl_v4(255))
                        .and_then(|()| match interface {
                            Some(address) => SockRef::from(socket).set_multicast_if_v4(&address),
                            None => Ok(()),
                        }),
                    IpAddr::V6(group) => socket.join_multicast_v6(&group, 0),
                };
                if let Err(error) = joined {
                    panic!("无法在端口 {port} 上加入多播组 {group}：{error}");
                }
                bound.groups.push(group);
            }
            Request::Send { port, to, payload } => {
                let sockets = self.sockets.borrow();
                let held = sockets.bound.get(&port);
                if let Some(bound) = held.filter(|bound| bound.held_by(&self.inbox)) {
                    // 无法发出的数据报予以丢弃。
                    let _ = bound.socket.send_to(&payload, to);
                }
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        if self.inbox.borrow().is_empty() {
            self.sockets.borrow_mut().read();
        }
        self.inbox.borrow_mut().pop_front()
    }

    fn pull(&mut self, _supply: &mut dyn Supply<Infallible>) -> bool {
        false
    }
}

/// 指定多播所经的接口须设定套接字的一项选项，模拟的目标平台不提供该选项：这些用例只在本机运行。
#[cfg(all(test, native))]
mod tests {
    use std::cell::RefCell;
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};
    use std::rc::Rc;

    use box_ports::Port;
    use box_types::datagram::Request;
    use mio::Poll;
    use socket2::SockRef;

    use super::{Sockets, Udp};
    use crate::reactor::Hub;

    /// 本机通往其他主机时所用的地址。
    fn local() -> Ipv4Addr {
        let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
        // 只为得知所用的本机地址：不发出任何数据报。
        probe
            .connect((Ipv4Addr::new(192, 0, 2, 1), 9))
            .expect("有路由");
        match probe.local_addr().expect("有地址").ip() {
            IpAddr::V4(address) => address,
            IpAddr::V6(address) => panic!("应当是 IPv4 地址：{address}"),
        }
    }

    /// 在一个空闲的端口上加入多播组之后，该端口的套接字发出多播时所用的接口地址。
    fn outgoing(interface: Option<Ipv4Addr>) -> Ipv4Addr {
        let poll = Poll::new().expect("可以创建");
        let registry = poll.registry().try_clone().expect("可以复制");
        let mut sockets = Sockets::new(Rc::new(Hub::new(registry)));
        sockets.interface = interface;
        let sockets = Rc::new(RefCell::new(sockets));
        let mut udp = Udp::new(&sockets);
        let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("可以绑定");
        let port = probe.local_addr().expect("有地址").port();
        drop(probe);
        udp.request(Request::Bind { port });
        let group = IpAddr::V4(Ipv4Addr::new(239, 255, 71, 12));
        udp.request(Request::Join { port, group });

        let sockets = sockets.borrow();
        let bound = sockets.bound.get(&port).expect("已绑定");
        let chosen = SockRef::from(&bound.socket).multicast_if_v4();
        chosen.expect("可以读取该选项")
    }

    #[test]
    fn multicast_leaves_by_the_interface_that_was_named_and_otherwise_by_the_systems_choice() {
        let local = local();

        assert_eq!(outgoing(Some(local)), local);
        // 没有指定时该选项保持未设定：由操作系统在发出时选取。
        assert_eq!(outgoing(None), Ipv4Addr::UNSPECIFIED);
    }
}
