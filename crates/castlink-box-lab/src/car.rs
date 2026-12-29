//! 虚拟车机，经真实的套接字运行：接入转接盒，接收画面与声音；转接盒请求麦克风的声音期间送出一段正弦波。
//!
//! - 虚拟亿连车机（[`car`]）等待邀请，反向连接转接盒。给出公布所用的地址时，它在所处的网络上公布车机的服务，
//!   转接盒据此找到它；多播经该地址所在的接口收发。按经线缆接入的方式运行时，它不等待邀请，
//!   每隔一秒主动连接转接盒，直到建立连接。
//! - 虚拟 CarLife 车机（[`carlife_car`]）等待转接盒发出的数据报，连接发出它的地址。

use std::io;
use std::time::Duration;

use adapters_linux::{entropy, Reactor};
use box_conformance::tone::tone;
use box_model::peer::{CarCommand, CarEvent};
use box_ports::Port;
use box_runtime::discovery::{Command, Host, Responder, Service};
use box_runtime::driver::Driver;
use box_types::{Beside, Boundary, Either, Machine, Never, NoticeOf, RequestOf, Stack};
use proto_carlife::head_unit::{self as carlife, Awaiting};
use proto_easyconn::head_unit::{Car as Virtual, Interpreter, Manner};
use proto_easyconn::{discovery, invite};

use crate::options::{Car, CarLifeCar};

/// 公布的服务的实例名称。
pub const INSTANCE: &str = "EasyConn";
/// 公布时本机在网络上的主机名。
pub const HOST: &str = "castlink-lab-car";

/// 车机公布的服务：它在惯用的端口上等待邀请，附加说明中给出该端口。
pub fn service() -> Service {
    let port = invite::PORT;
    Service {
        instance: INSTANCE.to_string(),
        kind: discovery::SERVICE.to_string(),
        port,
        txt: vec![(discovery::PORT_NOTE.to_string(), port.to_string())],
    }
}

/// 虚拟车机的麦克风：16 千赫、单声道，每 20 毫秒送出一段，其中是 [`VOICE_FRAMES`] 个采样帧。
const VOICE_RATE: u32 = 16_000;
const VOICE_FRAMES: usize = 320;
const VOICE_EVERY: Duration = Duration::from_millis(20);

/// 经线缆接入的车机主动连接转接盒的间隔。
const ARRIVE_EVERY: Duration = Duration::from_secs(1);

/// 运行虚拟亿连车机，持续 `options.duration`；它观察到的每一件事交给 `report`。
///
/// 转接盒请求麦克风的声音期间，它每 20 毫秒送出一段 440 赫兹的正弦波（16 千赫、单声道），各段首尾相接。
///
/// 监听的端口无法绑定、多播组无法加入时 panic；反应器或端口无法创建时返回错误。
pub fn car(options: Car, report: impl FnMut(&CarEvent)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let manner = Manner::default();
    let interpreter = Interpreter::new(&manner);
    let virtual_car = Stack::new(Virtual::new(options.boxed, manner), interpreter);
    let seed = u64::from_le_bytes(entropy()?);
    let machine = Beside::new(virtual_car, Responder::new(seed));
    if let Some(address) = options.announce {
        reactor.multicast_via(address);
    }
    let ports = (reactor.streams()?, reactor.datagrams());
    let mut driver = Driver::new(machine, ports, reactor);
    if let Some(address) = options.announce {
        let host = Host {
            name: HOST.to_string(),
            address,
        };
        let service = service();
        driver.command(Either::Right(Command::Publish { host, service }));
    }
    // 公布服务的一方只在服务无法公布时上报，此处公布的服务总是可以公布。
    let seen = |event| match event {
        Either::Left(event) => Some(event),
        Either::Right(_) => None,
    };
    let arriving = options.cabled.then_some(ARRIVE_EVERY);
    attend(
        driver,
        options.duration,
        arriving,
        Either::Left,
        seen,
        report,
    );
    Ok(())
}

/// 运行虚拟 CarLife 车机，持续 `options.duration`；它观察到的每一件事交给 `report`。
///
/// 它在数据报端口上等待：转接盒发出的数据报到达时，连接发出它的地址。转接盒请求麦克风的声音期间，
/// 它送出的声音同 [`car`]。
///
/// 数据报端口无法绑定时 panic；反应器或端口无法创建时返回错误。
pub fn carlife_car(options: CarLifeCar, report: impl FnMut(&CarEvent)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let machine = Awaiting::new(carlife::Manner::default());
    let ports = (reactor.streams()?, reactor.datagrams());
    let mut driver = Driver::new(machine, ports, reactor);
    driver.command(CarCommand::Arrive);
    attend(
        driver,
        options.duration,
        None,
        |command| command,
        Some,
        report,
    );
    Ok(())
}

/// 运行接在端口上的虚拟车机，持续 `duration`；它观察到的每一件事交给 `report`。
/// `command` 把对虚拟车机下达的命令写成该状态机接受的命令，`seen` 自它上报的事件中取出虚拟车机观察到的事。
///
/// 转接盒请求麦克风的声音期间，每 20 毫秒送出一段 440 赫兹的正弦波（16 千赫、单声道），各段首尾相接。
/// 给出 `arriving` 时，每隔该时长要求虚拟车机主动接入一次：已建立连接时该要求没有作用。
fn attend<M, P>(
    mut driver: Driver<M, P, Reactor>,
    duration: Duration,
    arriving: Option<Duration>,
    command: impl Fn(CarCommand) -> RequestOf<M::Up>,
    seen: impl Fn(NoticeOf<M::Up>) -> Option<CarEvent>,
    mut report: impl FnMut(&CarEvent),
) where
    M: Machine<Up: Boundary<Lane: Never>>,
    P: Port<M::Down>,
{
    let end = driver.now() + duration;
    // 转接盒请求麦克风的声音期间：已送出的采样帧数，以及下一段应当送出的时刻。
    let mut speaking = None;
    let mut arrival = arriving.map(|every| (driver.now(), every));
    while driver.now() < end {
        let now = driver.now();
        if let Some((due, every)) = arrival.as_mut().filter(|(due, _)| *due <= now) {
            driver.command(command(CarCommand::Arrive));
            *due = now + *every;
        }
        if let Some((spoken, due)) = speaking.as_mut().filter(|(_, due)| *due <= now) {
            let voice = tone(VOICE_RATE, 1, *spoken, VOICE_FRAMES);
            driver.command(command(CarCommand::Speak(voice)));
            (*spoken, *due) = (*spoken + VOICE_FRAMES, *due + VOICE_EVERY);
        }
        let spoken = speaking.map_or(end, |(_, due)| end.min(due));
        driver.turn_until(arrival.map_or(spoken, |(due, _)| spoken.min(due)));
        for event in driver.take_events().into_iter().filter_map(&seen) {
            if let CarEvent::Listening(listening) = event {
                speaking = listening.then(|| (0, driver.now()));
            }
            report(&event);
        }
    }
}
