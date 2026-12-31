//! 带有配置页的转接盒在仿真中：浏览器打开页面，看到转接盒此刻的状态；在页面上开启配对窗口，
//! 前来配对的设备完成配对；设备不具备配对所用的硬件时，页面显示无法配对；
//! 在页面上更改设定之后，转接盒向上报告，按更改之后的内容重新组装的转接盒显示新的内容并重新投屏。

use std::net::SocketAddr;
use std::time::Duration;

use box_console::steward::{self, SHORTEST_WINDOW, WINDOW};
use box_model::video::Size;
use box_runtime::console::{consoled, Change, Consoled, Managed, Shown, Window};
use box_runtime::easyconn::Invited;
use box_runtime::replay::{Clip, Replay};
use box_runtime::replay_easyconn::player;
use box_runtime::supervisor::{self, supervise, Phase, Policy, Supervised};
use box_sim::{
    sweep, Faceplate, Finger, Hostable, Node, Outcome, Pairable, Proposal, Sim, Suitor, Touch,
};
use box_types::bonding::Bonding;
use box_types::panel::{Light, Panel};
use box_types::{Either, Machine, Missing, Stack};
use link_http::form::encode;
use link_http::visitor::{self, get, post, Visitor};
use proto_easyconn::head_unit::{Car, Interpreter, Manner};

/// 配置页监听的端口。
const PAGE: u16 = 80;
/// 仿真中的无线电在配对窗口开启期间等待对方接入的端口。
const RADIO: u16 = 19;
/// 浏览器的一次访问、前来配对的设备的一次配对所需的时长上限。
const SETTLE: Duration = Duration::from_secs(2);

const SIZE: Size = Size {
    width: 1904,
    height: 672,
};

/// 一段三帧的码流。
fn clip() -> Clip {
    let units: [&[u8]; 5] = [
        &[0x67, 0x64, 0x00, 0x1F, 0xAC],
        &[0x68, 0xEE, 0x3C],
        &[0x65, 0x88, 0x84],
        &[0x41, 0x9A, 0x01],
        &[0x41, 0x9A, 0x02],
    ];
    let framed = units.iter().flat_map(|unit| [&[0, 0, 0, 1][..], unit]);
    let stream: Vec<u8> = framed.flatten().copied().collect();
    Clip::new(SIZE, 25, &stream).expect("码流可用")
}

/// 带有配置页的转接盒：回放接入、亿连接出，其上是监督器；`B` 是提供配对的一层，`L` 是管理面板的一层。
type Boxed<B, L = Missing<Panel>> = Consoled<Supervised<Replay, Invited>, B, L>;

/// 起初显示在页面上的名称与配对口令。
const SHOWN: Shown = Shown {
    name: "样机",
    pin: Some("3939"),
    caution: None,
};

/// 组装一台带有配置页的转接盒：车机是第 1 个节点。
fn assemble<B: Machine<Up = Bonding>>(shown: Shown, bonding: B) -> Boxed<B> {
    windowed(shown, Window::default(), bonding)
}

/// 同上，配对窗口的设定是 `window`。
fn windowed<B: Machine<Up = Bonding>>(shown: Shown, window: Window, bonding: B) -> Boxed<B> {
    fitted(shown, window, bonding, Missing::new())
}

/// 同上，管理面板的一层是 `panel`。
fn fitted<B, L>(shown: Shown, window: Window, bonding: B, panel: L) -> Boxed<B, L>
where
    B: Machine<Up = Bonding>,
    L: Machine<Up = Panel>,
{
    let supervised = supervise(
        player(clip(), Sim::nth_address(1), "org.example.box"),
        Policy::default(),
    );
    consoled(supervised, shown, Some(PAGE), window, bonding, panel)
}

/// 仿真中的各个节点。转接盒是第 0 个节点，车机是第 1 个。
struct Scene<B: Machine<Up = Bonding>, L: Machine<Up = Panel> = Missing<Panel>>
where
    Boxed<B, L>: Hostable,
{
    sim: Sim,
    boxed: Node<Boxed<B, L>>,
    browser: Node<Visitor>,
    /// 配置页的地址。
    page: SocketAddr,
}

impl<B: Machine<Up = Bonding>> Scene<B>
where
    Boxed<B>: Hostable + Machine<Up = Managed>,
{
    /// 转接盒、车机与浏览器。`bonding` 是提供配对的一层。
    fn new(sim: Sim, bonding: B) -> Self {
        Scene::windowed(sim, Window::default(), bonding)
    }

    /// 同上，配对窗口的设定是 `window`。
    fn windowed(sim: Sim, window: Window, bonding: B) -> Self {
        Scene::fitted(sim, window, bonding, Missing::new())
    }
}

