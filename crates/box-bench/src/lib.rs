//! 画面通路的基准：输入加密的画面流，输出复用通道的包。
//!
//! 一帧画面在转接盒中依次经过：读入、解密并解帧（CarPlay 的画面流）、封装为车机所需的帧（亿连的画面连接）、
//! 切分为复用通道的包。[`Path`] 按设备上的方式把这几步连接起来，[`Stream`] 生成送入它的合成画面流。
//! 两者均不做 I/O：字节由调用方送入，发出的包交给调用方提供的函数。

mod path;
mod report;
mod stream;

pub use path::{Error, Path, Stats, Tuning};
pub use report::{bench, run, seconds, SECONDS, WARM_UP_SECONDS};
pub use stream::{Shape, Stream};
