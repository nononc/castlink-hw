//! 面板的端口 `Panel`：按键的事件经一条管道送来，指示灯是临时目录中的几个文件。端口不接触真实的输入设备与指示灯。

use std::fs;
use std::io::{pipe, PipeWriter, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use adapters_linux::panel::{Panel, DEBOUNCE};
use adapters_linux::Reactor;
use box_ports::Port;
use box_ports::Reactor as _;
use box_types::panel::{Light, Pressed};

/// 一个事件的字节数：时刻的两栏各占一个机器字，其后是八个字节。
#[cfg(target_pointer_width = "64")]
const EVENT: usize = 24;
#[cfg(target_pointer_width = "32")]
const EVENT: usize = 16;

/// 事件的类型：同步、按键、杂项。
const SYN: u16 = 0;
const KEY: u16 = 1;
const MISC: u16 = 4;
/// 用例中按键的键码，以及另一个按键的键码。
const CODE: u16 = 408;
const OTHER: u16 = 116;

/// 时刻为 `micros`（自某个起点的微秒数）的一个事件，按内核在本机上的写法。
fn event(micros: u64, kind: u16, code: u16, value: i32) -> Vec<u8> {
    let (seconds, micros) = (micros / 1_000_000, micros % 1_000_000);
    let mut bytes = Vec::new();
    #[cfg(target_pointer_width = "64")]
    {
        bytes.extend(seconds.to_ne_bytes());
        bytes.extend(micros.to_ne_bytes());
    }
    #[cfg(target_pointer_width = "32")]
    {
        bytes.extend(u32::try_from(seconds).expect("在范围之内").to_ne_bytes());
        bytes.extend(u32::try_from(micros).expect("在范围之内").to_ne_bytes());
    }
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(code.to_ne_bytes());
    bytes.extend(value.to_ne_bytes());
    assert_eq!(bytes.len(), EVENT);
    bytes
}

/// 按键在时刻 `micros` 按下。
fn down(micros: u64) -> Vec<u8> {
    event(micros, KEY, CODE, 1)
}

/// 按键在时刻 `micros` 抬起。
fn up(micros: u64) -> Vec<u8> {
    event(micros, KEY, CODE, 0)
}

/// 内核在每组事件之后给出的同步事件。
fn report(micros: u64) -> Vec<u8> {
    event(micros, SYN, 0, 0)
}

/// 毫秒数对应的微秒数。
const fn ms(millis: u64) -> u64 {
    millis * 1000
}

/// 一个面板，它的按键经管道送来：返回反应器、面板与管道的写入端。
fn keyed() -> (Reactor, Panel, PipeWriter) {
    let reactor = Reactor::new().expect("可以创建反应器");
    let (reader, writer) = pipe().expect("可以创建管道");
    let panel = reactor.panel().with_keys(OwnedFd::from(reader), CODE);
    assert_eq!(panel.faults(), [] as [&str; 0]);
    (reactor, panel, writer)
}

/// 等到反应器得知管道上的动静。
fn settle(reactor: &mut Reactor) {
    let deadline = reactor.now() + Duration::from_secs(10);
    reactor.wait(Some(deadline));
    assert!(reactor.now() < deadline, "有动静时等待应当随即结束");
}

/// 把若干个事件一次写入管道，等到反应器得知，返回端口此后报告的次数。
fn pressed(
    reactor: &mut Reactor,
    panel: &mut Panel,
    writer: &mut PipeWriter,
    events: &[Vec<u8>],
) -> usize {
    writer.write_all(&events.concat()).expect("可以写入");
    settle(reactor);
    std::iter::from_fn(|| panel.poll()).count()
}

#[test]
fn a_press_followed_by_a_release_is_reported_once() {
    let (mut reactor, mut panel, mut writer) = keyed();
    assert_eq!(panel.poll(), None);

    // 只有按下：尚不报告。抬起之后报告一次。
    let held = [down(ms(1000)), report(ms(1000))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &held), 0);
    let released = [up(ms(1300)), report(ms(1300))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &released), 1);
    assert_eq!(panel.poll(), None);

    // 按住期间内核给出的自动重复不计：抬起之前不报告，抬起之后仍然只报告一次，与按住的时长无关。
    let long = [
        down(ms(5000)),
        event(ms(5250), KEY, CODE, 2),
        event(ms(5283), KEY, CODE, 2),
    ];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &long), 0);
    let released = [event(ms(8967), KEY, CODE, 2), up(ms(9000))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &released), 1);
    assert_eq!(panel.faults(), [] as [&str; 0]);
}

