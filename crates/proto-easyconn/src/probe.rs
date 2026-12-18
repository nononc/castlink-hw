//! 在邻居中找出等待邀请的车机：逐台试探邻居的邀请端口。
//!
//! 车机的无线服务就绪之后在所处的网络上公布一项服务（[`discovery`]），转接盒通常由此得知它的地址。
//! 公布与否取决于车机一侧的条件：车机连接的网络没有通往外界的路由时，它可能不公布。它等待邀请的端口
//! （[`invite::PORT`]）则一直在监听。本状态机因此以另一种途径查找车机：向邻居的边界询问此刻有哪些邻居，
//! 逐台连接其邀请端口，连接得以建立的即视为一台等待邀请的车机。连接建立之后随即关闭，不发送任何数据：
//! 车机对这样的连接不作处理。
//!
//! 下方左边是字节流，右边是邻居的边界；上方是查找服务的边界，与在多播 DNS 上查找的一方相同，
//! 二者可以合并使用（`box_types::Merged`）。
//!
//! - 被要求查找车机公布的服务（[`discovery::SERVICE`]）时开始，此前报告过的实例一并作废；
//!   被要求查找其他类型时停止。
//! - 查找期间每隔 [`ROUND`] 询问一次邻居，试探其中尚未报告、也不在试探之中的各个地址。
//!   正在试探的与已报告的地址合计至多 [`MOST_TRACKED`] 个；多出的邻居留待此后各轮，
//!   每一轮自上一轮停下之处继续，各个邻居因此轮流得到试探。
//! - 连接得以建立的地址报告一次（[`Notice::Found`]）：实例与主机的名称均为该地址的文字形式，
//!   端口为邀请端口，没有附加说明。此后不再试探该地址。
//! - 不报告实例已被撤回：使用者发现找到的车机已不在原处时，再次要求查找。

use alloc::collections::VecDeque;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::time::Duration;

use box_types::lookup::{Instance, Lookup, Notice, Request};
use box_types::neighbour::{self, Neighbours};
use box_types::stream::{self, ConnectRequest, Streams};
use box_types::{Both, Either, Input, InputOf, Instant, Machine, Output, OutputOf};

use crate::{discovery, invite};

/// 相邻两次询问邻居的间隔。
pub const ROUND: Duration = Duration::from_secs(3);
/// 正在试探的与已报告的地址合计至多的个数。
pub const MOST_TRACKED: usize = 32;

/// 下方的两道边界。
type Below = Both<Streams, Neighbours>;

/// 在邻居中找出等待邀请的车机的状态机。
#[derive(Default)]
pub struct Prober {
    outputs: VecDeque<OutputOf<Prober>>,
    /// 正在查找时，下一次询问邻居的时刻。
    next_round: Option<Instant>,
    /// 正在试探的各个地址，及各自的连接请求。
    probing: Vec<(ConnectRequest, Ipv4Addr)>,
    /// 已报告的各个地址。
    found: Vec<Ipv4Addr>,
    /// 最近一次开始试探的地址：下一轮自邻居中位于它之后的一个开始。
    last: Option<Ipv4Addr>,
    requests: u32,
}

impl Prober {
    pub fn new() -> Self {
        Self::default()
    }

    fn streams(&mut self, request: stream::Request) {
        self.outputs.push_back(Output::Below(Either::Left(request)));
    }

    /// 被要求查找：是车机公布的服务时自此刻开始，否则停止。此前报告过的实例一并作废。
    fn seek(&mut self, now: Instant, kind: &str) {
        self.found.clear();
        self.next_round = (kind == discovery::SERVICE).then_some(now);
    }

    /// 邻居已列出：试探其中尚未报告、也不在试探之中的各个地址，自上一轮停下之处开始。
    fn listed(&mut self, neighbours: &[Ipv4Addr]) {
        if self.next_round.is_none() {
            return;
        }
        let last = self.last;
        let resume = neighbours.iter().position(|address| Some(*address) == last);
        let start = resume.map_or(0, |index| index + 1);
        for address in neighbours.iter().cycle().skip(start).take(neighbours.len()) {
            if self.found.len() + self.probing.len() >= MOST_TRACKED {
                return;
            }
            let probing = self.probing.iter().any(|(_, probed)| probed == address);
            if probing || self.found.contains(address) {
                continue;
            }
            self.requests = self.requests.wrapping_add(1);
            let request = ConnectRequest(self.requests);
            let to = SocketAddr::new(IpAddr::V4(*address), invite::PORT);
            self.streams(stream::Request::Connect { request, to });
            self.probing.push((request, *address));
            self.last = Some(*address);
        }
    }

