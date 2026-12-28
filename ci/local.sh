#!/usr/bin/env bash
# 軽量 CI と同じ検査を Docker (Linux) の中で動かす。
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -nE 's/^channel = "(.*)"$/\1/p' rust-toolchain.toml)
image=php-linux-ci:rust-$version

docker build --quiet --tag "$image" --build-arg "RUST_VERSION=$version" - <ci/Dockerfile

# CI と同じく毎回まっさらな状態からビルドする。ホストの target/ とも混ざらない
docker run --rm --init \
  --user "$(id -u):$(id -g)" \
  --volume "$PWD:/work" --workdir /work \
  --env CARGO_TARGET_DIR=/tmp/target \
  --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
  "$image" sh -ec 'ci/selftest.sh; ci/rust.sh'

ci/php-docker.sh
