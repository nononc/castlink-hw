//! 浏览器接收端：转接盒在一个端口上提供接收页面，使用者以浏览器打开即可观看投屏。
//!
//! 它与朝车机的一侧并排，其上是使二者同时接收的一层（见 [`shared`]）：车机在场时投屏按车机的要求进行，
//! 浏览器观看同一路画面，由页面缩放，它的触控同样送达手机，车机上有手指按下期间除外；
//! 车机不在场时浏览器独自接收，画面按它的窗口。
//! 没有浏览器打开页面时，浏览器接收端只占用监听的端口，交给车机的每一项内容只多出一次判断；
//! 设定中没有给出端口时不监听。
//! 下方自左至右依次是：朝车机一侧的各处边界、浏览器接收端的字节流。
//!
//! 一台转接盒由朝手机的一侧与朝车机的一侧组装而成；朝车机的一侧之外另设浏览器接收端时见 [`sharing`]，
//! 两侧各自的组装见各协议的模块。

use box_model::endpoint::{SinkEnd, SourceEnd};
use box_session::{assemble, Assembled};
use box_supervisor::Together;
use box_types::{Beside, Machine, Stack};

use crate::cable::Tethered;
use crate::facing::Facing;

/// 浏览器接收端的状态机及其设定。
pub use browser_receiver::sink::{Browser, Settings};

/// 朝车机的一侧与浏览器接收端并排，其上是使二者同时接收的一层：朝车机的一侧决定计划，浏览器观看。
pub type Shared<K> = Stack<Beside<K, Browser>, Together>;

/// 在朝车机的一侧 `car` 之外另设浏览器接收端。浏览器观看的画面不超过它的设定中画面的大小的上限。
pub fn shared<K>(car: K, browser: Settings) -> Shared<K>
where
    K: Machine<Up = SinkEnd>,
{
    let largest = browser.size;
    Stack::new(
        Beside::new(car, Browser::new(browser)),
        Together::new(largest),
    )
}

/// 朝手机的一侧 `S` 与朝车机的一侧 `K` 组装成的转接盒，朝车机的一侧之外另设浏览器接收端。
pub type Sharing<S, K> = Assembled<S, Shared<K>>;

/// 把朝手机的一侧 `source` 与朝车机的一侧 `car` 组装成一台转接盒，朝车机的一侧之外另设浏览器接收端：
/// 投屏按车机的要求进行，浏览器观看同一路画面；车机不在场时浏览器独自接收。
/// 下方自左至右依次是：朝手机一侧的各处边界、朝车机一侧的各处边界、浏览器接收端的字节流。
pub fn sharing<S, K>(source: S, car: K, browser: Settings) -> Sharing<S, K>
where
    S: Machine<Up = SourceEnd>,
    K: Machine<Up = SinkEnd>,
{
    assemble(source, shared(car, browser))
}

impl<K> Facing for Shared<K>
where
    K: Facing,
    Shared<K>: Machine<Up = SinkEnd>,
{
    type Sink = K::Sink;

    fn sink(&self) -> &K::Sink {
        self.lower().left().sink()
    }

    fn cable(&self) -> Option<&Tethered> {
        self.lower().left().cable()
    }
}
