//! 射频的端口在可执行文件中：它的结果逐行写入运行日志，每一项只说明一次；
//! 它所处的环境经操作系统打开套接字，控制器不存在时出错而不影响调用方。

use std::convert::Infallible;
use std::io;

use adapters_linux::Reactor;
use ble_bluez::radio::{Bearer, Controller, Host, Interval, Packets, Sniffer, EVENTS};
use box_ports::Port;
use box_types::radio::Request;
use box_types::Instant;
use castlink_box::bluetooth::Controllers;
use castlink_box::Troubles;

/// 没有蓝牙适配器的设备。
struct Bare;

/// 无从取得的套接字。
struct Never(Infallible);

impl Packets for Never {
    fn recv(&mut self, _packet: &mut [u8]) -> io::Result<usize> {
        match self.0 {}
    }

    fn send(&mut self, _packet: &[u8]) -> io::Result<()> {
        match self.0 {}
    }
}

impl Controller for Never {
    fn links(&mut self) -> io::Result<Vec<(u16, Bearer)>> {
        match self.0 {}
    }
}

impl Host for Bare {
    type Controller = Never;
    type Management = Never;

    fn controller(&mut self, _adapter: u16, _events: &[u8]) -> io::Result<Never> {
        Err(io::Error::from_raw_os_error(19))
    }

    fn management(&mut self) -> io::Result<Never> {
        Err(io::Error::from_raw_os_error(19))
    }

    fn now(&mut self) -> Instant {
        Instant::default()
    }

    fn recall(&mut self, _at: Instant) {}
}

#[test]
fn each_outcome_of_the_radio_is_told_once_in_a_line() {
    let mut radio = Sniffer::new(Bare, Interval::default());
    let mut troubles = Troubles::default();
    assert_eq!(troubles.aired(&radio), [] as [&str; 0]);

    radio.request(Request::Quiet);
    let quiet =
        "蓝牙未能安静：查找是否停止不明：管理接口没有答复；无法向控制器发出命令：没有蓝牙适配器";
    assert_eq!(troubles.aired(&radio), [quiet]);
    assert_eq!(troubles.aired(&radio), [] as [&str; 0]);

    // 两次查看之间的各项结果按先后一并给出。
    radio.request(Request::Restore);
    radio.request(Request::Quiet);
    let restored = "蓝牙恢复：没有须恢复的设置";
    assert_eq!(troubles.aired(&radio), [restored, quiet]);
    assert_eq!(troubles.aired(&radio), [] as [&str; 0]);
}

#[test]
fn a_controller_that_does_not_exist_is_an_error_and_the_reactor_goes_on() {
    let reactor = Reactor::new().expect("可以创建反应器");
    let mut controllers = Controllers::new(reactor.outlet().expect("可以取得"));
    // 运行环境没有蓝牙时同样出错。
    assert!(controllers.controller(0xFFF0, &EVENTS).is_err());
    assert!(controllers.controller(0xFFF0, &EVENTS).is_err());
}
