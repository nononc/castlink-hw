//! 面板的端口 [`Panel`]：按键取自内核的一个输入设备，指示灯是内核的 LED 类设备的一个目录。
//!
//! 按键与指示灯各自可以没有：没有按键时从不报告，没有指示灯时要求不作处理。无法打开、无法读取、
//! 无法设置时记下一行故障（[`Panel::faults`]），该部分此后不再使用，端口的其余部分不受影响。
//!
//! 按键：输入设备每次给出若干个定长的事件，各栏按本机的字节序：两个与机器字等长的整数（秒与微秒）、
//! 十六位的类型与编码、三十二位的取值。只看类型为按键、编码与给出的键码相符的事件：取值 1 为按下，0 为抬起，
//! 其余（自动重复）不计。按下之后抬起计为按了一次；按下的时刻距上一次计入的抬起不足 [`DEBOUNCE`] 时该次不计，
//! 时刻取自事件；内核告知有事件被丢弃时，此前的按下不再计入。
//!
//! 指示灯：熄灭时把触发器写为 `none`、亮度写为 0；常亮时把触发器写为 `none`、亮度写为 `max_brightness` 给出的取值；
//! 闪烁时把触发器写为 `timer`，节奏是内核的默认值（亮与灭各半秒）。构造时先熄灭一次：
//! 上一次运行留下的闪烁由此清除。各个文件须已存在，端口不创建文件。

use std::ffi::c_ulong;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use box_ports::Port;
use box_types::panel::{self, Light, Pressed};
use box_types::Supply;
use mio::unix::pipe::Receiver;
use mio::Interest;

use crate::reactor::{Hub, Watch};

/// 一次按下距上一次计入的抬起不足该时长时不计。
pub const DEBOUNCE: Duration = Duration::from_millis(100);

/// 事件中一个机器字的字节数。
const WORD: usize = size_of::<c_ulong>();
/// 一个事件的字节数。
const EVENT: usize = 2 * WORD + 8;
/// 一次读取至多取回的事件数。
const BATCH: usize = 16;
/// 事件的类型：同步。
const SYN: u16 = 0;
/// 事件的类型：按键。
const KEY: u16 = 1;
/// 同步事件的编码：内核的缓冲区已满，此前有事件被丢弃。
const DROPPED: u16 = 3;

/// 输入设备给出的一个事件。
struct Event {
    /// 事件的时刻，单位为微秒。
    at: u128,
    kind: u16,
    code: u16,
    value: i32,
}

impl Event {
    /// 读出一个事件的各栏。
    fn parse(bytes: &[u8; EVENT]) -> Option<Event> {
        let (seconds, rest) = bytes.split_first_chunk::<WORD>()?;
        let (micros, rest) = rest.split_first_chunk::<WORD>()?;
        let (kind, rest) = rest.split_first_chunk::<2>()?;
        let (code, rest) = rest.split_first_chunk::<2>()?;
        let (value, _) = rest.split_first_chunk::<4>()?;
        let seconds = u128::from(c_ulong::from_ne_bytes(*seconds));
        let micros = u128::from(c_ulong::from_ne_bytes(*micros));
        Some(Event {
            at: seconds * 1_000_000 + micros,
            kind: u16::from_ne_bytes(*kind),
            code: u16::from_ne_bytes(*code),
            value: i32::from_ne_bytes(*value),
        })
    }
}

/// 一个输入设备上的一个按键。
struct Keys {
    source: Receiver,
    watch: Watch,
    /// 按键的键码。
    code: u16,
    /// 已读出而尚未处理的字节。
    unread: Vec<u8>,
    /// 按键处于按下状态时，按下的时刻。
    down: Option<u128>,
    /// 上一次计入的抬起的时刻。
    counted: Option<u128>,
}

