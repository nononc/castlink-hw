//! 取自操作系统的两样内容：时刻的起点对应的日历时刻，以及随机字节。

use std::time::SystemTime;

use adapters_linux::{entropy, Reactor};

#[test]
fn a_reactor_remembers_the_calendar_time_at_which_it_was_created() {
    let before = SystemTime::now();
    let reactor = Reactor::new().expect("可以创建反应器");
    let after = SystemTime::now();

    assert!(before <= reactor.started() && reactor.started() <= after);
    // 此后查询所得不变。
    assert_eq!(reactor.started(), reactor.started());
}

#[test]
fn random_bytes_differ_from_one_request_to_the_next() {
    let first: [u8; 32] = entropy().expect("可以取得随机字节");
    let second: [u8; 32] = entropy().expect("可以取得随机字节");

    assert_ne!(first, second);
    assert_ne!(first, [0; 32]);
}
