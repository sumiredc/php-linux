#!/usr/bin/env bash
# 変更検出と集約の判定をテストする。
set -euo pipefail

ci=$(cd "$(dirname "$0")" && pwd)
workflow=$ci/../.github/workflows/ci.yml
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

check() { # 名前 期待値 実際の値
  if [[ $2 == "$3" ]]; then
    echo "ok: $1"
  else
    echo "NG: $1 (期待: $2, 実際: $3)"
    failures=$((failures + 1))
  fi
}

# --- 変更検出 ---
cd "$tmp"
git init -q
git config user.name test
git config user.email test@example.invalid
git config commit.gpgsign false
git config core.hooksPath /dev/null
mkdir crates
echo 'seed' >crates/moved.rs
git add .
git commit -qm base
base=$(git rev-parse HEAD)

all=$(cd "$ci/areas" && printf '%s\n' * | jq -Rsc 'split("\n")[:-1]')

areas_for() { # パス
  git checkout -q --detach "$base"
  mkdir -p "$(dirname "$1")"
  echo changed >"$1"
  git add .
  git commit -qm change
  "$ci/detect.sh" "$base"
}

has_rust() { # パス
  areas_for "$1" | jq 'any(. == "rust")'
}

check '文書だけ' '[]' "$(has_rust README.md >/dev/null; "$ci/detect.sh" "$base")"
check 'docs の下' false "$(has_rust docs/crates/a.md)"
check 'crate' true "$(has_rust crates/a/src/lib.rs)"
check '日本語のパス' true "$(has_rust crates/a/日本語.rs)"
check 'Cargo.lock' true "$(has_rust Cargo.lock)"
check 'ツールチェーン' true "$(has_rust rust-toolchain.toml)"
check 'カーネル' '["kernel"]' "$(has_rust kernel/pins.toml >/dev/null; "$ci/detect.sh" "$base")"
check 'イメージ' '["kernel"]' "$(areas_for images/fetch.sh)"
check 'ワーカー' '["kernel","rust"]' "$(areas_for crates/sandbox-worker/src/lib.rs)"
check 'ワーカーが使う crate' '["kernel","rust"]' "$(areas_for crates/sandbox-proto/src/lib.rs)"
check 'JIT の crate' '["kernel","rust"]' "$(areas_for crates/sandbox-jit/src/lib.rs)"
check '.so の crate' '["kernel","rust"]' "$(areas_for crates/sandbox-ffi/src/lib.rs)"
check 'ワーカーに関係しない crate ならカーネルは対象外' '["rust"]' "$(areas_for crates/a/src/lib.rs)"
check 'ファジングの対象' '["rust"]' "$(areas_for fuzz/src/bin/a.rs)"
check 'カーネルのテストが使う種' '["kernel","rust"]' "$(areas_for fuzz/seeds/vsock/00)"
check 'PHP だけ' '["kernel","php"]' "$(areas_for php/src/Config.php)"
check 'composer.lock' '["kernel","php"]' "$(areas_for composer.lock)"
check 'PHP の検査の設定' '["php"]' "$(areas_for phpstan.neon)"
check 'crate だけなら PHP は対象外' false "$(areas_for crates/a/src/lib.rs | jq 'any(. == "php")')"
check 'workflow' "$all" "$(has_rust .github/workflows/ci.yml >/dev/null; "$ci/detect.sh" "$base")"
check 'ci' "$all" "$(has_rust ci/rust.sh >/dev/null; "$ci/detect.sh" "$base")"

git checkout -q --detach "$base"
git mv crates/moved.rs moved.txt
git commit -qm move
check '対象の外への移動' '["rust"]' "$("$ci/detect.sh" "$base")"

check '変更なし' '[]' "$("$ci/detect.sh" HEAD)"
check '比較元がない' "$all" "$("$ci/detect.sh" 0000000000000000000000000000000000000000 2>/dev/null)"
check '手動実行 (比較元が空)' "$all" "$("$ci/detect.sh" '' 2>/dev/null)"
check '比較先が不正なら失敗' 失敗 "$("$ci/detect.sh" "$base" no-such-ref >/dev/null 2>&1 && echo 成功 || echo 失敗)"

mkdir -p broken/areas
cp "$ci/detect.sh" broken/
echo '(' >broken/areas/rust
check '正規表現の誤りなら失敗' 失敗 "$(broken/detect.sh "$base" >/dev/null 2>&1 && echo 成功 || echo 失敗)"

# --- 集約 ---
gate() { # changes の結果 rust の結果 [選ばれた領域]
  jq -n --arg c "$1" --arg r "$2" --arg a "${3-[]}" \
    '{changes: {result: $c, outputs: {areas: $a}}, rust: {result: $r}}' |
    "$ci/gate.sh" >/dev/null 2>&1 && echo 成功 || echo 失敗
}

check '全て成功' 成功 "$(gate success success '["rust"]')"
check '選ばれたのに飛ばされた' 失敗 "$(gate success skipped '["rust"]')"
check '領域と同じ名前のジョブがない' 失敗 "$(gate success success '["rust","php"]')"
check '領域が空' 失敗 "$(gate success success '')"
check '対象外は飛ばす' 成功 "$(gate success skipped)"
check 'ジョブの失敗' 失敗 "$(gate success failure)"
check 'ジョブの取り消し' 失敗 "$(gate success cancelled)"
check '検出の失敗' 失敗 "$(gate failure skipped)"
check '検出の取り消し' 失敗 "$(gate cancelled skipped)"
check '検出が飛ばされた' 失敗 "$(gate skipped skipped)"
check '空の入力' 失敗 "$("$ci/gate.sh" </dev/null >/dev/null 2>&1 && echo 成功 || echo 失敗)"
check 'needs が空' 失敗 "$(echo '{}' | "$ci/gate.sh" >/dev/null 2>&1 && echo 成功 || echo 失敗)"

# needs への追加を忘れると、そのジョブの失敗を集約ジョブが見落とす
jobs=$(sed -n '/^jobs:/,$p' "$workflow" | sed -nE 's/^  ([A-Za-z0-9_-]+):([[:space:]].*)?$/\1/p' | grep -vx gate | sort)
needs=$(sed -n '/^  gate:$/,$p' "$workflow" | sed -nE 's/^      - ([A-Za-z0-9_-]+)$/\1/p' | sort)
check '集約ジョブが全てのジョブを待つ' "$jobs" "$needs"

exit $((failures > 0))
