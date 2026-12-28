#!/usr/bin/env bash
# ワーカーのテスト。カーネル CI で動かす。先に kernel/build.sh を実行しておく。
set -euxo pipefail
cd "$(dirname "$0")/.."

# kernel/out がなければ、カーネルを使うテストを省かずに失敗させる
export SANDBOX_REQUIRE_KERNEL=1
cargo test --package sandbox-worker --locked
