//! CarPlay：转接盒对手机扮演车机。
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

pub mod attest;
pub mod audio;
pub mod control;
mod crypt;
pub mod entropy;
pub mod events;
pub mod hid;
pub mod info;
pub mod keyframes;
pub mod modes;
pub mod pairing;
pub mod phone;
pub mod plist;
pub mod receiver;
pub mod rtsp;
pub mod screen;
pub mod secure;
pub mod srp;
pub mod streams;
pub mod timing;
pub mod tlv8;
pub mod touch;
