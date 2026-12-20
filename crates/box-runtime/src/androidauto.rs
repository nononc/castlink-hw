//! Android Auto 接入时朝手机的一侧：转接盒对手机扮演车机。
//!
//! - 握手时出示的证书与私钥取自一个目录（[`identity`]）：证书是其中的 [`CERTIFICATE`]，私钥是 [`PRIVATE_KEY`]，
//!   二者均为 PEM 的写法。证书与私钥放在仓库之外的本地目录，不入库。
//! - 手机连接转接盒监听的端口；设定中给出手机的地址时改由转接盒主动连接（见
//!   `proto_androidauto::source`）。
//! - 转接盒对手机的了解可以逐行说明（[`describe`]），运行日志据此说明手机答复的版本、握手商定的加密方式、
//!   手机报告的名称，以及握手失败的原因。
//! - 转接盒向手机说明的车辆与车机由 [`unit()`] 给出：转接盒不是某一款车，各项取固定的说明。
//!
//! 朝车机的一侧所能接收的画面须是协议规定的几种大小之一：CarLife 的车机可以；亿连的车机只在它要求的
//! 码流尺寸恰为其中一种时可以；浏览器接收端独自接收时要求的是它的窗口的大小，通常不在其列，
//! 车机在场时它观看车机的画面，不受此限。

use std::fs;
use std::io;
use std::path::Path;

use proto_androidauto::message::Unit;
use proto_androidauto::secure::Unusable;
use proto_carplay::receiver::Receiver;

use crate::facing::{Hosting, Telling};

/// 自行签发的身份：联调与用例由它生成一个可供 [`identity`] 读入的目录。转接盒自身不生成身份。
pub use proto_androidauto::secure::forged::Forged;
/// 握手时出示的证书与私钥。
pub use proto_androidauto::secure::{Identity, Suite};
/// 对手机扮演车机的状态机、它的设定、它对手机的了解，以及它等待手机连接的端口。
pub use proto_androidauto::source::{Phone, Settings, Source, PORT};

/// 证书（链）的文件名：出示者自身的证书在前。
pub const CERTIFICATE: &str = "certificate.pem";
/// 私钥的文件名。
pub const PRIVATE_KEY: &str = "key.pem";

/// 自 `directory` 读取握手时出示的证书与私钥。无法读取或无法使用时返回错误，其中说明是哪一份、为何不可用。
pub fn identity(directory: &Path) -> io::Result<Identity> {
    let read = |name: &str| {
        let path = directory.join(name);
        fs::read(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("无法读取 {}：{error}", path.display()),
            )
        })
    };
    let (certificate, key) = (read(CERTIFICATE)?, read(PRIVATE_KEY)?);
    Identity::from_pem(&certificate, &key).map_err(|unusable| {
        let why = match unusable {
            Unusable::NoCertificate => format!("{CERTIFICATE} 中没有证书"),
            Unusable::Certificate => format!("{CERTIFICATE} 中的证书里没有可用的公钥"),
            Unusable::Key => format!("{PRIVATE_KEY} 不是 PKCS#8 或 PKCS#1 写法的 RSA 私钥"),
            Unusable::Text => format!("{CERTIFICATE} 或 {PRIVATE_KEY} 不是 PEM 的写法"),
        };
        let directory = directory.display();
        io::Error::other(format!("握手所用的证书与私钥不可用（{directory}）：{why}"))
    })
}

/// 转接盒向手机说明的车辆与车机。车机的型号取转接盒的名称 `name`，其余各项是固定的说明。
pub fn unit(name: &str) -> Unit {
    Unit {
        make: "CastLink".to_string(),
        model: "Box".to_string(),
        year: "2024".to_string(),
        vehicle: "castlink-box".to_string(),
        head_make: "CastLink".to_string(),
        head_model: name.to_string(),
        build: "1".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// 握手商定的加密方式的名称。
fn named(suite: Suite) -> &'static str {
    match suite {
        Suite::ChaCha20Poly1305 => "ChaCha20-Poly1305",
        Suite::Aes128Gcm => "AES-128-GCM",
        Suite::Aes256Gcm => "AES-256-GCM",
    }
}

/// 以文字逐行说明对手机的了解：手机答复的协议版本，握手商定的加密方式，手机报告的名称；
/// 最近一次握手失败时是失败的原因。
pub fn describe(known: &Phone) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(version) = known.version {
        let (major, minor) = (version.major, version.minor);
        lines.push(format!("手机：协议的版本 {major}.{minor}"));
    }
    if let Some(reason) = &known.failure {
        lines.push(format!("与手机的握手失败：{reason}"));
    }
    if let Some(suite) = known.suite {
        lines.push(format!(
            "与手机的握手完成：此后的内容以 {} 加密",
            named(suite)
        ));
    }
    if !known.name.is_empty() {
        lines.push(format!("手机的名称：{}", known.name));
    }
    lines
}

impl Telling for Source {
    type Known = Phone;

    fn known(&self) -> &Phone {
        self.phone()
    }

    fn told(&self, known: &Phone) -> Vec<String> {
        describe(known)
    }
}

impl Hosting for Source {
    type Host = Source;

    fn host(&self) -> &Source {
        self
    }

    fn receiver(&self) -> Option<&Receiver> {
        None
    }
}
