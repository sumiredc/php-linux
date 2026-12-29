#!/usr/bin/env bash
# bench/workloads.json の処理で、実行時間のうち kw_run の中 (ゲストの計算) にいる割合を測る。Linux で動かし、Rust と
# jq が要る。macOS では bench/run.sh kw-run を使う。先に kernel/build.sh と images/build-python.sh を実行しておく。
#   bench/kw-run.sh [回数]  既定は 3 回
set -euo pipefail
cd "$(dirname "$0")/.."

# report.py は入力の用意が要るため除く
jq --raw-output0 '.[] | select(.command | any(contains("report.py")) | not)
  | .name, (.command | length + 1), .command[], .vm' bench/workloads.json |
  SANDBOX_REQUIRE_KERNEL=1 cargo bench --locked --package sandbox-worker --bench kw_run -- \
    "$PWD/images/out/python.erofs" "${1-3}"
