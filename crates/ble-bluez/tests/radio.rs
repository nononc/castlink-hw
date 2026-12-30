//! 射频的端口的场景。控制器与内核的管理接口由用例扮演，时刻由用例拨动。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::time::Duration;

use ble_bluez::radio::{
    Controller, Host, Interval, Packets, Sniffer, ADAPTER, BATCH, EVENTS, KEPT, LINKS, LONGEST,
    PAUSE, REST, SETTLE,
};
use box_ports::Port;
use box_types::radio::Request;
use box_types::Instant;

/// 操作系统的几个错误号。
const EPERM: i32 = 1;
const ENODEV: i32 = 19;
const EPIPE: i32 = 32;
const EAFNOSUPPORT: i32 = 97;
const ENETDOWN: i32 = 100;

/// 一个由用例扮演的套接字的另一端。
#[derive(Default)]
struct Far {
    /// 端口发出的各个包。
    sent: Vec<Vec<u8>>,
    /// 留待端口读取的各个包；其中的错误号使读取出错。
    arriving: VecDeque<Result<Vec<u8>, i32>>,
    /// 给出时发送以该错误号出错。
    refusing: Option<i32>,
    /// 端口此刻持有的套接字的个数。
    held: usize,
    /// 端口至今打开的次数。
    opened: usize,
    /// 给出时打开以该错误号出错。
    missing: Option<i32>,
}

#[derive(Default)]
struct World {
    now: Duration,
    recalled: Option<Instant>,
    controller: Far,
    management: Far,
    /// 控制器上已建立的经典连接。
    links: Vec<u16>,
    /// 端口打开原始套接字时给出的适配器与事件。
    asked: Option<(u16, Vec<u8>)>,
}

type Shared = Rc<RefCell<World>>;

/// 端口持有的一个套接字：`far` 自世界中取出它的另一端。
struct Near {
    world: Shared,
    far: fn(&mut World) -> &mut Far,
}

impl Near {
    fn open(world: &Shared, far: fn(&mut World) -> &mut Far) -> io::Result<Near> {
        let mut state = world.borrow_mut();
        let end = far(&mut state);
        end.opened += 1;
        if let Some(code) = end.missing {
            return Err(io::Error::from_raw_os_error(code));
        }
        end.held += 1;
        Ok(Near {
            world: world.clone(),
            far,
        })
    }
}

impl Drop for Near {
    fn drop(&mut self) {
        (self.far)(&mut self.world.borrow_mut()).held -= 1;
    }
}

impl Packets for Near {
    fn recv(&mut self, packet: &mut [u8]) -> io::Result<usize> {
        let mut world = self.world.borrow_mut();
        match (self.far)(&mut world).arriving.pop_front() {
            Some(Ok(bytes)) => {
                let length = bytes.len().min(packet.len());
                packet[..length].copy_from_slice(&bytes[..length]);
                Ok(length)
            }
            Some(Err(code)) => Err(io::Error::from_raw_os_error(code)),
            None => Err(io::Error::from(ErrorKind::WouldBlock)),
        }
    }

    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        let mut world = self.world.borrow_mut();
        let far = (self.far)(&mut world);
        if let Some(code) = far.refusing {
            return Err(io::Error::from_raw_os_error(code));
        }
        far.sent.push(packet.to_vec());
        Ok(())
    }
}

impl Controller for Near {
    fn links(&mut self) -> io::Result<Vec<u16>> {
        Ok(self.world.borrow().links.clone())
    }
}

struct Env(Shared);

impl Host for Env {
    type Controller = Near;
    type Management = Near;

    fn controller(&mut self, adapter: u16, events: &[u8]) -> io::Result<Near> {
        self.0.borrow_mut().asked = Some((adapter, events.to_vec()));
        Near::open(&self.0, |world| &mut world.controller)
    }

    fn management(&mut self) -> io::Result<Near> {
        Near::open(&self.0, |world| &mut world.management)
    }

