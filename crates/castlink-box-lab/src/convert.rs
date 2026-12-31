//! CarPlay、Android Auto 或 CarLife 接入，亿连或 CarLife 接出，经真实的套接字运行：所运行的即装到设备上的转接盒
//! （见 `castlink_box`），各项设定取联调所用的固定值与命令行给出的参数。

use std::io;

use box_runtime::journal::Seen;
use castlink_box::config::{CarPlay, Common, Phone, HOST};
use castlink_box::{serve, Config};

use crate::options::{Convert, Toward};

/// 在手机上显示的名称。
const NAME: &str = "CastLink 联调";
/// 设备标识：一个本地管理的地址，不属于任何真实的设备。
const DEVICE_ID: &str = "02:00:5E:10:00:01";
/// 报告给手机的屏幕物理宽度，单位为毫米。
const WIDTH_MM: u16 = 300;

/// 等待手机接入、使车机接入并转换，持续 `options.duration`；其间得知的每一件事交给 `report`。
/// 车机一侧的协议是亿连时邀请 `options.car` 处的车机，是 CarLife 时向该地址发出数据报。
/// `options.browser` 给出了端口时，在该端口上提供浏览器接收端。
///
/// 手机一侧的协议是 CarPlay 时，给出了公布所用的地址即以该地址在网络上公布服务；是 Android Auto 时，
/// 握手所出示的证书与私钥取自给出的目录；是 CarLife 时，转接盒等待手机发来数据报。
///
/// 监听的端口无法绑定时 panic；反应器或端口无法创建、配件的身份无法读回或保存时返回错误。
pub fn convert(options: Convert, report: impl FnMut(Seen)) -> io::Result<()> {
    let phone = match options.phone {
        Toward::CarPlay { pin, announce } => Phone::CarPlay(Box::new(CarPlay {
            device_id: DEVICE_ID.to_string(),
            pin,
            announce,
            identity: None,
            bluetooth: None,
        })),
        Toward::AndroidAuto(android) => Phone::AndroidAuto(android),
        Toward::CarLife(carlife) => Phone::CarLife(carlife),
    };
    let common = Common {
        name: NAME.to_string(),
        data: options.data,
        car_protocol: options.protocol,
        car: Some(options.car),
        neighbours: None,
        usb: None,
        package: options.package,
        width_mm: WIDTH_MM,
        right_hand_drive: false,
        host: HOST.to_string(),
        multicast: None,
        page: None,
        browser: options.browser,
    };
    let config = Config { phone, common };
    serve(&config, Some(options.duration), report)
}
