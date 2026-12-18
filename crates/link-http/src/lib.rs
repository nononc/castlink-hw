//! HTTP/1.1 的读写，转接盒处于服务一侧：浏览器经它打开转接盒的配置页。
//!
//! - [`request`]：请求的读取。
//! - [`form`]：表单内容的读写。
//! - [`response`]：应答的写出。
//! - [`server`]：服务一侧的状态机。下方是字节流，上方是问答的边界：到达的请求交给上层，上层给出应答。
//! - [`visitor`]：一个虚拟的浏览器，用于仿真与联调。
//! - [`websocket`]：升级为 WebSocket 的握手，以及帧的读写。
//!
//! 一条连接上只处理一个请求，应答之后关闭连接。
//!
//! 数据来自网络上的任意设备。读取不信任其中任何长度：格式不符时不予采用，不越界，不 panic；
//! 请求的各个部分均有上限。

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

pub mod form;
pub mod request;
pub mod response;
pub mod server;
pub mod visitor;
pub mod websocket;
