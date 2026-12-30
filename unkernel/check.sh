#!/usr/bin/env bash
# できた unkernel.wasm を、普段と同じ手順で変換し、カーネル CI と同じ検査を動かす。
# commit 済みの内容の写しの中で行うため、普段のビルド (kernel/out) は変わらない。
# 使い方: unkernel/check.sh <unkernel.wasm> <空の作業場所>
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
[[ $# == 2 && -f $1 ]] || { sed -n '2,4s/^# //p' "$0" >&2; exit 2; }
mkdir -p "$2"
work=$(cd "$2" && pwd)
[[ -z $(ls -A "$work") ]] || { echo "$work が空でない" >&2; exit 1; }

git -C "$root" archive HEAD | tar x -C "$work"
mkdir -p "$work/kernel/build"
cp "$1" "$work/kernel/build/unkernel.wasm"
cd "$work"

sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi <"$1" | cut -d' ' -f1; }
published=$(awk '$2 == "unkernel.wasm" { print $1 }' unkernel/SHA256SUMS)
built=$(sha256 kernel/build/unkernel.wasm)
# 固定値を変えると、置いてある物が取得済みとして使われる
sed "s/$published/$built/" kernel/pins.toml >kernel/build/pins.toml
grep -qF "$built" kernel/build/pins.toml
mv kernel/build/pins.toml kernel/pins.toml

ci/local.sh kernel
