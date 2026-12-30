# 编译

本文说明构建环境、编译命令与门禁。测试的写法与仿真的用法见 [TESTING.md](TESTING.md)。

## 1. 环境

构建与测试全部在一个 Docker 镜像内进行，开发机只需要 Docker。镜像由 `docker/Dockerfile` 定义，包含 Rust 工具链
（含度量覆盖率所用的 LLVM 工具）、各交叉目标的标准库与链接器，以及 QEMU 用户态模拟器。

`tools/toolchain.sh <命令>` 在镜像内执行命令。镜像按 `docker/Dockerfile` 的内容命名，镜像不存在或该文件变更后，
首次调用时自动构建。

```sh
tools/toolchain.sh cargo --version
```

Cargo 的下载缓存位于仓库内的 `.cargo-home/`，构建产物位于 `target/`，二者均不入库。

容器设有内存上限，默认为 8g，不另行提供交换区：失控的构建或用例在容器内被终止，不影响开发机上的其他进程。
该上限可用环境变量 `CASTLINK_HW_MEMORY` 修改，取值的写法与 `docker run --memory` 相同。
容器内的进程崩溃时不写出内存转储。

## 2. 编译

```sh
tools/toolchain.sh cargo build --workspace     # 开发构建，产物位于 target/debug/
```

装到设备上的可执行文件按设备的架构交叉编译，得到静态链接的可执行文件，复制到设备上即可运行，
不依赖设备上的任何动态库：

```sh
# 64 位 ARM：产物是 target/aarch64-unknown-linux-musl/release/castlink-box
tools/toolchain.sh cargo build --release --package castlink-box --target aarch64-unknown-linux-musl

# 32 位 ARM：产物是 target/armv7-unknown-linux-musleabihf/release/castlink-box
tools/toolchain.sh cargo build --release --package castlink-box --target armv7-unknown-linux-musleabihf
```

联调工具与基准以同样的方式编译，包名分别是 `castlink-box-lab` 与 `box-bench`。各交叉目标的标准库与链接器
已在镜像之内，无须另行安装。

开发构建（`dev`）以一级优化编译：用例中有成批的仿真，不优化时经 QEMU 运行过慢。断言与整数溢出检查保持开启。
发行构建（`release`）同样开启整数溢出检查：装到设备上的程序与用例所运行的程序在溢出时的表现相同，
终止运行，而不是得出回绕之后的数继续运行。
发行构建把整个程序作为一个单元优化并链接（`lto = "fat"`、`codegen-units = 1`）：可执行文件明显缩小，
编译的时间相应加长。panic 时仍然展开调用栈，符号表保留在可执行文件中。

## 3. 运行用例

```sh
tools/toolchain.sh cargo test --workspace                                              # 本机，全部用例
tools/toolchain.sh cargo test --package box-sim --target powerpc-unknown-linux-gnu     # 某个 crate，某个交叉目标
tools/toolchain.sh cargo run --package xtask -- coverage                               # 各 crate 的行覆盖率
```

交叉目标上的用例经 QEMU 用户态模拟器运行，镜像中已配置。

## 4. 门禁

```sh
tools/ci/gate.sh
```

门禁在镜像内依次执行以下各项，任何一项失败即终止：

| 步骤 | 内容 |
| --- | --- |
| 格式 | `cargo fmt --check` |
| 静态检查 | `cargo clippy`，警告视为错误 |
| 文档 | `cargo doc`，警告视为错误：文档注释中的链接须指向存在的条目 |
| 架构规则 | `xtask architecture`，见 [ARCHITECTURE.md](ARCHITECTURE.md) 第 9 节 |
| 第三方声明 | `xtask notices`：`THIRD_PARTY_NOTICES.md` 的依赖表与 `Cargo.lock` 一致，各依赖的许可在允许之列 |
| 本机用例与覆盖率 | `xtask coverage`：全部用例，x86-64，以插桩运行；每个 crate 的行覆盖率不低于 95%，见 [TESTING.md](TESTING.md) 第 7 节 |
| 交叉用例 | 全部用例，分别编译到下表各目标并经 QEMU 运行 |
| 裸机编译检查 | 核心 crate（`xtask freestanding` 列出）编译到 `thumbv7em-none-eabihf` |

| 交叉目标 | 字长 | 字节序 | 用途 |
| --- | --- | --- | --- |
| `aarch64-unknown-linux-musl` | 64 位 | 小端 | 首批设备的架构 |
| `armv7-unknown-linux-musleabihf` | 32 位 | 小端 | 32 位设备 |
| `powerpc-unknown-linux-gnu` | 32 位 | 大端 | 确认代码不依赖字节序 |

提交之前运行门禁。新增 crate 时先在 `xtask/src/rules.rs` 登记它所在的层与允许的依赖（见
[ARCHITECTURE.md](ARCHITECTURE.md) 第 9 节）；新增第三方依赖时在 `THIRD_PARTY_NOTICES.md` 的依赖表中登记，
`xtask notices` 核对该表与 `Cargo.lock` 一致。
