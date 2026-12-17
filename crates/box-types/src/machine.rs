use alloc::string::String;
use core::convert::Infallible;
use core::fmt;
use core::marker::PhantomData;

use crate::segments::Segments;
use crate::time::Instant;

/// 状态机与相邻一层之间的一道边界上使用的词汇。
///
/// 边界两侧分别是下层（提供方）与上层（使用方）。上层向下层提出要求，下层向上层报告发生的事；
/// 待发送的数据由下层在能够发出时向上层拉取（见 [`Machine::poll_transmit`]）。
pub trait Boundary {
    /// 上层向下层提出的要求。
    type Request;
    /// 下层向上层报告的事。
    type Notice;
    /// 可供下层拉取待发数据的通道的编号。没有这类通道的边界取 [`Infallible`]。
    type Lane: Copy;
}

/// 不存在的边界：没有要求，没有报告，没有通道。
pub enum Nothing {}

impl Boundary for Nothing {
    type Request = Infallible;
    type Notice = Infallible;
    type Lane = Infallible;
}

/// 命令与事件：上层下达类型为 `C` 的命令，状态机上报类型为 `E` 的事件。
pub struct Control<C, E>(PhantomData<fn(C) -> E>);

impl<C, E> Boundary for Control<C, E> {
    type Request = C;
    type Notice = E;
    type Lane = Infallible;
}

/// 两道边界并在一起：要求、报告与通道各是两者之一。
pub struct Both<A, B>(PhantomData<fn(A, B)>);

impl<A: Boundary, B: Boundary> Boundary for Both<A, B> {
    type Request = Either<A::Request, B::Request>;
    type Notice = Either<A::Notice, B::Notice>;
    type Lane = Either<A::Lane, B::Lane>;
}

/// 没有任何取值的类型。用作通道编号时，表示边界上没有可拉取的通道。
pub trait Never: Copy {
    /// 既然不可能存在这样的值，取得它即可得到任何结果。
    fn absurd<T>(self) -> T;
}

impl Never for Infallible {
    fn absurd<T>(self) -> T {
        match self {}
    }
}

impl<A: Never, B: Never> Never for Either<A, B> {
    fn absurd<T>(self) -> T {
        match self {
            Either::Left(never) => never.absurd(),
            Either::Right(never) => never.absurd(),
        }
    }
}

pub type RequestOf<B> = <B as Boundary>::Request;
pub type NoticeOf<B> = <B as Boundary>::Notice;
pub type LaneOf<B> = <B as Boundary>::Lane;

/// 状态机交给运行环境代为执行的计算。
///
/// 计算不做 I/O，结果只取决于它自身携带的数据。运行环境可以在另一个线程上执行它，
/// 状态机在此期间正常处理其他输入。
pub trait Job: Send + 'static {
    type Done: Send + 'static;

    fn run(self) -> Self::Done;
}

impl Job for Infallible {
    type Done = Infallible;

    fn run(self) -> Infallible {
        match self {}
    }
}

/// 两者之一。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Either<A, B> {
    Left(A),
    Right(B),
}

impl<A: Job, B: Job> Job for Either<A, B> {
    type Done = Either<A::Done, B::Done>;

    fn run(self) -> Self::Done {
        match self {
            Either::Left(job) => Either::Left(job.run()),
            Either::Right(job) => Either::Right(job.run()),
        }
    }
}

/// 交给状态机的输入。`D` 是状态机下方的边界，`U` 是上方的边界，`J` 是它交出的计算。
pub enum Input<D: Boundary, U: Boundary, J: Job> {
    /// 下层报告的事。
    Below(D::Notice),
    /// 上层提出的要求。
    Above(U::Request),
    /// [`Output::Job`] 交出的计算已经完成。
    Done(J::Done),
    /// [`Machine::next_wake`] 给出的时刻已到。
    Tick,
}

/// 状态机要求执行的动作。
pub enum Output<D: Boundary, U: Boundary, J: Job> {
    /// 向下层提出的要求。
    Below(D::Request),
    /// 向上层报告的事。
    Above(U::Notice),
    /// 交给运行环境执行的计算，结果以 [`Input::Done`] 返回。
    Job(J),
}

pub type InputOf<M> = Input<<M as Machine>::Down, <M as Machine>::Up, <M as Machine>::Job>;
pub type OutputOf<M> = Output<<M as Machine>::Down, <M as Machine>::Up, <M as Machine>::Job>;
pub type DoneOf<M> = <<M as Machine>::Job as Job>::Done;

impl<D, U, J> fmt::Debug for Input<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job,
    D::Notice: fmt::Debug,
    U::Request: fmt::Debug,
    J::Done: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Input::Below(notice) => formatter.debug_tuple("Below").field(notice).finish(),
            Input::Above(request) => formatter.debug_tuple("Above").field(request).finish(),
            Input::Done(done) => formatter.debug_tuple("Done").field(done).finish(),
            Input::Tick => formatter.write_str("Tick"),
        }
    }
}

impl<D, U, J> fmt::Debug for Output<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job + fmt::Debug,
    D::Request: fmt::Debug,
    U::Notice: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Output::Below(request) => formatter.debug_tuple("Below").field(request).finish(),
            Output::Above(notice) => formatter.debug_tuple("Above").field(notice).finish(),
            Output::Job(job) => formatter.debug_tuple("Job").field(job).finish(),
        }
    }
}

