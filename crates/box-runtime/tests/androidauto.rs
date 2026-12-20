//! Android Auto 接入时朝手机的一侧：握手所出示的身份自目录读取，对手机的了解逐行说明，
//! 向手机说明的车辆与车机。

use std::path::PathBuf;

use box_runtime::androidauto::{describe, identity, unit, Phone, Suite, CERTIFICATE, PRIVATE_KEY};
use proto_androidauto::message::Version;
use proto_androidauto::secure::forged::Forged;

/// 供用例使用的临时目录之下名为 `name` 的目录：上一次运行留下的内容不沿用。
fn fresh(name: &str) -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("可以建立目录");
    directory
}

#[test]
fn the_identity_is_read_from_the_two_files_of_a_directory() {
    assert_eq!((CERTIFICATE, PRIVATE_KEY), ("certificate.pem", "key.pem"));
    let forged = Forged::new([7; 32], 1024, "box").expect("生成身份");
    let (certificate, key) = forged.pem();
    let directory = fresh("androidauto-identity");
    let reason = |directory: &PathBuf| match identity(directory) {
        Ok(_) => panic!("应当无法读取"),
        Err(error) => error.to_string(),
    };

    // 目录中没有证书；有证书而没有私钥：说明是哪一份文件。
    let missing = reason(&directory);
    let path = directory.join(CERTIFICATE);
    assert!(
        missing.starts_with(&format!("无法读取 {}：", path.display())),
        "{missing}"
    );
    std::fs::write(&path, &certificate).expect("可以写入");
    let missing = reason(&directory);
    let path = directory.join(PRIVATE_KEY);
    assert!(
        missing.starts_with(&format!("无法读取 {}：", path.display())),
        "{missing}"
    );

    // 二者齐备：读入的即写出的那一张证书。
    std::fs::write(&path, &key).expect("可以写入");
    let read = identity(&directory).expect("可以读取");
    assert_eq!(read.certificate(), &forged.certificate[..]);

    // 无法使用的内容各有说明。
    let shown = directory.display();
    let unusable = |certificate: &str, key: &str| {
        std::fs::write(directory.join(CERTIFICATE), certificate).expect("可以写入");
        std::fs::write(directory.join(PRIVATE_KEY), key).expect("可以写入");
        let reason = reason(&directory);
        let opening = format!("握手所用的证书与私钥不可用（{shown}）：");
        assert!(reason.starts_with(&opening), "{reason}");
        reason[opening.len()..].to_string()
    };
    assert_eq!(unusable("", &key), "certificate.pem 中没有证书");
    assert_eq!(
        unusable(&certificate, "not a key"),
        "certificate.pem 或 key.pem 不是 PEM 的写法"
    );
    // 私钥的位置上是一张证书：不是 RSA 的私钥。
    let wrong = certificate.replace("CERTIFICATE", "PRIVATE KEY");
    assert_eq!(
        unusable(&certificate, &wrong),
        "key.pem 不是 PKCS#8 或 PKCS#1 写法的 RSA 私钥"
    );
    // 证书的位置上是一把私钥：其中没有可用的公钥。
    let wrong = key.replace("PRIVATE KEY", "CERTIFICATE");
    assert_eq!(
        unusable(&wrong, &key),
        "certificate.pem 中的证书里没有可用的公钥"
    );
}

#[test]
fn what_is_known_of_the_phone_is_told_line_by_line() {
    assert_eq!(describe(&Phone::default()), [] as [&str; 0]);
    let version = Some(Version { major: 1, minor: 7 });
    let greeted = Phone {
        version,
        ..Phone::default()
    };
    assert_eq!(describe(&greeted), ["手机：协议的版本 1.7"]);

    let suites = [
        (Suite::ChaCha20Poly1305, "ChaCha20-Poly1305"),
        (Suite::Aes128Gcm, "AES-128-GCM"),
        (Suite::Aes256Gcm, "AES-256-GCM"),
    ];
    for (suite, name) in suites {
        let known = Phone {
            version,
            suite: Some(suite),
            name: "Pixel".to_string(),
            failure: None,
        };
        let expected = [
            "手机：协议的版本 1.7".to_string(),
            format!("与手机的握手完成：此后的内容以 {name} 加密"),
            "手机的名称：Pixel".to_string(),
        ];
        assert_eq!(describe(&known), expected);
    }

    // 握手失败时说明原因。
    let failed = Phone {
        version,
        failure: Some("AlertReceived(UnknownCA)".to_string()),
        ..Phone::default()
    };
    let expected = [
        "手机：协议的版本 1.7",
        "与手机的握手失败：AlertReceived(UnknownCA)",
    ];
    assert_eq!(describe(&failed), expected);
}

#[test]
fn the_phone_is_told_of_a_car_that_is_the_box_itself() {
    let told = unit("前排的屏");
    assert_eq!(
        (told.make.as_str(), told.model.as_str()),
        ("CastLink", "Box")
    );
    assert_eq!(told.head_make, "CastLink");
    assert_eq!(told.head_model, "前排的屏");
    let stated = [&told.year, &told.vehicle, &told.build, &told.version];
    assert!(stated.iter().all(|item| !item.is_empty()), "{told:?}");
}
