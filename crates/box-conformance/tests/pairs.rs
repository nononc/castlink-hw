//! 两种内容源配两种接收端，每一对各在直连与一条改写每个字节的链路上完成 [`suite::pair`] 的场景，
//! 并各自经受一次 [`suite::disturbed`]。

mod support;

use std::time::Duration;

use box_conformance::fake::{cedar, maple, orchid, tulip};
use box_conformance::model::peer::{CarCommand, PhoneCommand};
use box_conformance::suite::{self, Joined};
use box_model::audio::Lane;
use box_session::{assemble, Assembled, Command, Event};
use box_sim::Sim;
use box_types::record::{Call, Mismatch, StepOf};
use box_types::stream::Request;
use box_types::{replay, Either, Output, Recorded};
use support::{
    cedar_car, maple_car, maple_sink, orchid_source, tulip_phone, tulip_source, veiled, HD,
    TOWARD_CAR, TOWARD_PHONE, WIDE,
};

const ORCHID_MAPLE: Joined = Joined {
    size: HD,
    sound: Some((Lane::Media, orchid::MEDIA)),
    microphone: false,
};
const ORCHID_CEDAR: Joined = Joined {
    size: WIDE,
    sound: Some((Lane::Media, orchid::MEDIA)),
    microphone: false,
};
const TULIP_MAPLE: Joined = Joined {
    size: HD,
    sound: Some((Lane::Guidance, tulip::GUIDANCE)),
    microphone: true,
};
const TULIP_CEDAR: Joined = Joined {
    size: HD,
    sound: None,
    microphone: false,
};

#[test]
fn a_pushing_source_with_any_size_meets_a_pulling_sink_with_one_size() {
    let joined = suite::pair(
        orchid::Phone::new,
        maple_car,
        suite::assembled(orchid_source, maple_sink),
    );

    assert_eq!(joined, ORCHID_MAPLE);
}

#[test]
fn a_pushing_source_with_any_size_meets_a_dialled_sink_with_several_sizes() {
    let joined = suite::pair(
        orchid::Phone::new,
        cedar_car,
        suite::assembled(orchid_source, cedar::Cedar::new),
    );

    assert_eq!(joined, ORCHID_CEDAR);
}

#[test]
fn a_source_with_fixed_sizes_meets_a_pulling_sink_with_one_size() {
    let joined = suite::pair(
        tulip_phone,
        maple_car,
        suite::assembled(tulip_source, maple_sink),
    );

    assert_eq!(joined, TULIP_MAPLE);
}

#[test]
fn a_source_with_fixed_sizes_meets_a_dialled_sink_with_several_sizes() {
    let joined = suite::pair(
        tulip_phone,
        cedar_car,
        suite::assembled(tulip_source, cedar::Cedar::new),
    );

    assert_eq!(joined, TULIP_CEDAR);
}

#[test]
fn the_first_pair_runs_the_same_over_a_link_that_rewrites_every_byte() {
    let joined = suite::pair(
        veiled(TOWARD_PHONE, orchid::Phone::new),
        veiled(TOWARD_CAR, maple_car),
        suite::assembled(
            veiled(TOWARD_PHONE, orchid_source),
            veiled(TOWARD_CAR, maple_sink),
        ),
    );

    assert_eq!(joined, ORCHID_MAPLE);
}

#[test]
fn the_second_pair_runs_the_same_over_a_link_that_rewrites_every_byte() {
    let joined = suite::pair(
        veiled(TOWARD_PHONE, orchid::Phone::new),
        veiled(TOWARD_CAR, cedar_car),
        suite::assembled(
            veiled(TOWARD_PHONE, orchid_source),
            veiled(TOWARD_CAR, cedar::Cedar::new),
        ),
    );

    assert_eq!(joined, ORCHID_CEDAR);
}

