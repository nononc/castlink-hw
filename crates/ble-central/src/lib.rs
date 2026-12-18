//! 低功耗蓝牙中心一侧的端口：把 `attribute::Central` 边界接到一个蓝牙后端上。
//!
//! 边界与某一种蓝牙栈无关：恢复与时序的逻辑都在 [`Central`] 里，[`Backend`] 只做中心一侧的原始操作，
//! 把任何失败报成一次连接结束。换一种蓝牙栈（其他系统、其他守护进程）另写一个 [`Backend`] 即可，
//! 端口与边界不变。
//!
//! 为无人看管的设备而设：后端出任何差错（守护进程重启、总线断开、网卡拔出、操作超时）都由端口报成一次
//! `Disconnected(Lost)`，上层重新 `Connect` 即重连。端口不因外部的差错而 panic，不符合当前进展的事件一律忽略。

use std::collections::VecDeque;
use std::convert::Infallible;

use box_ports::Port;
use box_types::attribute::central::{Ending, Notice, Request};
use box_types::attribute::{self, Characteristic, Uuid};
use box_types::Supply;
use bytes::{Bytes, BytesMut};

/// 一个蓝牙后端上发生的事。各项与中心一侧边界的报告对应，另加一个涵盖各类失败的结束。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// 已与一台外设建立连接，连同所查找服务下的特征与单次写入的字节数上限。
    Connected {
        characteristics: Vec<Characteristic>,
        limit: usize,
    },
    /// 订阅通知已成功。
    Subscribed,
    /// 写入的一段已被外设接收。
    Written,
    /// 已订阅通知的特征推送了一段。
    Notified {
        characteristic: Uuid,
        value: BytesMut,
    },
    /// 连接结束：外设断开、信号丢失、某一步未成功，或后端自身出错。
    Ended(Ending),
}

/// 一个蓝牙后端：中心一侧的原始操作，以及已发生的事。
///
/// 实现者把任何失败（包括守护进程、总线、网卡的失效）都报成 [`Event::Ended`]，并在下一次 [`Backend::connect`]
/// 时重建所需的一切（重连守护进程、重新查找）；查找期间的失败自行重试，不报结束。
pub trait Backend {
    /// 查找并连接一台正在广播 `service` 的外设；未找到时持续查找，直到 [`Backend::disconnect`]。
    fn connect(&mut self, service: Uuid);
    /// 订阅一条特征的通知。
    fn subscribe(&mut self, characteristic: Uuid);
    /// 向一条特征写入一段。
    fn write(&mut self, characteristic: Uuid, value: Bytes);
    /// 断开，并停止查找。
    fn disconnect(&mut self);
    /// 取一件已发生的事；此刻没有时没有。
    fn poll(&mut self) -> Option<Event>;
}

/// 加入外设的进展。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// 没有在查找，也没有连接着。
    Idle,
    /// 正在查找并连接，尚未建立连接。
    Finding,
    /// 已连接。`writing` 表示有一次写入尚未得到回执。
    Connected { writing: bool },
}

/// 提供低功耗蓝牙中心一侧边界的端口，架在一个 [`Backend`] 之上。
///
/// - 要求连接时转为查找并交给后端；连接建立时报告已连接。订阅、写入只在连接期间交给后端。
/// - 结束（后端报 [`Event::Ended`]）时转回空闲并报告已断开；需要再次连接时上层重新要求连接。
/// - 查找期间的结束不作结果：后端在查找期间持续重试，不报结束。
/// - 要求断开之后，此前到达而尚未处理的结束不再报告。
pub struct Central<B> {
    backend: B,
    state: State,
    notices: VecDeque<Notice>,
}

impl<B: Backend> Central<B> {
    /// 架在后端 `backend` 之上。
    pub fn new(backend: B) -> Self {
        Central {
            backend,
            state: State::Idle,
            notices: VecDeque::new(),
        }
    }

    /// 处理后端的一件事：按当前的进展给出报告，不符合的一律忽略。
    fn observe(&mut self, event: Event) {
        match (self.state, event) {
            (
                State::Finding,
                Event::Connected {
                    characteristics,
                    limit,
                },
            ) => {
                self.state = State::Connected { writing: false };
                self.notices.push_back(Notice::Connected {
                    characteristics,
                    limit,
                });
            }
            (State::Connected { .. }, Event::Subscribed) => {
                self.notices.push_back(Notice::Subscribed);
            }
            (State::Connected { writing: true }, Event::Written) => {
                self.state = State::Connected { writing: false };
                self.notices.push_back(Notice::Written);
            }
            (
                State::Connected { .. },
                Event::Notified {
                    characteristic,
                    value,
                },
            ) => {
                self.notices.push_back(Notice::Notified {
                    characteristic,
                    value,
                });
            }
            // 连接过才报结束：查找期间后端持续重试、不报结束，空闲时的结束是要求断开之后迟到的。
            (State::Connected { .. }, Event::Ended(ending)) => {
                self.state = State::Idle;
                self.notices.push_back(Notice::Disconnected(ending));
            }
            _ => {}
        }
    }
}

