# ci/local.sh 用。版は rust-toolchain.toml から渡す
ARG RUST_VERSION
FROM rust:${RUST_VERSION}-slim-trixie
RUN apt-get update \
  && apt-get install -y --no-install-recommends git jq \
  && rm -rf /var/lib/apt/lists/* \
  && rustup component add clippy rustfmt
