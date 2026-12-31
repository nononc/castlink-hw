//! 状态机与驱动它的一方之间共用的类型。
//!
//! 本 crate 不依赖操作系统：只使用 `core` 与 `alloc`。

#![no_std]

extern crate alloc;

pub mod attribute;
pub mod beside;
pub mod bonding;
pub mod datagram;
pub mod identity;
pub mod inbox;
pub mod lookup;
pub mod machine;
pub mod merged;
pub mod missing;
pub mod neighbour;
pub mod panel;
pub mod pool;
pub mod radio;
pub mod record;
pub mod segments;
pub mod stack;
pub mod station;
pub mod stream;
pub mod strict;
#[cfg(test)]
mod testing;
pub mod time;
pub mod usb;

pub use beside::Beside;
pub use bonding::Bonding;
pub use datagram::Datagrams;
pub use identity::Identity;
pub use inbox::Inbox;
pub use lookup::Lookup;
pub use machine::{
    Both, Boundary, Control, DoneOf, Either, Input, InputOf, Job, LaneOf, Machine, Never, Nothing,
    NoticeOf, Output, OutputOf, RequestOf, Supply, Top,
};
pub use merged::Merged;
pub use missing::Missing;
pub use neighbour::Neighbours;
pub use panel::Panel;
pub use pool::Pool;
pub use radio::Radio;
pub use record::{replay, Recorded};
pub use segments::Segments;
pub use stack::{Passthrough, Stack};
pub use station::Station;
pub use stream::{ConnId, ConnectRequest, Streams};
pub use strict::Strict;
pub use time::Instant;
