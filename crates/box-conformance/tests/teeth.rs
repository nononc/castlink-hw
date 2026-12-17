//! 场景本身能否发现错误：在接收端之下垫入一条故意带有错误的链路，场景应当无法通过。
//!
//! 该链路的错误只在窗口较窄时显现。链路状况固定不变的一次运行中窗口宽裕，错误不会显现；
//! 场景是在链路状况最不利的一次运行中发现它的。

mod support;

use box_conformance::fake::orchid;
use box_conformance::suite;
use support::{clipped, maple_car, maple_sink, orchid_source};

#[test]
#[should_panic(expected = "链路状况最不利时失败")]
fn a_link_that_loses_data_under_a_narrow_window_does_not_get_past_the_sink_scenario() {
    suite::sink(maple_car, clipped(maple_sink));
}

#[test]
#[should_panic(expected = "链路状况最不利时失败")]
fn a_link_that_loses_data_under_a_narrow_window_does_not_get_past_the_pair_scenario() {
    suite::pair(
        orchid::Phone::new,
        maple_car,
        suite::assembled(orchid_source, clipped(maple_sink)),
    );
}