impl<B: Machine<Up = Bonding>, L: Machine<Up = Panel>> Scene<B, L>
where
    Boxed<B, L>: Hostable + Machine<Up = Managed>,
{
    /// 转接盒、车机与浏览器。`bonding` 是提供配对的一层，`panel` 是管理面板的一层，配对窗口的设定是 `window`。
    fn fitted(mut sim: Sim, window: Window, bonding: B, panel: L) -> Self {
        let boxed = sim.add_node("box", fitted(SHOWN, window, bonding, panel));
        let manner = Manner::default();
        let car = Car::new(Sim::nth_address(0), manner.clone());
        sim.add_node("car", Stack::new(car, Interpreter::new(&manner)));
        let browser = sim.add_node("browser", Visitor::new());
        let page = SocketAddr::new(sim.address(boxed.id()), PAGE);
        Scene {
            sim,
            boxed,
            browser,
            page,
        }
    }

    /// 浏览器发出一个请求，返回应答的状态码与正文。
    fn visit(&mut self, request: bytes::Bytes) -> (u16, String) {
        let to = self.page;
        self.sim
            .command(self.browser, visitor::Command::Visit { to, request });
        self.sim.run_for(SETTLE);
        let events = self.sim.take_events(self.browser);
        match events.as_slice() {
            [visitor::Event::Answered { reply, .. }] => (reply.status, reply.text()),
            other => panic!("访问应当得到应答：{other:?}"),
        }
    }

    /// 浏览器打开首页，返回网页。
    fn home(&mut self) -> String {
        let host = self.page.ip().to_string();
        let (status, html) = self.visit(get(&host, "/"));
        assert_eq!(status, 200);
        html
    }

    /// 浏览器向 `path` 提交。
    fn submit(&mut self, path: &str) {
        self.fill(path, &[]);
    }

    /// 浏览器向 `path` 提交填写了 `items` 的表单。
    fn fill(&mut self, path: &str, items: &[(&str, &str)]) {
        let host = self.page.ip().to_string();
        let (status, _) = self.visit(post(&host, path, &encode(items)));
        assert_eq!(status, 303, "提交之后应当回到首页");
    }

    /// 转接盒至此向上报告的更改。
    fn changes(&mut self) -> Vec<Change> {
        let events = self.sim.take_events(self.boxed);
        let changes = events.into_iter().filter_map(|event| match event {
            Either::Left(_) => None,
            Either::Right(change) => Some(change),
        });
        changes.collect()
    }
}

impl<L: Machine<Up = Panel>> Scene<Pairable, L>
where
    Boxed<Pairable, L>: Hostable,
{
    /// 一台设备以名称 `name` 前来配对，返回结果。
    fn propose(&mut self, name: &str) -> Outcome {
        let suitor = self.sim.add_node(name, Suitor::new());
        let to = SocketAddr::new(self.page.ip(), RADIO);
        let name = name.to_string();
        self.sim.command(suitor, Proposal::Pair { to, name });
        self.sim.run_for(SETTLE);
        match self.sim.take_events(suitor).as_slice() {
            [outcome] => *outcome,
            other => panic!("配对应当有一个结果：{other:?}"),
        }
    }
}

