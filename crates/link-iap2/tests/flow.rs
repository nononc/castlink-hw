//! 配件与虚拟手机在仿真中完成整个过程，以及中途出现各种状况时配件的表现。

use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{sweep, End, Node, Signer, Sim};
use box_types::stream::Streams;
use box_types::{Beside, Passthrough, Stack};
use link_iap2::accessory::Wifi;
use link_iap2::phone::{self, Invited, Manner, Phone};
use link_iap2::session::{
    Accessory, Command, Event, Invitation, Reason, Settings, INVITE_AFTER_LEAVING, INVITE_AGAIN,
    STAYED,
};

const PORT: u16 = 3000;
const SETTLE: Duration = Duration::from_millis(900);

/// 配件及其身份：两者并排，配件叠在其上。
type Boxed = Stack<Beside<Passthrough<Streams>, Signer>, Accessory>;

fn boxed(signer: Signer) -> Boxed {
    let settings = Settings {
        port: PORT,
        name: String::from("Box"),
        id: [0x02, 0x43, 0x4C, 0x53, 0x44, 0x01],
    };
    Stack::new(
        Beside::new(Passthrough::new(), signer),
        Accessory::new(settings),
    )
}

fn invitation() -> Invitation {
    Invitation {
        address: String::from("192.168.50.1"),
        port: 7000,
        wifi: Some(Wifi::new("Car-AP", "password123", 36).expect("热点符合要求")),
    }
}

fn invited() -> phone::Event {
    phone::Event::Invited(Invited {
        address: String::from("192.168.50.1"),
        port: 7000,
        device: String::from("02:43:4C:53:44:01"),
        hotspot: Some((String::from("Car-AP"), String::from("password123"), 36, 2)),
    })
}

/// 配件上报的各个事件，不含手机对邀请的确认：确认随链路上的往返到达，其时刻另有用例核对。
fn events(scene: &mut Scene) -> Vec<Event> {
    let all = scene.sim.take_events(scene.accessory);
    let kept = all.into_iter().filter(|event| *event != Event::Delivered);
    kept.collect()
}

struct Scene {
    sim: Sim,
    accessory: Node<Boxed>,
    phone: Node<Phone>,
}

fn scene(mut sim: Sim, signer: Signer, manner: Manner) -> Scene {
    let accessory = sim.add_node("accessory", boxed(signer));
    let target = SocketAddr::new(sim.address(accessory.id()), PORT);
    let phone = sim.add_node("phone", Phone::new(target, manner));
    Scene {
        sim,
        accessory,
        phone,
    }
}

/// 手机接入，进行到「无线 CarPlay 可用」为止。
fn available(sim: Sim) -> Scene {
    let mut scene = scene(sim, Signer::new(), Manner::default());
    scene.sim.command(scene.phone, phone::Command::Dial);
    scene.sim.run_for(SETTLE);
    assert_eq!(
        events(&mut scene),
        [
            Event::Linked,
            Event::Authenticated,
            Event::Identified,
            Event::Available
        ]
    );
    scene
}

#[test]
fn a_phone_that_dials_in_is_taken_through_every_step_and_then_invited() {
    let mut scene = available(Sim::new(1));
    assert_eq!(
        scene.sim.take_events(scene.phone),
        [
            phone::Event::Linked,
            phone::Event::Certificate(Signer::CERTIFICATE.to_vec()),
            phone::Event::Verified(true),
            phone::Event::Named(String::from("Box")),
        ]
    );

    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.run_for(SETTLE);

    assert_eq!(events(&mut scene), [Event::Invited]);
    assert_eq!(scene.sim.take_events(scene.phone), [invited()]);
}

