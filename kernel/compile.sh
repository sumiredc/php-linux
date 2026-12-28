#!/usr/bin/env bash
# build.sh がコンテナの中で動かす。取得 → 検証 → 変換 → コンパイル。
# 使い方: compile.sh <キー>
set -euo pipefail
cd "$(dirname "$0")"
key=$1
jobs=${JOBS:-4}

step() { echo "[${SECONDS}s] $*"; }

# 失敗したときに、前の入力から作った出力を使わせない
rm -rf out build/c build/out
mkdir -p build/c build/out/include

step 取得と検証
./assets.py fetch unkernel build/unkernel.wasm
./assets.py fetch wabt build/wabt.tar.xz
./assets.py section build/unkernel.wasm unkernel.initrd build/out/initrd
./assets.py section build/unkernel.wasm unkernel.cmdline build/out/cmdline

step wasm2c のビルド
wabt=build/wabt-$(sha256sum build/wabt.tar.xz | cut -c1-16)
if [[ ! -x $wabt/bin/wasm2c ]]; then
  rm -rf build/wabt-*
  mkdir -p "$wabt/src"
  tar xf build/wabt.tar.xz -C "$wabt/src" --strip-components=1
  cmake -S "$wabt/src" -B "$wabt/bin" -DCMAKE_BUILD_TYPE=Release -DCMAKE_CXX_FLAGS=-w \
    -DBUILD_TESTS=OFF -DBUILD_LIBWASM=OFF -DUSE_INTERNAL_SHA256=ON >/dev/null
  cmake --build "$wabt/bin" --target wasm2c --parallel "$jobs" >/dev/null
fi

step C への変換
# 記号名の接頭辞 (w2c_kernel_) を unkernel 側の名前に左右されないようにする
"$wabt/bin/wasm2c" build/unkernel.wasm --module-name=kernel --num-outputs=48 --output=build/c/kernel.c
cp build/c/kernel.h include/wasm-rt.h build/out/include/

# JIT (PRD §5.4) で kw_run などを差し替えるときは、ここで build/c の定義を改名する。
# 同じファイル内からも呼ばれるため、リンク時の差し替えでは漏れる。

step コンパイル
cflags=(
  -std=gnu17 -O2 -w -Iinclude
  # Rust の実行ファイル (PIE) にリンクする
  -fPIE
  # 浮動小数点を wasm の仕様に合わせる。aarch64 の gcc は既定で積和を 1 命令にまとめる
  -ffp-contract=off -frounding-math -fsignaling-nans
  -fno-strict-aliasing
  # 大きなフレームがスタックのガードページを飛び越えないようにする。
  # 12 は 4 KiB ごとに触れる指定 (aarch64 の既定は 64 KiB)
  -fstack-clash-protection --param=stack-clash-protection-guard-size=12
  # 途中で止めたタスクのスタックを巻き戻す余地と、バックトレースのために残す
  -fasynchronous-unwind-tables
)
# 大きいファイルから始めて、最後に 1 つだけ残るのを避ける
find build/c -name '*.c' -printf '%s %p\n' | sort -rn | cut -d' ' -f2 |
  xargs -P "$jobs" -I{} sh -ec 'src=$1; shift; gcc "$@" -c "$src" -o "${src%.c}.o"' _ {} "${cflags[@]}"
ar rcsD build/out/libkernel.a build/c/*.o

echo "$key" >build/out/key
step 検査
./check.sh build/out
mv build/out out
rm -rf build/c
step 完了
