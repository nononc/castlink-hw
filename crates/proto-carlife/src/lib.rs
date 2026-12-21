//! CarLife：转接盒对车机扮演手机。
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

pub mod auth;
pub mod beacon;
pub mod car;
pub mod cipher;
pub mod head_unit;
pub mod key;
pub mod message;
pub mod sink;
pub mod source;
pub mod video;
pub mod wire;
