#!/usr/bin/env bash
# カーネルを C に変換し、静的ライブラリにする。出力は kernel/out/ (README.md を参照)。
#   kernel/build.sh        ビルドする。入力が前回と同じなら何もしない
#   kernel/build.sh check  出力の検査と、ビルド手順のテストを行う
#   kernel/build.sh key    入力から決まるキーを出力する (CI のキャッシュ用)
# 並列数は JOBS で変える (既定は 4)。
set -euo pipefail
cd "$(dirname "$0")"

sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }

# 出力に影響しない物だけを除く。新しいファイルは自動でキーに入る
key() {
  local arch file
  arch=$(uname -m)
  [[ $arch != arm64 ]] || arch=aarch64
  {
    echo "$arch"
    find . \( -path ./out -o -path ./build \) -prune -o -type f \
      ! -name README.md ! -name check.sh ! -name test.sh ! -name .DS_Store -print | LC_ALL=C sort |
      while IFS= read -r file; do echo "$file $(sha256 <"$file")"; done
  } | sha256
}

in_container() {
  local image
  # 別の worktree のビルドと取り違えないように、タグではなく ID で動かす
  image=$(docker build --quiet - <Dockerfile)
  docker run --rm --init --user "$(id -u):$(id -g)" \
    --volume "$PWD:/kernel" --workdir /kernel \
    --env JOBS="${JOBS:-4}" --env HOME=/tmp --env PYTHONDONTWRITEBYTECODE=1 \
    "$image" "$@"
}

case ${1-build} in
  key) key ;;
  check) in_container sh -ec './check.sh; ./test.sh' ;;
  build)
    key=$(key)
    if [[ -f out/key && $(<out/key) == "$key" ]]; then
      echo "kernel/out は最新"
      exit
    fi
    in_container ./compile.sh "$key"
    ;;
  *)
    sed -n '2,6s/^# //p' build.sh >&2
    exit 2
    ;;
esac
