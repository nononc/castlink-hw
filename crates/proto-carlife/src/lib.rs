//! CarLife：转接盒对车机扮演手机（[`sink`]），或对手机扮演车机（[`source`]）。
//!
//! 两侧各有一台按对端的行为实现的虚拟对端，供仿真与用例使用：虚拟车机（[`head_unit`]）与虚拟手机（[`phone`]）。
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
pub mod phone;
pub mod sink;
pub mod source;
pub mod video;
pub mod wire;
