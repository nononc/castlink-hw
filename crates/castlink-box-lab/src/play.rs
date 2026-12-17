//! 回放接入、亿连接出，经真实的套接字运行。

use std::io;

use adapters_linux::Reactor;
use box_ports::Absent;
use box_runtime::driver::Driver;
use box_runtime::journal::{watch, Seen};
use box_runtime::replay_easyconn::player;
use box_runtime::supervisor::{supervise, Policy};

use crate::options::Play;

/// 邀请车机并投屏，持续 `options.duration`；其间得知的每一件事交给 `report`。
///
/// 监听的端口无法绑定时 panic；反应器或端口无法创建时返回错误。
pub fn play(options: Play, report: impl FnMut(Seen)) -> io::Result<()> {
    let reactor = Reactor::new()?;
    let ports = (Absent, (reactor.streams()?, reactor.streams()?));
    let player = player(options.clip, options.car, &options.package);
    let machine = supervise(player, Policy::default());
    let mut driver = Driver::new(machine, ports, reactor);
    let until = driver.now() + options.duration;
    watch(&mut driver, Some(until), report);
    Ok(())
}
