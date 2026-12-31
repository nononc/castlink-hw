use std::cell::{Cell, RefCell};
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Wake, Waker};
use std::time::{Instant as Monotonic, SystemTime};

use box_types::Instant;
use mio::event::{Event, Source};
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Registry, Token};

use crate::panel::Panel;
use crate::tcp::Tcp;
use crate::udp::{Sockets, Udp};
use crate::wireless::Wireless;

/// 一次等待中至多取回的事件数。其余的事件由下一次等待取回。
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

/// 不逐个登记的套接字在等待中的标记。事件只用于唤醒，其内容不被读取。
const WAKE: Token = Token(0);

/// 反应器交给不由本 crate 提供的端口的能力：它的时钟，要求等待按时结束，把套接字登记到等待中。
///
/// 这样的端口自行打开套接字（例如与某个守护进程的连接，或由守护进程交来的连接），经此使反应器的等待
/// 被它们唤醒。
pub struct Outlet {
    registry: Registry,
    recall: Recall,
    origin: Monotonic,
}

impl Outlet {
    /// 此刻的单调时刻，与反应器给出的一致。
    pub fn now(&self) -> Instant {
        Instant::from_origin(self.origin.elapsed())
    }

    /// 要求下一次等待至迟在 `at` 结束。只对下一次等待有效，仍然需要时在每次被询问时重新提出。
    pub fn recall(&self, at: Instant) {
        self.recall.by(self.origin + at.since_origin());
    }

    /// 把 `socket` 登记到等待中：它可读或可写时，反应器的等待结束。套接字须不阻塞；
    /// 指向它的描述符全部关闭时登记随之失效，其中包括交来该套接字的进程所持有的描述符。
    /// 同一个套接字只登记一次。
    pub fn watch(&self, socket: BorrowedFd<'_>) -> io::Result<()> {
        let raw = socket.as_raw_fd();
        let interests = Interest::READABLE | Interest::WRITABLE;
        self.registry.register(&mut SourceFd(&raw), WAKE, interests)
    }
}

/// 其他线程的唤醒在等待中的标记。
const ROUSED: Token = Token(1);

/// 逐个登记的套接字在等待中的标记自该值起。
const FIRST: usize = 2;

/// 一个套接字自上次尝试以来可能有的动静。
#[derive(Clone, Copy)]
struct Mark {
    /// 可能可以读取或接受。
    readable: bool,
    /// 可能可以写入。
    writable: bool,
}

/// 逐个登记的套接字各自的动静：等待把操作系统报告的动静记在此处，端口据此只尝试有动静的套接字。
///
/// 操作系统只在套接字的状态变化时报告一次。端口因此在操作系统表示暂无可读、暂不可写之后才清除相应的记录，
/// 此前每次被询问都继续尝试。
pub(crate) struct Hub {
    registry: Registry,
    /// 各个标记的记录，以标记减去 [`FIRST`] 为下标。
    marks: RefCell<Vec<Mark>>,
    /// 已归还、可供再次使用的下标。
    free: RefCell<Vec<usize>>,
    /// 端口至此对套接字尝试的次数。
    attempts: Cell<u64>,
}

impl Hub {
    pub(crate) fn new(registry: Registry) -> Self {
        Hub {
            registry,
            marks: RefCell::new(Vec::new()),
            free: RefCell::new(Vec::new()),
            attempts: Cell::new(0),
        }
    }

    /// 登记一个套接字。它此前可能已有动静：登记之时记为可读、可写，由第一次尝试得知实情。
    pub(crate) fn watch(
        self: &Rc<Self>,
        source: &mut impl Source,
        interests: Interest,
    ) -> io::Result<Watch> {
        let fresh = Mark {
            readable: true,
            writable: true,
        };
        let mut marks = self.marks.borrow_mut();
        let index = self.free.borrow_mut().pop().unwrap_or(marks.len());
        // 先占用下标再登记：登记失败时下标随返回的 `Watch` 归还。
        match marks.get_mut(index) {
            Some(mark) => *mark = fresh,
            None => marks.push(fresh),
        }
        let watch = Watch {
            hub: Rc::clone(self),
            index,
        };
        self.registry
            .register(source, Token(FIRST + index), interests)?;
        Ok(watch)
    }

    /// 记下操作系统报告的一项动静。连接出错或被关闭时，读取与写入都应当再尝试一次以得知结果。
    fn note(&self, event: &Event) {
        let Some(index) = event.token().0.checked_sub(FIRST) else {
            return;
        };
        let ended = event.is_error() || event.is_read_closed() || event.is_write_closed();
        if let Some(mark) = self.marks.borrow_mut().get_mut(index) {
            mark.readable |= event.is_readable() || ended;
            mark.writable |= event.is_writable() || ended;
        }
    }

