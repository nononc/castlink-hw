//! 只在开发机上使用的联调工具，用法见 `castlink_box_lab::USAGE`。
//!
//! 四种用途：`play` 把一段码流投到亿连车机上；`convert` 是 CarPlay 接入、亿连或 CarLife 接出的转接盒；
//! `phone` 是一部接入转接盒并放映的虚拟 iPhone；`car` 是一台虚拟亿连车机或虚拟 CarLife 车机。
//! 运行期间得知的事逐行写到标准输出，其中车机的标识只说明是否报告。
//! 退出码：`play` 与 `convert` 在有画面送给车机时为 0，`phone` 在转接盒给出过画面时为 0，`car` 在收到过画面时
//! 为 0，否则为 1；参数或码流不可用、或无法运行时为 2。

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let words = std::env::args().skip(1);
    ExitCode::from(castlink_box_lab::run(
        words,
        &mut io::stdout(),
        &mut io::stderr(),
    ))
}