#[test]
fn the_page_shows_the_state_of_the_box_as_it_changes() {
    let mut scene = Scene::new(Sim::new(8), Missing::new());

    // 车机被邀请并接入之后开始投屏。
    scene.sim.run_for(Duration::from_secs(3));
    let html = scene.home();
    assert!(html.contains("<h1>样机</h1>"));
    assert!(html.contains("<h2>正在投屏</h2>"), "{html}");
    // 手机、车机与投屏三方各有一个指示；本次投屏的各项成组列出。
    for party in [
        "<span class=\"who\">手机</span><span class=\"pill\">已就绪</span>",
        "<span class=\"who\">车机</span><span class=\"pill\">已就绪</span>",
        "<span class=\"who\">投屏</span><span class=\"pill\">画面在送达</span>",
    ] {
        assert!(html.contains(party), "{html}");
    }
    assert_eq!(html.matches("<li class=\"party t-good\">").count(), 3);
    assert!(html.contains("<h2>本次投屏</h2>"), "{html}");
    assert!(html.contains("<dt>画面</dt><dd>1904 × 672</dd>"), "{html}");
    assert!(html.contains("<dt>帧率</dt><dd>每秒 25 帧</dd>"), "{html}");
    assert!(html.contains("<dt>编码</dt><dd>H.264</dd>"), "{html}");
    // 供脚本读取的数据出自同一份状态。
    let host = scene.page.ip().to_string();
    let (status, state) = scene.visit(get(&host, "/state"));
    assert_eq!(status, 200);
    assert!(
        state.starts_with("{\"name\":\"样机\",\"applying\":false,"),
        "{state}"
    );
    assert!(state.contains("h2\\u003e正在投屏\\u003c/h2"), "{state}");

    // 监督器的命令原样通过；状态的变化既上报，也显示在页面上。
    scene.sim.take_events(scene.boxed);
    let hold = Either::Left(supervisor::Command::Hold);
    scene.sim.command(scene.boxed, hold);
    scene.sim.run_for(SETTLE);
    let held = scene.sim.take_events(scene.boxed);
    let phases: Vec<Phase> = held
        .iter()
        .filter_map(|event| match event {
            Either::Left(supervisor::Event::Status(status)) => Some(status.phase),
            Either::Left(supervisor::Event::Session(_)) | Either::Right(_) => None,
        })
        .collect();
    assert_eq!(phases.last(), Some(&Phase::Held));
    assert!(held
        .iter()
        .any(|event| matches!(event, Either::Left(supervisor::Event::Session(_)))));
    // 结束过之后，状态一栏另说明最近一次结束的原因；本次投屏的各项不再列出。
    let html = scene.home();
    assert!(
        html.contains("<h2>已按要求停止；车机与手机均已到齐</h2>"),
        "{html}"
    );
    assert!(
        html.contains("<span>最近一次结束：按要求停止</span>"),
        "{html}"
    );
    assert!(html.contains("<span class=\"who\">投屏</span><span class=\"pill\">已停止</span>"));
    assert!(!html.contains("本次投屏"), "{html}");

    let release = Either::Left(supervisor::Command::Release);
    scene.sim.command(scene.boxed, release);
    scene.sim.run_for(Duration::from_secs(3));
    assert!(scene.home().contains("<h2>正在投屏</h2>"));
}

#[test]
fn before_the_car_comes_the_page_says_the_box_is_waiting_for_it() {
    let mut sim = Sim::new(9);
    // 车机的地址上没有节点在等待邀请。
    let supervised = supervise(
        player(clip(), Sim::nth_address(5), "org.example.box"),
        Policy::default(),
    );
    let boxed = sim.add_node(
        "box",
        consoled(
            supervised,
            SHOWN,
            Some(PAGE),
            Window::default(),
            Missing::new(),
            Missing::new(),
        ),
    );
    let browser = sim.add_node("browser", Visitor::new());
    let to = SocketAddr::new(sim.address(boxed.id()), PAGE);

    let request = get(&to.ip().to_string(), "/");
    sim.command(browser, visitor::Command::Visit { to, request });
    sim.run_for(SETTLE);

    let events = sim.take_events(browser);
    let [visitor::Event::Answered { reply, .. }] = events.as_slice() else {
        panic!("访问应当得到应答：{events:?}");
    };
    assert!(
        reply.text().contains("<h2>等待车机</h2>"),
        "{}",
        reply.text()
    );
}

#[test]
fn a_box_without_the_hardware_for_pairing_says_so_and_ignores_the_request() {
    let mut scene = Scene::new(Sim::new(10), Missing::new());

    let html = scene.home();
    assert!(html.contains("无法以蓝牙配对"));
    assert!(!html.contains("<form"));

    // 此前打开的页面上的按钮：提交之后回到首页，页面不变。
    scene.submit("/pair");
    assert!(scene.home().contains("无法以蓝牙配对"));
}

#[test]
fn a_caution_given_at_assembly_is_shown_with_the_pairing_and_pairing_works_as_before() {
    let caution = "没有配件身份：手机不会被邀请";
    let mut scene = Scene::new(Sim::new(10), Pairable::new(RADIO));
    assert!(!scene.home().contains(caution));

    let cautioned = Shown {
        caution: Some(caution),
        ..SHOWN
    };
    scene
        .sim
        .power_cycle(scene.boxed, assemble(cautioned, Pairable::new(RADIO)));
    scene.sim.run_for(SETTLE);
    let html = scene.home();
    assert_eq!(html.matches(caution).count(), 1, "{html}");
    assert!(html.contains(">开始配对</button>"), "{html}");

    // 提醒不改变可用的操作：窗口可以开启，开启期间提醒仍在。
    scene.submit("/pair");
    let html = scene.home();
    assert!(html.contains(">结束配对</button>"), "{html}");
    assert_eq!(html.matches(caution).count(), 1, "{html}");
}

