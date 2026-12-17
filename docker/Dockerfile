FROM rust:1.100.1-slim-bookworm

RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        gcc-powerpc-linux-gnu \
        libc6-dev-powerpc-cross \
        qemu-user \
    && rm -rf /var/lib/apt/lists/*

RUN rustup component add rustfmt clippy llvm-tools \
    && rustup target add \
        aarch64-unknown-linux-musl \
        armv7-unknown-linux-musleabihf \
        powerpc-unknown-linux-gnu \
        thumbv7em-none-eabihf

ENV CASTLINK_HW_TOOLCHAIN=1
WORKDIR /work
