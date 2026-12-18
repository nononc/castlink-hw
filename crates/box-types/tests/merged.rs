//! 合并的一层：要求同时下达给两侧，两侧的报告原样上传。

use box_types::lookup::{Instance, Lookup, Notice, Request};
use box_types::{Either, Input, Instant, Machine, Merged, Output, OutputOf, Strict};
use core::net::Ipv4Addr;

type Out = OutputOf<Merged<Lookup>>;

fn drain(merged: &mut Strict<Merged<Lookup>>) -> Vec<Out> {
    std::iter::from_fn(|| merged.poll_output(Instant::ORIGIN)).collect()
}

fn found(name: &str) -> Notice {
    Notice::Found(Instance {
        name: name.to_string(),
        host: String::new(),
        address: Ipv4Addr::new(10, 0, 0, 7),
        port: 9,
        txt: Vec::new(),
    })
}

#[test]
fn a_request_goes_to_both_sides_left_first() {
    let mut merged = Strict::new(Merged::<Lookup>::new());
    assert!(drain(&mut merged).is_empty());
    let seek = Request::Seek {
        kind: "_example._tcp".to_string(),
    };

    merged.handle(Instant::ORIGIN, Input::Above(seek.clone()));

    let both = [
        Output::Below(Either::Left(seek.clone())),
        Output::Below(Either::Right(seek)),
    ];
    assert_eq!(drain(&mut merged), both);
}

#[test]
fn what_either_side_reports_goes_up_unchanged_in_the_order_it_came() {
    let mut merged = Strict::new(Merged::<Lookup>::default());
    drain(&mut merged);
    let lost = Notice::Lost {
        name: "left".to_string(),
    };

    merged.handle(Instant::ORIGIN, Input::Below(Either::Right(found("right"))));
    assert_eq!(drain(&mut merged), [Output::Above(found("right"))]);
    merged.handle(Instant::ORIGIN, Input::Below(Either::Left(lost.clone())));
    assert_eq!(drain(&mut merged), [Output::Above(lost)]);

    // 唤醒不引出任何动作，也不要求再次唤醒。
    merged.handle(Instant::ORIGIN, Input::Tick);
    assert!(drain(&mut merged).is_empty());
    assert_eq!(merged.next_wake(), None);
}