#[test]
fn the_third_pair_runs_the_same_over_a_link_that_rewrites_every_byte() {
    let joined = suite::pair(
        veiled(TOWARD_PHONE, tulip_phone),
        veiled(TOWARD_CAR, maple_car),
        suite::assembled(
            veiled(TOWARD_PHONE, tulip_source),
            veiled(TOWARD_CAR, maple_sink),
        ),
    );

    assert_eq!(joined, TULIP_MAPLE);
}

#[test]
fn the_fourth_pair_runs_the_same_over_a_link_that_rewrites_every_byte() {
    let joined = suite::pair(
        veiled(TOWARD_PHONE, tulip_phone),
        veiled(TOWARD_CAR, cedar_car),
        suite::assembled(
            veiled(TOWARD_PHONE, tulip_source),
            veiled(TOWARD_CAR, cedar::Cedar::new),
        ),
    );

    assert_eq!(joined, TULIP_CEDAR);
}

#[test]
fn the_first_pair_starts_again_after_garbled_bytes_and_cut_connections() {
    suite::disturbed(
        orchid::Phone::new,
        maple_car,
        suite::assembled(orchid_source, maple_sink),
    );
}

#[test]
fn the_second_pair_starts_again_after_garbled_bytes_and_cut_connections() {
    suite::disturbed(
        orchid::Phone::new,
        cedar_car,
        suite::assembled(orchid_source, cedar::Cedar::new),
    );
}

#[test]
fn the_third_pair_starts_again_after_garbled_bytes_and_cut_connections() {
    suite::disturbed(
        tulip_phone,
        maple_car,
        suite::assembled(tulip_source, maple_sink),
    );
}

#[test]
fn the_fourth_pair_starts_again_after_garbled_bytes_and_cut_connections() {
    suite::disturbed(
        tulip_phone,
        cedar_car,
        suite::assembled(tulip_source, cedar::Cedar::new),
    );
}

#[test]
fn a_link_on_one_side_only_cannot_be_understood_by_the_other() {
    let at_box = Sim::nth_address(2);
    let mut sim = Sim::new(7);
    let phone = sim.add_node("phone", veiled(TOWARD_PHONE, orchid::Phone::new)(at_box));
    let car = sim.add_node("car", maple_car(at_box));
    let boxed = sim.add_node("box", assemble(orchid::Orchid::new(), maple::Maple::new()));

    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.command(phone, PhoneCommand::Join);
    sim.run_for(Duration::from_millis(300));

    assert!(!sim
        .take_events(boxed)
        .iter()
        .any(|event| matches!(event, Event::Started(_))));
}

#[test]
fn a_recording_does_not_replay_on_a_box_set_up_differently() {
    let (at_car, elsewhere) = (Sim::nth_address(0), Sim::nth_address(9));
    let set_up = |car| assemble(orchid::Orchid::new(), cedar::Cedar::new(car));
    let mut sim = Sim::new(7);
    let car = sim.add_node("car", cedar_car(Sim::nth_address(1)));
    let boxed = sim.add_node("box", Recorded::new(set_up(at_car), 1 << 16));
    sim.command(boxed, Command::Start);
    sim.command(car, CarCommand::Arrive);
    sim.run_for(Duration::from_millis(300));
    let log = sim.machine(boxed).log();
    assert_eq!(replay(log, set_up(at_car)), Ok(()));

    let outcome = replay(log, set_up(elsewhere));

    let Err(Mismatch::Diverged {
        recorded, replayed, ..
    }) = outcome
    else {
        panic!("更换了车机地址的转接盒不应当重放出相同的所得：{outcome:?}");
    };
    let dialled = |step: &StepOf<Assembled<orchid::Orchid, cedar::Cedar>>| match &step.call {
        Call::Output(Some(Output::Below(Either::Right(Request::Connect { to, .. })))) => {
            Some(to.ip())
        }
        _ => None,
    };
    assert_eq!(dialled(&recorded), Some(at_car));
    assert_eq!(dialled(&replayed), Some(elsewhere));
}
