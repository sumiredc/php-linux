# ci/local.sh 用。版は rust-toolchain.toml から渡す
ARG RUST_VERSION
FROM rust:${RUST_VERSION}-slim-trixie
RUN apt-get update \
  && apt-get install -y --no-install-recommends git jq libcap2-bin \
  && rm -rf /var/lib/apt/lists/* \
  && rustup component add clippy rustfmt \
  && rustup target add aarch64-unknown-none
# ci/inspect-process.pl と ci/inject-syscall.pl 用
RUN cp /usr/bin/perl /usr/local/bin/perl-ptrace \
  && setcap cap_sys_ptrace,cap_dac_override+ep /usr/local/bin/perl-ptrace
ENV SANDBOX_PRIVILEGED_PERL=/usr/local/bin/perl-ptrace
