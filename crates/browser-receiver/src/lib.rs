//! 浏览器接收端：转接盒在一个端口上提供接收页面，使用者以浏览器打开即可观看投屏的画面、听到声音，
//! 并以触摸或鼠标操作。
//!
//! - [`page`]：发给浏览器的接收页面。
//! - [`wire`]：页面与转接盒之间的消息：以文字写出的控制消息，以及以二进制写出的画面与声音。
//! - [`fmp4`]：把画面封装为分片的 MP4，供没有逐帧解码接口的浏览器播放。
//! - [`sink`]：接收端的状态机。下方是字节流，上方是中间模型的接收端边界。
//! - [`viewer`]：一个虚拟的浏览器，用于仿真与联调。
//!
//! 没有浏览器打开页面时，状态机只占用监听的端口：不保留画面，不占用缓冲区。
//!
//! 数据来自网络上的任意设备。读取不信任其中任何长度：格式不符时不予采用，不越界，不 panic；
//! 各种占用均有上限。

#![no_std]
#![cfg_attr(
    not(test),
    deny(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::cast_possible_truncation
    )
)]

extern crate alloc;

pub mod fmp4;
pub mod page;
pub mod sink;
pub mod viewer;
pub mod wire;
