//! 配件通道：配件与手机之间的一条可靠链路，其上是一问一答的控制消息。转接盒在其中处于配件一侧。
//!
//! 数据来自对端。解析不信任其中任何长度：格式不符时返回错误，不越界，不 panic。
//!
//! 线上格式与配件一侧的流程参照 CastLink 的 `Sources/Experimental/CarPlaySameDevice` 中的
//! `IAP2LinkCodec.swift` 与 `IAP2AccessorySession.swift` 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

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

pub mod accessory;
pub mod control;
pub mod packet;
pub mod phone;
pub mod session;
