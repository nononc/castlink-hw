#!/usr/bin/env bash
# 在构建镜像内执行给定的命令。镜像按 Dockerfile 的内容命名，Dockerfile 变更后自动重新构建。
#
# 容器带内存上限（默认 8g，环境变量 CASTLINK_HW_MEMORY 可改），不另行提供交换区：
# 失控的构建或用例在容器内被终止，不影响宿主机上的其他进程。
# 容器内的进程崩溃时不写出内存转储：转储写在工作目录中，其中有进程当时的全部内存。
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
image="castlink-hw-toolchain:$(sha256sum "$repo/docker/Dockerfile" | cut -c1-12)"

if ! docker image inspect "$image" >/dev/null 2>&1; then
    docker build --tag "$image" "$repo/docker"
fi

terminal=()
if [ -t 0 ] && [ -t 1 ]; then
    terminal=(--interactive --tty)
fi

memory=${CASTLINK_HW_MEMORY:-8g}

exec docker run --rm ${terminal[@]+"${terminal[@]}"} \
    --memory "$memory" \
    --memory-swap "$memory" \
    --ulimit core=0 \
    --user "$(id -u):$(id -g)" \
    --volume "$repo:/work" \
    --workdir /work \
    --env CARGO_HOME=/work/.cargo-home \
    --env HOME=/tmp \
    "$image" "$@"