    fn now(&mut self) -> Instant {
        Instant::from_origin(self.0.borrow().now)
    }

    fn recall(&mut self, at: Instant) {
        self.0.borrow_mut().recalled = Some(at);
    }
}

/// 一个场景：端口，以及它所处的环境。
struct Scene {
    port: Sniffer<Env>,
    world: Shared,
    /// 用例已经核对过的结果的项数。
    seen: u64,
}

/// 进入 sniff 的命令：间隔 500 毫秒。
fn sniff(handle: u16) -> Vec<u8> {
    let [low, high] = handle.to_le_bytes();
    vec![
        0x01, 0x03, 0x08, 0x0A, low, high, 0x20, 0x03, 0x20, 0x03, 0x04, 0x00, 0x01, 0x00,
    ]
}

/// 退出 sniff 的命令。
fn exit(handle: u16) -> Vec<u8> {
    let [low, high] = handle.to_le_bytes();
    vec![0x01, 0x04, 0x08, 0x02, low, high]
}

/// 停止查找的命令，类型是 `kind`。
fn stop(kind: u8) -> Vec<u8> {
    vec![0x24, 0x00, 0x00, 0x00, 0x01, 0x00, kind]
}

/// 连接的模式改变的事件。
fn mode(status: u8, handle: u16, mode: u8) -> Vec<u8> {
    let [low, high] = handle.to_le_bytes();
    vec![0x04, 0x14, 0x06, status, low, high, mode, 0x20, 0x03]
}

/// 连接建立的事件，种类是 `kind`。
fn connected(status: u8, handle: u16, kind: u8) -> Vec<u8> {
    let [low, high] = handle.to_le_bytes();
    vec![
        0x04, 0x03, 0x0B, status, low, high, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, kind, 0x00,
    ]
}

/// 连接断开的事件。
fn disconnected(handle: u16) -> Vec<u8> {
    let [low, high] = handle.to_le_bytes();
    vec![0x04, 0x05, 0x04, 0x00, low, high, 0x13]
}

/// 管理接口对停止查找的答复，状态是 `status`。
fn reply(status: u8, kind: u8) -> Vec<u8> {
    vec![0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x24, 0x00, status, kind]
}

impl Scene {
    /// 控制器上已建立的经典连接是 `links`。
    fn new(links: &[u16]) -> Scene {
        let world = Shared::default();
        world.borrow_mut().links = links.to_vec();
        let interval = Interval::from_millis(500).expect("间隔在范围之内");
        Scene {
            port: Sniffer::new(Env(world.clone()), interval),
            world,
            seen: 0,
        }
    }

    fn ask(&mut self, request: Request) {
        self.world.borrow_mut().recalled = None;
        self.port.request(request);
    }

    /// 询问端口一次。
    fn turn(&mut self) {
        self.world.borrow_mut().recalled = None;
        assert_eq!(self.port.poll(), None);
    }

    /// 时刻前进 `by`，然后询问端口。
    fn pass(&mut self, by: Duration) {
        self.world.borrow_mut().now += by;
        self.turn();
    }

    /// 控制器发来 `packet`，然后询问端口。
    fn event(&mut self, packet: Vec<u8>) {
        self.world
            .borrow_mut()
            .controller
            .arriving
            .push_back(Ok(packet));
        self.turn();
    }

    /// 管理接口发来 `packet`，然后询问端口。
    fn answer(&mut self, packet: Vec<u8>) {
        self.world
            .borrow_mut()
            .management
            .arriving
            .push_back(Ok(packet));
        self.turn();
    }

    /// 管理接口答复三条停止查找的命令：没有进行中的查找。
    fn idle(&mut self) {
        for kind in [0x07, 0x06, 0x01] {
            self.answer(reply(0x0B, kind));
        }
    }

