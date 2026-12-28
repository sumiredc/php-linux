#!/usr/bin/env bash
set -euxo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
# ワーカーのテストは、カーネルが必要なため ci/worker.sh で動かす
cargo test --workspace --exclude sandbox-worker --locked

# GPL-2.0-only のワーカーに、Apache-2.0 だけの crate を混ぜない (PRD §2.4)
cargo metadata --locked --format-version 1 |
  jq -e '[.packages[] | select(.license // "" | test("MIT|GPL-2.0-only") and (test("AND Apache") | not) | not)
    | "\(.name): \(.license)"] | if . == [] then "ライセンス OK" else "ライセンスを確認する: \(.)\n" | halt_error(1) end'
