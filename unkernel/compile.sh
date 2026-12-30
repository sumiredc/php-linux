#!/usr/bin/env bash
# build.sh がコンテナの中で動かす。上流の kernel/build.sh を、取得元だけを手元の写しに変えて動かす。
set -euo pipefail
materials=/materials
work=/tmp/work
export HOME=$work/home

step() { echo "[${SECONDS}s] $*"; }

step 材料の展開
mkdir -p "$HOME" "$work/tools"
for name in unkernel linux llvm; do tar xf "$materials/$name.git.tar" -C "$work"; done
for name in zig-x86_64-linux-0.16.0 node-v26.15.1-linux-x64; do
  tar xf "$materials/$name.tar.xz" -C "$work/tools"
  PATH=$work/tools/$name:$work/tools/$name/bin:$PATH
done
export PATH

src=$work/unkernel
git -c advice.detachedHead=false clone --quiet --branch v0.3.0-261211-8c60aa6 "file://$work/unkernel.git" "$src"
[[ $(git -C "$src" rev-parse HEAD) == 8c60aa603a3e57e385b2abc7217702faf9a6cf81 ]]

# 上流のスクリプトは変えず、取得元を写しに向ける。必要なファイルだけを取り出す指定も、写しで受け付ける
export LINUX_REPO=file://$work/linux.git
git config --global "url.file://$work/llvm.git.insteadOf" https://github.com/llvm/llvm-project.git
git config --global uploadpack.allowFilter true
git config --global uploadpack.allowAnySHA1InWant true
mkdir -p "$src/vendor/downloads"
cp "$materials"/binaryen-*.tar.gz "$src/vendor/downloads/"

# 固定した busybox が配布元から消えたため、initrd は作らず、配布版から取り出して使う。
# 置いておくと、上流の kernel/build.sh がカーネルと一緒にまとめる
mkdir -p "$src/vendor/build/initramfs"
/scripts-kernel/assets.py section "$materials/unkernel.wasm" unkernel.initrd "$src/vendor/build/initramfs/base.cpio"

cd "$src"
step wasm-ld
kernel/build.sh toolchain

step kwemu
# 上流の配布版と同じ指定。ビルドした CPU によって結果が変わらないようにする
zig build -Dkwemu-jit=true -Dcpu=baseline "-j$JOBS"

step カーネル
KWEMU=$src/zig-out/lib/libkwemu.a KW_SMP=0 kernel/build.sh kernel

cp vendor/build/bundle/unkernel.wasm /out/unkernel.wasm.partial
mv /out/unkernel.wasm.partial /out/unkernel.wasm
cp vendor/build/kernel/.config /out/config
step 完了
sha256sum /out/unkernel.wasm
