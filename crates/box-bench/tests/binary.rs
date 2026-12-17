//! 命令行程序本身：进程的入口把参数交给库、把退出码交还系统。
//!
//! 交叉目标上的用例经模拟器运行，无法由用例启动同一目标的程序，因此只在本机构建时编译。
#![cfg(native)]

use std::process::Command;

#[test]
fn started_with_unusable_seconds_the_program_says_how_it_is_used_and_exits_with_two() {
    let output = Command::new(env!("CARGO_BIN_EXE_box-bench"))
        .arg("soon")
        .output()
        .expect("可以启动");

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    assert_eq!(
        String::from_utf8(output.stderr).expect("是文字"),
        "用法：box-bench [秒数]，秒数大于 10\n"
    );
}
