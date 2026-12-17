use std::cell::RefCell;
use std::io;
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::time::{Instant as Monotonic, SystemTime};

use box_types::Instant;
use mio::{Events, Poll};

use crate::tcp::Tcp;
use crate::udp::{Sockets, Udp};

/// 一次等待中至多取回的事件数。事件只用于唤醒，其内容不被读取。
const EVENTS: usize = 64;

/// 操作系统的单调时钟，以及对套接字的等待。全部端口须取自同一个反应器，等待才能被它们的套接字唤醒。
pub struct Reactor {
    poll: Poll,
    events: Events,
    /// 时刻的起点：反应器创建之时。
    origin: Monotonic,
    /// 创建之时的日历时刻。
    started: SystemTime,
    /// 各个数据报端口共用的套接字。
    sockets: Rc<RefCell<Sockets>>,
}

impl Reactor {
    pub fn new() -> io::Result<Self> {
        let poll = Poll::new()?;
        let sockets = Sockets::new(poll.registry().try_clone()?);
        Ok(Reactor {
            poll,
            events: Events::with_capacity(EVENTS),
            origin: Monotonic::now(),
            started: SystemTime::now(),
            sockets: Rc::new(RefCell::new(sockets)),
        })
    }

    /// 时刻的起点对应的日历时刻，取自操作系统的时钟。此后操作系统的时钟被调整时，该值不变。
    pub fn started(&self) -> SystemTime {
        self.started
    }

    /// 一个提供字节流的端口，它的套接字有动静时唤醒该反应器的等待。
    pub fn streams(&self) -> io::Result<Tcp> {
        Ok(Tcp::new(self.poll.registry().try_clone()?))
    }

    /// 多播经本机地址 `address` 所在的接口收发：此后各个数据报端口经该接口加入多播组，
    /// 发往这些端口所加入的多播组的数据报自该接口发出。
    ///
    /// 没有指定时由操作系统按路由选取接口；没有通往多播地址的路由时无法选取，
    /// 例如只提供一路热点而没有上行网络的设备。
    pub fn multicast_via(&self, address: Ipv4Addr) {
        self.sockets.borrow_mut().interface = Some(address);
    }

    /// 一个提供数据报的端口，它的套接字有动静时唤醒该反应器的等待。
    /// 取自同一个反应器的各个数据报端口可以各自绑定同一个本地端口（见 [`Udp`]）。
    pub fn datagrams(&self) -> Udp {
        Udp::new(&self.sockets)
    }
}

impl box_ports::Reactor for Reactor {
    fn now(&mut self) -> Instant {
        Instant::from_origin(self.origin.elapsed())
    }

    fn wait(&mut self, deadline: Option<Instant>) {
        let now = self.now();
        let timeout = deadline.map(|deadline| deadline.saturating_duration_since(now));
        match self.poll.poll(&mut self.events, timeout) {
            Ok(()) => {}
            // 被信号打断等同于提前返回。
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => panic!("等待套接字时出错：{error}"),
        }
    }
}
