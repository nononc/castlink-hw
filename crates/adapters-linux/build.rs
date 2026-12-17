//! 构建脚本：宿主平台与目标平台相同时声明 `native`，供只能在本机运行的用例使用。

fn main() {
    println!("cargo::rustc-check-cfg=cfg(native)");
    if std::env::var("HOST").ok() == std::env::var("TARGET").ok() {
        println!("cargo::rustc-cfg=native");
    }
}
