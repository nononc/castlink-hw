use std::cell::{Cell, RefCell};
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Instant as Monotonic, SystemTime};

use box_types::Instant;
use mio::{Events, Poll};

use crate::tcp::Tcp;
use crate::udp::{Sockets, Udp};
use crate::wireless::Wireless;

/// 一次等待中至多取回的事件数。事件只用于唤醒，其内容不被读取。
const EVENTS: usize = 64;

/// 端口对下一次等待的时限：没有套接字可等的端口据此要求等待按时结束。
///
/// 要求只对下一次等待有效，仍然需要的端口在每次被询问时重新提出；驱动在每次等待之前询问全部端口。
#[derive(Clone, Default)]
pub(crate) struct Recall(Rc<Cell<Option<Monotonic>>>);

impl Recall {
    /// 要求下一次等待至迟在 `at` 结束。已有更早的要求时不变。
    pub(crate) fn by(&self, at: Monotonic) {
        let earliest = self.0.get().map_or(at, |held| held.min(at));
        self.0.set(Some(earliest));
    }
}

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
    /// 端口对下一次等待的时限。
    recall: Recall,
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
            recall: Recall::default(),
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

    /// 一个提供无线网络客户端一侧的端口：经 `control` 处的 wpa_supplicant 控制套接字加入热点，
    /// 自 `routes` 处的路由表读取接口 `interface` 的路由。控制接口发来事件时唤醒该反应器的等待；
    /// 等待取得地址期间，该反应器的等待每隔一段时间结束一次。
    ///
    /// 控制套接字无法连接，或控制接口不同意发送事件时出错。
    pub fn wireless(
        &self,
        control: &Path,
        routes: PathBuf,
        interface: String,
    ) -> io::Result<Wireless> {
        let recall = self.recall.clone();
        Wireless::new(self.poll.registry(), recall, control, routes, interface)
    }
}

impl box_ports::Reactor for Reactor {
    fn now(&mut self) -> Instant {
        Instant::from_origin(self.origin.elapsed())
    }

    fn wait(&mut self, deadline: Option<Instant>) {
        let now = self.now();
        let asked = deadline.map(|deadline| deadline.saturating_duration_since(now));
        let recalled = self.recall.0.take();
        let recalled = recalled.map(|at| at.saturating_duration_since(Monotonic::now()));
        let timeout = match (asked, recalled) {
            (Some(asked), Some(recalled)) => Some(asked.min(recalled)),
            (asked, recalled) => asked.or(recalled),
        };
        match self.poll.poll(&mut self.events, timeout) {
            Ok(()) => {}
            // 被信号打断等同于提前返回。
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => panic!("等待套接字时出错：{error}"),
        }
    }
}