#[test]
fn an_invitation_given_beforehand_goes_out_as_soon_as_the_phone_says_it_is_ready() {
    let mut scene = scene(Sim::new(1), Signer::new(), Manner::default());
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.command(scene.phone, phone::Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(
        events(&mut scene),
        [
            Event::Linked,
            Event::Authenticated,
            Event::Identified,
            Event::Available,
            Event::Invited
        ]
    );
    assert_eq!(scene.sim.take_events(scene.phone).last(), Some(&invited()));
}

#[test]
fn a_phone_that_does_not_join_is_invited_again_three_times_and_then_left_alone() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    let sent = scene.sim.now();
    scene.sim.run_for(SETTLE);
    events(&mut scene);

    for delay in INVITE_AGAIN {
        scene
            .sim
            .run_until(sent + (delay - Duration::from_millis(1)));
        assert_eq!(events(&mut scene), []);
        scene.sim.run_until(sent + delay);
        assert_eq!(events(&mut scene), [Event::Invited]);
    }
    scene.sim.run_for(Duration::from_secs(60));

    assert_eq!(events(&mut scene), []);
    assert_eq!(scene.sim.census().armed_wakes, 0);
}

#[test]
fn once_the_phone_has_joined_it_is_not_invited_again_until_it_leaves() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.command(scene.accessory, Command::Joined);
    assert_eq!(scene.sim.census().armed_wakes, 0);
    scene.sim.command(scene.phone, phone::Command::Announce);
    scene.sim.run_for(Duration::from_secs(20));
    assert_eq!(events(&mut scene), [Event::Invited, Event::Available]);

    // 停留了一段时间之后离开：隔第一项间隔再次请求，此后按原有的间隔重新请求。
    scene.sim.command(scene.accessory, Command::Left);
    let left = scene.sim.now();
    let first = INVITE_AFTER_LEAVING[0];
    scene
        .sim
        .run_until(left + (first - Duration::from_millis(1)));
    assert_eq!(events(&mut scene), []);
    scene.sim.run_until(left + first);
    assert_eq!(events(&mut scene), [Event::Invited]);
    for delay in INVITE_AGAIN {
        scene
            .sim
            .run_until(left + first + (delay - Duration::from_millis(1)));
        assert_eq!(events(&mut scene), []);
        scene.sim.run_until(left + first + delay);
        assert_eq!(events(&mut scene), [Event::Invited]);
    }
    scene.sim.run_for(Duration::from_secs(60));
    assert_eq!(events(&mut scene), []);
    assert_eq!(scene.sim.census().armed_wakes, 0);
}

/// 手机接入之后停留 `stay` 即离开；给出自离开到下一次请求的时长。
fn invited_again_after(scene: &mut Scene, stay: Duration) -> Duration {
    scene.sim.command(scene.accessory, Command::Joined);
    scene.sim.run_for(stay);
    events(scene);
    scene.sim.command(scene.accessory, Command::Left);
    let left = scene.sim.now();
    for _ in 0..40_000 {
        scene.sim.run_for(Duration::from_millis(1));
        if events(scene) == [Event::Invited] {
            return scene.sim.now().saturating_duration_since(left);
        }
    }
    panic!("手机离开之后应当再次请求");
}

#[test]
fn a_phone_that_keeps_joining_and_leaving_at_once_is_invited_at_longer_and_longer_intervals() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.run_for(SETTLE);
    events(&mut scene);

    let brief = Duration::from_millis(20);
    for wait in INVITE_AFTER_LEAVING {
        assert_eq!(invited_again_after(&mut scene, brief), wait);
    }
    // 到最后一项为止，不再加长。
    let longest = INVITE_AFTER_LEAVING[INVITE_AFTER_LEAVING.len() - 1];
    assert_eq!(invited_again_after(&mut scene, brief), longest);

    // 停留得够久之后离开：从头取起；差一毫秒时不视为停留。
    assert_eq!(
        invited_again_after(&mut scene, STAYED),
        INVITE_AFTER_LEAVING[0]
    );
    assert_eq!(
        invited_again_after(&mut scene, brief),
        INVITE_AFTER_LEAVING[1]
    );
    let almost = STAYED - Duration::from_millis(1);
    assert_eq!(
        invited_again_after(&mut scene, almost),
        INVITE_AFTER_LEAVING[2]
    );
    let seconds = [1, 2, 4, 8, 16, 30].map(Duration::from_secs);
    assert_eq!(INVITE_AFTER_LEAVING, seconds);
    assert_eq!(STAYED, Duration::from_secs(10));
}

