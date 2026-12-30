//! 架构规则：工作区内每个 crate 属于哪一层，允许依赖哪些 crate。
//!
//! 名字以 `*` 结尾的条目按前缀匹配。新增 crate 必须先在 [`RULES`] 登记。

/// crate 所在的层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// 不做 I/O、不依赖操作系统的核心。必须能编译到裸机目标。
    Core,
    /// 核心之外：端口、驱动、适配器、仿真、可执行文件与工具。
    Outside,
}

pub struct Rule {
    pub name: &'static str,
    pub layer: Layer,
    /// 源码中不得出现任何协议的名字。
    pub neutral: bool,
    /// 解析对端发来的数据，必须拒绝 [`UNTRUSTED_INPUT_LINTS`]。
    pub untrusted_input: bool,
    /// 允许作为正式依赖的工作区内 crate。
    pub may_use: &'static [&'static str],
}

/// 任何 crate 都可以在测试中使用的工作区内 crate。
pub const TEST_SUPPORT: &[&str] = &["box-sim", "box-budget", "box-conformance"];

/// 允许使用不安全代码的 crate。其余 crate 的源码与用例中不得出现该关键字。
pub const UNSAFE_ALLOWED: &[&str] = &["box-budget", "hci-socket"];

/// 解析对端数据的 crate 对非测试代码拒绝的 clippy 检查项：下标与切片越界、对空值与错误取值、
/// 显式 panic、可能截断的整数转换。对端发来的任何字节因此都不会使这些 crate panic。
pub const UNTRUSTED_INPUT_LINTS: &[&str] = &[
    "clippy::indexing_slicing",
    "clippy::unwrap_used",
    "clippy::expect_used",
    "clippy::panic",
    "clippy::unreachable",
    "clippy::cast_possible_truncation",
];

/// 第三方依赖可以采用的许可。依赖的许可表达式中有一个可选项全部由这些许可组成即可。
pub const ALLOWED_LICENSES: &[&str] = &["MIT", "Apache-2.0", "BSD-3-Clause", "ISC", "Unicode-3.0"];

/// 不得出现在中立 crate 源码中的词，比较时不区分大小写。
pub const PROTOCOL_WORDS: &[&str] = &[
    "carplay",
    "airplay",
    "iap2",
    "easyconn",
    "carlife",
    "hicar",
    "androidauto",
    "android auto",
    "usbmux",
    "lockdown",
];

const fn core(name: &'static str, may_use: &'static [&'static str]) -> Rule {
    Rule {
        name,
        layer: Layer::Core,
        neutral: false,
        untrusted_input: false,
        may_use,
    }
}

/// 核心中解析对端数据的 crate。
const fn parser(name: &'static str, may_use: &'static [&'static str]) -> Rule {
    Rule {
        name,
        layer: Layer::Core,
        neutral: false,
        untrusted_input: true,
        may_use,
    }
}

const fn neutral(name: &'static str, may_use: &'static [&'static str]) -> Rule {
    Rule {
        name,
        layer: Layer::Core,
        neutral: true,
        untrusted_input: false,
        may_use,
    }
}

const fn outside(name: &'static str, may_use: &'static [&'static str]) -> Rule {
    Rule {
        name,
        layer: Layer::Outside,
        neutral: false,
        untrusted_input: false,
        may_use,
    }
}

pub const RULES: &[Rule] = &[
    core("box-types", &[]),
    neutral("box-model", &["box-types"]),
    parser("video-framing", &["box-types", "box-model"]),
    // 声音的编解码：解码对端发来的包，不依赖工作区内的其他 crate。
    parser("audio-coding", &[]),
    // 由种子生成随机字节的来源：各协议共用，不依赖工作区内的其他 crate。
    core("box-entropy", &[]),
    // 消息正文的编码：解析对端发来的正文，正文采用该编码的各协议共用，不依赖工作区内的其他 crate。
    parser("message-coding", &[]),
    // 协议之间互不依赖；协议与链路互不依赖。
    parser(
        "proto-*",
        &[
            "box-types",
            "box-model",
            "box-entropy",
            "video-framing",
            "audio-coding",
            "message-coding",
        ],
    ),
    parser("link-*", &["box-types"]),
    // 配置页是 HTTP 之上的应用：使用它的请求与应答，不依赖其他链路，也不依赖任何协议。
    parser("box-console", &["box-types", "link-http"]),
    // 浏览器接收端同样是 HTTP 之上的应用：使用它的请求与 WebSocket 的帧，另使用中间模型与视频的分帧。
    parser(
        "browser-receiver",
        &["box-types", "box-model", "video-framing", "link-http"],
    ),
    neutral("box-session", &["box-types", "box-model"]),
    neutral("box-supervisor", &["box-types", "box-model", "box-session"]),
    outside("box-ports", &["box-types", "box-model"]),
    outside(
        "box-runtime",
        &[
            "box-types",
            "box-model",
            "box-ports",
            "box-session",
            "box-supervisor",
            "box-console",
            "browser-receiver",
            "video-framing",
            "proto-*",
            "link-*",
        ],
    ),
    outside("adapters-linux", &["box-types", "box-ports"]),
    outside("ble-central", &["box-types", "box-ports"]),
    outside("ble-bluez", &["box-types", "box-ports", "ble-central"]),
    // 直接与蓝牙控制器往来的套接字：只包含没有安全写法的系统调用，不依赖工作区内的其他 crate。
    outside("hci-socket", &[]),
    outside("mfi-identity", &["box-types", "box-ports"]),
    outside("box-sim", &["box-types", "box-model", "box-ports"]),
    outside("box-budget", &[]),
    outside(
        "box-bench",
        &[
            "box-types",
            "box-model",
            "video-framing",
            "audio-coding",
            "proto-*",
            "link-*",
            "box-budget",
        ],
    ),
    outside(
        "box-conformance",
        &[
            "box-types",
            "box-model",
            "box-ports",
            "box-session",
            "box-sim",
        ],
    ),
    // 装到设备上的可执行文件不得链接仿真。
    outside(
        "castlink-box",
        &[
            "box-types",
            "box-model",
            "box-ports",
            "box-runtime",
            "adapters-linux",
            "ble-bluez",
            "hci-socket",
            "mfi-identity",
        ],
    ),
    // 只在开发机上使用的工具可以链接仿真与各协议、各链路中的虚拟对端；它运行的转接盒即装到设备上的一份。
    outside(
        "castlink-box-lab",
        &[
            "box-types",
            "box-model",
            "box-ports",
            "box-runtime",
            "adapters-linux",
            "castlink-box",
            "box-sim",
            "box-conformance",
            "proto-*",
            "link-*",
        ],
    ),
    outside("xtask", &[]),
];

/// 名字是否与条目匹配。条目以 `*` 结尾时按前缀匹配。
pub fn matches(entry: &str, name: &str) -> bool {
    match entry.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => entry == name,
    }
}

pub fn rule_for(name: &str) -> Option<&'static Rule> {
    RULES.iter().find(|rule| matches(rule.name, name))
}
