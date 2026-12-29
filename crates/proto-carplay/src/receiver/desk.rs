//! 已建立的各条连接：控制端口上的各条连接，以及当前呼叫。

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::net::SocketAddr;

use box_types::stream::ConnId;
use box_types::{Instant, Segments};

use crate::control::Control;
use crate::pairing::Work;

use super::call::{Aftermath, Call, Greeting};
use super::{CONTROL, EVENTS, MOST_UNVERIFIED, SCREEN};

/// 一条控制连接。
pub(super) struct Link {
    pub(super) id: ConnId,
    /// 对端的地址。
    pub(super) from: SocketAddr,
    pub(super) control: Control,
    pub(super) outbox: Segments,
    /// 已提出、尚未交给运行环境的验证第 1 步的计算：来自该地址的手机此前接连来了就走，须待约定的时刻才开始。
    pub(super) held: Option<Box<Work>>,
}

/// 已建立的各条连接。
#[derive(Default)]
pub(super) struct Desk {
    /// 控制端口上的各条连接，按建立的先后排列，当前呼叫的控制连接也在其中。
    pub(super) links: Vec<Link>,
    pub(super) call: Option<Call>,
}

impl Desk {
    pub(super) fn link_mut(&mut self, conn: ConnId) -> Option<&mut Link> {
        self.links.iter_mut().find(|link| link.id == conn)
    }

    /// `conn` 是否为当前呼叫的控制连接。
    pub(super) fn is_call(&self, conn: ConnId) -> bool {
        self.call.as_ref().is_some_and(|call| call.control == conn)
    }

    /// 当前已建立的所有连接。
    fn conns(&self) -> impl Iterator<Item = ConnId> + '_ {
        let links = self.links.iter().map(|link| link.id);
        links.chain(self.call.iter().flat_map(Call::streams))
    }

    /// 是否有一条连接被记录了两次。判断时不分配内存：驱动在每次调用之后核对一次。
    pub(super) fn doubled(&self) -> bool {
        let later = |index: usize| self.conns().skip(index + 1);
        let mut conns = self.conns().enumerate();
        conns.any(|(index, one)| later(index).any(|other| other == one))
    }

    /// 未通过验证的控制连接。
    pub(super) fn unverified(&self) -> impl Iterator<Item = ConnId> + '_ {
        let links = self.links.iter().map(|link| link.id);
        links.filter(|conn| !self.is_call(*conn))
    }

    /// 把一条新建立的连接归入相应的位置，给出因此需要关闭的连接：被它取代的连接，或它本身。
    /// 事件端口与画面端口上的连接不是来自当前呼叫的手机的地址时，关闭的是它本身。
    pub(super) fn admit(
        &mut self,
        port: u16,
        conn: ConnId,
        from: SocketAddr,
        now: Instant,
        greeting: Greeting,
    ) -> Option<ConnId> {
        if port == CONTROL {
            self.links.push(Link {
                id: conn,
                from,
                control: Control::new(),
                outbox: Segments::new(),
                held: None,
            });
            let crowded = self.unverified().count() > MOST_UNVERIFIED;
            let oldest = self.unverified().next().filter(|_| crowded);
            self.links.retain(|link| Some(link.id) != oldest);
            return oldest;
        }
        match (port, &mut self.call) {
            // 事件连接与画面连接上没有验证：只有来自当前呼叫的控制连接对端地址的连接归入该呼叫。
            (_, Some(call)) if call.address().ip() != from.ip() => Some(conn),
            (EVENTS, Some(call)) => call.attach_events(conn, greeting),
            (SCREEN, Some(call)) => call.attach_viewing(conn, now),
            _ => Some(conn),
        }
    }

    /// 移除已断开的连接。
    pub(super) fn forget(&mut self, conn: ConnId) {
        self.links.retain(|link| link.id != conn);
        let Some(call) = &mut self.call else {
            return;
        };
        if call
            .events
            .as_ref()
            .is_some_and(|channel| channel.id == conn)
        {
            call.detach_events();
        }
        if call.viewing().is_some_and(|viewing| viewing.id == conn) {
            call.detach_viewing();
        }
    }

    /// 当前呼叫到此结束：移除该呼叫及其名下的连接，给出其中仍未断开的连接，以及需要向上层报告的内容。
    pub(super) fn leave(&mut self) -> Aftermath {
        let Some(call) = self.call.take() else {
            return Aftermath::default();
        };
        let before = self.links.len();
        self.links.retain(|link| link.id != call.control);
        let control = (self.links.len() < before).then_some(call.control);
        Aftermath {
            closing: control.into_iter().chain(call.streams()).collect(),
            said: call.farewell(),
        }
    }
}
