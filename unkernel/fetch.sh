#!/usr/bin/env bash
# unkernel のビルドに使う材料を取得し、固定値と照合する。ある物は飛ばす。通信と Docker が必要。
# 使い方: unkernel/fetch.sh <材料の置き場所>
# git の写しとイメージは、作り直すと SHA-256 が変わる。変わったら SHA256SUMS も直す。
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# == 1 ]] || { sed -n '2,4s/^# //p' "$0" >&2; exit 2; }
mkdir -p "$1"
materials=$(cd "$1" && pwd)
image=php-linux-unkernel-builder:8c60aa6

if [[ ! -f $materials/builder-image.tar.gz ]]; then
  docker build --platform linux/amd64 --tag "$image" - <"$here/Dockerfile"
  docker save "$image" | gzip -n >"$materials/builder-image.tar.gz.partial"
  mv "$materials/builder-image.tar.gz.partial" "$materials/builder-image.tar.gz"
else
  docker load --quiet --input "$materials/builder-image.tar.gz"
fi

docker run --rm --init --platform linux/amd64 --pull never --user "$(id -u):$(id -g)" \
  --cap-drop ALL --security-opt no-new-privileges --cpus 3 --memory 6g \
  --volume "$here:/scripts:ro" --volume "$materials:/materials" \
  "$image" /scripts/fetch-in-container.sh