    /// 端口自上一次查看以来经原始套接字发出的各个包。
    fn commands(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.world.borrow_mut().controller.sent)
    }

    /// 端口自上一次查看以来经管理接口发出的各个包。
    fn managed(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.world.borrow_mut().management.sent)
    }

    /// 端口自上一次查看以来给出的各项结果。
    fn told(&mut self) -> Vec<String> {
        let told: Vec<String> = self.port.since(self.seen).map(str::to_string).collect();
        self.seen = self.port.said();
        told
    }

    /// 端口要求的再次询问的时刻，自起点起算。
    fn recalled(&self) -> Option<Duration> {
        self.world.borrow().recalled.map(Instant::since_origin)
    }

    /// 端口此刻持有的原始套接字与管理接口的套接字的个数。
    fn held(&self) -> (usize, usize) {
        let world = self.world.borrow();
        (world.controller.held, world.management.held)
    }

    /// 进入安静并得到全部答复：各条连接进入 sniff，没有进行中的查找。结果与发出的包均已查看。
    fn quieted(links: &[u16]) -> Scene {
        let mut scene = Scene::new(links);
        scene.ask(Request::Quiet);
        scene.idle();
        for link in links {
            scene.event(mode(0, *link, 2));
        }
        assert_eq!(scene.told().len(), 1);
        scene.commands();
        scene.managed();
        scene
    }
}

#[test]
fn nothing_is_opened_before_quiet_is_asked_for() {
    let mut scene = Scene::new(&[15]);
    scene.pass(Duration::from_secs(60));
    scene.ask(Request::Restore);
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.world.borrow().controller.opened, 0);
    assert_eq!(scene.world.borrow().management.opened, 0);
    assert_eq!(scene.told(), [] as [&str; 0]);
    assert_eq!(scene.recalled(), None);
}

#[test]
fn entering_quiet_stops_discovery_and_puts_each_classic_link_into_sniff() {
    let mut scene = Scene::new(&[15, 0x0E01]);
    scene.ask(Request::Quiet);
    assert_eq!(scene.managed(), [stop(0x07), stop(0x06), stop(0x01)]);
    assert_eq!(scene.commands(), [sniff(15), sniff(0x0E01)]);
    let asked = scene.world.borrow().asked.clone();
    assert_eq!(asked, Some((ADAPTER, EVENTS.to_vec())));
    assert_eq!(EVENTS, [0x03, 0x05, 0x14]);
    // 结果尚未给出：至迟在时限给出。
    assert_eq!(scene.told(), [] as [&str; 0]);
    assert_eq!(scene.recalled(), Some(SETTLE));
}

#[test]
fn the_outcome_of_entering_quiet_is_told_once_every_command_is_answered() {
    let mut scene = Scene::new(&[15, 16]);
    scene.ask(Request::Quiet);
    scene.answer(reply(0x0D, 0x07));
    scene.answer(reply(0x00, 0x06));
    scene.answer(reply(0x0D, 0x01));
    scene.event(mode(0, 15, 2));
    assert_eq!(scene.told(), [] as [&str; 0]);
    scene.event(mode(0, 16, 2));
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：查找已停止；2 条经典连接中 2 条进入 sniff，间隔 500 毫秒"]
    );
    // 管理接口的套接字在答复到齐之后关闭，原始套接字保留到恢复。
    assert_eq!(scene.held(), (1, 0));
    scene.pass(SETTLE);
    assert_eq!(scene.told(), [] as [&str; 0]);
}

#[test]
fn the_outcome_is_told_at_the_deadline_when_answers_are_missing() {
    let mut scene = Scene::new(&[15, 16]);
    scene.ask(Request::Quiet);
    scene.event(mode(0, 16, 2));
    scene.pass(SETTLE - Duration::from_millis(1));
    assert_eq!(scene.told(), [] as [&str; 0]);
    scene.pass(Duration::from_millis(1));
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：查找是否停止不明：管理接口没有答复；2 条经典连接中 1 条进入 sniff，间隔 500 毫秒"]
    );
    assert_eq!(scene.held(), (1, 0));
}

