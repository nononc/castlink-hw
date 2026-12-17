use std::collections::VecDeque;
use std::convert::Infallible;

use box_types::stream::{ConnId, Notice, Request, Streams};
use box_types::usb::{self, Function, ToHost};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Segments, Supply};

/// 把仿真中的一条连接作为一条 USB 线缆的设备一端。
///
/// 它在一个端口上等待「主机」接入：连接建立相当于主机配置了功能，断开相当于线缆被拔出，连接上的字节即为两个管道中的字节。
/// 链路的拆块、停滞、复位因此对应 USB 上的短读、主机不读取、拔线。已有主机接入时，再建立的连接被拒绝。
/// 上层要求从总线上断开并重新连接时，它关闭该连接，等待主机重新接入。
///
/// 发往主机的数据按传输取得：上一次传输全部写入连接之后，才向上层拉取下一次传输，预算为 [`TRANSFER`]，
/// 与连接此刻可以写入多少无关；取得的传输随后按连接的窗口逐步写出。设备控制器同样如此：一次传输整个交给它，
/// 再由总线按自身的速度送出。传输的边界不被保留：主机一侧按内容中的长度自行分包。
pub struct Cable {
    outputs: VecDeque<OutputOf<Cable>>,
    host: Option<ConnId>,
    /// 已向上层取得、尚未全部写入连接的一次传输。
    transfer: Segments,
}

/// 向上层拉取一次传输时的预算。
pub const TRANSFER: usize = 16 * 1024;

impl Cable {
    /// `port` 是等待主机接入的端口。
    pub fn new(port: u16) -> Self {
        Cable {
            outputs: VecDeque::from([Output::Below(Request::Listen { port })]),
            host: None,
            transfer: Segments::new(),
        }
    }
}

impl Machine for Cable {
    type Down = Streams;
    type Up = Function;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Below(Notice::Accepted { conn, .. }) if self.host.is_some() => {
                Output::Below(Request::Close { conn })
            }
            Input::Below(Notice::Accepted { conn, .. }) => {
                self.host = Some(conn);
                Output::Above(usb::Notice::Enabled)
            }
            Input::Below(Notice::Data { conn, bytes }) if self.host == Some(conn) => {
                Output::Above(usb::Notice::Received(bytes))
            }
            Input::Below(Notice::Closed { conn }) if self.host == Some(conn) => {
                self.host = None;
                // 尚未写出的部分随线缆的拔出作废。
                self.transfer.clear();
                Output::Above(usb::Notice::Disabled)
            }
            Input::Above(usb::Request::Reconnect) => match self.host.take() {
                Some(conn) => {
                    self.transfer.clear();
                    self.outputs
                        .push_back(Output::Below(Request::Close { conn }));
                    Output::Above(usb::Notice::Disabled)
                }
                None => return,
            },
            Input::Below(_) | Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn poll_transmit(
        &mut self,
        _now: Instant,
        lane: ConnId,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<ToHost>,
    ) {
        if self.host != Some(lane) {
            return;
        }
        if self.transfer.is_empty() {
            above.pull(ToHost, TRANSFER, &mut self.transfer);
        }
        self.transfer.transfer(budget, out);
    }
}
