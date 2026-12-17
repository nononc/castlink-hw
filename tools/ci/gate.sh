#!/usr/bin/env bash
# 门禁：格式、静态检查、文档中的链接、架构规则、第三方声明、本机上带覆盖率度量的全部用例、
# 各交叉目标上的全部用例、核心 crate 在裸机目标上的编译检查。
# 在构建镜像之外调用时，自动转入镜像内执行。
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
if [ -z "${CASTLINK_HW_TOOLCHAIN:-}" ]; then
    exec "$repo/tools/toolchain.sh" tools/ci/gate.sh "$@"
fi
cd "$repo"

cross_targets=(
    aarch64-unknown-linux-musl
    armv7-unknown-linux-musleabihf
    powerpc-unknown-linux-gnu
)
freestanding_target=thumbv7em-none-eabihf

step() {
    printf '\n== %s\n' "$*"
    "$@"
}

step cargo fmt --all --check
step cargo clippy --workspace --all-targets --locked -- --deny warnings
RUSTDOCFLAGS='--deny warnings' step cargo doc --workspace --no-deps --locked --quiet
step cargo run --quiet --locked --package xtask -- architecture
step cargo run --quiet --locked --package xtask -- notices
step cargo run --quiet --locked --package xtask -- coverage
for target in "${cross_targets[@]}"; do
    step cargo test --workspace --locked --target "$target"
done
freestanding_crates=$(cargo run --quiet --locked --package xtask -- freestanding)
for crate in $freestanding_crates; do
    step cargo check --package "$crate" --locked --target "$freestanding_target"
done

printf '\n门禁通过\n'