#[test]
fn a_stay_counts_once_however_often_the_phone_is_said_to_have_left() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.run_for(SETTLE);
    events(&mut scene);
    assert_eq!(
        invited_again_after(&mut scene, STAYED),
        INVITE_AFTER_LEAVING[0]
    );

    // 没有再次接入就又被告知离开：此前的停留不再计入，间隔继续加长。
    scene.sim.command(scene.accessory, Command::Left);
    let left = scene.sim.now();
    let second = INVITE_AFTER_LEAVING[1];
    scene
        .sim
        .run_until(left + (second - Duration::from_millis(1)));
    assert_eq!(events(&mut scene), []);
    scene.sim.run_until(left + second);
    assert_eq!(events(&mut scene), [Event::Invited]);
}

#[test]
fn a_phone_that_leaves_while_the_link_is_down_is_invited_when_it_is_ready_again() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.command(scene.accessory, Command::Joined);
    scene.sim.run_for(SETTLE);
    events(&mut scene);

    // 没有邀请的内容、或手机尚未告知可用时离开：不安排再次请求。
    let mut bare = available(Sim::new(1));
    bare.sim.command(bare.accessory, Command::Joined);
    bare.sim.command(bare.accessory, Command::Left);
    bare.sim.run_for(Duration::from_millis(1));
    assert_eq!(bare.sim.census().armed_wakes, 0);
    bare.sim.run_for(Duration::from_secs(60));
    assert_eq!(bare.sim.take_events(bare.accessory), []);
    assert_eq!(bare.sim.census().armed_wakes, 0);

    // 离开之后、再次请求之前又接入：不再请求。
    scene.sim.command(scene.accessory, Command::Left);
    scene.sim.command(scene.accessory, Command::Joined);
    scene.sim.run_for(Duration::from_secs(60));
    assert_eq!(events(&mut scene), []);
    assert_eq!(scene.sim.census().armed_wakes, 0);
}

#[test]
fn each_invitation_is_reported_as_delivered_once_the_phone_has_acknowledged_it() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.run_for(SETTLE);

    let told = scene.sim.take_events(scene.accessory);
    assert_eq!(told, [Event::Invited, Event::Delivered]);

    // 再次邀请之后再次确认。
    scene.sim.run_for(INVITE_AGAIN[0]);
    let told = scene.sim.take_events(scene.accessory);
    assert_eq!(told, [Event::Invited, Event::Delivered]);
}

#[test]
fn every_time_the_phone_says_it_is_ready_again_it_is_invited_again() {
    let mut scene = available(Sim::new(1));
    scene
        .sim
        .command(scene.accessory, Command::Invite(invitation()));
    scene.sim.run_for(SETTLE);
    events(&mut scene);
    scene.sim.take_events(scene.phone);

    scene.sim.command(scene.phone, phone::Command::Announce);
    scene.sim.run_for(SETTLE);

    assert_eq!(events(&mut scene), [Event::Available, Event::Invited]);
    assert_eq!(scene.sim.take_events(scene.phone), [invited()]);
}

/// 手机按 `manner` 行事、配件的身份为 `signer` 时，配件上报的事件与手机最后看到的事件。
fn outcome(signer: Signer, manner: Manner) -> (Vec<Event>, Option<phone::Event>) {
    let mut scene = scene(Sim::new(1), signer, manner);
    scene.sim.command(scene.phone, phone::Command::Dial);
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.census().links, 0);
    (events(&mut scene), scene.sim.take_events(scene.phone).pop())
}

#[test]
fn a_signature_the_phone_does_not_accept_ends_the_connection() {
    let distrustful = Manner {
        signature: vec![1, 2, 3],
        ..Manner::default()
    };

    assert_eq!(
        outcome(Signer::new(), distrustful),
        (
            vec![Event::Linked, Event::Ended(Reason::AuthenticationRejected)],
            Some(phone::Event::Closed)
        )
    );
}

#[test]
fn an_identification_the_phone_rejects_ends_the_connection() {
    let picky = Manner {
        accepts_identification: false,
        ..Manner::default()
    };

    assert_eq!(
        outcome(Signer::new(), picky),
        (
            vec![
                Event::Linked,
                Event::Authenticated,
                Event::Ended(Reason::IdentificationRejected)
            ],
            Some(phone::Event::Closed)
        )
    );
}