#[test]
fn quiet_without_any_classic_link_says_so() {
    let mut scene = Scene::new(&[]);
    scene.ask(Request::Quiet);
    scene.idle();
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：没有进行中的查找；没有经典连接"]
    );
    assert_eq!(scene.recalled(), None);
}

#[test]
fn what_the_management_interface_answers_decides_what_is_told_of_discovery() {
    let told = |statuses: [u8; 3]| {
        let mut scene = Scene::new(&[]);
        scene.ask(Request::Quiet);
        for (status, kind) in statuses.into_iter().zip([0x07, 0x06, 0x01]) {
            scene.answer(reply(status, kind));
        }
        scene.told()
    };
    assert_eq!(
        told([0x14, 0x14, 0x14]),
        ["蓝牙进入安静：查找未能停止：没有权限（须有 CAP_NET_ADMIN）；没有经典连接"]
    );
    assert_eq!(
        told([0x11, 0x11, 0x11]),
        ["蓝牙进入安静：查找未能停止：没有蓝牙适配器；没有经典连接"]
    );
    assert_eq!(
        told([0x0B, 0x0B, 0x03]),
        ["蓝牙进入安静：查找是否停止不明：管理接口没有答复；没有经典连接"]
    );
}

#[test]
fn a_command_status_counts_as_an_answer_and_other_packets_do_not() {
    let mut scene = Scene::new(&[]);
    scene.ask(Request::Quiet);
    // 其他命令的答复、其他事件、过短的包。
    scene.answer(vec![0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x23, 0x00, 0x00]);
    scene.answer(vec![0x13, 0x00, 0x00, 0x00, 0x03, 0x00, 0x24, 0x00, 0x00]);
    scene.answer(vec![0x01, 0x00, 0x00]);
    scene.answer(Vec::new());
    assert_eq!(scene.told(), [] as [&str; 0]);
    for _ in 0..3 {
        scene.answer(vec![0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x24, 0x00, 0x0B]);
    }
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：没有进行中的查找；没有经典连接"]
    );
}

#[test]
fn links_still_enter_sniff_when_the_management_interface_cannot_be_used() {
    for refusing in [false, true] {
        let mut scene = Scene::new(&[15]);
        match refusing {
            true => scene.world.borrow_mut().management.refusing = Some(EPERM),
            false => scene.world.borrow_mut().management.missing = Some(EAFNOSUPPORT),
        }
        scene.ask(Request::Quiet);
        assert_eq!(scene.commands(), [sniff(15)]);
        scene.event(mode(0, 15, 2));
        assert_eq!(
            scene.told(),
            ["蓝牙进入安静：查找是否停止不明：管理接口没有答复；1 条经典连接中 1 条进入 sniff，间隔 500 毫秒"]
        );
        assert_eq!(scene.held(), (1, 0));
    }
}

#[test]
fn restoring_takes_out_of_sniff_the_links_this_port_put_there_and_closes_the_sockets() {
    let mut scene = Scene::quieted(&[15, 16, 17]);
    // 对端使一条连接退出了 sniff；另一条已断开。
    scene.event(mode(0, 16, 0));
    scene.event(disconnected(17));
    scene.ask(Request::Restore);
    assert_eq!(scene.commands(), [exit(15)]);
    assert_eq!(scene.told(), ["蓝牙恢复：1 条经典连接退出 sniff"]);
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.recalled(), None);
    // 恢复之后不再有动作。
    scene.pass(LONGEST);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.told(), [] as [&str; 0]);
}

#[test]
fn restoring_before_the_outcome_is_settled_tells_both_in_order() {
    let mut scene = Scene::new(&[15]);
    scene.ask(Request::Quiet);
    scene.commands();
    scene.ask(Request::Restore);
    // 命令已发出而尚未确认的连接同样被要求退出。
    assert_eq!(scene.commands(), [exit(15)]);
    assert_eq!(
        scene.told(),
        [
            "蓝牙进入安静：查找是否停止不明：管理接口没有答复；1 条经典连接中 0 条进入 sniff，间隔 500 毫秒",
            "蓝牙恢复：1 条经典连接退出 sniff"
        ]
    );
    assert_eq!(scene.held(), (0, 0));
}

