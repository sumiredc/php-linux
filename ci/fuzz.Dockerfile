# ci/fuzz.sh 用。nightly の版は fuzz/rust-toolchain.toml から、土台の版は rust-toolchain.toml から渡す
ARG RUST_VERSION
FROM rust:${RUST_VERSION}-slim-trixie
ARG NIGHTLY
# g++ は libFuzzer のビルドに使う
RUN apt-get update \
  && apt-get install -y --no-install-recommends g++ \
  && rm -rf /var/lib/apt/lists/* \
  && rustup toolchain install "$NIGHTLY" --profile minimal \
  && cargo install cargo-fuzz --version 0.13.2 --locked
