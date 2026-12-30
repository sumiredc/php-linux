#!/usr/bin/env bash
# fetch.sh がコンテナの中で動かす。できた物の照合は、fetch.sh がホストで行う。
set -euo pipefail
export HOME=/tmp
cd /materials

file() { # 名前 URL
  local want got
  want=$(awk -v name="$1" '$2 == name { print $1 }' /scripts/SHA256SUMS)
  [[ -n $want ]] || { echo "$1 が SHA256SUMS にない" >&2; exit 1; }
  if [[ ! -f $1 ]]; then
    # 途中で止まる配布元があるため、遅すぎれば切って続きから取り直す
    curl --fail --silent --show-error --location --proto '=https' --retry 20 --retry-all-errors --continue-at - \
      --speed-limit 50000 --speed-time 20 --output "$1.partial" "$2"
    got=$(sha256sum <"$1.partial" | cut -d' ' -f1)
    if [[ $got != "$want" ]]; then
      # 残すと、次の実行が壊れた物の続きから取ろうとする
      rm -f "$1.partial"
      echo "$1: SHA-256 が違う (期待: $want, 実際: $got)" >&2
      exit 1
    fi
    mv "$1.partial" "$1"
  fi
}

repository() { # 名前 URL タグ commit [git fetch の引数...]
  local name=$1 url=$2 tag=$3 commit=$4 dir got
  shift 4
  [[ ! -f $name.tar ]] || return 0
  dir=$(mktemp -d)
  git init --quiet --bare "$dir/$name"
  git -C "$dir/$name" -c transfer.fsckObjects=true fetch --quiet "$@" "$url" "refs/tags/$tag:refs/tags/$tag"
  got=$(git -C "$dir/$name" rev-parse "$tag^{commit}")
  [[ $got == "$commit" ]] || { echo "$name: $tag の commit が違う (期待: $commit, 実際: $got)" >&2; exit 1; }
  tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf "$name.tar.partial" \
    --exclude="$name/hooks" -C "$dir" "$name"
  mv "$name.tar.partial" "$name.tar"
  rm -rf "$dir"
}

release=https://github.com/pithings/unkernel/releases/download/v0.3.0-261211-8c60aa6
file unkernel.wasm "$release/unkernel.wasm"
file alpine.erofs "$release/alpine.erofs"
file wabt-1.0.36.tar.xz https://github.com/WebAssembly/wabt/releases/download/1.0.36/wabt-1.0.36.tar.xz
file binaryen-version_133-x86_64-linux.tar.gz \
  https://github.com/WebAssembly/binaryen/releases/download/version_133/binaryen-version_133-x86_64-linux.tar.gz
file zig-x86_64-linux-0.16.0.tar.xz https://ziglang.org/download/0.16.0/zig-x86_64-linux-0.16.0.tar.xz
file node-v26.15.1-linux-x64.tar.xz https://nodejs.org/dist/v26.15.1/node-v26.15.1-linux-x64.tar.xz

repository unkernel.git https://github.com/pithings/unkernel.git v0.3.0-261211-8c60aa6 \
  8c60aa603a3e57e385b2abc7217702faf9a6cf81
repository linux.git https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git v7.3.8 \
  5c986616994475d0e5f56f22dfddd2fadcd2c07b --depth 1
repository llvm.git https://github.com/llvm/llvm-project.git llvmorg-22.1.8 \
  ca7933e47d3a3451d81e72ac174dcb5aa28b59d1 --depth 1
