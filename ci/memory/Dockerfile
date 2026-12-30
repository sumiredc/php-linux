# ci/memory.sh 用。ci/php-vm.Dockerfile のイメージ (BASE) に、Rust と Valgrind を足す。
# nightly の版は fuzz/rust-toolchain.toml から渡す
ARG RUST_VERSION
ARG BASE
FROM rust:${RUST_VERSION}-slim-trixie AS rust
ARG NIGHTLY
RUN rustup toolchain install "$NIGHTLY" --profile minimal

FROM ${BASE}
RUN apt-get update \
  && apt-get install -y --no-install-recommends gcc libc6-dev patch valgrind \
  && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
