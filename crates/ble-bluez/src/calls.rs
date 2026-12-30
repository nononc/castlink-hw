//! 各个端口与总线往来时共用的部分：已发出而尚未得到应答的调用，对总线转来的调用的应答，
//! 以及总线告知的名称更替。

use std::num::NonZeroU32;

use zbus::message::Message;
use zbus::DynamicType;

use crate::dbus::Dbus;

/// 总线自身的名称，也是它的接口名。
pub(crate) const BUS: &str = "org.freedesktop.DBus";

/// 一条调用的去处：目的地、对象路径、接口与方法。
pub(crate) type Target<'a> = (&'a str, &'a str, &'a str, &'a str);

/// 一条尚未得到应答的调用。
struct Call<R, T> {
    serial: NonZeroU32,
    role: R,
    /// 至迟此刻须有应答。
    deadline: T,
}

/// 已发出而尚未得到应答的各条调用；`R` 说明每条调用的应答的用途，`T` 是时刻。
pub(crate) struct Calls<R, T>(Vec<Call<R, T>>);

impl<R, T: Copy + Ord> Calls<R, T> {
    pub(crate) fn new() -> Self {
        Calls(Vec::new())
    }

    /// 经 `bus` 向 `target` 发出一条调用并记下它：应答的用途是 `role`，至迟在 `deadline` 须有应答。
    /// 没有与总线的连接时不发出；无法发出时放弃该连接。
    pub(crate) fn send<A>(
        &mut self,
        bus: &mut Option<Dbus>,
        target: Target<'_>,
        body: &A,
        role: R,
        deadline: T,
    ) where
        A: serde::Serialize + DynamicType,
    {
        let Some(connected) = bus.as_mut() else {
            return;
        };
        let (destination, path, interface, member) = target;
        match connected.call(destination, path, interface, member, body) {
            Ok(serial) => self.0.push(Call {
                serial,
                role,
                deadline,
            }),
            Err(_) => *bus = None,
        }
    }

    /// `reply` 所应答的调用的用途；该调用随即不再等待。它不是记下的任何一条调用的应答时没有。
    pub(crate) fn answered(&mut self, reply: &Message) -> Option<R> {
        let serial = reply.header().reply_serial()?;
        let index = self.0.iter().position(|call| call.serial == serial)?;
        Some(self.0.swap_remove(index).role)
    }

    /// 到 `now` 已过时限的一条调用的用途；该调用随即不再等待。
    pub(crate) fn overdue(&mut self, now: T) -> Option<R> {
        let index = self.0.iter().position(|call| call.deadline <= now)?;
        Some(self.0.swap_remove(index).role)
    }

    /// 各条调用的时限之中最早的。
    pub(crate) fn earliest(&self) -> Option<T> {
        self.0.iter().map(|call| call.deadline).min()
    }

    /// 是否有用途合于 `wanted` 的调用尚未得到应答。
    pub(crate) fn awaiting(&self, wanted: impl Fn(&R) -> bool) -> bool {
        self.0.iter().any(|call| wanted(&call.role))
    }

    /// 不再等待任何一条调用：此后到达的应答不被认出。
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// 应答总线转来的一条调用：`outcome` 是出错应答的名称时以它拒绝。无法发出时放弃与总线的连接。
pub(crate) fn respond(bus: &mut Option<Dbus>, call: &Message, outcome: Result<(), &str>) {
    let Some(connected) = bus.as_mut() else {
        return;
    };
    let sent = match outcome {
        Ok(()) => connected.reply(call, &()),
        Err(name) => connected.refuse(call, name, "refused"),
    };
    if sent.is_err() {
        *bus = None;
    }
}

/// `signal` 是总线自身发出的名称更替时，其中的名称、原先的持有者与新的持有者。
/// 其他来源发出的同名信号不在此列：名称的更替只由总线告知。
pub(crate) fn renamed(signal: &Message) -> Option<(String, String, String)> {
    let header = signal.header();
    let named = header
        .member()
        .is_some_and(|name| name.as_str() == "NameOwnerChanged");
    let genuine = header.sender().is_some_and(|name| name.as_str() == BUS);
    let changed = signal.body().deserialize::<(String, String, String)>();
    changed.ok().filter(|_| named && genuine)
}
