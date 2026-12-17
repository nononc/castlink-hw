//! 装到设备上的可执行文件，用法见 `castlink_box::USAGE`，配置文件的各项见 `castlink_box::config`。
//!
//! 运行期间得知的事逐行写到标准输出。正常运行时不退出；参数或配置不可用、或无法运行时以 2 退出，
//! 原因写到标准错误输出。

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let words = std::env::args().skip(1);
    ExitCode::from(castlink_box::run(
        words,
        &mut io::stdout(),
        &mut io::stderr(),
    ))
}
