//! 面板的故障在可执行文件中：逐行写入运行日志，每一行只说明一次。

use castlink_box::Troubles;

#[test]
fn each_fault_of_the_panel_is_told_once_in_a_line() {
    let mut troubles = Troubles::default();
    let none: [String; 0] = [];
    assert_eq!(troubles.faulted(&none), none);

    let keys = "面板的按键无法打开（/dev/input/event1）：Permission denied".to_string();
    let lamp = "面板的指示灯无法设置（/sys/class/leds/blue:wan）：Permission denied".to_string();
    let mut faults = vec![keys.clone()];
    assert_eq!(troubles.faulted(&faults), [keys]);
    assert_eq!(troubles.faulted(&faults), none);

    // 两次查看之间新出现的各行按先后给出，此前说明过的不再给出。
    faults.push(lamp.clone());
    assert_eq!(troubles.faulted(&faults), [lamp]);
    assert_eq!(troubles.faulted(&faults), none);
}
