//! 没有事可做时，服务一侧、配置页与二者之上的一层均不分配内存。
//!
//! 驱动在每次调用状态机之后核对它内部的条件，转接盒投屏期间这些状态机被反复询问有无动作：
//! 询问与核对不应当占用投屏所需的资源。

use std::time::Duration;

use box_budget::{measure, MeteredAllocator};
use box_console::page::{Glyph, Group, Page, Pairing, Party, Summary, Tone, View};
use box_console::steward::Steward;
use box_types::bonding;
use box_types::{Either, Input, Instant, Machine, Strict};
use link_http::server::Server;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 询问的次数。
const POLLS: usize = 1000;

fn at(seconds: u64) -> Instant {
    Instant::from_origin(Duration::from_secs(seconds))
}

/// 取尽动作之后，反复询问 `machine` 有无动作并读取唤醒的时刻；返回其间分配的次数。
fn idle<M: Machine>(machine: &mut Strict<M>, now: Instant) -> u64 {
    while machine.poll_output(now).is_some() {}
    let ((), usage) = measure(|| {
        for _ in 0..POLLS {
            assert!(machine.poll_output(now).is_none());
            let _ = machine.next_wake();
        }
    });
    usage.allocations
}

#[test]
fn asking_a_machine_that_has_nothing_to_do_allocates_nothing() {
    // 中间的一层：已有状态、配对窗口已开启、此前有设备完成过配对。
    let depict = |line: &&str, shown: &mut Summary| shown.headline = line.to_string();
    let mut steward = Strict::new(Steward::<(), &str>::new("样机", Some("3939"), depict));
    while steward.poll_output(at(0)).is_some() {}
    let inputs = [
        Input::Below(Either::Left("正在投屏")),
        Input::Below(Either::Right(Either::Right(Either::Left(
            bonding::Notice::Usable(true),
        )))),
        Input::Below(Either::Right(Either::Right(Either::Left(
            bonding::Notice::Bonded {
                name: "某人的手机".to_string(),
            },
        )))),
        Input::Below(Either::Right(Either::Left(box_console::page::Event::Pair))),
    ];
    for input in inputs {
        steward.handle(at(1), input);
        while steward.poll_output(at(1)).is_some() {}
    }
    assert!(matches!(
        steward.inner().view().pairing,
        Pairing::Open { .. }
    ));
    assert_eq!(idle(&mut steward, at(2)), 0);

    // 配置页。
    let view = View {
        name: "样机".to_string(),
        status: Summary {
            headline: "正在投屏".to_string(),
            tone: Tone::Good,
            parties: vec![Party {
                glyph: Glyph::Phone,
                label: "手机".to_string(),
                tone: Tone::Good,
                text: "已就绪".to_string(),
            }],
            groups: vec![Group {
                title: "本次投屏".to_string(),
                facts: vec![("画面".to_string(), "1920 × 720".to_string())],
            }],
            ended: None,
        },
        pairing: Pairing::Closed,
        bonded: Some("某人的手机".to_string()),
        pin: Some("3939".to_string()),
        caution: None,
        applying: false,
    };
    let mut page = Strict::new(Page::new(view));
    assert!(page.poll_output(at(0)).is_none());
    let noted = vec!["状态：正在投屏".to_string()];
    page.handle(at(1), Input::Above(box_console::page::Command::Note(noted)));
    assert_eq!(idle(&mut page, at(2)), 0);

    // 服务一侧：监听与不监听。
    assert_eq!(idle(&mut Strict::new(Server::new(Some(80))), at(2)), 0);
    assert_eq!(idle(&mut Strict::new(Server::new(None)), at(2)), 0);
}
