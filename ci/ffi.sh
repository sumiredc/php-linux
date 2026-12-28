#!/usr/bin/env bash
# .so から本物のワーカーを動かすテスト。カーネル CI で動かす。先に kernel/build.sh を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

export SANDBOX_REQUIRE_KERNEL=1
# 配布する物と同じ、最適化したビルドで動かす。エラーの検査は、軽量 CI でも最適化なしで動く
cargo build --package sandbox-ffi --package sandbox-worker --locked --release
cargo test --package sandbox-ffi --locked --release -- --include-ignored

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
./install.sh "$dir/a b"
[[ $(sed -n 2p "$dir/a b/php_linux_sandbox.ffi.h") == "#define FFI_LIB \"$(cd "$dir" && pwd -P)/a b/libphp_linux_sandbox.so\"" ]]
[[ -x $dir/a\ b/php-linux-worker && -f $dir/a\ b/libphp_linux_sandbox.so ]]

# この後の PHP のテスト (ci/php-vm.sh) で使う
./install.sh lib
