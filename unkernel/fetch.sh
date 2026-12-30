#!/usr/bin/env bash
# unkernel のビルドに使う材料を取得し、固定値と照合する。ある物は照合だけを行う。通信と Docker が必要。
# 使い方: unkernel/fetch.sh <材料の置き場所>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $# == 1 ]] || { sed -n '2,3s/^# //p' "$0" >&2; exit 2; }
mkdir -p "$1"
materials=$(cd "$1" && pwd)
image=php-linux-unkernel-builder:8c60aa6

sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi <"$1" | cut -d' ' -f1; }

mismatched() { # ある材料のうち、SHA256SUMS と違う物の名前を出す
  local want name
  while read -r want name; do
    [[ ! -e $materials/$name || $(sha256 "$materials/$name") == "$want" ]] || echo "$name"
  done <"$here/SHA256SUMS"
}

# 照合は必ずホストで行う。イメージも材料なので、差し替わっていれば、その中での照合は信用できない
bad=$(mismatched)
if [[ -n $bad ]]; then
  printf 'SHA256SUMS と違う材料がある。何も動かさずに止める:\n%s\n' "$bad" >&2
  echo '自分で作り直した物なら SHA256SUMS を直し、そうでなければ消してから、もう一度動かす' >&2
  exit 1
fi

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

while read -r _ name; do
  [[ -f $materials/$name ]] || { echo "$name がない" >&2; exit 1; }
done <"$here/SHA256SUMS"
bad=$(mismatched)
if [[ -z $bad ]]; then
  echo '全ての材料が SHA256SUMS と一致した'
  exit
fi
printf 'SHA256SUMS と違う材料:\n%s\n' "$bad" >&2
if ! grep -qvE '^(builder-image\.tar\.gz|(unkernel|linux|llvm)\.git\.tar)$' <<<"$bad"; then
  # 始めの照合は通っているため、違うのは今回作った物だけ
  cat >&2 <<'END'
どれも今回作り直した物で、中身が正しくても SHA-256 は変わる。git の写しは、固定した commit と一致している。
この写しを使うなら、次の値で unkernel/SHA256SUMS の行を置き換える:
END
  while read -r name; do echo "$(sha256 "$materials/$name")  $name"; done <<<"$bad" >&2
fi
exit 1
