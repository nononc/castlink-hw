//! 现生成一份自签的身份：转接盒以 Android Auto 接入虚拟手机时，握手所出示的证书与私钥取自一个目录，
//! 联调时由此得到这样一个目录。
//!
//! 证书是自行签发的，只供与虚拟手机联调：虚拟手机不核对证书的签发链。

use std::fs;
use std::io;

use adapters_linux::entropy;
use box_runtime::androidauto::{CERTIFICATE, PRIVATE_KEY};
use proto_androidauto::secure::forged::Forged;

use crate::options::Forge;
use crate::phone::KEY_BITS;

/// 自签证书中的名称。
const ORGANIZATION: &str = "castlink-box-lab";

/// 生成一把私钥与一张自签的证书，写入 `options.out`；写出的每一份文件的路径交给 `report`。
/// 目录不存在、文件无法写入或身份无法生成时返回错误。
pub fn forge(options: Forge, mut report: impl FnMut(&str)) -> io::Result<()> {
    let forged = Forged::new(entropy()?, KEY_BITS, ORGANIZATION);
    let forged = forged.ok_or(io::Error::other("身份无法生成"))?;
    let (certificate, key) = forged.pem();
    for (name, text) in [(CERTIFICATE, certificate), (PRIVATE_KEY, key)] {
        let path = options.out.join(name);
        fs::write(&path, text)?;
        report(&format!("已写出 {}", path.display()));
    }
    Ok(())
}
