#!/usr/bin/env bash
# 基本イメージ (unkernel の Alpine) を images/out/ に取得し、SHA-256 を確かめる。取得済みなら検証だけを行う。
# kernel/ の下に置くと、版を変えるたびにカーネルのビルドのキャッシュが無効になる。
set -euo pipefail
cd "$(dirname "$0")"

# 版を上げるときは、sha256 を必ず一緒に直す
version=0.3.0-261211-8c60aa6
sha256=562fe5903b78ff621cb06ba89c16a07a62eb951fbbad3a2873975a09541c28bc
url=https://github.com/pithings/unkernel/releases/download/v$version/alpine.erofs

if ! grep -qxF "version = \"$version\"" ../kernel/pins.toml; then
  echo "イメージの版 $version が、kernel/pins.toml の unkernel の版と違う" >&2
  exit 1
fi

out=out/alpine.erofs
partial=$out.$$.partial

actual() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi <"$1" | cut -d' ' -f1; }

if [[ ! -f $out || $(actual "$out") != "$sha256" ]]; then
  mkdir -p out
  rm -f "$out"
  trap 'rm -f "$partial"' EXIT
  curl --fail --silent --show-error --location --proto '=https' --retry 3 --max-time 120 --output "$partial" "$url"
  got=$(actual "$partial")
  if [[ $got != "$sha256" ]]; then
    echo "alpine.erofs: SHA-256 が違う (期待: $sha256, 実際: $got)" >&2
    exit 1
  fi
  # 検証を通った物だけを置く
  mv "$partial" "$out"
fi
echo "alpine.erofs $version: SHA-256 OK"
