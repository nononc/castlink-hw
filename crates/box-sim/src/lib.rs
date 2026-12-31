//! 确定性仿真：在一个线程、一条虚拟时间线上驱动若干状态机及其间的连接。
//!
//! 仿真只依赖状态机的接口（`box_types::Machine`），被测的状态机与装到设备上的是同一份代码。

mod air;
mod bonding;
mod cable;
mod hotspots;
mod net;
mod panel;
mod radio;
mod rng;
mod roster;
mod shelf;
mod signer;
mod sim;
mod sweep;
mod trace;

pub use air::Quietable;
pub use bonding::{Outcome, Pairable, Proposal, Suitor};
pub use cable::{Cable, TRANSFER};
pub use hotspots::{Hotspot, Hotspots};
pub use net::{Full, Network};
pub use panel::{Faceplate, Finger, Touch};
pub use radio::{Advertiser, Scanner, RESCAN};
pub use rng::Rng;
pub use roster::Roster;
pub use shelf::Shelf;
pub use signer::Signer;
pub use sim::{
    Census, CommandOf, DatagramProfile, End, EventOf, Hostable, LinkId, LinkInfo, LinkProfile,
    Node, NodeId, Sim, HARSH_CLOCK_PPM,
};
pub use sweep::{labelled, sweep};
pub use trace::{Entry, Step, Trace, DEFAULT_TRACE_LIMIT};
