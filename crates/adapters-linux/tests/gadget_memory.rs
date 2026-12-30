//! USB 功能的端口稳定之后收发均不分配内存：端口所在的线程、读取主机数据的线程与写入的线程各自核对。

use std::io::{self, IoSlice, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapters_linux::gadget::Gadget;
use adapters_linux::Reactor;
use box_budget::{allocations_so_far, measure, MeteredAllocator};
use box_ports::{Port, Reactor as _};
use box_types::usb::{Notice, ToHost};
use box_types::Segments;
use bytes::Bytes;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 等待不应超过的时长。
const PATIENCE: Duration = Duration::from_secs(30);
/// 核对之前的往来次数：各个缓冲区与队列在其间达到稳定。
const WARM: usize = 64;
/// 核对的往来次数。
const ROUNDS: usize = 256;
/// 主机每次发来的字节数：缓冲池的一个块在核对期间多次用完。
const PIECE: usize = 6000;

/// 所在线程每次读写开始时的分配次数。
type Marks = Arc<Mutex<Vec<u64>>>;

fn marks() -> Marks {
    Arc::new(Mutex::new(Vec::with_capacity(4 * (WARM + ROUNDS))))
}

fn mark(marks: &Marks) {
    let count = allocations_so_far();
    marks.lock().expect("未中毒").push(count);
}

/// 控制端点的替身：给出主机配置功能的事件，此后不再有事件，直到用例结束。
struct Control {
    configured: bool,
    closed: Receiver<()>,
}

impl Read for Control {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.configured {
            let _ = self.closed.recv();
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        self.configured = true;
        buffer[..12].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]);
        Ok(12)
    }
}

impl Write for Control {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 来自主机的端点的替身：用例每放行一次，读到 [`PIECE`] 字节。自身不分配内存。
struct FromHost {
    go: Receiver<()>,
    marks: Marks,
}

impl Read for FromHost {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        mark(&self.marks);
        if self.go.recv().is_err() {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        buffer[..PIECE].fill(0x5a);
        Ok(PIECE)
    }
}

/// 发往主机的端点的替身：写入一律完成。自身不分配内存。
struct ToHostEnd {
    marks: Marks,
}

impl Write for ToHostEnd {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        mark(&self.marks);
        Ok(bytes.len())
    }

    fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        mark(&self.marks);
        Ok(parts.iter().map(|part| part.len()).sum())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 端口与放行各端点的一端。
struct Rig {
    reactor: Reactor,
    /// 只在用例结束时取走。
    gadget: Option<Gadget>,
    /// 放行对来自主机的端点的一次读取。
    go: Option<SyncSender<()>>,
    /// 控制端点读取到结束之前持有。
    close: Option<Sender<()>>,
    written: Marks,
    attachment: PathBuf,
}

impl Drop for Rig {
    /// 各端点先不再给出内容，端口的各线程才能结束：用例失败时同样如此。
    fn drop(&mut self) {
        self.go = None;
        self.close = None;
        self.gadget = None;
        let _ = std::fs::remove_file(&self.attachment);
    }
}

impl Rig {
    /// 等到 `done` 给出结果，其间等待反应器被唤醒。期限之内没有结果时用例失败。
    fn until<T>(&mut self, what: &str, mut done: impl FnMut(&mut Gadget) -> Option<T>) -> T {
        let deadline = self.reactor.now() + PATIENCE;
        loop {
            let gadget = self.gadget.as_mut().expect("端口仍在使用");
            if let Some(result) = done(gadget) {
                return result;
            }
            assert!(self.reactor.now() < deadline, "{what}在期限之内没有出现");
            self.reactor.wait(Some(deadline));
        }
    }

    /// 主机发来一段、端口取走并释放，随后端口拉取一次两段的传输并等它写出。
    fn round(&mut self) {
        const HEAD: Bytes = Bytes::from_static(&[1; 16]);
        const BODY: Bytes = Bytes::from_static(&[2; 1500]);
        let go = self.go.as_ref().expect("端点仍在使用");
        go.try_send(()).expect("上一次放行已被读取取走");
        let notice = self.until("主机的数据", |gadget| gadget.poll());
        match notice {
            Notice::Received(bytes) => assert_eq!(bytes.len(), PIECE),
            other => panic!("稳定之后只有数据到达：{other:?}"),
        }
        let before = self.written.lock().expect("未中毒").len();
        let gadget = self.gadget.as_mut().expect("端口仍在使用");
        // 端口接连索取，直到没有数据：上层只有一次传输可供发出。
        let mut offered = false;
        let pulled = gadget.pull(&mut |_: ToHost, _: usize, out: &mut Segments| {
            if !offered {
                out.push(HEAD);
                out.push(BODY);
            }
            offered = true;
        });
        assert!(pulled);
        let written = Arc::clone(&self.written);
        self.until("传输的写出", |_| {
            (written.lock().expect("未中毒").len() > before).then_some(())
        });
    }
}

/// 自第 `from` 次读数起，相继两次读数之间的分配次数之和。
fn allocated(marks: &Marks, from: usize) -> u64 {
    let marks = marks.lock().expect("未中毒");
    let late = marks.get(from..).expect("核对之前的往来已经完成");
    late.last().map_or(0, |last| last - late[0])
}

#[test]
fn once_settled_neither_receiving_nor_sending_allocates_on_any_thread() {
    let reactor = Reactor::new().expect("可以创建反应器");
    let outlet = reactor.outlet().expect("可以取得");
    let (go, gate) = mpsc::sync_channel(1);
    let (close, closed) = mpsc::channel();
    let (read, written) = (marks(), marks());
    let control = Control {
        configured: false,
        closed,
    };
    let from_host = FromHost {
        go: gate,
        marks: Arc::clone(&read),
    };
    let to_host = ToHostEnd {
        marks: Arc::clone(&written),
    };
    let attachment = std::env::temp_dir().join(format!("gadget-memory-{}", std::process::id()));
    let controller = "controller.0".to_string();
    let file = attachment.clone();
    let gadget = Gadget::over(control, to_host, from_host, file, controller, &outlet);
    let mut rig = Rig {
        reactor,
        gadget: Some(gadget.expect("可以创建端口")),
        go: Some(go),
        close: Some(close),
        written: Arc::clone(&written),
        attachment,
    };
    let enabled = rig.until("功能可用的报告", |gadget| gadget.poll());
    assert_eq!(enabled, Notice::Enabled);

    for _ in 0..WARM {
        rig.round();
    }
    let ((), usage) = measure(|| {
        for _ in 0..ROUNDS {
            rig.round();
        }
    });

    drop(rig);
    let threads = (allocated(&read, WARM), allocated(&written, WARM));
    assert_eq!((usage.allocations, threads), (0, (0, 0)));
}