impl Keys {
    /// 处理一个事件。它使按键被按了一次时为真。
    fn pressed(&mut self, event: &Event) -> bool {
        match (event.kind, event.code, event.value) {
            (SYN, DROPPED, _) => self.down = None,
            (KEY, code, 1) if code == self.code => self.down = Some(event.at),
            (KEY, code, 0) if code == self.code => {
                let Some(down) = self.down.take() else {
                    return false;
                };
                // 时刻取自可以被调整的时钟：早于上一次时按间隔足够处理。
                let settled = |counted: u128| {
                    let since = down.checked_sub(counted);
                    since.is_none_or(|since| since >= DEBOUNCE.as_micros())
                };
                if self.counted.is_none_or(settled) {
                    self.counted = Some(event.at);
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    /// 已读出的字节中的下一个事件。不足一个事件时没有。
    fn event(&mut self) -> Option<Event> {
        let (first, _) = self.unread.split_first_chunk::<EVENT>()?;
        let event = Event::parse(first);
        self.unread.drain(..EVENT);
        event
    }

    /// 读取并处理事件，直到按键被按了一次（为真），或设备暂无事件（为假）。设备无法读取或已到结尾时出错。
    fn next(&mut self) -> io::Result<bool> {
        loop {
            while let Some(event) = self.event() {
                if self.pressed(&event) {
                    return Ok(true);
                }
            }
            if !self.watch.readable() {
                return Ok(false);
            }
            self.watch.attempt();
            let mut batch = [0; BATCH * EVENT];
            match self.source.read(&mut batch) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.unread.extend(batch.iter().take(count)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.watch.drained(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// 内核的 LED 类设备的一个目录。
struct Lamp {
    directory: PathBuf,
}

impl Lamp {
    /// 把 `content` 写入目录中已有的文件 `name`。
    fn put(&self, name: &str, content: &str) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(self.directory.join(name))?;
        file.write_all(content.as_bytes())
    }

    /// 使指示灯处于状态 `light`。
    fn show(&self, light: Light) -> io::Result<()> {
        match light {
            Light::Dark => {
                self.put("trigger", "none")?;
                self.put("brightness", "0")
            }
            Light::Steady => {
                let most = fs::read_to_string(self.directory.join("max_brightness"))?;
                self.put("trigger", "none")?;
                self.put("brightness", most.trim())
            }
            Light::Blinking => self.put("trigger", "timer"),
        }
    }
}

/// 面板的端口。取自反应器（`Reactor::panel`），起初既没有按键也没有指示灯。
pub struct Panel {
    hub: Rc<Hub>,
    keys: Option<Keys>,
    lamp: Option<Lamp>,
    /// 至此记下的各行故障。
    faults: Vec<String>,
}

impl Panel {
    pub(crate) fn new(hub: Rc<Hub>) -> Self {
        Panel {
            hub,
            keys: None,
            lamp: None,
            faults: Vec::new(),
        }
    }

    /// 按键取自 `device` 处的输入设备，键码是 `code`。无法打开时记下一行故障，没有按键。
    pub fn with_button(mut self, device: &Path, code: u16) -> Self {
        match File::open(device) {
            Ok(file) => self.with_keys(OwnedFd::from(file), code),
            Err(error) => {
                let device = device.display();
                self.faults
                    .push(format!("面板的按键无法打开（{device}）：{error}"));
                self
            }
        }
    }

    /// 按键取自已打开的输入设备 `device`，键码是 `code`：设备有事件时反应器的等待结束。
    /// 无法登记到等待中时记下一行故障，没有按键。
    pub fn with_keys(mut self, device: OwnedFd, code: u16) -> Self {
        let mut source = Receiver::from(device);
        let watched = source
            .set_nonblocking(true)
            .and_then(|()| self.hub.watch(&mut source, Interest::READABLE));
        match watched {
            Ok(watch) => {
                self.keys = Some(Keys {
                    source,
                    watch,
                    code,
                    unread: Vec::with_capacity(BATCH * EVENT),
                    down: None,
                    counted: None,
                });
            }
            Err(error) => self.faults.push(format!("面板的按键无法等待：{error}")),
        }
        self
    }

    /// 指示灯是 `directory` 处的 LED 类设备。先使它熄灭；无法设置时记下一行故障，没有指示灯。
    pub fn with_light(mut self, directory: &Path) -> Self {
        self.lamp = Some(Lamp {
            directory: directory.to_path_buf(),
        });
        self.light(Light::Dark);
        self
    }

    /// 至此记下的各行故障，按先后。每个部分至多记下一行：出了故障的部分不再使用。
    pub fn faults(&self) -> &[String] {
        &self.faults
    }

    /// 使指示灯处于状态 `light`。无法设置时记下一行故障，此后没有指示灯。
    fn light(&mut self, light: Light) {
        let Some(lamp) = &self.lamp else {
            return;
        };
        if let Err(error) = lamp.show(light) {
            let directory = lamp.directory.display();
            self.faults
                .push(format!("面板的指示灯无法设置（{directory}）：{error}"));
            self.lamp = None;
        }
    }
}

impl Port<panel::Panel> for Panel {
    fn request(&mut self, light: Light) {
        self.light(light);
    }

    fn poll(&mut self) -> Option<Pressed> {
        match self.keys.as_mut()?.next() {
            Ok(true) => Some(Pressed),
            Ok(false) => None,
            Err(error) => {
                self.faults.push(format!("面板的按键无法读取：{error}"));
                self.keys = None;
                None
            }
        }
    }

    fn pull(&mut self, _supply: &mut dyn Supply<core::convert::Infallible>) -> bool {
        false
    }
}