    /// 一次试探有了结果：该地址不再处于试探之中。不是本状态机发起的请求时没有地址。
    fn settle(&mut self, request: ConnectRequest) -> Option<Ipv4Addr> {
        let index = self
            .probing
            .iter()
            .position(|(asked, _)| *asked == request)?;
        Some(self.probing.swap_remove(index).1)
    }

    /// 邀请端口上的连接得以建立：随即关闭；仍在查找时报告该地址上有一台车机。
    fn connected(&mut self, request: ConnectRequest, conn: stream::ConnId) {
        self.streams(stream::Request::Close { conn });
        let Some(address) = self.settle(request) else {
            return;
        };
        if self.next_round.is_none() {
            return;
        }
        self.found.push(address);
        let name = address.to_string();
        let instance = Instance {
            host: name.clone(),
            name,
            address,
            port: invite::PORT,
            txt: Vec::new(),
        };
        self.outputs
            .push_back(Output::Above(Notice::Found(instance)));
    }
}

impl Machine for Prober {
    type Down = Below;
    type Up = Lookup;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(Request::Seek { kind }) => self.seek(now, &kind),
            Input::Below(Either::Right(neighbour::Notice::Listed(neighbours))) => {
                self.listed(&neighbours);
            }
            Input::Below(Either::Left(stream::Notice::Connected { request, conn })) => {
                self.connected(request, conn);
            }
            Input::Below(Either::Left(stream::Notice::ConnectFailed { request })) => {
                self.settle(request);
            }
            // 没有监听的端口，建立的连接随即关闭：其余的报告不会出现。
            Input::Below(Either::Left(_)) | Input::Tick => {}
        }
        if self.next_round.is_some_and(|at| at <= now) {
            self.next_round = Some(now + ROUND);
            let list = Either::Right(neighbour::Request::List);
            self.outputs.push_back(Output::Below(list));
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.next_round
    }

    fn check(&self) -> Result<(), alloc::string::String> {
        if self.found.len() + self.probing.len() > MOST_TRACKED {
            return Err("正在试探的与已报告的地址超过了上限".to_string());
        }
        let reported = |(_, address): &(ConnectRequest, Ipv4Addr)| self.found.contains(address);
        if self.probing.iter().any(reported) {
            return Err("已报告的地址仍在试探之中".to_string());
        }
        if self.next_round.is_none() && !self.found.is_empty() {
            return Err("没有在查找，却记有已报告的地址".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正在查找的一台，其状态经 `change` 改动之后自检的结果。
    fn broken(change: impl FnOnce(&mut Prober)) -> Result<(), alloc::string::String> {
        let mut prober = Prober::new();
        prober.next_round = Some(Instant::ORIGIN);
        assert_eq!(prober.check(), Ok(()));
        change(&mut prober);
        prober.check()
    }

    fn address(host: u8) -> Ipv4Addr {
        Ipv4Addr::new(192, 168, 4, host)
    }

    #[test]
    fn more_addresses_than_the_limit_do_not_pass() {
        let full = |prober: &mut Prober| {
            let hosts = 0..u8::try_from(MOST_TRACKED).expect("上限不超过一个字节");
            prober.found = hosts.map(address).collect();
        };
        assert_eq!(broken(full), Ok(()));
        assert_eq!(
            broken(|prober| {
                full(prober);
                prober.probing.push((ConnectRequest(1), address(200)));
            }),
            Err("正在试探的与已报告的地址超过了上限".to_string())
        );
    }

    #[test]
    fn an_address_both_reported_and_being_probed_does_not_pass() {
        assert_eq!(
            broken(|prober| {
                prober.found.push(address(2));
                prober.probing.push((ConnectRequest(1), address(3)));
            }),
            Ok(())
        );
        assert_eq!(
            broken(|prober| {
                prober.found.push(address(2));
                prober.probing.push((ConnectRequest(1), address(2)));
            }),
            Err("已报告的地址仍在试探之中".to_string())
        );
    }

    #[test]
    fn addresses_reported_while_not_seeking_do_not_pass() {
        assert_eq!(
            broken(|prober| {
                prober.next_round = None;
                prober.probing.push((ConnectRequest(1), address(2)));
            }),
            Ok(())
        );
        assert_eq!(
            broken(|prober| {
                prober.next_round = None;
                prober.found.push(address(2));
            }),
            Err("没有在查找，却记有已报告的地址".to_string())
        );
    }
}