#[test]
fn the_window_opened_from_the_page_lets_one_device_bond_and_then_closes() {
    let mut scene = Scene::new(Sim::new(11), Pairable::new(RADIO));
    let html = scene.home();
    assert!(html.contains(">开始配对</button>"));

    // 窗口尚未开启：无法配对。
    assert_eq!(scene.propose("过早的手机"), Outcome::Refused);

    scene.submit("/pair");
    let html = scene.home();
    assert!(html.contains("配对窗口已开启"), "{html}");
    assert!(html.contains(">结束配对</button>"));

    assert_eq!(scene.propose("某人的手机"), Outcome::Paired);
    let html = scene.home();
    assert!(
        html.contains("<span>最近一次配对</span><b>某人的手机</b>"),
        "{html}"
    );
    assert!(
        html.contains(">开始配对</button>"),
        "完成一次配对之后窗口关闭"
    );

    // 窗口已关闭：其后的设备无法配对。
    assert_eq!(scene.propose("随后的手机"), Outcome::Refused);
    // 其间投屏不受影响。
    assert!(scene.home().contains("<h2>正在投屏</h2>"));
}

#[test]
fn the_window_closes_by_itself_after_its_time_or_when_the_user_ends_it() {
    let mut scene = Scene::new(Sim::new(12), Pairable::new(RADIO));

    scene.submit("/pair");
    scene.sim.run_for(WINDOW);
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("迟到的手机"), Outcome::Refused);

    scene.submit("/pair");
    assert!(scene.home().contains(">结束配对</button>"));
    scene.submit("/unpair");
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("又一部手机"), Outcome::Refused);

    // 再次开启之后可以配对。
    scene.submit("/pair");
    assert_eq!(scene.propose("最后的手机"), Outcome::Paired);
}

#[test]
fn the_window_lasts_as_long_as_the_assembly_sets_it_to() {
    let window = Window {
        lasts: SHORTEST_WINDOW,
        ..Window::default()
    };
    let mut scene = Scene::windowed(Sim::new(13), window, Pairable::new(RADIO));

    scene.submit("/pair");
    scene.sim.run_for(SHORTEST_WINDOW - 4 * SETTLE);
    assert!(scene.home().contains(">结束配对</button>"));
    scene.sim.run_for(4 * SETTLE);
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("迟到的手机"), Outcome::Refused);
}

#[test]
fn set_to_the_window_opens_by_itself_when_no_device_is_bonded_at_the_start() {
    let window = Window {
        unprompted: true,
        ..Window::default()
    };

    // 没有任何设备与转接盒保持配对：使用者无须在页面上要求，附近的设备即可配对；配成之后窗口关闭。
    let mut scene = Scene::windowed(Sim::new(14), window, Pairable::keeping(RADIO, 0));
    assert!(scene.home().contains(">结束配对</button>"));
    assert_eq!(scene.propose("第一部手机"), Outcome::Paired);
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("随后的手机"), Outcome::Refused);

    // 无人配对时到时关闭。
    let mut scene = Scene::windowed(Sim::new(15), window, Pairable::keeping(RADIO, 0));
    scene.sim.run_for(WINDOW);
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("迟到的手机"), Outcome::Refused);

    // 已有设备保持配对、台数不明、或设定没有要求时，窗口不自行开启。
    let mut scene = Scene::windowed(Sim::new(16), window, Pairable::keeping(RADIO, 1));
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("不速之客"), Outcome::Refused);
    let mut scene = Scene::windowed(Sim::new(17), window, Pairable::new(RADIO));
    assert!(scene.home().contains(">开始配对</button>"));
    let mut scene = Scene::new(Sim::new(18), Pairable::keeping(RADIO, 0));
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("不速之客"), Outcome::Refused);
}

/// 带有面板的场景：面板在该端口上等待使用者。
const FASCIA: u16 = 23;

