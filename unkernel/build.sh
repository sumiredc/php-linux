#!/usr/bin/env bash
# 保管した材料だけを使い、通信せずに unkernel.wasm (1 CPU 用) をビルドする。x86_64 の Docker が必要。
# 使い方: unkernel/build.sh <材料の置き場所> <出力先>
# 並列数は JOBS で変える (既定は 3)。
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# == 2 ]] || { sed -n '2,4s/^# //p' "$0" >&2; exit 2; }
materials=$(cd "$1" && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)
jobs=${JOBS:-3}

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

# イメージも材料の 1 つなので、読み込む前に照合する
(cd "$materials" && sha256 -c "$here/SHA256SUMS")
# 普段のビルドの版だけが上がり、ここが取り残されるのを防ぐ
grep -qF "$(awk '$2 == "unkernel.wasm" { print $1 }' "$here/SHA256SUMS")" "$here/../kernel/pins.toml" ||
  { echo 'kernel/pins.toml の unkernel と版が違う' >&2; exit 1; }

docker load --quiet --input "$materials/builder-image.tar.gz"
rm -f "$out/unkernel.wasm"
docker run --rm --init --platform linux/amd64 --pull never --network none --user "$(id -u):$(id -g)" \
  --cap-drop ALL --security-opt no-new-privileges --cpus "$jobs" --memory 6g --env JOBS="$jobs" \
  --volume "$here:/scripts:ro" --volume "$here/../kernel/assets.py:/scripts-kernel/assets.py:ro" \
  --volume "$materials:/materials:ro" --volume "$out:/out" \
  php-linux-unkernel-builder:8c60aa6 /scripts/compile.sh
