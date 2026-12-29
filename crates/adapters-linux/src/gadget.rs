//! 以 FunctionFS 提供 USB 功能的边界。
//!
//! FunctionFS 挂载的目录中，控制端点与两个批量端点各是一个文件。对它们的读写会阻塞，因此各由一个线程读写，
//! 线程有事交付时唤醒反应器的等待。功能的描述符写入之后设备才能连接总线：端口写入描述符，
//! 随后把控制器的名称写入设备的配置，由此连接总线；端口不再使用时从总线上断开，各线程随之结束。

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use box_ports::Port;
use box_types::usb::{Function, Interface, Notice, Request, ToHost};
use box_types::{Segments, Supply};
use bytes::BytesMut;

use crate::reactor::Outlet;

/// 一次传输至多的字节数，也是每次读取主机的数据所用的缓冲区的长度。
///
/// 部分设备控制器把较长的读取拆成几段，主机的传输以短包结束在第一段时读取并不完成；
/// 该长度之内的读取在这些控制器上只占一段。
const TRANSFER: usize = 16384;

/// 已拉取而尚未写完的传输的个数上限：写入的线程写出一次传输期间，其后的几次传输已在等待，
/// 不必等端口再次被询问。
const MOST_WAITING: usize = 4;

/// 高速总线上批量端点的包长。传输的长度恰为它的整数倍时补发一个空包。
const PACKET: usize = 512;

/// 全速总线上批量端点的包长。
const FULL_SPEED_PACKET: u16 = 64;

/// 在同一次配置之中，读取主机的数据接连出错达到该次数时，认定该次配置已结束。
const MOST_ERRORS: u32 = 8;

/// 打开批量端点的文件所用的标志（`O_NONBLOCK`）：功能不可用期间读写立即出错，不等待它重新可用。
/// 功能可用期间的读写仍然阻塞到完成。
const WITHOUT_WAITING: i32 = 0o4000;

/// 内核经控制端点的文件交来的事件的长度：八字节的控制请求，一字节的类别，三字节的填充。
const EVENT: usize = 12;

/// 事件的类别中，主机配置了功能。
const ENABLE: u8 = 2;
/// 事件的类别中，功能不再可用。
const DISABLE: u8 = 3;
/// 事件的类别中，主机发来一项控制请求。
const SETUP: u8 = 4;

/// 写入控制端点的文件的描述符：一个接口，先后是发往主机与来自主机的两个批量端点，全速与高速各一份。
pub fn descriptors(interface: &Interface) -> Vec<u8> {
    const MAGIC: u32 = 3;
    const FULL_AND_HIGH_SPEED: u32 = 1 | 2;
    const COUNT: u32 = 3;
    let speed = |packet: u16| {
        let (class, subclass) = (interface.class, interface.subclass);
        let mut bytes = vec![9, 4, 0, 0, 2, class, subclass, interface.protocol, 1];
        for address in [0x81, 0x02] {
            bytes.extend([7, 5, address, 2]);
            bytes.extend(packet.to_le_bytes());
            bytes.push(0);
        }
        bytes
    };
    let body = [speed(FULL_SPEED_PACKET), speed(PACKET as u16)].concat();
    let length = 20 + body.len() as u32;
    let mut bytes = Vec::with_capacity(length as usize);
    for word in [MAGIC, length, FULL_AND_HIGH_SPEED, COUNT, COUNT] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(body);
    bytes
}

/// 写入控制端点的文件的字符串：接口的名称，语言为美国英语。
pub fn strings(interface: &Interface) -> Vec<u8> {
    const MAGIC: u32 = 2;
    const ENGLISH: u16 = 0x0409;
    let length = 16 + 2 + interface.name.len() as u32 + 1;
    let mut bytes = Vec::with_capacity(length as usize);
    for word in [MAGIC, length, 1, 1] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(ENGLISH.to_le_bytes());
    bytes.extend(interface.name.as_bytes());
    bytes.push(0);
    bytes
}

/// 功能被主机配置的经过。
#[derive(Clone, Copy, Default)]
struct Course {
    /// 主机配置功能至此的次数。
    enables: u32,
    /// 已结束的最近一次配置是第几次。
    ended: u32,
    /// 端口不再使用：各线程应当结束。
    closing: bool,
}

/// 各线程与端口共同持有的内容。
struct Shared {
    course: Mutex<Course>,
    /// 功能被配置或端口不再使用时通知。
    changed: Condvar,
    /// 唤醒用的套接字中由线程写入的一端。
    wake: UnixStream,
}

impl Shared {
    fn course(&self) -> MutexGuard<'_, Course> {
        // 持有锁期间只改写几个数，不会 panic：锁中毒时其中的内容仍然完整。
        self.course.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 改写功能被配置的经过，并唤醒等待它的线程与反应器的等待。
    fn change(&self, change: impl FnOnce(&mut Course)) {
        change(&mut self.course());
        self.changed.notify_all();
        self.wake();
    }

