//! H.264 与 HEVC 字节流的分帧：Annex-B 与长度前缀两种封装，配置记录中的参数集，
//! 以及一条码流中陆续到达的参数集与画面。
//!
//! 数据来自对端。解析不信任其中任何长度：格式不符时返回 [`Error`]，不越界，不 panic。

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

pub mod annex_b;
pub mod config;
mod error;
pub mod h264;
pub mod h265;
pub mod sets;

pub use error::Error;

/// 单个 NAL 单元的长度上限。
pub const MAX_UNIT: usize = 8 * 1024 * 1024;