#[test]
fn a_request_repeated_does_nothing() {
    let mut scene = Scene::quieted(&[15]);
    scene.ask(Request::Quiet);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.managed(), [] as [Vec<u8>; 0]);
    scene.ask(Request::Restore);
    scene.commands();
    scene.ask(Request::Restore);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.told(), ["蓝牙恢复：1 条经典连接退出 sniff"]);
}

#[test]
fn a_link_established_during_quiet_enters_sniff_after_a_pause() {
    let mut scene = Scene::quieted(&[]);
    scene.event(connected(0, 0x2021, 1));
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.recalled(), Some(PAUSE));
    scene.pass(PAUSE - Duration::from_millis(1));
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    scene.pass(Duration::from_millis(1));
    // 句柄只有低十二位。
    assert_eq!(scene.commands(), [sniff(0x0021)]);
    assert_eq!(scene.recalled(), None);
    scene.ask(Request::Restore);
    assert_eq!(scene.commands(), [exit(0x0021)]);
}

#[test]
fn links_that_are_not_classic_data_links_or_failed_to_establish_are_left_alone() {
    let mut scene = Scene::quieted(&[]);
    scene.event(connected(0, 20, 0));
    scene.event(connected(0, 21, 2));
    scene.event(connected(0x04, 22, 1));
    scene.pass(PAUSE);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.recalled(), None);
}

#[test]
fn a_link_that_disconnects_before_its_pause_is_over_is_not_asked() {
    let mut scene = Scene::quieted(&[]);
    scene.event(connected(0, 20, 1));
    scene.event(disconnected(20));
    scene.pass(PAUSE);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
}

#[test]
fn a_link_the_peer_takes_out_of_sniff_is_asked_again_after_pauses_that_double() {
    let mut scene = Scene::quieted(&[15]);
    let mut pause = PAUSE;
    let mut pauses = Vec::new();
    for _ in 0..8 {
        scene.event(mode(0, 15, 0));
        assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
        scene.pass(pause - Duration::from_millis(1));
        assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
        scene.pass(Duration::from_millis(1));
        assert_eq!(scene.commands(), [sniff(15)]);
        scene.event(mode(0, 15, 2));
        pauses.push(pause.as_secs());
        pause = (pause * 2).min(LONGEST);
    }
    assert_eq!(pauses, [2, 4, 8, 16, 32, 64, 64, 64]);
    // 补发不产生结果。
    assert_eq!(scene.told(), [] as [&str; 0]);
}

#[test]
fn a_link_whose_sniff_the_controller_refuses_is_not_asked_again() {
    let mut scene = Scene::new(&[15]);
    scene.ask(Request::Quiet);
    scene.idle();
    scene.commands();
    scene.event(mode(0x0C, 15, 0));
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：没有进行中的查找；1 条经典连接中 0 条进入 sniff，间隔 500 毫秒"]
    );
    scene.pass(LONGEST);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    scene.ask(Request::Restore);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
    assert_eq!(scene.told(), ["蓝牙恢复：没有连接须退出 sniff"]);
}

#[test]
fn a_mode_change_of_an_unknown_link_or_one_not_yet_asked_changes_nothing() {
    let mut scene = Scene::quieted(&[15]);
    scene.event(mode(0, 99, 0));
    scene.event(connected(0, 20, 1));
    scene.event(mode(0, 20, 0));
    scene.pass(PAUSE);
    assert_eq!(scene.commands(), [sniff(20)]);
}

