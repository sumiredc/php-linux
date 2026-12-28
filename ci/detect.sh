#!/usr/bin/env bash
# 使い方: ci/detect.sh <比較元の commit> [比較先の commit]
# 変更があった領域を JSON 配列で出力する。領域は ci/areas/ のファイル名で、中身は 1 行 1 つの拡張正規表現
# (空行は全てのパスに一致するため書かない)。
set -euo pipefail

base=$1
head=${2:-HEAD}
areas_dir=$(cd "$(dirname "$0")/areas" && pwd)

# 最初の push や force push では比較元がないため、全ての領域を対象にする
if git rev-parse --quiet --verify "$base^{commit}" >/dev/null; then
  # -z は日本語などのパスの引用を防ぎ、--no-renames は移動元のパスも対象にする
  files=$(git diff --name-only --no-renames -z "$base" "$head" | tr '\0' '\n')
else
  echo "比較元 $base がないため、全ての領域を対象にする" >&2
  files=ci/
fi

matches() { # grep の引数。正規表現の誤り (終了コード 2) は「一致なし」とせず失敗にする
  local status=0
  grep -qE "$@" <<<"$files" || status=$?
  ((status <= 1)) || exit "$status"
  return "$status"
}

selected=()
for area in "$areas_dir"/*; do
  if matches '^(\.github/(workflows|actions)|ci)/' || matches -f "$area"; then
    selected+=("\"$(basename "$area")\"")
  fi
done

(IFS=,; echo "[${selected[*]-}]")
