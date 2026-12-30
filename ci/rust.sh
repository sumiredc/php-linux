#!/usr/bin/env bash
set -euxo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
# テストは、できた .so を読み込む。cargo test は .so を所定の場所に置かない
cargo build --package sandbox-ffi --locked
# ワーカーのテストと、VM を動かす .so のテストは、カーネルが必要なため ci/worker.sh と ci/ffi.sh で動かす
cargo test --workspace --exclude sandbox-worker --locked

# C に公開する関数は host_functions! で定義する。直接書くと、スタックの残りの検査が漏れる
if grep -rn --include='*.rs' --exclude=host.rs --exclude=trap.rs no_mangle crates/sandbox-worker; then
  echo 'host_functions! を使う' >&2
  exit 1
fi

# PHP のプロセスに読み込まれる .so は、MIT で使える物だけで作る
cargo tree --locked --package sandbox-ffi --edges normal,build --target all --prefix none --format '{p}: {l}' |
  awk '!/: .*MIT/ { print "ライセンスを確認する: " $0 > "/dev/stderr"; bad = 1 } END { exit bad }'

# GPL-2.0-only のワーカーに、Apache-2.0 だけの crate を混ぜない (PRD §2.4)。
# AND でつながれた条件は、全てに従う必要がある。
# cbindgen (MPL-2.0) はヘッダーの生成だけに使い、配布物には入らない
cargo metadata --locked --format-version 1 |
  jq -e '[.packages[] | select(.name != "cbindgen") | select(.license // "不明" | split(" AND ") | all(test("MIT|GPL-2.0-only|Unicode-3.0")) | not)
    | "\(.name): \(.license)"] | if . == [] then "ライセンス OK" else "ライセンスを確認する: \(.)\n" | halt_error(1) end'

# ファジングの対象 (fuzz/) が、製品の変更で壊れていないかだけを見る。動かすのは heavy.yml。
# libFuzzer (C++) はリンクしないため、空の物で代えてビルドを省く
target=${CARGO_TARGET_DIR:-$PWD/target}
ar rcs "$target/libfuzzer.a"
in_fuzz() { CARGO_TARGET_DIR=$target CUSTOM_LIBFUZZER_PATH=$target/libfuzzer.a cargo "$1" --manifest-path fuzz/Cargo.toml "${@:2}"; }
in_fuzz fmt --check
# カーネルが要る対象は、ここではリンクしない。中身は、カーネル CI の sandbox-worker のテストが動かす
in_fuzz clippy --all-targets --features kernel --locked -- -D warnings
in_fuzz test --lib --locked
# 製品と違う版の依存関係を試さない
awk '/^name = / { name = $3 }
  /^version = "/ && NR == FNR { product[name]; same[name, $3] }
  /^version = "/ && NR != FNR && name in product && !((name, $3) in same) {
    print "fuzz/Cargo.lock の版を Cargo.lock に合わせる: " name " " $3 > "/dev/stderr"; bad = 1 }
  END { exit bad }' Cargo.lock fuzz/Cargo.lock