#[test]
fn without_the_permission_nothing_more_is_tried_until_the_next_quiet() {
    let mut scene = Scene::new(&[15]);
    scene.world.borrow_mut().controller.refusing = Some(EPERM);
    scene.ask(Request::Quiet);
    scene.idle();
    assert_eq!(
        scene.told(),
        ["蓝牙未能安静：没有进行中的查找；经典连接无法进入 sniff：没有权限（须有 CAP_NET_RAW）"]
    );
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.recalled(), None);
    scene.pass(REST * 4);
    assert_eq!(scene.world.borrow().controller.opened, 1);
    scene.ask(Request::Restore);
    assert_eq!(scene.told(), ["蓝牙恢复：没有连接须退出 sniff"]);
    // 下一次安静重新尝试。
    scene.world.borrow_mut().controller.refusing = None;
    scene.ask(Request::Quiet);
    assert_eq!(scene.commands(), [sniff(15)]);
}

#[test]
fn a_link_established_later_reveals_the_missing_permission() {
    let mut scene = Scene::quieted(&[]);
    scene.world.borrow_mut().controller.refusing = Some(EPERM);
    scene.event(connected(0, 20, 1));
    scene.pass(PAUSE);
    assert_eq!(
        scene.told(),
        ["蓝牙的安静中止：没有权限（须有 CAP_NET_RAW）"]
    );
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.recalled(), None);
}

#[test]
fn without_an_adapter_quiet_is_tried_again_at_intervals_and_entered_once_it_appears() {
    let mut scene = Scene::new(&[15]);
    scene.world.borrow_mut().controller.missing = Some(ENODEV);
    scene.ask(Request::Quiet);
    scene.idle();
    assert_eq!(
        scene.told(),
        ["蓝牙未能安静：没有进行中的查找；经典连接无法进入 sniff：没有蓝牙适配器"]
    );
    assert_eq!(scene.recalled(), Some(REST));
    scene.pass(REST - Duration::from_millis(1));
    assert_eq!(scene.world.borrow().controller.opened, 1);
    scene.pass(Duration::from_millis(1));
    scene.pass(REST);
    // 仍然没有适配器：每次尝试不另给出结果。
    assert_eq!(scene.world.borrow().controller.opened, 3);
    assert_eq!(scene.told(), [] as [&str; 0]);
    scene.managed();
    scene.world.borrow_mut().controller.missing = None;
    scene.pass(REST);
    assert_eq!(scene.commands(), [sniff(15)]);
    assert_eq!(scene.managed(), [stop(0x07), stop(0x06), stop(0x01)]);
    scene.idle();
    scene.event(mode(0, 15, 2));
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：没有进行中的查找；1 条经典连接中 1 条进入 sniff，间隔 500 毫秒"]
    );
    scene.pass(REST);
    assert_eq!(scene.world.borrow().controller.opened, 4);
}

#[test]
fn an_adapter_that_appears_without_the_permission_ends_the_attempts() {
    let mut scene = Scene::new(&[15]);
    scene.world.borrow_mut().controller.missing = Some(ENODEV);
    scene.ask(Request::Quiet);
    scene.idle();
    scene.told();
    scene.world.borrow_mut().controller.missing = None;
    scene.world.borrow_mut().controller.refusing = Some(EPERM);
    scene.pass(REST);
    assert_eq!(
        scene.told(),
        ["蓝牙的安静中止：没有权限（须有 CAP_NET_RAW）"]
    );
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.recalled(), None);
    scene.pass(REST * 3);
    assert_eq!(scene.world.borrow().controller.opened, 2);
    assert_eq!(scene.told(), [] as [&str; 0]);
}

#[test]
fn a_kernel_without_the_radio_is_told_in_the_words_of_the_system() {
    let mut scene = Scene::new(&[]);
    scene.world.borrow_mut().controller.missing = Some(EAFNOSUPPORT);
    scene.world.borrow_mut().management.missing = Some(EAFNOSUPPORT);
    scene.ask(Request::Quiet);
    let told = scene.told();
    let expected = io::Error::from_raw_os_error(EAFNOSUPPORT).to_string();
    assert_eq!(
        told,
        [format!(
            "蓝牙未能安静：查找是否停止不明：管理接口没有答复；经典连接无法进入 sniff：{expected}"
        )]
    );
    assert_eq!(scene.recalled(), Some(REST));
}

