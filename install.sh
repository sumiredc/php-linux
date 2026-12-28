#!/usr/bin/env bash
# 使い方: ./install.sh <ディレクトリ>
# cargo build --release でできた .so とワーカーを置き、.so の絶対パスを埋め込んだ FFI 用ヘッダーを作る。
# ヘッダーは場所に依存するため、ディレクトリを移すときは、移した先で作り直す。
set -euo pipefail

(($# == 1)) || { sed -n '2,4s/^# //p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")" && pwd)
built=${CARGO_TARGET_DIR:-$root/target}/release
library=libphp_linux_sandbox.so
header=php_linux_sandbox.ffi.h

mkdir -p "$1"
dest=$(cd "$1" && pwd -P)
# PHP は FFI_LIB の値を、次の " までそのまま読む
[[ $dest != *[\"$'\n']* ]] || { echo "パスに引用符と改行は使えない: $dest" >&2; exit 1; }

# 動いている PHP が使う .so を書き換えないように、別名で置いてから入れ替える
new=$(mktemp -d "$dest/.install.XXXXXX")
trap 'rm -rf "$new"' EXIT
install -m 755 "$built/$library" "$built/php-linux-worker" "$new/"
template=$(<"$root/crates/sandbox-ffi/include/$header")
printf '%s\n' "${template%%@FFI_LIB@*}$dest/$library${template#*@FFI_LIB@}" >"$new/$header"
chmod 644 "$new/$header"
mv -f "$new"/* "$dest/"