#[test]
fn events_of_other_keys_and_other_kinds_are_not_presses() {
    let (mut reactor, mut panel, mut writer) = keyed();

    let others = [
        event(ms(1000), KEY, OTHER, 1),
        event(ms(1100), KEY, OTHER, 0),
        event(ms(1200), MISC, CODE, 1),
        event(ms(1300), MISC, CODE, 0),
        report(ms(1300)),
    ];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &others), 0);

    // 没有按下的抬起不计；另一个按键的抬起不作为该按键的抬起。
    let stray = [up(ms(2000)), down(ms(3000)), event(ms(3100), KEY, OTHER, 0)];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &stray), 0);
    assert_eq!(
        pressed(&mut reactor, &mut panel, &mut writer, &[up(ms(3200))]),
        1
    );
}

#[test]
fn a_press_too_soon_after_a_counted_release_is_not_counted() {
    let (mut reactor, mut panel, mut writer) = keyed();
    let bounce = u64::try_from(DEBOUNCE.as_micros()).expect("在范围之内");
    assert_eq!(DEBOUNCE, Duration::from_millis(100));

    // 计入的抬起在时刻 2000 毫秒。
    let first = [down(ms(1900)), up(ms(2000))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &first), 1);
    // 其后不足时限的按下连同它的抬起不计，也不使时限重新起算。
    let early = [down(ms(2000) + bounce - 1), up(ms(2000) + bounce + 500)];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &early), 0);
    let jitter = [down(ms(2010)), up(ms(2020)), down(ms(2030)), up(ms(2040))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &jitter), 0);
    // 恰在时限的按下计入。
    let due = [down(ms(2000) + bounce), up(ms(2000) + bounce + 10)];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &due), 1);

    // 事件的时刻取自可以被调整的时钟：时刻早于上一次计入的抬起时仍然计入。
    let earlier = [down(ms(500)), up(ms(600))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &earlier), 1);
}

#[test]
fn a_press_is_forgotten_when_the_kernel_dropped_events() {
    let (mut reactor, mut panel, mut writer) = keyed();

    let dropped = [down(ms(1000)), event(ms(1100), SYN, 3, 0), up(ms(1200))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &dropped), 0);
    // 此后的一次完整的按下仍然计入。
    let whole = [down(ms(2000)), up(ms(2100))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &whole), 1);
}

#[test]
fn events_are_read_whole_however_they_arrive() {
    let (mut reactor, mut panel, mut writer) = keyed();

    // 一个事件分两次到达：到齐之后才处理。
    let (head, tail) = (down(ms(1000)), up(ms(1100)));
    let split = EVENT - 3;
    let first = [head.clone(), tail[..split].to_vec()];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &first), 0);
    let rest = [tail[split..].to_vec()];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &rest), 1);

    // 一次到达许多个事件，多于一次读取所取回的：各次按下逐一报告，一次不少。
    let mut many = Vec::new();
    for press in 0..40 {
        let at = ms(10_000 + press * 1000);
        many.extend([down(at), report(at), up(at + ms(200)), report(at + ms(200))]);
    }
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &many), 40);
}

