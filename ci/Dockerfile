# ci/local.sh 用。版は rust-toolchain.toml から渡す
ARG RUST_VERSION
# rust-toolchain.toml の版を上げるときは、digest も一緒に直す。digest があると、タグは見られない
FROM rust:${RUST_VERSION}-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e
RUN rustc --version | grep -qF "rustc $RUST_VERSION "
RUN apt-get update \
  && apt-get install -y --no-install-recommends git jq libcap2-bin \
  && rm -rf /var/lib/apt/lists/* \
  && rustup component add clippy rustfmt \
  && rustup target add aarch64-unknown-none
# ci/inspect-process.pl と ci/inject-syscall.pl 用
RUN cp /usr/bin/perl /usr/local/bin/perl-ptrace \
  && setcap cap_sys_ptrace,cap_dac_override+ep /usr/local/bin/perl-ptrace
ENV SANDBOX_PRIVILEGED_PERL=/usr/local/bin/perl-ptrace
