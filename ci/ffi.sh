#!/usr/bin/env bash
# .so から本物のワーカーを動かすテスト。カーネル CI で動かす。先に kernel/build.sh と images/fetch.sh を実行して
# おく。
#   ci/ffi.sh        テストを動かす
#   ci/ffi.sh build  ビルドして、PHP のテスト (ci/php-vm.sh) で使う lib/ に置くだけ
set -euxo pipefail
cd "$(dirname "$0")/.."

export SANDBOX_REQUIRE_KERNEL=1
# 配布する物と同じ、最適化したビルドで動かす。エラーの検査は、軽量 CI でも最適化なしで動く
cargo build --package sandbox-ffi --package sandbox-worker --locked --release
if [[ ${1-} == build ]]; then
  ./install.sh lib
  exit
fi
cargo test --package sandbox-ffi --locked --release -- --include-ignored

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
dir=$(cd "$dir" && pwd -P)
./install.sh "$dir/app"
[[ $(sed -n 2p "$dir/app/php_linux_sandbox.ffi.h") == "#define FFI_LIB \"$dir/app/libphp_linux_sandbox.so\"" ]]
[[ -x $dir/app/php-linux-worker && -f $dir/app/libphp_linux_sandbox.so ]]
cmp images/out/alpine.erofs "$dir/app/alpine.erofs"
[[ ! -L $dir/app/alpine.erofs && -s $dir/app/php-linux-images.json ]]
# 登録したイメージは、置き直しても残る
echo '{"default": "a", "images": {"a": "/a"}}' >"$dir/app/php-linux-images.json"
./install.sh "$dir/app"
grep -q '"/a"' "$dir/app/php-linux-images.json"
[[ -z $(find "$dir/app" -name '.install.*') ]]

# PHP が読めないパスは断る。リンク先と、末尾の改行も調べる
for name in 'a b' 日本語 'a"b' $'a\n'; do
  mkdir "$dir/$name"
  ln -sfn "$dir/$name" "$dir/link"
  for path in "$dir/$name" "$dir/link"; do
    if ./install.sh "$path"; then
      echo "断るはずのパスに置いた: $path" >&2
      exit 1
    fi
  done
  [[ -z $(ls -A "$dir/$name") ]]
done