impl<D, U, J> Clone for Input<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job,
    D::Notice: Clone,
    U::Request: Clone,
    J::Done: Clone,
{
    fn clone(&self) -> Self {
        match self {
            Input::Below(notice) => Input::Below(notice.clone()),
            Input::Above(request) => Input::Above(request.clone()),
            Input::Done(done) => Input::Done(done.clone()),
            Input::Tick => Input::Tick,
        }
    }
}

impl<D, U, J> Clone for Output<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job + Clone,
    D::Request: Clone,
    U::Notice: Clone,
{
    fn clone(&self) -> Self {
        match self {
            Output::Below(request) => Output::Below(request.clone()),
            Output::Above(notice) => Output::Above(notice.clone()),
            Output::Job(job) => Output::Job(job.clone()),
        }
    }
}

impl<D, U, J> PartialEq for Input<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job,
    D::Notice: PartialEq,
    U::Request: PartialEq,
    J::Done: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Input::Below(left), Input::Below(right)) => left == right,
            (Input::Above(left), Input::Above(right)) => left == right,
            (Input::Done(left), Input::Done(right)) => left == right,
            (Input::Tick, Input::Tick) => true,
            _ => false,
        }
    }
}

impl<D, U, J> PartialEq for Output<D, U, J>
where
    D: Boundary,
    U: Boundary,
    J: Job + PartialEq,
    D::Request: PartialEq,
    U::Notice: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Output::Below(left), Output::Below(right)) => left == right,
            (Output::Above(left), Output::Above(right)) => left == right,
            (Output::Job(left), Output::Job(right)) => left == right,
            _ => false,
        }
    }
}

/// 可以被拉取待发数据的一方。
pub trait Supply<L> {
    /// 向 `out` 追加通道 `lane` 上待发送的数据，追加的总长不超过 `budget`。没有待发送的数据时不追加。
    fn pull(&mut self, lane: L, budget: usize, out: &mut Segments);
}

impl<L, F> Supply<L> for F
where
    F: FnMut(L, usize, &mut Segments),
{
    fn pull(&mut self, lane: L, budget: usize, out: &mut Segments) {
        self(lane, budget, out);
    }
}

/// 最上层的状态机之上没有可拉取的一方。
pub struct Top;

impl<L: Never> Supply<L> for Top {
    fn pull(&mut self, lane: L, _budget: usize, _out: &mut Segments) {
        lane.absurd()
    }
}

/// 不做 I/O 的状态机。
///
/// 状态机不读取时钟、不创建线程、不访问套接字。它位于两道边界之间：下方是 [`Down`](Machine::Down)，
/// 上方是 [`Up`](Machine::Up)。驱动它的一方（运行环境，或把它与其他状态机叠在一起的组合）遵守以下次序：
///
/// 1. 调用 [`handle`](Machine::handle) 交付一项输入；
/// 2. 反复调用 [`poll_output`](Machine::poll_output)，直到返回 `None`；
/// 3. 对下方边界上每条当前可以发出数据的通道调用 [`poll_transmit`](Machine::poll_transmit)，
///    然后回到第 2 步，直到这两步都不再有所得；
/// 4. 读取 [`next_wake`](Machine::next_wake) 并据此安排下一次 [`Input::Tick`]。
///
/// 动作取尽之前不得交付下一项输入：`handle` 之前的最后一次调用必须是返回 `None` 的 `poll_output`。
/// 状态机构造完成后、收到第一项输入之前同样如此。各次调用给出的 `now` 单调不减。
pub trait Machine {
    type Down: Boundary;
    type Up: Boundary;
    type Job: Job;

    /// 交付一项输入。
    fn handle(&mut self, now: Instant, input: InputOf<Self>);

    /// 取出下一项待执行的动作。
    fn poll_output(&mut self, now: Instant) -> Option<OutputOf<Self>>;

    /// 向 `out` 追加下方通道 `lane` 上待发送的数据，追加的总长不超过 `budget`。
    /// 没有待发送的数据时不追加。
    ///
    /// 发送由下层在能够发出时拉取，尚未取走的数据留在状态机内，积压的上限与丢弃策略由状态机决定。
    /// 状态机转发上层的数据时，经 `above` 向上层拉取。
    fn poll_transmit(
        &mut self,
        now: Instant,
        lane: LaneOf<Self::Down>,
        budget: usize,
        out: &mut Segments,
        above: &mut dyn Supply<LaneOf<Self::Up>>,
    ) {
        let _ = (now, lane, budget, out, above);
    }

    /// 状态机最迟需要在何时收到 [`Input::Tick`]。`None` 表示不需要定时唤醒。
    ///
    /// 驱动方在每轮驱动之后重新读取该值，此前安排的唤醒随之作废。
    fn next_wake(&self) -> Option<Instant> {
        None
    }

    /// 状态机内部在任意两次调用之间都应当成立的条件是否成立；不成立时返回说明。
    ///
    /// 默认不检查任何条件。有这类条件的状态机在此处写出它们；由几个部分组合而成的状态机依次检查各个部分。
    /// [`Strict`](crate::Strict) 在每次调用之后检查，仿真中的每个节点因此每处理完一件事都被检查一次。
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
}
