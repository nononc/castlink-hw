//! 一个最小的 D-Bus 客户端：消息的编解码与握手命令取自 zbus，套接字的读写由本模块进行。
//!
//! 只实现所需的部分：凭套接字上对端的凭据认证，向总线报到，发出方法调用，取回应答与信号；
//! 应答总线转来的方法调用；经商定之后接收随消息送来的文件描述符（[`Dbus::accepting_fds`]）。
//! 套接字自始至终不阻塞：连接之后，认证与报到随 [`Dbus::recv`] 逐步完成，其间发出的调用留待报到时一并送出。
//! 本模块不读取时钟：总线不应答时没有消息，时限由使用方掌握。
//!
//! 任何一步出错之后该连接不再可用，使用方丢弃它并重新连接。总线不再读取、以致无法写入套接字时，同样按出错处理。

use std::io::{self, ErrorKind, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::num::NonZeroU32;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream as Connected;
use std::path::Path;

use mio::net::UnixStream;
use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
use zbus::connection::handshake::{AuthMechanism, Command};
use zbus::message::{Message, PrimaryHeader, Type};
use zbus::zvariant::DynamicType;

/// 接受的消息长度上限，以字节计。
///
/// 规范允许的上限为 128 MiB，远超所需；声明的长度超过本上限的消息按出错处理，
/// 本机占用的内存因此不由对端声明的长度决定。
pub const LIMIT: usize = 1 << 20;

/// 握手期间一行应答的长度上限，以字节计。
pub const LINE: usize = 1024;
/// 消息开头的这些字节给出整条消息的长度。
const PRIMARY: usize = 16;
/// 一次读入的字节数上限。
const CHUNK: usize = 4096;
/// 已到达而尚未归入消息的文件描述符的个数上限。
///
/// 所需的调用每条至多带一个；超出本上限时按出错处理，本机打开的文件描述符的个数因此不由对端决定。
pub const MOST_FDS: usize = 4;

/// 总线自身的名称，也是它的接口名。
const BUS: &str = "org.freedesktop.DBus";
/// 总线自身的对象路径。
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// 连接所处的阶段。
#[derive(Clone, Copy)]
enum Stage {
    /// 认证尚未通过：往来的是握手的文本行。
    Authenticating,
    /// 认证已通过，已要求传递文件描述符，总线尚未答复。
    Negotiating,
    /// 认证已通过并已报到；报到的调用为该序号，其应答尚未到达。
    Reporting(NonZeroU32),
    /// 报到已得到应答。
    Ready,
}

/// 一条 D-Bus 连接。
pub struct Dbus {
    socket: UnixStream,
    stage: Stage,
    /// 已读入而尚未处理的字节：至多一行未收全的握手应答，或一条未收全的消息，另加一次读入的量。
    inbox: Vec<u8>,
    /// 认证通过之前发出的调用，留待报到时送出。
    held: Vec<u8>,
    /// 认证通过之后要求总线同意传递文件描述符。
    wants_fds: bool,
    /// 已随字节到达而尚未归入消息的文件描述符，按到达的先后。
    fds: Vec<OwnedFd>,
    /// 下一条调用的序号。
    next_serial: NonZeroU32,
}

impl Dbus {
    /// 连接到 `path` 处的总线并开始认证。不阻塞：总线无法立即接受连接时出错。
    pub fn connect(path: &Path) -> io::Result<Self> {
        Self::start(UnixStream::connect(path)?)
    }

    /// 在一条已经连接的套接字上开始认证。
    pub fn over(socket: Connected) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        Self::start(UnixStream::from_std(socket))
    }

    /// 开始认证：一个空字节在前，然后以 `EXTERNAL` 机制认证而不报身份，由总线取套接字上对端的凭据。
    fn start(socket: UnixStream) -> io::Result<Self> {
        let mut dbus = Dbus {
            socket,
            stage: Stage::Authenticating,
            inbox: Vec::new(),
            held: Vec::new(),
            wants_fds: false,
            fds: Vec::new(),
            next_serial: NonZeroU32::MIN,
        };
        let auth = Command::Auth(Some(AuthMechanism::External), None);
        dbus.write(format!("\0{auth}\r\n").as_bytes())?;
        Ok(dbus)
    }

    /// 认证通过之后要求总线同意传递文件描述符。须在认证通过之前、即第一次调用 [`Dbus::recv`] 之前设定。
    ///
    /// 总线不同意时同样报到，此后带有文件描述符的消息不会到达。
    pub fn accepting_fds(mut self) -> Self {
        self.wants_fds = true;
        self
    }

    /// 应答总线转来的一条方法调用。
    pub fn reply<A>(&mut self, call: &Message, body: &A) -> io::Result<()>
    where
        A: serde::Serialize + DynamicType,
    {
        let serial = self.serial();
        let reply = Message::method_return(&call.header()).serial(serial);
        let reply = reply.build(body).map_err(as_io)?;
        self.write(reply.data().bytes())
    }

    /// 以出错应答总线转来的一条方法调用：`name` 是错误的名称，`text` 是给人看的说明。
    pub fn refuse(&mut self, call: &Message, name: &str, text: &str) -> io::Result<()> {
        let serial = self.serial();
        let refusal = Message::error(&call.header(), name).serial(serial);
        let refusal = refusal.build(&text).map_err(as_io)?;
        self.write(refusal.data().bytes())
    }

    /// 发出一条方法调用，返回它的序号；应答的 `reply_serial` 与之相同。
    ///
    /// 认证通过之前发出的调用留待报到时送出，次序不变。
    pub fn call<A>(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: &A,
    ) -> io::Result<NonZeroU32>
    where
        A: serde::Serialize + DynamicType,
    {
        let message = self.message(destination, path, interface, member, body)?;
        let bytes = message.data().bytes();
        match self.stage {
            Stage::Authenticating | Stage::Negotiating => self.held.extend_from_slice(bytes),
            Stage::Reporting(_) | Stage::Ready => self.write(bytes)?,
        }
        Ok(message.primary_header().serial_num())
    }

    /// 取下一条已到达的消息；此刻没有时没有。认证与报到在其中逐步完成，报到的应答不交给使用方。
    ///
    /// 套接字有动静之后，使用方须反复调用，直到没有消息为止。只在没有整条的消息可交时才读入，
    /// 使用方尚未取走消息时，其后的字节留在套接字中，由对端等待。
    pub fn recv(&mut self) -> io::Result<Option<Message>> {
        loop {
            if let Some(message) = self.advance()? {
                return Ok(Some(message));
            }
            if !self.read()? {
                return Ok(None);
            }
        }
    }

    /// 处理已读入的字节中完整的部分：有一条应交给使用方的消息时返回该消息，余下的字节不足一行或不足一条时没有。
    fn advance(&mut self) -> io::Result<Option<Message>> {
        loop {
            match self.stage {
                Stage::Authenticating => {
                    let Some(command) = self.line()? else {
                        return Ok(None);
                    };
                    match command {
                        // 总线要求给出身份：答以空的数据，即以套接字上的凭据为准。
                        Command::Data(_) => self.command(&Command::Data(None))?,
                        Command::Ok(_) if self.wants_fds => {
                            self.command(&Command::NegotiateUnixFD)?;
                            self.stage = Stage::Negotiating;
                        }
                        Command::Ok(_) => self.report()?,
                        other => return Err(io::Error::other(format!("总线拒绝认证：{other}"))),
                    }
                }
                Stage::Negotiating => {
                    let Some(command) = self.line()? else {
                        return Ok(None);
                    };
                    match command {
                        // 总线不同意时答以出错：同样报到。
                        Command::AgreeUnixFD | Command::Error(_) => self.report()?,
                        other => {
                            return Err(io::Error::other(format!("总线的答复不合握手：{other}")))
                        }
                    }
                }
                Stage::Reporting(serial) => {
                    let Some(message) = self.frame()? else {
                        return Ok(None);
                    };
                    if message.header().reply_serial() != Some(serial) {
                        return Ok(Some(message));
                    }
                    if message.message_type() == Type::Error {
                        return Err(io::Error::other("总线拒绝报到"));
                    }
                    self.stage = Stage::Ready;
                }
                Stage::Ready => return self.frame(),
            }
        }
    }

    /// 认证已通过：结束握手，向总线报到，然后送出此前留下的调用。
    fn report(&mut self) -> io::Result<()> {
        self.command(&Command::Begin)?;
        let hello = self.message(BUS, BUS_PATH, BUS, "Hello", &())?;
        self.write(hello.data().bytes())?;
        self.stage = Stage::Reporting(hello.primary_header().serial_num());
        let held = std::mem::take(&mut self.held);
        self.write(&held)
    }

    /// 构造一条方法调用，序号由本连接给出。
    fn message<A>(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: &A,
    ) -> io::Result<Message>
    where
        A: serde::Serialize + DynamicType,
    {
        let serial = self.serial();
        Message::method_call(path, member)
            .destination(destination)
            .interface(interface)
            .serial(serial)
            .build(body)
            .map_err(as_io)
    }

    /// 下一条发出的消息的序号。
    fn serial(&mut self) -> NonZeroU32 {
        let serial = self.next_serial;
        self.next_serial = serial.checked_add(1).unwrap_or(NonZeroU32::MIN);
        serial
    }

    /// 取出已读入的字节中下一行握手应答；尚未收全时没有。
    fn line(&mut self) -> io::Result<Option<Command>> {
        let Some(end) = self.inbox.windows(2).position(|pair| pair == b"\r\n") else {
            if self.inbox.len() > LINE {
                return Err(io::Error::other("握手应答过长"));
            }
            return Ok(None);
        };
        let line: Vec<u8> = self.inbox.drain(..end + 2).collect();
        let text = std::str::from_utf8(&line[..end]).map_err(as_io)?;
        text.parse().map(Some).map_err(as_io)
    }

    /// 取出已读入的字节中下一条消息；尚未收全时没有。
    fn frame(&mut self) -> io::Result<Option<Message>> {
        let Some(primary) = self.inbox.get(..PRIMARY) else {
            return Ok(None);
        };
        let (_, len) = PrimaryHeader::parse_with_len(primary).map_err(as_io)?;
        if len > LIMIT {
            return Err(io::Error::other("消息过长"));
        }
        if self.inbox.len() < len {
            return Ok(None);
        }
        // 消息的头中写有它带来的文件描述符的个数：自已到达的之中依次取出，不足时出错。
        let bytes: Vec<u8> = self.inbox.drain(..len).collect();
        Message::from_parts(bytes, &mut self.fds)
            .map(Some)
            .map_err(as_io)
    }

    /// 自套接字读入一次，随字节送来的文件描述符一并收下。读入了字节时为真，此刻没有可读的时为假；
    /// 总线关闭连接按出错处理。
    fn read(&mut self) -> io::Result<bool> {
        let mut chunk = [0u8; CHUNK];
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MOST_FDS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut slices = [IoSliceMut::new(&mut chunk)];
        let flags = RecvFlags::CMSG_CLOEXEC;
        let received = match recvmsg(&self.socket, &mut slices, &mut control, flags) {
            Ok(received) => received,
            Err(error) => {
                return match io::Error::from(error) {
                    error if error.kind() == ErrorKind::WouldBlock => Ok(false),
                    // 被信号打断：再读一次。
                    error if error.kind() == ErrorKind::Interrupted => Ok(true),
                    error => Err(error),
                };
            }
        };
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = message {
                self.fds.extend(fds);
            }
        }
        // 一次送来的多于所能收下的，其余的已被内核丢弃：其后的消息与文件描述符不再对应。
        if received.flags.contains(ReturnFlags::CTRUNC) || self.fds.len() > MOST_FDS {
            return Err(io::Error::other("总线送来的文件描述符过多"));
        }
        if received.bytes == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "总线关闭了连接"));
        }
        self.inbox.extend_from_slice(&chunk[..received.bytes]);
        Ok(true)
    }

    /// 发出一条握手命令。
    fn command(&mut self, command: &Command) -> io::Result<()> {
        self.write(format!("{command}\r\n").as_bytes())
    }

    /// 写入套接字。无法全部写入（总线不再读取）时出错。
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.socket.write_all(bytes)
    }
}

/// 这条连接的套接字，供使用方登记到对套接字的等待中。
impl AsFd for Dbus {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

/// 把 zbus 的错误转成 I/O 错误。
fn as_io<E: std::fmt::Display>(error: E) -> io::Error {
    io::Error::other(error.to_string())
}