/// 带有面板的转接盒，以及使用者：已接入面板，看到的指示灯起初的状态已取走。
fn panelled(seed: u64, window: Window) -> (Scene<Pairable, Faceplate>, Node<Finger>) {
    let (bonding, panel) = (Pairable::new(RADIO), Faceplate::new(FASCIA));
    let mut scene = Scene::fitted(Sim::new(seed), window, bonding, panel);
    let user = scene.sim.add_node("user", Finger::new());
    let to = SocketAddr::new(scene.page.ip(), FASCIA);
    scene.sim.command(user, Touch::Reach { to });
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(user), [Light::Dark]);
    (scene, user)
}

#[test]
fn a_press_of_the_button_opens_the_window_and_the_light_follows_it() {
    let (mut scene, user) = panelled(19, Window::default());
    assert_eq!(scene.propose("过早的手机"), Outcome::Refused);

    // 按一次按键：配对窗口开启，指示灯闪烁，页面上同样显示窗口已开启。
    scene.sim.command(user, Touch::Press);
    scene.sim.run_for(SETTLE);
    assert_eq!(scene.sim.take_events(user), [Light::Blinking]);
    assert!(scene.home().contains(">结束配对</button>"));

    // 一台设备完成配对：窗口关闭，指示灯常亮一段时间之后熄灭。
    assert_eq!(scene.propose("某人的手机"), Outcome::Paired);
    assert_eq!(scene.sim.take_events(user), [Light::Steady]);
    assert!(scene.home().contains(">开始配对</button>"));
    assert_eq!(scene.propose("随后的手机"), Outcome::Refused);
    scene.sim.run_for(steward::GLOW);
    assert_eq!(scene.sim.take_events(user), [Light::Dark]);

    // 无人配对时窗口到时关闭，指示灯熄灭；其间再按一次则自该次起重新计时。
    scene.sim.command(user, Touch::Press);
    scene.sim.run_for(WINDOW - 8 * SETTLE);
    assert_eq!(scene.sim.take_events(user), [Light::Blinking]);
    scene.sim.command(user, Touch::Press);
    scene.sim.run_for(WINDOW - 8 * SETTLE);
    assert_eq!(scene.sim.take_events(user), []);
    assert!(scene.home().contains(">结束配对</button>"));
    scene.sim.run_for(8 * SETTLE);
    assert_eq!(scene.sim.take_events(user), [Light::Dark]);
    assert_eq!(scene.propose("迟到的手机"), Outcome::Refused);

    // 页面上开启与结束窗口时指示灯同样随之改变。
    scene.submit("/pair");
    assert_eq!(scene.sim.take_events(user), [Light::Blinking]);
    scene.submit("/unpair");
    assert_eq!(scene.sim.take_events(user), [Light::Dark]);
}

#[test]
fn on_a_harsh_network_pairing_from_the_page_still_works() {
    sweep(0..12, |seed| {
        let mut scene = Scene::new(Sim::harsh(seed), Pairable::new(RADIO));

        scene.submit("/pair");
        assert_eq!(scene.propose("某人的手机"), Outcome::Paired);

        let html = scene.home();
        assert!(
            html.contains("<span>最近一次配对</span><b>某人的手机</b>"),
            "{html}"
        );
        assert!(html.contains(">开始配对</button>"));
        assert_eq!(scene.propose("随后的手机"), Outcome::Refused);
    });
}

#[test]
fn a_change_made_on_the_page_is_reported_and_the_reassembled_box_shows_it() {
    let mut scene = Scene::new(Sim::new(13), Pairable::new(RADIO));
    scene.sim.run_for(Duration::from_secs(3));
    assert!(scene.home().contains("<h2>正在投屏</h2>"));
    let host = scene.page.ip().to_string();
    let (status, html) = scene.visit(get(&host, "/settings"));
    assert_eq!(status, 200);
    assert!(html.contains("value=\"样机\""), "{html}");
    assert!(
        html.contains("<strong class=\"pin\">3939</strong>"),
        "{html}"
    );
    // 配对窗口开启期间提出更改：窗口随之关闭。
    scene.submit("/pair");
    scene.changes();
    let asked = scene.sim.now();

    // 提交之后浏览器回到首页（`fill` 之内已经过 `SETTLE`，更改已向上报告），页面说明即将重新启动。
    scene.fill("/name", &[("name", "后排的屏")]);
    assert_eq!(scene.changes(), [Change::Name("后排的屏".to_string())]);
    assert!(scene.sim.now() >= asked + steward::SETTLE);
    let html = scene.home();
    assert!(html.contains("正在应用新的设定"), "{html}");
    assert!(html.contains("<h1>样机</h1>"), "重新组装之前名称不变");
    assert_eq!(scene.propose("此时的手机"), Outcome::Refused);
    // 其后的操作不再办理，也不再报告。
    scene.fill("/pin", &[("pin", "2468")]);
    scene.submit("/forget");
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(scene.changes(), []);

    // 运行环境按更改之后的内容重新组装：页面显示新的名称，车机重新被邀请，投屏重新开始。
    let renamed = Shown {
        name: "后排的屏",
        ..SHOWN
    };
    scene
        .sim
        .power_cycle(scene.boxed, assemble(renamed, Pairable::new(RADIO)));
    scene.sim.run_for(Duration::from_secs(10));
    let html = scene.home();
    assert!(html.contains("<h1>后排的屏</h1>"), "{html}");
    assert!(html.contains("<h2>正在投屏</h2>"), "{html}");
    assert!(html.contains(">开始配对</button>"), "{html}");
    assert_eq!(scene.changes(), []);
}

