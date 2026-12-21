//! 一部虚拟手机，经真实的套接字接入转接盒并放映：虚拟 iPhone 以 CarPlay 接入，虚拟的 Android 手机以
//! Android Auto 或 CarLife 接入。

use std::io;
use std::time::Duration;

use adapters_linux::{entropy, Reactor};
use box_conformance::tone::tone as sine;
use box_model::peer::PhoneEvent;
use box_runtime::carplay::epoch;
use box_runtime::driver::Driver;
use box_runtime::presenter::{Presenter, Soundtrack};
use box_types::Stack;
use proto_androidauto::phone as android;
use proto_androidauto::secure::forged::Forged;
use proto_androidauto::source::PORT;
use proto_carlife::phone as carlife;
use proto_carplay::pairing::Identity;
use proto_carplay::phone::{Interpreter, Manner, Phone as Virtual};

use crate::options::{AndroidPhone, CarLifePhone, Phone};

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

/// 通话一路的采样率，以及每段声音的采样帧数。
const VOICE_RATE: u16 = 16_000;
const VOICE_FRAMES: u16 = 320;

/// 通话中对方的声音：一段 440 赫兹的正弦波，16 千赫、单声道、16 位、低字节在前，每段 20 毫秒，共一秒。
/// 其中恰有整数个周期，循环播放时首尾相接。
///
/// 转接盒为通话一路协商出其他格式时，车机播放的不是该正弦波。
fn voice() -> Soundtrack {
    let pieces = (0..VOICE_RATE / VOICE_FRAMES).map(|piece| {
        let from = usize::from(piece * VOICE_FRAMES);
        sine(u32::from(VOICE_RATE), 1, from, usize::from(VOICE_FRAMES))
    });
    Soundtrack {
        pieces: pieces.collect(),
        interval: Duration::from_millis(20),
    }
}

/// 接入转接盒并放映，持续 `options.duration`；虚拟手机观察到的每一件事交给 `report`。
///
/// `options.call` 为真时声音是一次通话：虚拟手机以通话的用途送出对方的声音，并使用车机的麦克风；
/// 否则以媒体的用途送出一段音调。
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
    let presenter = match options.call {
        true => Presenter::calling(options.clip, voice()),
        false => Presenter::new(options.clip, Some(tone())),
    };
    let machine = Stack::new(calling, presenter);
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

/// 虚拟的 Android 手机握手时出示的自签证书中的名称。
const ORGANIZATION: &str = "castlink-box-lab phone";
/// 现生成的私钥的位数。
pub(crate) const KEY_BITS: usize = 2048;

/// 以 Android Auto 接入转接盒并放映，持续 `options.duration`；虚拟手机观察到的每一件事交给 `report`。
/// 声音是以媒体的用途送出的一段音调。
///
/// 手机握手时出示的身份每次运行重新生成。反应器或端口无法创建、身份无法生成时返回错误。
pub fn android_phone(options: AndroidPhone, mut report: impl FnMut(&PhoneEvent)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let forged = Forged::new(entropy()?, KEY_BITS, ORGANIZATION);
    let identity = forged.and_then(|forged| forged.identity().ok());
    let settings = android::Settings {
        seed: entropy()?,
        identity: identity.ok_or(io::Error::other("虚拟手机的身份无法生成"))?,
        suites: Vec::new(),
        name: "CastLink 联调的虚拟手机".to_string(),
        to: (options.boxed, PORT).into(),
    };
    let presenter = Presenter::new(options.clip, Some(tone()));
    let machine = Stack::new(android::Phone::new(settings), presenter);
    let mut driver = Driver::new(machine, reactor.streams()?, reactor);
    let end = driver.now() + options.duration;
    while driver.now() < end {
        driver.turn_until(end);
        for event in driver.take_events() {
            report(&event);
        }
    }
    Ok(())
}

/// 以 CarLife 接入转接盒并放映，持续 `options.duration`；虚拟手机观察到的每一件事交给 `report`。
/// 声音是在媒体的通道上送出的一段音调。
///
/// 虚拟手机在协议规定的六个端口上等待转接盒连接，并向转接盒发出数据报，转接盒由此找到它。
/// 内容加密的密钥每次运行重新生成。监听的端口无法绑定时 panic；反应器或端口无法创建时返回错误。
pub fn carlife_phone(options: CarLifePhone, mut report: impl FnMut(&PhoneEvent)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let mut manner = carlife::Manner {
        seed: entropy()?,
        ..carlife::Manner::default()
    };
    manner.device.model = "CastLink 联调的虚拟手机".to_string();
    let presenter = Presenter::new(options.clip, Some(tone()));
    let machine = Stack::new(carlife::Phone::new(options.boxed, manner), presenter);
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
