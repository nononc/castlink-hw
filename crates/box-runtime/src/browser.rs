//! 浏览器接收端：转接盒在一个端口上提供接收页面，使用者以浏览器打开即可观看投屏。
//!
//! 它与朝车机的一侧并排，其上是在两个接收端之中择一的一层（见 [`shared`]）：先有对端的一方接收投屏，
//! 另一方等到它结束。没有浏览器打开页面时，浏览器接收端只占用监听的端口；设定中没有给出端口时不监听。
//! 下方自左至右依次是：朝车机一侧的各处边界、浏览器接收端的字节流。

use box_model::endpoint::SinkEnd;
use box_supervisor::Alternate;
use box_types::{Beside, Machine, Stack};
use proto_easyconn::sink::Sink;

use crate::easyconn::Facing;

/// 浏览器接收端的状态机及其设定。
pub use browser_receiver::sink::{Browser, Settings};

/// 朝车机的一侧与浏览器接收端并排，其上是在二者之中择一的一层。
pub type Shared<K> = Stack<Beside<K, Browser>, Alternate>;

/// 在朝车机的一侧 `car` 之外另设浏览器接收端。
pub fn shared<K>(car: K, browser: Settings) -> Shared<K>
where
    K: Machine<Up = SinkEnd>,
{
    Stack::new(Beside::new(car, Browser::new(browser)), Alternate::new())
}

impl<K> Facing for Shared<K>
where
    K: Facing,
    Shared<K>: Machine<Up = SinkEnd>,
{
    fn sink(&self) -> &Sink {
        self.lower().left().sink()
    }
}
