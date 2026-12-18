//! 发给浏览器的接收页面。
//!
//! 页面连接 `/stream`，按 [`crate::wire`] 中的消息接收画面与声音、回传触控。画面有两种解码的途径，
//! 由页面自行选择：浏览器提供逐帧解码的接口时逐帧解码（只在安全的上下文中提供）；否则把分片的 MP4
//! 交给 `<video>` 播放。
//!
//! 页面带有它自身的版本（[`version`]）：转接盒在每条连接开头告知当前的版本，浏览器中打开的页面
//! 与之不同时自行重新载入一次。
//!
//! 页面的原文是一段静态的文字，不占用堆：交给浏览器时分为版本之前的文字、版本、版本之后的文字三段。
//!
//! 页面改写自 CastLink 的 `Sources/Sinks/BrowserReceiver/BrowserReceiverPage.swift`，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::format;
use alloc::string::String;

/// 页面的种类。
pub const KIND: &str = "text/html; charset=utf-8";

/// 页面的原文。[`MARK`] 处填入版本。
const TEMPLATE: &str = include_str!("page.html");
/// 原文中填入版本的位置。
const MARK: &str = "@PAGE@";

/// 页面的版本：原文的 FNV-1a（32 位）以八位十六进制写出。原文有任何改动，它随之改变。
pub fn version() -> String {
    let mix = |hash: u32, byte: u8| (hash ^ u32::from(byte)).wrapping_mul(16_777_619);
    let hash = TEMPLATE.bytes().fold(2_166_136_261, mix);
    format!("{hash:08x}")
}

/// 页面中版本之前与之后的文字。
pub fn around() -> (&'static str, &'static str) {
    TEMPLATE.split_once(MARK).unwrap_or((TEMPLATE, ""))
}

/// 页面的字节数。
pub fn len() -> usize {
    let (before, after) = around();
    before.len() + 8 + after.len()
}
