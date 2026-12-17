//! 中间模型：内容源（朝手机的一面）与接收端（朝车机的一面）只在此处交汇。
//!
//! 每个协议只实现它与该模型之间的转换，协议之间互不了解。本 crate 不含任何协议的名字。
//!
//! [`peer`] 是仿真与用例中各协议的虚拟对端共用的命令与事件，同样只以该模型的类型表达。

#![no_std]

extern crate alloc;

pub mod audio;
pub mod capability;
pub mod display;
pub mod endpoint;
pub mod input;
pub mod peer;
pub mod status;
pub mod video;
