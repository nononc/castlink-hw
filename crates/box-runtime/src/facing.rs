//! 朝车机的一侧与朝手机的一侧：不论所用的协议与组装的方式，运行日志以同样的方式说明转接盒对两侧对端的了解。

use box_model::endpoint::{SinkEnd, SourceEnd};
use box_types::Machine;
use proto_carplay::receiver::Receiver;

use crate::cable::Tethered;

/// 对对端扮演另一方的状态机（对车机扮演手机的，或对手机扮演车机的）：它对对端的了解可以逐行说明。
pub trait Telling {
    /// 对对端的了解。没有对端接入时是它的默认值。
    type Known: Clone + Default + PartialEq;

    /// 此刻对对端的了解。
    fn known(&self) -> &Self::Known;

    /// 对对端的了解为 `known` 时的各行说明：对端报告的内容，以及由此得出的结论。
    /// 结论按该状态机实际所用的设定得出。
    fn told(&self, known: &Self::Known) -> Vec<String>;
}

/// 没有可以说明的了解。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Untold;

impl Telling for Untold {
    type Known = ();

    fn known(&self) -> &() {
        &()
    }

    fn told(&self, (): &()) -> Vec<String> {
        Vec::new()
    }
}

/// 朝车机的一侧的各种组装：其中对车机扮演手机的状态机可供查看。
pub trait Facing: Machine<Up = SinkEnd> {
    /// 其中对车机扮演手机的状态机。
    type Sink: Telling;

    /// 其中对车机扮演手机的状态机，供查看它对车机的了解。
    fn sink(&self) -> &Self::Sink;

    /// 车机经 USB 线缆接入时，线缆上的设备一侧，供查看车机一侧的主机在配对服务上的核对进行到何处。
    /// 车机不经线缆接入时没有。
    fn cable(&self) -> Option<&Tethered> {
        None
    }
}

/// 朝手机的一侧的各种组装：其中对手机扮演车机的状态机可供查看。
pub trait Hosting: Machine<Up = SourceEnd> {
    /// 其中对手机的了解可以逐行说明的状态机。内容源没有这类了解时是 [`Untold`]。
    type Host: Telling;

    /// 该状态机，供查看它对手机的了解。
    fn host(&self) -> &Self::Host;

    /// 其中 CarPlay 扮演车机的状态机，供查看手机已打开的各路声音。内容源不由它构成时没有。
    fn receiver(&self) -> Option<&Receiver>;
}
