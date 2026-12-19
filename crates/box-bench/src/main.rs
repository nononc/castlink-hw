//! 在当前机器上运行画面通路与声音通路的基准，报告每帧画面、每包声音的开销。
//!
//! 用法：`box-bench [秒数]`。秒数是合成的画面流与语音的时长，缺省 30 秒；开头 10 秒用于预热，不计入结果：
//! 读缓冲更换过几轮块之后，画面通路所用的内存才全部分配完毕。

use std::io;
use std::process::ExitCode;

use box_bench::{run, WARM_UP_SECONDS};
use box_budget::MeteredAllocator;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

fn main() -> ExitCode {
    let seconds = std::env::args().nth(1);
    let (mut out, mut err) = (io::stdout(), io::stderr());
    ExitCode::from(run(seconds.as_deref(), WARM_UP_SECONDS, &mut out, &mut err))
}