impl<B: Backend> Port<attribute::Central> for Central<B> {
    fn request(&mut self, request: Request) {
        match request {
            Request::Connect { service } => {
                self.state = State::Finding;
                self.backend.connect(service);
            }
            Request::Subscribe { characteristic } => {
                if matches!(self.state, State::Connected { .. }) {
                    self.backend.subscribe(characteristic);
                }
            }
            Request::Write {
                characteristic,
                value,
            } => {
                if let State::Connected { writing: false } = self.state {
                    self.state = State::Connected { writing: true };
                    self.backend.write(characteristic, value);
                }
            }
            Request::Disconnect => {
                self.state = State::Idle;
                self.backend.disconnect();
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        // 向后端取事件，至得出一项报告为止：后端的事件多于上层所取时，余下的留在后端，不在本端口中积压。
        while self.notices.is_empty() {
            let event = self.backend.poll()?;
            self.observe(event);
        }
        self.notices.pop_front()
    }

    fn pull(&mut self, _supply: &mut dyn Supply<Infallible>) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 后端上一次操作的记录。
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Did {
        Connect(Uuid),
        Subscribe(Uuid),
        Write(Uuid, Bytes),
        Disconnect,
    }

    /// 一个供用例驱动的后端：记录收到的操作，按次序给出预置的事件。
    #[derive(Default)]
    struct Fake {
        did: Vec<Did>,
        events: VecDeque<Event>,
    }

    impl Fake {
        /// 预置一件此后被取走的事件。
        fn will(&mut self, event: Event) {
            self.events.push_back(event);
        }
    }

    impl Backend for Fake {
        fn connect(&mut self, service: Uuid) {
            self.did.push(Did::Connect(service));
        }
        fn subscribe(&mut self, characteristic: Uuid) {
            self.did.push(Did::Subscribe(characteristic));
        }
        fn write(&mut self, characteristic: Uuid, value: Bytes) {
            self.did.push(Did::Write(characteristic, value));
        }
        fn disconnect(&mut self) {
            self.did.push(Did::Disconnect);
        }
        fn poll(&mut self) -> Option<Event> {
            self.events.pop_front()
        }
    }

    const SERVICE: Uuid = Uuid(0x1234);
    const CHAR: Uuid = Uuid(0xABCD);

    fn characteristic() -> Characteristic {
        Characteristic {
            uuid: CHAR,
            notifies: true,
            writes: true,
        }
    }

    fn connected() -> Event {
        Event::Connected {
            characteristics: vec![characteristic()],
            limit: 180,
        }
    }

    /// 向端口发出一件后端事件，再取走报告。
    fn after(central: &mut Central<Fake>, event: Event) -> Option<Notice> {
        central.backend.will(event);
        central.poll()
    }

    /// 已要求连接、尚未建立连接的端口。
    fn finding() -> Central<Fake> {
        let mut central = Central::new(Fake::default());
        central.request(Request::Connect { service: SERVICE });
        assert_eq!(central.backend.did, [Did::Connect(SERVICE)]);
        assert_eq!(central.poll(), None);
        central
    }

    /// 已建立连接的端口。
    fn connected_central() -> Central<Fake> {
        let mut central = finding();
        assert_eq!(
            after(&mut central, connected()),
            Some(Notice::Connected {
                characteristics: vec![characteristic()],
                limit: 180,
            })
        );
        central
    }

    #[test]
    fn it_connects_subscribes_writes_and_passes_notifications_up() {
        let mut central = connected_central();

        central.request(Request::Subscribe {
            characteristic: CHAR,
        });
        assert_eq!(central.backend.did.last(), Some(&Did::Subscribe(CHAR)));
        assert_eq!(
            after(&mut central, Event::Subscribed),
            Some(Notice::Subscribed)
        );

        let value = Bytes::from_static(&[1, 2, 3]);
        central.request(Request::Write {
            characteristic: CHAR,
            value: value.clone(),
        });
        assert_eq!(central.backend.did.last(), Some(&Did::Write(CHAR, value)));
        assert_eq!(after(&mut central, Event::Written), Some(Notice::Written));

        let pushed = BytesMut::from(&[9, 8][..]);
        assert_eq!(
            after(
                &mut central,
                Event::Notified {
                    characteristic: CHAR,
                    value: pushed.clone(),
                }
            ),
            Some(Notice::Notified {
                characteristic: CHAR,
                value: pushed,
            })
        );
    }

    #[test]
    fn a_second_write_before_the_first_is_acknowledged_is_not_sent() {
        let mut central = connected_central();
        let first = Bytes::from_static(&[1]);
        central.request(Request::Write {
            characteristic: CHAR,
            value: first.clone(),
        });
        central.request(Request::Write {
            characteristic: CHAR,
            value: Bytes::from_static(&[2]),
        });
        // 只发出了第一次写入。
        assert_eq!(
            central.backend.did,
            [Did::Connect(SERVICE), Did::Write(CHAR, first)]
        );
        // 回执之后才能再次写入。
        assert_eq!(after(&mut central, Event::Written), Some(Notice::Written));
        let third = Bytes::from_static(&[3]);
        central.request(Request::Write {
            characteristic: CHAR,
            value: third.clone(),
        });
        assert_eq!(central.backend.did.last(), Some(&Did::Write(CHAR, third)));
    }

    #[test]
    fn subscribe_and_write_before_connecting_are_not_sent() {
        let mut central = finding();
        central.request(Request::Subscribe {
            characteristic: CHAR,
        });
        central.request(Request::Write {
            characteristic: CHAR,
            value: Bytes::from_static(&[1]),
        });
        // 查找期间不向后端发订阅或写入。
        assert_eq!(central.backend.did, [Did::Connect(SERVICE)]);
    }

    #[test]
    fn an_ended_after_connecting_reports_disconnected_and_a_new_connect_reconnects() {
        let mut central = connected_central();
        assert_eq!(
            after(&mut central, Event::Ended(Ending::Lost)),
            Some(Notice::Disconnected(Ending::Lost))
        );
        // 已空闲：重新要求连接即重连。
        central.request(Request::Connect { service: SERVICE });
        assert_eq!(central.backend.did.last(), Some(&Did::Connect(SERVICE)));
        assert!(matches!(
            after(&mut central, connected()),
            Some(Notice::Connected { .. })
        ));
    }

    #[test]
    fn a_peripheral_that_wants_pairing_reports_it() {
        let mut central = connected_central();
        assert_eq!(
            after(&mut central, Event::Ended(Ending::Unpaired)),
            Some(Notice::Disconnected(Ending::Unpaired))
        );
    }

    #[test]
    fn an_ended_while_only_finding_is_not_a_result() {
        let mut central = finding();
        // 查找期间后端持续重试、不报结束；即便报了，也不作结果。
        assert_eq!(after(&mut central, Event::Ended(Ending::Lost)), None);
        // 仍可建立连接。
        assert!(matches!(
            after(&mut central, connected()),
            Some(Notice::Connected { .. })
        ));
    }

    #[test]
    fn events_before_any_connect_are_ignored_and_do_not_panic() {
        let mut central = Central::new(Fake::default());
        for event in [
            connected(),
            Event::Subscribed,
            Event::Written,
            Event::Notified {
                characteristic: CHAR,
                value: BytesMut::from(&[0][..]),
            },
            Event::Ended(Ending::Lost),
        ] {
            assert_eq!(after(&mut central, event), None);
        }
    }

    #[test]
    fn after_a_requested_disconnect_a_late_ending_is_not_reported() {
        let mut central = connected_central();
        central.request(Request::Disconnect);
        assert_eq!(central.backend.did.last(), Some(&Did::Disconnect));
        // 断开之后迟到的结束不再报告。
        assert_eq!(after(&mut central, Event::Ended(Ending::Lost)), None);
        // 连接期间推送的通知迟到了也不再报告。
        assert_eq!(
            after(
                &mut central,
                Event::Notified {
                    characteristic: CHAR,
                    value: BytesMut::from(&[1][..]),
                }
            ),
            None
        );
    }

    #[test]
    fn a_stray_written_without_a_pending_write_is_ignored() {
        let mut central = connected_central();
        // 没有未回执的写入时，写入回执忽略。
        assert_eq!(after(&mut central, Event::Written), None);
    }

    #[test]
    fn events_are_taken_from_the_backend_one_report_at_a_time() {
        let mut central = connected_central();
        let pushed = |byte: u8| BytesMut::from(&[byte][..]);
        let notified = |byte: u8| Notice::Notified {
            characteristic: CHAR,
            value: pushed(byte),
        };
        // 一件不作报告的事件（没有进行中的写入时的回执），其后是两次通知。
        central.backend.will(Event::Written);
        for byte in [1, 2] {
            central.backend.will(Event::Notified {
                characteristic: CHAR,
                value: pushed(byte),
            });
        }
        assert_eq!(central.poll(), Some(notified(1)));
        // 第二次通知仍在后端，没有被取入端口。
        assert_eq!(central.backend.events.len(), 1);
        assert_eq!(central.poll(), Some(notified(2)));
        assert_eq!(central.poll(), None);
    }

    #[test]
    fn the_boundary_has_no_lanes_so_nothing_is_pulled() {
        let mut central = connected_central();
        let mut never = |lane: Infallible, _: usize, _: &mut box_types::Segments| match lane {};
        assert!(!central.pull(&mut never));
    }
}