#[test]
fn each_poll_reports_one_press_and_an_idle_device_is_not_read() {
    let (mut reactor, mut panel, mut writer) = keyed();
    let two = [down(ms(1000)), up(ms(1100)), down(ms(2000)), up(ms(2100))];
    writer.write_all(&two.concat()).expect("可以写入");
    settle(&mut reactor);

    assert_eq!(panel.poll(), Some(Pressed));
    assert_eq!(panel.poll(), Some(Pressed));
    assert_eq!(panel.poll(), None);
    // 设备表示暂无事件之后，下一次有动静之前不再读取。
    let attempts = reactor.attempts();
    for _ in 0..5 {
        assert_eq!(panel.poll(), None);
    }
    assert_eq!(reactor.attempts(), attempts);
}

#[test]
fn a_device_that_ends_is_a_fault_told_once_and_the_button_is_gone() {
    let (mut reactor, mut panel, mut writer) = keyed();
    let half = [down(ms(1000))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &half), 0);

    drop(writer);
    settle(&mut reactor);
    assert_eq!(panel.poll(), None);
    let faults = panel.faults().to_vec();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert!(faults[0].starts_with("面板的按键无法读取："), "{faults:?}");
    assert_eq!(panel.poll(), None);
    assert_eq!(panel.faults(), faults);
}

#[test]
fn the_button_is_opened_at_a_path_and_a_device_that_cannot_be_used_is_a_fault() {
    let mut reactor = Reactor::new().expect("可以创建反应器");

    // 路径处是一个可以等待的设备：此处以本进程持有的一条管道的读取端充当。
    let (reader, mut writer) = pipe().expect("可以创建管道");
    let device = PathBuf::from(format!("/proc/self/fd/{}", reader.as_raw_fd()));
    let mut panel = reactor.panel().with_button(&device, CODE);
    assert_eq!(panel.faults(), [] as [&str; 0]);
    let press = [down(ms(1000)), up(ms(1100))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &press), 1);

    // 路径处没有设备。
    let missing = Path::new("/nonexistent/input/event0");
    let mut panel = reactor.panel().with_button(missing, CODE);
    let faults = panel.faults().to_vec();
    assert_eq!(faults.len(), 1, "{faults:?}");
    let opening = "面板的按键无法打开（/nonexistent/input/event0）：";
    assert!(faults[0].starts_with(opening), "{faults:?}");
    assert_eq!(panel.poll(), None);

    // 路径处的设备无法等待。
    let mut panel = reactor.panel().with_button(Path::new("/dev/null"), CODE);
    let faults = panel.faults().to_vec();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert!(faults[0].starts_with("面板的按键无法等待："), "{faults:?}");
    assert_eq!(panel.poll(), None);
    assert_eq!(panel.faults(), faults);
}

/// 临时目录中充当指示灯的目录，其中的三个文件起初是上一次运行留下的闪烁。
fn lamp(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("panel-{name}"));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).expect("可以建立目录");
    fs::write(directory.join("trigger"), "timer").expect("可以写出");
    fs::write(directory.join("brightness"), "255").expect("可以写出");
    fs::write(directory.join("max_brightness"), "255\n").expect("可以写出");
    directory
}

/// 指示灯的触发器与亮度此刻的内容。
fn lit(directory: &Path) -> (String, String) {
    let read = |name: &str| fs::read_to_string(directory.join(name)).expect("可以读取");
    (read("trigger"), read("brightness"))
}

fn written(trigger: &str, brightness: &str) -> (String, String) {
    (trigger.to_string(), brightness.to_string())
}

