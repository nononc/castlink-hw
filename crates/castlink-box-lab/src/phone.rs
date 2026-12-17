//! 一部虚拟 iPhone，经真实的套接字接入转接盒并放映。

use std::io;
use std::time::Duration;

use adapters_linux::{entropy, Reactor};
use box_model::peer::PhoneEvent;
use box_runtime::carplay::epoch;
use box_runtime::driver::Driver;
use box_runtime::presenter::{Presenter, Soundtrack};
use box_types::Stack;
use proto_carplay::pairing::Identity;
use proto_carplay::phone::{Interpreter, Manner, Phone as Virtual};

use crate::options::Phone;

/// 一段 1 千赫的三角波：48 千赫、双声道、16 位、低字节在前，共 20 毫秒。其中恰有整数个周期，
/// 循环播放时首尾相接。波形只用整数运算得出，在各种目标平台上逐字节相同。
///
/// 转接盒为媒体一路协商出其他格式时，车机播放的不是该音调。
fn tone() -> Soundtrack {
    /// 一个周期的帧数。
    const PERIOD: i16 = 48;
    /// 相邻两帧的差。峰值是它的 12 倍，即 7200。
    const STEP: i16 = 600;
    let piece = (0..20 * PERIOD)
        .flat_map(|frame| {
            // 前半个周期由谷升至峰，后半个周期由峰降至谷。
            let rising = frame % PERIOD;
            let level = rising.min(PERIOD - rising);
            let [low, high] = ((level - PERIOD / 4) * STEP).to_le_bytes();
            [low, high, low, high]
        })
        .collect();
    Soundtrack {
        pieces: vec![piece],
        interval: Duration::from_millis(20),
    }
}

/// 接入转接盒并放映，持续 `options.duration`；虚拟手机观察到的每一件事交给 `report`。
///
/// 手机的身份每次运行重新生成，因此每次都先按口令配对。
/// 数据报端口无法绑定时 panic；反应器或端口无法创建时返回错误。
pub fn phone(options: Phone, mut report: impl FnMut(&PhoneEvent)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let manner = Manner {
        identity: Identity::generate(entropy()?, entropy()?),
        accessory: None,
        pin: options.pin,
        seed: entropy()?,
        epoch: epoch(reactor.started()),
    };
    let calling = Stack::new(Virtual::new(options.boxed, manner), Interpreter::new());
    let machine = Stack::new(calling, Presenter::new(options.clip, Some(tone())));
    let ports = (reactor.streams()?, reactor.datagrams());
    let mut driver = Driver::new(machine, ports, reactor);
    let end = driver.now() + options.duration;
    while driver.now() < end {
        driver.turn_until(end);
        for event in driver.take_events() {
            report(&event);
        }
    }
    Ok(())
}
