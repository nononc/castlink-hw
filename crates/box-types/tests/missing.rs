//! 缺席的一层：要求一概不执行，从不报告。

use std::time::Duration;

use box_types::station::{Request, Station};
use box_types::{Input, Instant, Machine, Missing, Strict};

#[test]
fn a_missing_layer_takes_requests_and_never_does_or_reports_anything() {
    let mut missing = Strict::new(Missing::<Station>::default());
    let later = Instant::from_origin(Duration::from_secs(60));
    assert!(missing.poll_output(Instant::ORIGIN).is_none());

    for (now, input) in [
        (Instant::ORIGIN, Input::Above(Request::Leave)),
        (later, Input::Tick),
    ] {
        missing.handle(now, input);
        assert!(missing.poll_output(now).is_none());
        assert_eq!(missing.next_wake(), None);
    }
}
