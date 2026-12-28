#!/usr/bin/env bash
set -euxo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
# ワーカーのテストは、カーネルが必要なため ci/worker.sh で動かす
cargo test --workspace --exclude sandbox-worker --locked

# C に公開する関数は host_functions! で定義する。直接書くと、スタックの残りの検査が漏れる
if grep -rn --include='*.rs' --exclude=host.rs --exclude=trap.rs no_mangle crates/sandbox-worker; then
  echo 'host_functions! を使う' >&2
  exit 1
fi

# GPL-2.0-only のワーカーに、Apache-2.0 だけの crate を混ぜない (PRD §2.4)。
# AND でつながれた条件は、全てに従う必要がある
cargo metadata --locked --format-version 1 |
  jq -e '[.packages[] | select(.license // "不明" | split(" AND ") | all(test("MIT|GPL-2.0-only|Unicode-3.0")) | not)
    | "\(.name): \(.license)"] | if . == [] then "ライセンス OK" else "ライセンスを確認する: \(.)\n" | halt_error(1) end'