    fn mark(&self, index: usize) -> Mark {
        let marks = self.marks.borrow();
        let absent = Mark {
            readable: false,
            writable: false,
        };
        marks.get(index).copied().unwrap_or(absent)
    }

    fn amend(&self, index: usize, amend: impl FnOnce(&mut Mark)) {
        if let Some(mark) = self.marks.borrow_mut().get_mut(index) {
            amend(mark);
        }
    }
}

/// 一个已登记的套接字的动静。与套接字一同保存，不再使用时它的标记随之归还。
pub(crate) struct Watch {
    hub: Rc<Hub>,
    index: usize,
}

impl Watch {
    /// 套接字可能可以读取或接受。
    pub(crate) fn readable(&self) -> bool {
        self.hub.mark(self.index).readable
    }

    /// 套接字可能可以写入。
    pub(crate) fn writable(&self) -> bool {
        self.hub.mark(self.index).writable
    }

    /// 操作系统表示暂无可读：下一次报告之前不再尝试读取。
    pub(crate) fn drained(&self) {
        self.hub.amend(self.index, |mark| mark.readable = false);
    }

    /// 操作系统表示暂不可写：下一次报告之前不再尝试写入。
    pub(crate) fn blocked(&self) {
        self.hub.amend(self.index, |mark| mark.writable = false);
    }

    /// 下一次被询问时再次尝试读取，不等操作系统报告。
    pub(crate) fn revisit(&self) {
        self.hub.amend(self.index, |mark| mark.readable = true);
    }

    /// 计入对套接字的一次尝试。
    pub(crate) fn attempt(&self) {
        let attempts = &self.hub.attempts;
        attempts.set(attempts.get().wrapping_add(1));
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.hub.free.borrow_mut().push(self.index);
    }
}

/// 供其他线程结束反应器的等待。
struct Rouse(mio::Waker);

impl Wake for Rouse {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // 无法写入时，此前的唤醒尚未被等待取走，等待仍会返回。
        let _ = self.0.wake();
    }
}

/// 操作系统的单调时钟，以及对套接字的等待。全部端口须取自同一个反应器，等待才能被它们的套接字唤醒。
pub struct Reactor {
    poll: Poll,
    events: Events,
    /// 逐个登记的套接字各自的动静。
    hub: Rc<Hub>,
    /// 时刻的起点：反应器创建之时。
    origin: Monotonic,
    /// 创建之时的日历时刻。
    started: SystemTime,
    /// 各个数据报端口共用的套接字。
    sockets: Rc<RefCell<Sockets>>,
    /// 端口对下一次等待的时限。
    recall: Recall,
    rouse: Arc<Rouse>,
}

impl Reactor {
    pub fn new() -> io::Result<Self> {
        let poll = Poll::new()?;
        let hub = Rc::new(Hub::new(poll.registry().try_clone()?));
        let sockets = Sockets::new(Rc::clone(&hub));
        let rouse = Arc::new(Rouse(mio::Waker::new(poll.registry(), ROUSED)?));
        Ok(Reactor {
            poll,
            events: Events::with_capacity(EVENTS),
            hub,
            origin: Monotonic::now(),
            started: SystemTime::now(),
            sockets: Rc::new(RefCell::new(sockets)),
            recall: Recall::default(),
            rouse,
        })
    }

    /// 时刻的起点对应的日历时刻，取自操作系统的时钟。此后操作系统的时钟被调整时，该值不变。
    pub fn started(&self) -> SystemTime {
        self.started
    }

    /// 一个提供字节流的端口，它的套接字有动静时唤醒该反应器的等待。
    pub fn streams(&self) -> io::Result<Tcp> {
        Ok(Tcp::new(Rc::clone(&self.hub)))
    }

    /// 取自该反应器的字节流与数据报端口至此对套接字尝试读取、写入、接受与查看连接结果的次数。
    /// 没有动静的套接字不被尝试：该数目与持有的套接字数量无关。
    pub fn attempts(&self) -> u64 {
        self.hub.attempts.get()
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

    /// 一个提供面板的端口，起初既没有按键也没有指示灯（见 [`Panel`]）：它的按键有事件时唤醒该反应器的等待。
    pub fn panel(&self) -> Panel {
        Panel::new(Rc::clone(&self.hub))
    }

    /// 交给不由本 crate 提供的端口的能力（见 [`Outlet`]）。
    pub fn outlet(&self) -> io::Result<Outlet> {
        Ok(Outlet {
            registry: self.poll.registry().try_clone()?,
            recall: self.recall.clone(),
            origin: self.origin,
        })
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
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return,
            Err(error) => panic!("等待套接字时出错：{error}"),
        }
        for event in &self.events {
            self.hub.note(event);
        }
    }

    fn waker(&self) -> Waker {
        Waker::from(Arc::clone(&self.rouse))
    }
}
