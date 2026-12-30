#!/usr/bin/env bash
# できた unkernel.wasm を、普段と同じ手順で変換し、カーネル CI と同じ検査を動かす。
# commit 済みの内容の写しの中で行うため、普段のビルド (kernel/out) は変わらない。
# 基本イメージと wabt は、配布が止まっても動くように、材料の写しを使う。
# 使い方: unkernel/check.sh <材料の置き場所> <unkernel.wasm> <空の作業場所>
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
[[ $# == 3 && -d $1 && -f $2 ]] || { sed -n '2,5s/^# //p' "$0" >&2; exit 2; }
materials=$(cd "$1" && pwd)
mkdir -p "$3"
work=$(cd "$3" && pwd)
[[ -z $(ls -A "$work") ]] || { echo "$work が空でない" >&2; exit 1; }

git -C "$root" archive HEAD | tar x -C "$work"
mkdir -p "$work/kernel/build" "$work/images/out"
cp "$2" "$work/kernel/build/unkernel.wasm"
# kernel/build.sh と images/fetch.sh は、置いてある物の SHA-256 も確かめ、合えば取得しない
cp "$materials/wabt-1.0.36.tar.xz" "$work/kernel/build/wabt.tar.xz"
cp "$materials/alpine.erofs" "$work/images/out/alpine.erofs"
cd "$work"

sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi <"$1" | cut -d' ' -f1; }
published=$(awk '$2 == "unkernel.wasm" { print $1 }' unkernel/SHA256SUMS)
built=$(sha256 kernel/build/unkernel.wasm)
# 固定値を変えると、置いてある物が取得済みとして使われる
sed "s/$published/$built/" kernel/pins.toml >kernel/build/pins.toml
grep -qF "$built" kernel/build/pins.toml
mv kernel/build/pins.toml kernel/pins.toml

ci/local.sh kernel
