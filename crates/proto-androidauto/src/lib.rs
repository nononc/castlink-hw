//! Android Auto：转接盒对手机扮演车机。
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

pub mod message;
pub mod phone;
pub mod secure;
pub mod source;
pub mod tunnel;
pub mod wire;
