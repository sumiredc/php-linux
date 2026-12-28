#!/usr/bin/env bash
# 使い方: ./install.sh <ディレクトリ>
# cargo build --release でできた .so とワーカー、images/fetch.sh で取得した基本イメージを置き、.so の絶対
# パスを埋め込んだ FFI 用ヘッダーを作る。イメージの設定 (php-linux-images.json) は、なければ作り、
# あれば変えない。ヘッダーは場所に依存するため、ディレクトリを移すときは、移した先で作り直す。
set -euo pipefail
unset CDPATH # 設定されていると、cd が別の場所に移り、パスを出力する
LC_ALL=C     # 下の検査を、文字ではなくバイトの単位で行う

(($# == 1)) || { sed -n '2,5s/^# //p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")" && pwd)
built=${CARGO_TARGET_DIR:-$root/target}/release
library=libphp_linux_sandbox.so
header=php_linux_sandbox.ffi.h
image=$root/images/out/alpine.erofs
images=php-linux-images.json

# PHP の FFI は、FFI_LIB に空白と制御文字を認めず、x86_64 では ASCII 以外も認めない。" は値の終わりになる
check() { # パス
  [[ $1 != *[!\!-~]* && $1 != *\"* ]] ||
    { printf 'パスには、空白と " を除く、表示できる ASCII だけを使える: %q\n' "$1" >&2; exit 1; }
}
check "$1"
[[ -f $image ]] || { echo "$image がない。images/fetch.sh を実行する" >&2; exit 1; }
mkdir -p -- "$1"
dest=$(cd -- "$1" && pwd -P && echo .)
dest=${dest%$'\n.'} # $(...) は末尾の改行を全て除くため、印を付けて残す
check "$dest"

# 動いている PHP が使う .so を書き換えないように、別名で置いてから入れ替える
new=$(mktemp -d "$dest/.install.XXXXXX")
trap 'rm -rf "$new"' EXIT
install -m 755 "$built/$library" "$built/php-linux-worker" "$new/"
template=$(<"$root/crates/sandbox-ffi/include/$header")
printf '%s\n' "${template%%@FFI_LIB@*}$dest/$library${template#*@FFI_LIB@}" >"$new/$header"
chmod 644 "$new/$header"
# リンクではなく写す。images/out/ を消しても、置いた先だけを別の場所やコンテナに移しても使えるようにするため
install -m 644 "$image" "$new/"
if [[ ! -e $dest/$images && ! -L $dest/$images ]]; then
  printf '%s\n' '{' '  "default": "alpine",' '  "images": {' '    "alpine": "alpine.erofs"' '  }' '}' >"$new/$images"
  chmod 644 "$new/$images"
fi
mv -f "$new"/* "$dest/"
