//! 亿连：转接盒对车机扮演手机。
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

pub mod approach;
pub mod audio;
pub mod ble;
pub mod business;
pub mod button;
pub mod capture;
pub mod car;
pub mod client_info;
pub mod command;
pub mod discovery;
pub mod head_unit;
pub mod invite;
pub mod microphone;
pub mod probe;
pub mod sink;
pub mod status;
pub mod touch;
pub mod video;