#[test]
fn an_adapter_removed_during_quiet_is_told_and_quiet_is_entered_again_when_it_returns() {
    let mut scene = Scene::quieted(&[15]);
    let removed = Err(EPIPE);
    scene
        .world
        .borrow_mut()
        .controller
        .arriving
        .push_back(removed);
    scene.world.borrow_mut().controller.missing = Some(ENODEV);
    scene.turn();
    assert_eq!(scene.told(), ["蓝牙的安静中止：没有蓝牙适配器"]);
    assert_eq!(scene.held(), (0, 0));
    assert_eq!(scene.recalled(), Some(REST));
    scene.pass(REST);
    assert_eq!(scene.told(), [] as [&str; 0]);
    // 适配器重新出现，其上是另一条连接。
    scene.world.borrow_mut().controller.missing = None;
    scene.world.borrow_mut().links = vec![33];
    scene.pass(REST);
    assert_eq!(scene.commands(), [sniff(33)]);
    scene.idle();
    scene.event(mode(0, 33, 2));
    assert_eq!(
        scene.told(),
        ["蓝牙进入安静：没有进行中的查找；1 条经典连接中 1 条进入 sniff，间隔 500 毫秒"]
    );
    scene.ask(Request::Restore);
    assert_eq!(scene.commands(), [exit(33)]);
}

#[test]
fn an_adapter_that_is_down_when_a_command_is_due_is_tried_again_later() {
    let mut scene = Scene::quieted(&[15]);
    scene.event(mode(0, 15, 0));
    scene.world.borrow_mut().controller.refusing = Some(ENETDOWN);
    scene.pass(PAUSE);
    assert_eq!(scene.told(), ["蓝牙的安静中止：蓝牙适配器没有启用"]);
    assert_eq!(scene.recalled(), Some(PAUSE + REST));
    scene.ask(Request::Restore);
    assert_eq!(scene.told(), ["蓝牙恢复：没有连接须退出 sniff"]);
    assert_eq!(scene.recalled(), None);
}

#[test]
fn an_adapter_lost_before_the_outcome_is_settled_is_told_within_that_outcome() {
    let mut scene = Scene::new(&[15]);
    scene.ask(Request::Quiet);
    scene.idle();
    scene
        .world
        .borrow_mut()
        .controller
        .arriving
        .push_back(Err(EPIPE));
    scene.turn();
    assert_eq!(
        scene.told(),
        ["蓝牙未能安静：没有进行中的查找；经典连接无法进入 sniff：没有蓝牙适配器"]
    );
}

#[test]
fn no_more_links_are_tracked_than_the_limit() {
    let entered: Vec<u16> = (1..=LINKS as u16 + 4).collect();
    let mut scene = Scene::new(&entered);
    scene.ask(Request::Quiet);
    assert_eq!(scene.commands().len(), LINKS);
    for handle in 100..110 {
        scene.event(connected(0, handle, 1));
    }
    // 同一条连接重复报告时只记一次。
    scene.event(disconnected(1));
    scene.event(connected(0, 200, 1));
    scene.event(connected(0, 200, 1));
    scene.pass(PAUSE);
    assert_eq!(scene.commands(), [sniff(200)]);
}

#[test]
fn each_time_it_is_asked_the_port_handles_a_bounded_number_of_packets() {
    let mut scene = Scene::quieted(&[]);
    for handle in 0..(BATCH as u16 + 3) {
        let packet = Ok(connected(0, handle, 0));
        scene
            .world
            .borrow_mut()
            .controller
            .arriving
            .push_back(packet);
    }
    scene.turn();
    assert_eq!(scene.world.borrow().controller.arriving.len(), 3);
    scene.turn();
    assert_eq!(scene.world.borrow().controller.arriving.len(), 0);
}

