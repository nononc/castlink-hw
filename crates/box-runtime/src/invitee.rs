//! 受邀的手机：一部虚拟手机，在配件通道上得到邀请之后才向转接盒发起连接。用于不需要真实手机的联调与仿真。
//!
//! 下方左边是配件通道上的虚拟手机的命令与事件，右边是各协议的虚拟手机共用的命令与事件（见 `box_model::peer`）；
//! 上方是后者。
//!
//! - 构造之后即要求在配件通道上连接配件；该连接断开或无法建立时，[`REDIAL`] 之后重新连接。
//! - 上层要求接入时，等到配件发出邀请才转达。一次邀请只用于一次接入；配件通道断开时，尚未使用的邀请作废。
//!   上层要求告别时，尚未转达的接入要求一并取消。
//! - 其余命令，以及虚拟手机观察到的每一件事，原样通过。配件通道上的其余事件不向上传递；
//!   配件至今发出的各次邀请可以经 [`Invitee::invitations`] 查看。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use box_model::peer::{PhoneCommand, PhoneEvent};
use box_types::{Both, Control, Either, Input, InputOf, Instant, Machine, Output, OutputOf};
use link_iap2::phone::{Command, Event, Invited};

/// 配件通道上的连接断开或无法建立之后，重新连接之前等待的时间。
pub const REDIAL: Duration = Duration::from_secs(1);

/// 受邀的手机的状态机。
pub struct Invitee {
    outputs: VecDeque<OutputOf<Invitee>>,
    /// 上层已要求接入，尚未转达。
    wanted: bool,
    /// 有一次尚未用于接入的邀请。
    invited: bool,
    invitations: Vec<Invited>,
    /// 到该时刻在配件通道上重新连接。
    redial: Option<Instant>,
}

impl Invitee {
    pub fn new() -> Self {
        Invitee {
            outputs: VecDeque::from([Output::Below(Either::Left(Command::Dial))]),
            wanted: false,
            invited: false,
            invitations: Vec::new(),
            redial: None,
        }
    }

    /// 配件至今发出的各次邀请，先发出的在前。
    pub fn invitations(&self) -> &[Invited] {
        &self.invitations
    }

    /// 上层要求接入且有尚未使用的邀请时，转达接入的要求。
    fn join(&mut self) {
        if self.wanted && self.invited {
            (self.wanted, self.invited) = (false, false);
            self.tell(PhoneCommand::Join);
        }
    }

    fn tell(&mut self, command: PhoneCommand) {
        self.outputs
            .push_back(Output::Below(Either::Right(command)));
    }

    /// 配件通道上的一件事。
    fn channel(&mut self, now: Instant, event: Event) {
        match event {
            Event::Invited(invitation) => {
                self.invitations.push(invitation);
                self.invited = true;
                self.join();
            }
            Event::Closed | Event::Unreachable => {
                self.invited = false;
                self.redial = Some(now + REDIAL);
            }
            Event::Linked | Event::Certificate(_) | Event::Verified(_) | Event::Named(_) => {}
        }
    }
}

impl Default for Invitee {
    fn default() -> Self {
        Invitee::new()
    }
}

impl Machine for Invitee {
    type Down = Both<Control<Command, Event>, Control<PhoneCommand, PhoneEvent>>;
    type Up = Control<PhoneCommand, PhoneEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(PhoneCommand::Join) => {
                self.wanted = true;
                self.join();
            }
            Input::Above(command) => {
                if command == PhoneCommand::Leave {
                    self.wanted = false;
                }
                self.tell(command);
            }
            Input::Below(Either::Left(event)) => self.channel(now, event),
            Input::Below(Either::Right(event)) => self.outputs.push_back(Output::Above(event)),
            Input::Tick => {
                if self.redial.take_if(|at| *at <= now).is_some() {
                    self.outputs
                        .push_back(Output::Below(Either::Left(Command::Dial)));
                }
            }
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.redial
    }
}
