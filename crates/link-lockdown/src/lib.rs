//! iPhone 的配对服务：主机在连接设备上的其他端口之前，先在该服务的端口上核对设备并与之配对。
//! 转接盒在其中处于设备一侧。
//!
//! 每条消息是 4 字节的长度（大端）加一份 XML 属性列表。设备一侧不持有任何需要保护的内容：
//! 它接受任何主机的配对，不建立加密的会话，也不提供其他服务。
//!
//! 数据来自对端。解析不信任其中任何长度：格式不符时返回错误，不越界，不 panic。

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

mod base64;
pub mod device;
pub mod host;
pub mod key;
pub mod message;
pub mod plist;
pub mod wire;