#[test]
fn only_the_most_recent_outcomes_are_kept() {
    let mut scene = Scene::new(&[]);
    for _ in 0..KEPT {
        scene.ask(Request::Quiet);
        scene.ask(Request::Restore);
    }
    assert_eq!(scene.port.said(), 2 * KEPT as u64);
    assert_eq!(scene.port.since(0).count(), KEPT);
    let last: Vec<&str> = scene.port.since(2 * KEPT as u64 - 1).collect();
    assert_eq!(last, ["蓝牙恢复：没有连接须退出 sniff"]);
    assert_eq!(scene.port.since(2 * KEPT as u64).count(), 0);
    assert_eq!(scene.port.since(u64::MAX).count(), 0);
}

/// 一个确定的伪随机数列。
fn noise(state: &mut u64) -> u8 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 24) as u8
}

#[test]
fn arbitrary_packets_from_either_socket_never_stop_the_port() {
    let mut state = 0x9E37_79B9_7F4A_7C15;
    for round in 0..200 {
        let mut scene = Scene::new(&[15, 16]);
        scene.ask(Request::Quiet);
        for _ in 0..40 {
            let length = usize::from(noise(&mut state)) % 24;
            let mut packet: Vec<u8> = (0..length).map(|_| noise(&mut state)).collect();
            // 半数的包带有可以识别的开头，其后的内容任意。
            let heads: [&[u8]; 4] = [&[0x04, 0x03], &[0x04, 0x05], &[0x04, 0x14], &[0x01, 0x00]];
            if noise(&mut state).is_multiple_of(2) {
                let head = heads[usize::from(noise(&mut state)) % heads.len()];
                let kept = head.len().min(packet.len());
                packet[..kept].copy_from_slice(&head[..kept]);
            }
            match noise(&mut state) % 2 {
                0 => scene.event(packet),
                _ => scene.answer(packet),
            }
            scene.pass(Duration::from_millis(u64::from(noise(&mut state)) * 8));
        }
        scene.ask(Request::Restore);
        assert_eq!(scene.held(), (0, 0), "第 {round} 轮");
        let commands = scene.commands();
        let framed = |packet: &Vec<u8>| [14, 6].contains(&packet.len()) && packet[0] == 0x01;
        assert!(commands.iter().all(framed), "第 {round} 轮");
    }
}

#[test]
fn a_packet_longer_than_it_declares_is_read_only_as_far_as_declared() {
    let mut scene = Scene::quieted(&[]);
    // 声明的参数只有三个字节：其后的字节不构成一次连接建立。
    let mut packet = connected(0, 20, 1);
    packet[2] = 3;
    scene.event(packet);
    scene.pass(PAUSE);
    assert_eq!(scene.commands(), [] as [Vec<u8>; 0]);
}

#[test]
fn the_interval_is_bounded_and_rounded_down_to_what_the_controller_accepts() {
    assert_eq!(Interval::from_millis(Interval::SHORTEST - 1), None);
    assert_eq!(Interval::from_millis(Interval::LONGEST + 1), None);
    assert_eq!(Interval::from_millis(0), None);
    let millis = |asked: u16| Interval::from_millis(asked).map(Interval::millis);
    assert_eq!(millis(100), Some(100));
    assert_eq!(millis(500), Some(500));
    assert_eq!(millis(1280), Some(1280));
    // 粒度是 1.25 毫秒：101 毫秒取 100 毫秒。
    assert_eq!(Interval::from_millis(101), Interval::from_millis(100));
    assert_eq!(millis(104), Some(103));
    let mut scene = Scene::new(&[15]);
    scene.port = Sniffer::new(
        Env(scene.world.clone()),
        Interval::from_millis(1280).expect("间隔在范围之内"),
    );
    scene.ask(Request::Quiet);
    let expected = [
        0x01, 0x03, 0x08, 0x0A, 0x0F, 0x00, 0x00, 0x08, 0x00, 0x08, 0x04, 0x00, 0x01, 0x00,
    ];
    assert_eq!(scene.commands(), [expected.to_vec()]);
}
