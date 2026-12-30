#!/usr/bin/env bash
# .so のメモリ検査を Docker の中で動かす。kernel/out がないか古ければビルドする。
#   ci/memory.sh             全て
#   ci/memory.sh asan        AddressSanitizer で、Rust と C のテストを動かす
#   ci/memory.sh valgrind    Valgrind で、PHP のテストを動かす
#   ci/memory.sh defects     わざと欠陥を入れた写しで、上の 2 つが見つけることを確かめる
# 詳細は ci/memory/README.md を参照。
set -euo pipefail
cd "$(dirname "$0")/.."

case $#:${1-} in
  0: | 1:asan | 1:valgrind | 1:defects) ;;
  *)
    sed -n '2,7s/^# //p' "$0" >&2
    exit 2
    ;;
esac

kernel/build.sh
images/fetch.sh

channel() { sed -nE 's/^channel = "(.*)"$/\1/p' "$1"; }
base=php-linux-ci:memory-base
image=php-linux-ci:memory
docker build --quiet --tag "$base" - <ci/php-vm.Dockerfile
docker build --quiet --tag "$image" --build-arg "BASE=$base" \
  --build-arg "RUST_VERSION=$(channel rust-toolchain.toml)" \
  --build-arg "NIGHTLY=$(channel fuzz/rust-toolchain.toml)" \
  - <ci/memory/Dockerfile

# 手元のファイルは変えない。中の写しを使う。
# SYS_PTRACE は、ci/php-vm.Dockerfile で権限を付けた perl だけが使う
exec docker run --rm --init --cap-add SYS_PTRACE \
  --user "$(id -u):$(id -g)" \
  --volume "$PWD:/src:ro" \
  --env HOME=/tmp --env CARGO_HOME=/tmp/cargo \
  --env NIGHTLY="$(channel fuzz/rust-toolchain.toml)" \
  --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" --env RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}" \
  --env VALGRIND_OPTS \
  "$image" /src/ci/memory/check.sh "$@"
