//! 对端是否仍然存在，内容送达接收端对端的进展，以及一次投屏结束的原因。

/// 对端是否仍然存在。各协议各有判定方法，模型中只有这两种状态；认定对端已不存在时，
/// 端点报告的是结束，原因为 [`EndReason::Timeout`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    /// 应有的应答迟迟未到。
    Suspect,
}

/// 内容送达接收端对端的进展。
///
/// 计划下达只说明两侧就内容达成一致，不说明内容已在送达：内容源可能迟迟不给出画面。
/// 接收端在进展发生时各报告一次，上层据此区分「已开始」与「画面已在送达」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// 本次投屏的第一帧画面已交给发往对端的通道。对端是否已经显示无从得知。
    FirstPicture,
}

/// 一次投屏结束的原因。转接盒没有屏幕，事后只能凭它得知断开的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// 对端关闭了连接。
    PeerClosed,
    /// 对端不再应答。
    Timeout,
    /// 两侧可输出与可接收的内容没有交集。
    NegotiationFailed,
    /// 认证未通过。
    AuthenticationFailed,
    /// 用户要求停止。此后不自动重连。
    Requested,
    /// 另一个接收端取代了正在接收的一方：投屏随即按它的要求重新开始。
    Superseded,
    /// 转接盒自身出错。
    Internal,
}
