//! 各组用例共用的工具：由用例扮演的总线一端。
#![allow(dead_code)]

use std::io::{ErrorKind, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};

use zbus::message::{Message, PrimaryHeader};
use zbus::DynamicType;

/// 总线在认证通过时给出的标识。
pub const GUID: &str = "0123456789abcdef0123456789abcdef";

/// 总线一端。
pub struct Bus(pub UnixStream);

/// 以 `socket` 为总线一端。客户端没有发出预期的字节时，读取在时限之后失败，而不是一直等待。
pub fn bus(socket: UnixStream) -> Bus {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("可以设置时限");
    Bus(socket)
}

impl Bus {
    /// 客户端接下来发出的字节正是 `expected`。
    pub fn hears(&mut self, expected: &[u8]) {
        let mut heard = vec![0; expected.len()];
        self.0
            .read_exact(&mut heard)
            .expect("客户端应当已经发出这些字节");
        assert_eq!(
            String::from_utf8_lossy(&heard),
            String::from_utf8_lossy(expected)
        );
    }

    /// 客户端此刻没有发出字节。客户端已关闭连接时同样没有。
    pub fn hears_nothing(&mut self) {
        self.0.set_nonblocking(true).expect("可以改为不阻塞");
        let outcome = self.0.read(&mut [0; 1]);
        self.0.set_nonblocking(false).expect("可以改回阻塞");
        match outcome {
            Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock),
            Ok(0) => {}
            Ok(len) => panic!("客户端不应发出字节，却读到 {len} 个"),
        }
    }

    /// 客户端是否已关闭连接。此前发出而尚未读取的字节略过。
    pub fn closed(&mut self) -> bool {
        self.0.set_nonblocking(true).expect("可以改为不阻塞");
        let mut scratch = [0; 4096];
        let closed = loop {
            match self.0.read(&mut scratch) {
                Ok(0) => break true,
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break false,
                Err(error) => panic!("读取出错：{error}"),
            }
        };
        self.0.set_nonblocking(false).expect("可以改回阻塞");
        closed
    }

    /// 客户端接下来发出的一条消息。
    pub fn receives(&mut self) -> Message {
        let mut bytes = vec![0; 16];
        self.0
            .read_exact(&mut bytes)
            .expect("客户端应当已经发出一条消息");
        let (_, len) = PrimaryHeader::parse_with_len(&bytes).expect("消息的开头合乎格式");
        bytes.resize(len, 0);
        self.0
            .read_exact(&mut bytes[16..])
            .expect("消息应当已经发全");
        Message::from_parts(bytes, &mut Vec::new()).expect("消息合乎格式")
    }

    /// 向客户端发出这些字节。
    pub fn says(&mut self, bytes: &[u8]) {
        self.0.write_all(bytes).expect("可以写入");
    }

    /// 向客户端发出一条消息。
    pub fn sends(&mut self, message: &Message) {
        self.says(message.data().bytes());
    }

    /// 向客户端发出这些字节，并随之送出这些文件描述符。
    pub fn passes(&mut self, bytes: &[u8], fds: &[BorrowedFd<'_>]) {
        let mut space = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(16))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
        let slices = [IoSlice::new(bytes)];
        let sent = sendmsg(&self.0, &slices, &mut control, SendFlags::empty());
        assert_eq!(sent.expect("可以写入"), bytes.len());
    }

    /// 调用客户端在 `path` 处的对象的方法，内容为 `body`；其中的文件描述符随消息送出。给出该调用。
    pub fn calls<B>(&mut self, path: &str, interface: &str, member: &str, body: &B) -> Message
    where
        B: serde::Serialize + DynamicType,
    {
        let call = Message::method_call(path, member)
            .interface(interface)
            .sender(":1.3")
            .build(body)
            .expect("可以构造调用");
        let fds: Vec<BorrowedFd<'_>> = call.data().fds().iter().map(|fd| fd.as_fd()).collect();
        if fds.is_empty() {
            self.sends(&call);
        } else {
            self.passes(call.data().bytes(), &fds);
        }
        call
    }

    /// 应答 `call`，内容为 `body`。
    pub fn returns<B>(&mut self, call: &Message, body: &B)
    where
        B: serde::Serialize + DynamicType,
    {
        let reply = Message::method_return(&call.header())
            .build(body)
            .expect("可以构造应答");
        self.sends(&reply);
    }

    /// 以名为 `name` 的出错应答答复 `call`，说明为 `text`。
    pub fn refuses(&mut self, call: &Message, name: &str, text: &str) {
        let reply = Message::error(&call.header(), name)
            .build(&text)
            .expect("可以构造出错应答");
        self.sends(&reply);
    }

    /// 发出一条信号。
    pub fn emits<B>(&mut self, path: &str, interface: &str, member: &str, body: &B)
    where
        B: serde::Serialize + DynamicType,
    {
        let signal = Message::signal(path, interface, member)
            .build(body)
            .expect("可以构造信号");
        self.sends(&signal);
    }

    /// 总线转来一条信号，发出它的一方在总线上的名称是 `sender`。
    pub fn emits_from<B>(
        &mut self,
        sender: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: &B,
    ) where
        B: serde::Serialize + DynamicType,
    {
        let signal = Message::signal(path, interface, member).sender(sender);
        let signal = signal.build(body).expect("可以构造信号");
        self.sends(&signal);
    }

    /// 总线告知名称 `name` 的持有者由 `old` 变为 `new`；`sender` 是发出该信号的一方，总线自身是
    /// `org.freedesktop.DBus`。
    pub fn renames(&mut self, sender: &str, name: &str, old: &str, new: &str) {
        let (path, interface) = ("/org/freedesktop/DBus", "org.freedesktop.DBus");
        self.emits_from(
            sender,
            path,
            interface,
            "NameOwnerChanged",
            &(name, old, new),
        );
    }
}

/// 消息的路径、接口与方法（或信号）名。
pub fn target(message: &Message) -> (String, String, String) {
    let header = message.header();
    let text = |part: Option<String>| part.unwrap_or_default();
    (
        text(header.path().map(|path| path.to_string())),
        text(header.interface().map(|name| name.to_string())),
        text(header.member().map(|name| name.to_string())),
    )
}
