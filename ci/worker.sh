#!/usr/bin/env bash
# ワーカーと JIT のテスト。カーネル CI で動かす。先に kernel/build.sh と images/fetch.sh を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

# kernel/out がなければ、カーネルを使うテストを省かずに失敗させる
export SANDBOX_REQUIRE_KERNEL=1
# JIT の差分テストが、ゲストのプログラムを組み立てるのに使う
rustup target add aarch64-unknown-none
# 配布するのは最適化した物で、スタックの使い方や命令の順番が変わるため、両方で動かす
cargo test --package sandbox-worker --package sandbox-jit --locked
cargo test --package sandbox-worker --package sandbox-jit --locked --release
