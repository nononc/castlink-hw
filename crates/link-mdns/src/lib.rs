//! 多播 DNS 上的服务公布与查找：转接盒在自身提供的网络上公布一项服务，手机据此找到它；
//! 转接盒按服务的类型查找车机公布的服务，据此找到车机。
//!
//! - [`name`]、[`message`]：域名与报文的读写。
//! - [`responder`]：应答的一方，公布一项服务并应答对它的查询。
//! - [`browser`]：查找的一方，按服务的类型查找实例。
//!
//! 二者在同一个端口上收发，并排使用时各自绑定该端口。
//!
//! 数据来自网络上的任意设备。解析不信任其中任何长度：格式不符时不予采用，不越界，不 panic。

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

pub mod browser;
pub mod message;
pub mod name;
pub mod responder;