    /// 唤醒反应器的等待。
    fn wake(&self) {
        // 套接字已满时，端口尚未读取此前的唤醒，不必再写。
        let _ = (&self.wake).write(&[0]);
    }

    /// 等到功能处于 `after` 之后的某一次配置之中，返回是第几次。端口不再使用时返回 `None`。
    fn enabled_after(&self, after: u32) -> Option<u32> {
        let mut course = self.course();
        loop {
            if course.closing {
                return None;
            }
            if course.enables > after && course.ended != course.enables {
                return Some(course.enables);
            }
            course = self
                .changed
                .wait(course)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// 设备的配置中记录控制器名称的文件，以及控制器的名称。
struct Attachment {
    file: PathBuf,
    controller: String,
}

impl Attachment {
    fn attach(&self) -> io::Result<()> {
        fs::write(&self.file, &self.controller)
    }

    fn detach(&self) -> io::Result<()> {
        fs::write(&self.file, "\n")
    }
}

/// 以 FunctionFS 提供一个 USB 功能的边界。
///
/// 发往主机的数据每次拉取至多一次传输的量，尚未写完的传输达到上限时不再拉取；传输的长度恰为高速总线
/// 包长的整数倍时补发一个空包。发给接口的控制请求一律不予支持。主机取消配置之后随即再次配置、其间端口未被询问时，
/// 两次配置之间的不可用仍被报告，更早的往来不再报告。
pub struct Gadget {
    shared: Arc<Shared>,
    /// 主机发来的各段字节，各带读到它时功能处于第几次配置之中。
    received: Receiver<(u32, BytesMut)>,
    /// 唤醒用的套接字中由端口读取的一端。
    woken: UnixStream,
    /// 交给写入线程的传输。端口不再使用时先行关闭。
    transfers: Option<Sender<Vec<u8>>>,
    /// 交给写入线程而尚未写完的传输的个数。
    waiting: Arc<AtomicUsize>,
    attachment: Attachment,
    threads: Vec<JoinHandle<()>>,
    /// 向上层报告过的最近一次配置是第几次。
    generation: u32,
    /// 已向上层报告功能可用，此后尚未报告不可用。
    enabled: bool,
    /// 已取出而尚未交付的一段字节。
    held: Option<(u32, BytesMut)>,
}

impl Gadget {
    /// 打开 `directory` 处挂载的 FunctionFS，写入接口 `interface` 的描述符，然后把控制器的名称 `controller`
    /// 写入设备的配置中记录它的文件 `attachment`，由此连接总线。
    pub fn open(
        directory: &Path,
        attachment: PathBuf,
        controller: String,
        interface: &Interface,
        outlet: &Outlet,
    ) -> io::Result<Self> {
        let mut control = OpenOptions::new()
            .read(true)
            .write(true)
            .open(directory.join("ep0"))?;
        control.write_all(&descriptors(interface))?;
        control.write_all(&strings(interface))?;
        let mut endpoint = OpenOptions::new();
        endpoint.custom_flags(WITHOUT_WAITING);
        let to_host = endpoint.clone().write(true).open(directory.join("ep1"))?;
        let from_host = endpoint.read(true).open(directory.join("ep2"))?;
        Self::over(control, to_host, from_host, attachment, controller, outlet)
    }

    /// 同 [`open`](Gadget::open)，三个端点由调用的一方给出，描述符已经写入。
    pub fn over<C, T, F>(
        control: C,
        to_host: T,
        from_host: F,
        attachment: PathBuf,
        controller: String,
        outlet: &Outlet,
    ) -> io::Result<Self>
    where
        C: Read + Write + Send + 'static,
        T: Write + Send + 'static,
        F: Read + Send + 'static,
    {
        let (woken, wake) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        wake.set_nonblocking(true)?;
        outlet.watch(woken.as_fd())?;
        let shared = Arc::new(Shared {
            course: Mutex::new(Course::default()),
            changed: Condvar::new(),
            wake,
        });
        let (deliveries, received) = mpsc::channel();
        let (transfers, queued) = mpsc::channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let attending = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("usb-control".into())
                .spawn(move || attend(control, &shared))?
        };
        let receiving = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("usb-from-host".into())
                .spawn(move || receive(from_host, &deliveries, &shared))?
        };
        let sending = {
            let shared = Arc::clone(&shared);
            let waiting = Arc::clone(&waiting);
            thread::Builder::new()
                .name("usb-to-host".into())
                .spawn(move || send(to_host, &queued, &waiting, &shared))?
        };
        let gadget = Gadget {
            shared,
            received,
            woken,
            transfers: Some(transfers),
            waiting,
            attachment: Attachment {
                file: attachment,
                controller,
            },
            threads: vec![attending, receiving, sending],
            generation: 0,
            enabled: false,
            held: None,
        };
        // 无法连接总线时端口随即不再使用，各线程随之结束。
        gadget.attachment.attach()?;
        Ok(gadget)
    }
}

impl Drop for Gadget {
    /// 从总线上断开，等待各线程结束：它们持有的端点文件随之关闭，此后可以重新打开。
    /// 无法断开时不等待：阻塞在读写中的线程不会结束。
    fn drop(&mut self) {
        self.transfers = None;
        self.shared.change(|course| course.closing = true);
        if self.attachment.detach().is_ok() {
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
}

/// 读取控制端点上的事件：记录功能可用与否，对控制请求一律表示不支持。
fn attend<C: Read + Write>(mut control: C, shared: &Shared) {
    let mut events = [0; EVENT * 4];
    loop {
        let length = match control.read(&mut events) {
            Ok(length) if length > 0 => length,
            _ => return shared.change(|course| course.ended = course.enables),
        };
        for event in events[..length].as_chunks::<EVENT>().0 {
            match event[8] {
                ENABLE => shared.change(|course| course.enables += 1),
                DISABLE => shared.change(|course| course.ended = course.enables),
                SETUP => {
                    // 以相反方向的读写表示不支持：主机要求数据时读取，主机给出数据时写入。
                    let to_host = event[0] & 0x80 != 0;
                    let _ = if to_host {
                        control.read(&mut [])
                    } else {
                        control.write(&[])
                    };
                }
                _ => {}
            }
        }
        if shared.course().closing {
            return;
        }
    }
}

/// 在功能被配置期间读取主机发来的数据。取消配置的一刻进行中的读取出错，此后等待下一次配置。
fn receive<F: Read>(mut from_host: F, deliveries: &Sender<(u32, BytesMut)>, shared: &Shared) {
    let mut generation = 0;
    while let Some(current) = shared.enabled_after(generation) {
        generation = current;
        let mut errors = 0;
        while errors < MOST_ERRORS {
            let mut bytes = BytesMut::zeroed(TRANSFER);
            match from_host.read(&mut bytes) {
                Ok(length) if length > 0 => {
                    errors = 0;
                    bytes.truncate(length);
                    if deliveries.send((generation, bytes)).is_err() {
                        return;
                    }
                    shared.wake();
                }
                _ => errors += 1,
            }
            let course = *shared.course();
            if course.closing || course.enables != generation || course.ended == generation {
                break;
            }
        }
        // 该次配置没有被取消而读取接连出错：认定它已结束，由上层决定是否重新连接总线。
        shared.change(|course| {
            if course.enables == generation {
                course.ended = generation;
            }
        });
    }
}

/// 逐次写出交来的传输。写入出错时该次传输作废：功能不可用时上层另行得到报告。
fn send<T: Write>(
    mut to_host: T,
    queued: &Receiver<Vec<u8>>,
    waiting: &AtomicUsize,
    shared: &Shared,
) {
    while let Ok(transfer) = queued.recv() {
        if to_host.write_all(&transfer).is_ok() && transfer.len().is_multiple_of(PACKET) {
            let _ = to_host.write(&[]);
        }
        waiting.fetch_sub(1, Ordering::SeqCst);
        // 端口此后可以再次拉取。
        shared.wake();
    }
}

impl Port<Function> for Gadget {
    fn request(&mut self, request: Request) {
        match request {
            // 无法写入时总线保持原状，上层在主机没有动静时再次提出。
            Request::Reconnect => {
                let _ = self.attachment.detach();
                let _ = self.attachment.attach();
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        let mut drained = [0; 64];
        while matches!((&self.woken).read(&mut drained), Ok(length) if length > 0) {}
        loop {
            // 先取数据，再看配置：数据所属的配置此时必已记录，可用与否因此先于属于它的数据报告。
            if self.held.is_none() {
                self.held = self.received.try_recv().ok();
            }
            let course = *self.shared.course();
            let superseded = course.enables > self.generation;
            if self.enabled && (superseded || course.ended == self.generation) {
                self.enabled = false;
                return Some(Notice::Disabled);
            }
            if !self.enabled && superseded {
                self.generation = course.enables;
                if course.ended != course.enables {
                    self.enabled = true;
                    return Some(Notice::Enabled);
                }
            }
            // 不属于当前这次配置的数据作废。
            let (generation, bytes) = self.held.take()?;
            if self.enabled && generation == self.generation {
                return Some(Notice::Received(bytes));
            }
        }
    }

    fn pull(&mut self, supply: &mut dyn Supply<ToHost>) -> bool {
        let Some(transfers) = &self.transfers else {
            return false;
        };
        let mut pulled = false;
        while self.enabled && self.waiting.load(Ordering::SeqCst) < MOST_WAITING {
            let mut segments = Segments::default();
            supply.pull(ToHost, TRANSFER, &mut segments);
            if segments.is_empty() {
                break;
            }
            pulled = true;
            self.waiting.fetch_add(1, Ordering::SeqCst);
            if transfers.send(segments.parts().concat()).is_err() {
                self.waiting.fetch_sub(1, Ordering::SeqCst);
                break;
            }
        }
        pulled
    }
}
