//! 一台虚拟亿连车机，经真实的套接字运行：等待邀请，反向连接转接盒，接收画面与声音。
//!
//! 给出公布所用的地址时，它在所处的网络上公布车机的服务，转接盒据此找到它；多播经该地址所在的接口收发。

use std::io;

use adapters_linux::{entropy, Reactor};
use box_model::peer::CarEvent;
use box_runtime::discovery::{Command, Host, Responder, Service};
use box_runtime::driver::Driver;
use box_types::{Beside, Either, Stack};
use proto_easyconn::head_unit::{Car as Virtual, Interpreter, Manner};
use proto_easyconn::{discovery, invite};

use crate::options::Car;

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

/// 运行虚拟车机，持续 `options.duration`；它观察到的每一件事交给 `report`。
///
/// 监听的端口无法绑定、多播组无法加入时 panic；反应器或端口无法创建时返回错误。
pub fn car(options: Car, mut report: impl FnMut(&CarEvent)) -> io::Result<()> {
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
    let end = driver.now() + options.duration;
    while driver.now() < end {
        driver.turn_until(end);
        for event in driver.take_events() {
            // 公布服务的一方只在服务无法公布时上报，此处公布的服务总是可以公布。
            if let Either::Left(event) = event {
                report(&event);
            }
        }
    }
    Ok(())
}
