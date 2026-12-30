//! 射频：投屏所用的无线网络与其他无线电（例如蓝牙）共用一颗射频时，画面在送达期间要求其他无线电安静。
//!
//! 组装（[`hushed`]）：受监督的转接盒旁并排有管理其他无线电的一层，二者之上是
//! `box_supervisor::Hush`：它按监督器上报的状态决定何时要求安静、何时要求恢复（见该模块的说明）。
//! 上方仍是监督器的命令与事件，原样通过：其上可以按原有的方式加上配置页。
//!
//! 下方在转接盒的各个端口之后多出管理其他无线电的一层的端口。安静具体由哪些动作构成由该端口决定，
//! 转接盒的其余部分不得知。
//!
//! 设备不具备这样的无线电时，该层以缺席的一层（`box_types::Missing`）代替，下方相应的一处没有边界：
//! 安静与恢复的要求无人执行，投屏不受影响。

use box_types::radio::Radio;
use box_types::{Beside, Control, Machine, Stack};

use crate::journal::{Seen, Watched};
use crate::supervisor::{Command, Event, Hush, Supervised};

/// 画面在送达期间要求其他无线电安静的转接盒。`M` 是受监督的转接盒，`R` 是管理其他无线电的一层。
pub type Hushed<M, R> = Stack<Beside<M, R>, Hush>;

/// 为受监督的转接盒 `machine` 加上管理其他无线电的一层 `radio`；设备不具备这样的无线电时给出
/// `box_types::Missing`。
pub fn hushed<M, R>(machine: M, radio: R) -> Hushed<M, R>
where
    M: Machine<Up = Control<Command, Event>>,
    R: Machine<Up = Radio>,
{
    Stack::new(Beside::new(machine, radio), Hush::new())
}

impl<M, R> Watched for Hushed<M, R>
where
    M: Watched<Up = Control<Command, Event>>,
    R: Machine<Up = Radio>,
    Hushed<M, R>: Machine<Up = Control<Command, Event>>,
{
    type Source = M::Source;
    type Car = M::Car;

    fn supervised(&self) -> &Supervised<M::Source, M::Car> {
        self.lower().left().supervised()
    }

    fn tell(event: &Event, report: &mut dyn FnMut(Seen)) {
        M::tell(event, report);
    }

    fn note(seen: Seen) -> Option<Command> {
        M::note(seen)
    }
}