#[test]
fn the_light_is_dark_at_first_and_follows_each_request() {
    let reactor = Reactor::new().expect("可以创建反应器");
    let directory = lamp("light");

    // 构造时熄灭：上一次运行留下的闪烁由此清除。
    let mut panel = reactor.panel().with_light(&directory);
    assert_eq!(lit(&directory), written("none", "0"));

    // 闪烁只改触发器，节奏由内核决定。
    panel.request(Light::Blinking);
    assert_eq!(lit(&directory), written("timer", "0"));
    // 常亮：亮度取该灯的最大值。
    panel.request(Light::Steady);
    assert_eq!(lit(&directory), written("none", "255"));
    panel.request(Light::Blinking);
    assert_eq!(lit(&directory).0, "timer");
    panel.request(Light::Dark);
    assert_eq!(lit(&directory), written("none", "0"));
    // 同一种状态可以重复要求。
    panel.request(Light::Dark);
    assert_eq!(lit(&directory), written("none", "0"));

    // 端口只写已有的文件，不读取按键。
    let mut names: Vec<_> = fs::read_dir(&directory)
        .expect("可以列出")
        .map(|entry| entry.expect("可以读取").file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["brightness", "max_brightness", "trigger"]);
    assert_eq!(panel.poll(), None);
    assert_eq!(panel.faults(), [] as [&str; 0]);
}

#[test]
fn a_light_that_cannot_be_set_is_a_fault_told_once_and_is_not_set_again() {
    let reactor = Reactor::new().expect("可以创建反应器");

    // 目录不存在：构造时即得知，不创建任何文件。
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("panel-no-light");
    let _ = fs::remove_dir_all(&missing);
    let mut panel = reactor.panel().with_light(&missing);
    let faults = panel.faults().to_vec();
    assert_eq!(faults.len(), 1, "{faults:?}");
    let setting = format!("面板的指示灯无法设置（{}）：", missing.display());
    assert!(faults[0].starts_with(&setting), "{faults:?}");
    panel.request(Light::Blinking);
    assert_eq!(panel.faults(), faults);
    assert!(!missing.exists());

    // 目录之中没有触发器的文件：同样是故障，端口不创建它。
    let bare = lamp("bare");
    fs::remove_file(bare.join("trigger")).expect("可以删除");
    let panel = reactor.panel().with_light(&bare);
    assert_eq!(panel.faults().len(), 1, "{:?}", panel.faults());
    assert!(!bare.join("trigger").exists());
    assert_eq!(
        fs::read_to_string(bare.join("brightness")).expect("可以读取"),
        "255"
    );

    // 最大亮度无从读取：要求常亮时得知，触发器与亮度不被改动；此后的要求不再执行。
    let directory = lamp("dim");
    let mut panel = reactor.panel().with_light(&directory);
    panel.request(Light::Blinking);
    fs::remove_file(directory.join("max_brightness")).expect("可以删除");
    panel.request(Light::Steady);
    assert_eq!(panel.faults().len(), 1, "{:?}", panel.faults());
    assert_eq!(lit(&directory), written("timer", "0"));
    panel.request(Light::Dark);
    assert_eq!(lit(&directory), written("timer", "0"));
    assert_eq!(panel.faults().len(), 1);
}

#[test]
fn a_panel_with_neither_part_does_nothing() {
    let reactor = Reactor::new().expect("可以创建反应器");
    let mut panel = reactor.panel();

    panel.request(Light::Blinking);
    assert_eq!(panel.poll(), None);
    assert_eq!(panel.faults(), [] as [&str; 0]);
}

#[test]
fn a_button_and_a_light_work_side_by_side() {
    let mut reactor = Reactor::new().expect("可以创建反应器");
    let directory = lamp("both");
    let (reader, mut writer) = pipe().expect("可以创建管道");
    let panel = reactor.panel().with_keys(OwnedFd::from(reader), CODE);
    let mut panel = panel.with_light(&directory);

    let press = [down(ms(1000)), up(ms(1100))];
    assert_eq!(pressed(&mut reactor, &mut panel, &mut writer, &press), 1);
    panel.request(Light::Blinking);
    assert_eq!(lit(&directory), written("timer", "0"));

    // 按键出了故障之后指示灯仍然可用。
    drop(writer);
    settle(&mut reactor);
    assert_eq!(panel.poll(), None);
    assert_eq!(panel.faults().len(), 1);
    panel.request(Light::Steady);
    assert_eq!(lit(&directory), written("none", "255"));
}
