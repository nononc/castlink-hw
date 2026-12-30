//! CarLife 接入时朝手机的一侧：转接盒对手机扮演车机。
//!
//! - 手机在六个端口上等待连接，转接盒在一个数据报端口上等待：手机发来数据报之后，转接盒连接发出它的地址上的
//!   六个端口（见 `proto_carlife::source`）。下方左边是字节流，右边是数据报；上方是内容源的边界。
//! - 内容加密所用的私钥每次运行现生成（[`Private::from_seed`]），不写出、不落盘。生成一把耗时较长：
//!   要求内容加密时才生成，运行期间生成一次，此后构造的各台状态机共用。还原手机交来的密钥是一次私钥运算，
//!   由状态机作为计算交给运行环境。
//! - 画面的大小由朝车机的一侧决定，作为显示区域的大小报告给手机；可向手机要求的画面不超过 [`LARGEST`]。
//! - 转接盒对手机的了解可以逐行说明（[`describe`]），运行日志据此说明手机的设备信息、内容加密是否生效，
//!   以及手机答复的画面的大小：它与要求的不同时本次投屏无法进行，运行日志说明二者。
//! - 转接盒向手机报告的设备信息中，型号取转接盒的名称（[`settings`]）。
//!
//! 手机每一次投屏各用一次连接：会话要求停止之后转接盒断开各条连接，手机再次发来数据报时重新接入。

use box_model::video::Size;
use proto_carplay::receiver::Receiver;

use crate::facing::{Hosting, Telling};

/// 转接盒等待手机发来数据报的端口。
pub use proto_carlife::beacon::PORT;
/// 内容加密所用的私钥。
pub use proto_carlife::key::Private;
/// 对手机扮演车机的状态机、它的设定，以及它对手机的了解。
pub use proto_carlife::source::{Phone, Picture, Settings, Source};

/// 可向手机要求的画面的上限。
pub const LARGEST: Size = Size {
    width: 1920,
    height: 1080,
};

/// 对手机扮演车机时的设定：可向手机要求的画面不超过 [`LARGEST`]，向手机报告的设备信息中型号取
/// 转接盒的名称 `name`，其余各项取通常的设定。
pub fn settings(name: &str) -> Settings {
    let mut settings = Settings::new(LARGEST);
    settings.device.model = name.to_string();
    settings
}

/// 以文字逐行说明对手机的了解：手机的设备信息，内容加密是否生效，手机答复的画面的大小；
/// 它与要求的不同时说明二者。
pub fn describe(known: &Phone) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(device) = &known.device {
        let text = |item: &str| match item {
            "" => "未报告".to_string(),
            item => item.to_string(),
        };
        lines.push(format!(
            "手机的设备信息：系统 {} {}，品牌 {}，制造商 {}，型号 {}，投屏应用的版本 {}",
            text(&device.os),
            text(&device.release),
            text(&device.brand),
            text(&device.manufacturer),
            text(&device.model),
            text(&device.app)
        ));
    }
    if known.sealed {
        lines.push("与手机之间的内容加密已生效".to_string());
    }
    if let Some(Picture { asked, answered }) = known.picture {
        let shown = |size: Size| format!("{}×{}", size.width, size.height);
        lines.push(if asked == answered {
            format!("手机输出的画面：{}", shown(answered))
        } else {
            format!(
                "手机输出的画面 {} 与要求的 {} 不同：本次投屏无法进行",
                shown(answered),
                shown(asked)
            )
        });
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