#[test]
fn an_identity_that_cannot_be_had_ends_the_connection() {
    assert_eq!(
        outcome(Signer::unavailable(), Manner::default()),
        (
            vec![Event::Linked, Event::Ended(Reason::IdentityUnavailable)],
            Some(phone::Event::Closed)
        )
    );
}

#[test]
fn a_phone_that_resets_the_link_or_hangs_up_ends_the_connection_and_the_invitations() {
    for (command, reason) in [
        (phone::Command::Reset, Reason::LinkReset),
        (phone::Command::HangUp, Reason::PeerClosed),
    ] {
        let mut scene = available(Sim::new(1));
        scene
            .sim
            .command(scene.accessory, Command::Invite(invitation()));
        scene.sim.run_for(SETTLE);
        events(&mut scene);

        scene.sim.command(scene.phone, command);
        scene.sim.run_for(Duration::from_secs(20));

        assert_eq!(events(&mut scene), [Event::Ended(reason)]);
        assert_eq!(scene.sim.census().links, 0);
        assert_eq!(scene.sim.census().armed_wakes, 0);
    }
}

#[test]
fn after_a_connection_has_ended_the_phone_can_dial_in_again_and_start_over() {
    let mut scene = available(Sim::new(1));
    scene.sim.command(scene.phone, phone::Command::Reset);
    scene.sim.run_for(SETTLE);
    events(&mut scene);

    scene.sim.command(scene.phone, phone::Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(
        events(&mut scene),
        [
            Event::Linked,
            Event::Authenticated,
            Event::Identified,
            Event::Available
        ]
    );
}

#[test]
fn a_second_connection_takes_the_place_of_the_first() {
    let mut scene = available(Sim::new(1));
    let target = SocketAddr::new(scene.sim.address(scene.accessory.id()), PORT);
    let second = scene
        .sim
        .add_node("second", Phone::new(target, Manner::default()));

    scene.sim.command(second, phone::Command::Dial);
    scene.sim.run_for(SETTLE);

    assert_eq!(
        events(&mut scene),
        [
            Event::Ended(Reason::Replaced),
            Event::Linked,
            Event::Authenticated,
            Event::Identified,
            Event::Available
        ]
    );
    assert_eq!(
        scene.sim.take_events(scene.phone).pop(),
        Some(phone::Event::Closed)
    );
    assert_eq!(scene.sim.census().links, 1);
}

#[test]
fn the_whole_exchange_goes_through_whatever_the_link_and_the_clocks_are_like() {
    sweep(0..32, |seed| {
        let mut scene = scene(Sim::harsh(seed), Signer::new(), Manner::default());
        scene
            .sim
            .command(scene.accessory, Command::Invite(invitation()));
        scene.sim.command(scene.phone, phone::Command::Dial);
        scene.sim.run_for(Duration::from_secs(2));

        let events = events(&mut scene);
        assert_eq!(
            events[..5],
            [
                Event::Linked,
                Event::Authenticated,
                Event::Identified,
                Event::Available,
                Event::Invited
            ]
        );
        assert!(scene.sim.take_events(scene.phone).contains(&invited()));
    });
}

#[test]
fn garbled_bytes_from_the_phone_never_bring_the_accessory_down_and_a_fresh_connection_works() {
    sweep(0..32, |seed| {
        let mut scene = scene(Sim::harsh(seed), Signer::new(), Manner::default());
        scene.sim.command(scene.phone, phone::Command::Dial);
        scene.sim.run_for(Duration::from_millis(60));
        for link in scene.sim.links() {
            scene.sim.garble(link.id, End::Acceptor, 300);
        }
        scene.sim.run_for(Duration::from_secs(2));
        scene.sim.command(scene.phone, phone::Command::Announce);
        scene.sim.run_for(Duration::from_secs(2));

        scene.sim.command(scene.phone, phone::Command::HangUp);
        scene.sim.run_for(Duration::from_secs(1));
        events(&mut scene);
        scene.sim.command(scene.phone, phone::Command::Dial);
        scene.sim.run_for(Duration::from_secs(2));

        assert_eq!(
            events(&mut scene),
            [
                Event::Linked,
                Event::Authenticated,
                Event::Identified,
                Event::Available
            ]
        );
    });
}
