//! 朝车机的一侧：不论所用的协议与组装的方式，运行日志以同样的方式说明转接盒对车机的了解。

use box_model::endpoint::SinkEnd;
use box_types::Machine;

/// 对车机扮演手机的状态机：它对车机的了解可以逐行说明。
pub trait Telling {
    /// 对车机的了解。没有车机接入时是它的默认值。
    type Known: Clone + Default + PartialEq;

    /// 此刻对车机的了解。
    fn known(&self) -> &Self::Known;

    /// 对车机的了解为 `known` 时的各行说明：车机报告的内容，以及由此得出的结论。
    /// 结论按该状态机实际所用的设定得出。
    fn told(&self, known: &Self::Known) -> Vec<String>;
}

/// 朝车机的一侧的各种组装：其中对车机扮演手机的状态机可供查看。
pub trait Facing: Machine<Up = SinkEnd> {
    /// 其中对车机扮演手机的状态机。
    type Sink: Telling;

    /// 其中对车机扮演手机的状态机，供查看它对车机的了解。
    fn sink(&self) -> &Self::Sink;
}
