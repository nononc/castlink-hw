//! 仿真中的邻居表。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::Ipv4Addr;

use box_types::neighbour::{Neighbours, Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Nothing, Output, OutputOf};

/// 仿真中的邻居表：上方是邻居的边界，下方不需要任何边界。每次被询问时列出构造时给出的各个地址。
///
/// 表中的地址不必对应仿真中的节点：真实的邻居表同样留有已经离开网络的主机。
pub struct Roster {
    listed: Vec<Ipv4Addr>,
    outputs: VecDeque<OutputOf<Roster>>,
}

impl Roster {
    pub fn new(listed: impl IntoIterator<Item = Ipv4Addr>) -> Self {
        Roster {
            listed: listed.into_iter().collect(),
            outputs: VecDeque::new(),
        }
    }
}

impl Machine for Roster {
    type Down = Nothing;
    type Up = Neighbours;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        if let Input::Above(Request::List) = input {
            let listed = Notice::Listed(self.listed.clone());
            self.outputs.push_back(Output::Above(listed));
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use box_types::Strict;

    use super::*;

    #[test]
    fn each_time_it_is_asked_it_lists_the_addresses_it_was_given() {
        let addresses = [Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 9)];
        let mut roster = Strict::new(Roster::new(addresses));
        assert!(roster.poll_output(Instant::ORIGIN).is_none());

        for _ in 0..2 {
            roster.handle(Instant::ORIGIN, Input::Above(Request::List));
            let listed = Notice::Listed(addresses.to_vec());
            assert_eq!(
                roster.poll_output(Instant::ORIGIN),
                Some(Output::Above(listed))
            );
            assert!(roster.poll_output(Instant::ORIGIN).is_none());
        }

        // 唤醒不引出任何动作。
        roster.handle(Instant::ORIGIN, Input::Tick);
        assert!(roster.poll_output(Instant::ORIGIN).is_none());
    }
}
