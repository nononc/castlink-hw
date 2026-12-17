//! 受邀的手机：在配件通道上得到邀请之后才转达接入的要求。

use std::time::Duration;

use box_model::peer::{PhoneCommand, PhoneEvent};
use box_runtime::invitee::{Invitee, REDIAL};
use box_types::{Either, Input, InputOf, Instant, Machine, Output, OutputOf, Strict};
use link_iap2::phone::{Command, Event, Invited};

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_millis(millis))
}

/// 配件的一次邀请，其中的端口各次不同，以便区分。
fn invitation(port: u16) -> Invited {
    Invited {
        address: "192.0.2.1".to_string(),
        port,
        device: "02:00:5E:10:00:01".to_string(),
        hotspot: None,
    }
}

/// 在配件通道上连接配件的要求。
fn dial() -> OutputOf<Invitee> {
    Output::Below(Either::Left(Command::Dial))
}

/// 转达给虚拟手机的一条命令。
fn told(command: PhoneCommand) -> OutputOf<Invitee> {
    Output::Below(Either::Right(command))
}

/// 配件通道上的一件事。
fn channel(event: Event) -> InputOf<Invitee> {
    Input::Below(Either::Left(event))
}

struct Driven {
    invitee: Strict<Invitee>,
}

impl Driven {
    /// 刚构造的一台：它已要求在配件通道上连接配件。
    fn new() -> Driven {
        let mut invitee = Strict::new(Invitee::default());
        assert_eq!(invitee.poll_output(at(0)), Some(dial()));
        assert_eq!(invitee.poll_output(at(0)), None);
        Driven { invitee }
    }

    /// 交付一项输入，给出它的各项动作。
    fn feed(&mut self, now: Instant, input: InputOf<Invitee>) -> Vec<OutputOf<Invitee>> {
        self.invitee.handle(now, input);
        std::iter::from_fn(|| self.invitee.poll_output(now)).collect()
    }
}

#[test]
fn a_join_is_passed_on_only_once_the_accessory_has_invited() {
    let mut driven = Driven::new();

    // 尚未得到邀请：接入的要求不转达。
    assert_eq!(driven.feed(at(10), Input::Above(PhoneCommand::Join)), []);
    // 配件通道上的其余事件不引起任何动作，也不向上传递。
    for event in [
        Event::Linked,
        Event::Certificate(vec![1, 2]),
        Event::Verified(true),
        Event::Named("Box".to_string()),
    ] {
        assert_eq!(driven.feed(at(20), channel(event)), []);
    }
    // 得到邀请：转达。
    let invited = channel(Event::Invited(invitation(7000)));
    assert_eq!(driven.feed(at(30), invited), [told(PhoneCommand::Join)]);
    assert_eq!(driven.invitee.inner().invitations(), [invitation(7000)]);
    assert_eq!(driven.invitee.next_wake(), None);
}

#[test]
fn an_invitation_that_came_first_serves_the_next_join_and_only_that_one() {
    let mut driven = Driven::new();
    let invited = channel(Event::Invited(invitation(7000)));
    assert_eq!(driven.feed(at(10), invited), []);

    let join = || Input::Above(PhoneCommand::Join);
    assert_eq!(driven.feed(at(20), join()), [told(PhoneCommand::Join)]);
    // 该邀请已经用过：再次接入须等待配件再次邀请。
    assert_eq!(driven.feed(at(30), join()), []);
    let again = channel(Event::Invited(invitation(7001)));
    assert_eq!(driven.feed(at(40), again), [told(PhoneCommand::Join)]);
    // 没有接入的要求时，再多的邀请也只是记下。
    let more = channel(Event::Invited(invitation(7002)));
    assert_eq!(driven.feed(at(50), more), []);

    let ports = |invited: &Invited| invited.port;
    let seen: Vec<u16> = driven
        .invitee
        .inner()
        .invitations()
        .iter()
        .map(ports)
        .collect();
    assert_eq!(seen, [7000, 7001, 7002]);
}

#[test]
fn when_the_accessory_channel_is_lost_it_dials_again_and_an_unused_invitation_is_void() {
    for lost in [Event::Closed, Event::Unreachable] {
        let mut driven = Driven::new();
        let invited = channel(Event::Invited(invitation(7000)));
        assert_eq!(driven.feed(at(10), invited), []);

        // 配件通道断开或无法建立：稍后重新连接。
        assert_eq!(driven.feed(at(100), channel(lost.clone())), [], "{lost:?}");
        assert_eq!(driven.invitee.next_wake(), Some(at(100) + REDIAL));
        let early =
            Instant::from_origin((at(100) + REDIAL).since_origin() - Duration::from_millis(1));
        assert_eq!(driven.feed(early, Input::Tick), []);
        assert_eq!(driven.feed(at(100) + REDIAL, Input::Tick), [dial()]);
        assert_eq!(driven.invitee.next_wake(), None);

        // 此前的邀请已经作废：接入的要求等到重新得到邀请才转达。
        let later = at(5_000);
        assert_eq!(driven.feed(later, Input::Above(PhoneCommand::Join)), []);
        let again = channel(Event::Invited(invitation(7001)));
        assert_eq!(driven.feed(later, again), [told(PhoneCommand::Join)]);
    }
}

#[test]
fn other_commands_and_everything_the_phone_observes_pass_straight_through() {
    let mut driven = Driven::new();

    let commands = [
        PhoneCommand::Configure(vec![1, 2, 3]),
        PhoneCommand::SoundStart,
        PhoneCommand::Sound(vec![4, 5]),
        PhoneCommand::Quiet(30),
        PhoneCommand::Listen(true),
    ];
    for command in commands {
        let passed = driven.feed(at(10), Input::Above(command.clone()));
        assert_eq!(passed, [told(command)]);
    }
    for event in [
        PhoneEvent::KeyframeAsked,
        PhoneEvent::Stopped,
        PhoneEvent::Gone,
    ] {
        let passed = driven.feed(at(20), Input::Below(Either::Right(event.clone())));
        assert_eq!(passed, [Output::Above(event)]);
    }
    // 时间的流逝不引起任何动作。
    assert_eq!(driven.feed(at(30), Input::Tick), []);
}

#[test]
fn leaving_cancels_a_join_that_was_still_waiting_for_an_invitation() {
    let mut driven = Driven::new();
    assert_eq!(driven.feed(at(10), Input::Above(PhoneCommand::Join)), []);

    let leave = Input::Above(PhoneCommand::Leave);
    assert_eq!(driven.feed(at(20), leave), [told(PhoneCommand::Leave)]);

    // 此后得到的邀请不引起接入；它留给下一次接入的要求。
    let invited = channel(Event::Invited(invitation(7000)));
    assert_eq!(driven.feed(at(30), invited), []);
    let join = Input::Above(PhoneCommand::Join);
    assert_eq!(driven.feed(at(40), join), [told(PhoneCommand::Join)]);
}