#[test]
fn a_change_is_reported_only_after_the_page_had_time_to_say_so() {
    let mut scene = Scene::new(Sim::new(14), Missing::new());
    let host = scene.page.ip().to_string();
    let to = scene.page;
    let visit = |request| visitor::Command::Visit { to, request };

    // 提交之后不足 `SETTLE`：浏览器已得到应答并打开了首页，更改尚未向上报告。
    let form = encode(&[("pin", "2468")]);
    scene
        .sim
        .command(scene.browser, visit(post(&host, "/pin", &form)));
    scene.sim.run_for(Duration::from_millis(300));
    scene.sim.command(scene.browser, visit(get(&host, "/")));
    scene.sim.run_for(Duration::from_millis(300));
    let events = scene.sim.take_events(scene.browser);
    let [visitor::Event::Answered { reply: sent, .. }, visitor::Event::Answered { reply: home, .. }] =
        events.as_slice()
    else {
        panic!("两次访问都应当得到应答：{events:?}");
    };
    assert_eq!((sent.status, sent.header("location")), (303, Some("/")));
    assert!(home.text().contains("正在应用新的设定"), "{}", home.text());
    assert_eq!(scene.changes(), []);

    scene.sim.run_for(steward::SETTLE);
    assert_eq!(scene.changes(), [Change::Pin("2468".to_string())]);

    // 填写的内容不可用：页面指出原因，不向上报告。
    let mut scene = Scene::new(Sim::new(15), Missing::new());
    let (status, html) = scene.visit(post(&host, "/pin", &encode(&[("pin", "12")])));
    assert_eq!(status, 400);
    assert!(html.contains("口令不可用"), "{html}");
    scene.sim.run_for(Duration::from_secs(5));
    assert_eq!(scene.changes(), []);
    assert!(!scene.home().contains("正在应用新的设定"));
}

#[test]
fn what_the_environment_notes_can_be_read_on_the_journal_page() {
    let mut scene = Scene::new(Sim::new(16), Missing::new());
    let host = scene.page.ip().to_string();
    scene.sim.run_for(Duration::from_secs(3));

    let noted = vec![
        "配件的身份：沿用已保存的一份".to_string(),
        "车机尚未给出视频配置".to_string(),
    ];
    scene.sim.command(scene.boxed, Either::Right(noted));
    scene.sim.run_for(Duration::from_secs(4));
    let later = vec!["状态：正在投屏".to_string()];
    scene.sim.command(scene.boxed, Either::Right(later));

    let (status, html) = scene.visit(get(&host, "/journal"));
    assert_eq!(status, 200);
    let (_, rest) = html
        .split_once("<ol id=\"lines\"")
        .expect("应当有列出各行的一段");
    let (listed, _) = rest.split_once("</ol>").expect("该段应当结束");
    let lines: Vec<&str> = listed.lines().skip(1).collect();
    // 最新的在前；每行之前是记入它的时刻。
    assert_eq!(
        lines,
        [
            "<li><b>7.0</b><span>状态：正在投屏</span></li>",
            "<li><b>3.0</b><span>车机尚未给出视频配置</span></li>",
            "<li><b>3.0</b><span>配件的身份：沿用已保存的一份</span></li>",
        ]
    );
    // 记入运行日志不上报任何事，也不影响投屏。
    assert_eq!(scene.changes(), []);
    assert!(scene.home().contains("<h2>正在投屏</h2>"));
}
