//! 命令行程序本身：进程的入口把参数交给库、把退出码交还系统。
//!
//! 交叉目标上的用例经模拟器运行，无法由用例启动同一目标的程序，因此只在本机构建时编译。
#![cfg(native)]

use std::process::Command;

use castlink_box_lab::USAGE;

#[test]
fn started_with_unusable_arguments_the_program_says_why_and_exits_with_two() {
    let output = Command::new(env!("CARGO_BIN_EXE_castlink-box-lab"))
        .args(["play", "--car"])
        .output()
        .expect("可以启动");

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"");
    assert_eq!(
        String::from_utf8(output.stderr).expect("是文字"),
        format!("--car 之后缺少取值\n{USAGE}\n")
    );
}
