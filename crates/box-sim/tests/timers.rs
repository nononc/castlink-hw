mod support;

use std::time::Duration;

use box_sim::Sim;
use support::{at, Alarm, AlarmCommand, AlarmEvent};

#[test]
fn an_alarm_fires_exactly_when_asked() {
    let mut sim = Sim::new(1);
    let alarm = sim.add_node("alarm", Alarm::default());

    sim.command(alarm, AlarmCommand::Set(at(5_000)));
    assert_eq!(sim.census().armed_wakes, 1);
    sim.run_until(at(4_999));
    assert!(sim.take_events(alarm).is_empty());

    sim.run_until(at(5_000));
    assert_eq!(sim.take_events(alarm), [AlarmEvent::Fired(at(5_000))]);
    assert_eq!(sim.census().armed_wakes, 0);
}

#[test]
fn moving_an_alarm_earlier_or_later_leaves_a_single_firing() {
    let mut sim = Sim::new(1);
    let earlier = sim.add_node("earlier", Alarm::default());
    let later = sim.add_node("later", Alarm::default());

    sim.command(earlier, AlarmCommand::Set(at(5_000)));
    sim.command(earlier, AlarmCommand::Set(at(2_000)));
    sim.command(later, AlarmCommand::Set(at(2_000)));
    sim.command(later, AlarmCommand::Set(at(5_000)));
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    assert_eq!(sim.take_events(earlier), [AlarmEvent::Fired(at(2_000))]);
    assert_eq!(sim.take_events(later), [AlarmEvent::Fired(at(5_000))]);
    assert_eq!(sim.now(), at(5_000));
}

#[test]
fn a_cleared_alarm_never_fires() {
    let mut sim = Sim::new(1);
    let alarm = sim.add_node("alarm", Alarm::default());

    sim.command(alarm, AlarmCommand::Set(at(1_000)));
    sim.command(alarm, AlarmCommand::Clear);
    assert_eq!(sim.census().armed_wakes, 0);
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    assert!(sim.take_events(alarm).is_empty());
}

#[test]
fn an_alarm_set_in_the_past_fires_without_time_passing() {
    let mut sim = Sim::new(1);
    let alarm = sim.add_node("alarm", Alarm::default());
    sim.run_until(at(1_000));

    sim.command(alarm, AlarmCommand::Set(at(500)));
    sim.run_for(Duration::ZERO);

    assert_eq!(sim.take_events(alarm), [AlarmEvent::Fired(at(1_000))]);
    assert_eq!(sim.now(), at(1_000));
}

#[test]
fn the_clock_stops_at_the_last_event_once_nothing_is_left() {
    let mut sim = Sim::new(1);
    let alarm = sim.add_node("alarm", Alarm::default());
    sim.command(alarm, AlarmCommand::Set(at(300)));

    assert!(!sim.run_until_quiet(Duration::from_millis(100)));
    assert_eq!(sim.now(), at(100));
    assert!(sim.run_until_quiet(Duration::from_secs(60)));
    assert_eq!(sim.now(), at(300));
}
